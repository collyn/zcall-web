//! Zalo relay ("ZRTP") packet framing over UDP :4200.
//!
//! - Media (types 3/5/7/13/15, client -> server): 1 byte type, u32 LE server token, payload.
//! - Media down (types 4/14, server -> client): 1 byte type, RTP right after.
//! - Control (type 1) and server reply (type 2): 21-byte header
//!   `type | magic | u32 0 | u32 seq | u32 uid | u32 token | u16 cmd | u8 subCmd`, then payload.
//!
//! Ported from zalo-for-linux `native/engines/zcall/native-engine/zrtp-packet.js`
//! (BSD-3-Clause, see NOTICE): what a 1-1 call needs, and the group (SFU) packets
//! of a group call.

pub mod msg {
    pub const CONTROL: u8 = 0x01;
    pub const SERVER_REPLY: u8 = 0x02;
    pub const AUDIO_RTP: u8 = 0x03;
    pub const AUDIO_RTP_DOWN: u8 = 0x04;
    pub const AUDIO_RTCP_A: u8 = 0x05;
    pub const AUDIO_RTCP: u8 = 0x07;
    pub const VIDEO_RTP: u8 = 0x0d;
    pub const VIDEO_DOWN: u8 = 0x0e;
    pub const VIDEO_RTCP: u8 = 0x0f;
    pub const P2P_EXT: u8 = 0x7f;
}

pub mod cmd {
    pub const PING: u16 = 2;
    pub const END_CALL: u16 = 3;
    pub const INIT_CALL_CALLER: u16 = 11;
    pub const INIT_CALL_CALLEE: u16 = 12;
    pub const REQ_FORWARD: u16 = 32;
    pub const ROOM_UPDATED: u16 = 50;
    pub const ZAVI_PING: u16 = 0x33;
}

pub const MAGIC: u8 = 0x7e;
pub const CONTROL_HEADER_LEN: usize = 21;
pub const MEDIA_HEADER_LEN: usize = 5;

/// Who started the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Caller,
    Callee,
}

struct Header {
    msg_type: u8,
    magic: u8,
    seq: u32,
    uid: u32,
    token: u32,
    cmd: u16,
    sub_cmd: u8,
}

impl Header {
    fn control(magic: u8, uid: u32, token: u32, cmd: u16, sub_cmd: u8) -> Self {
        Self { msg_type: msg::CONTROL, magic, seq: 0, uid, token, cmd, sub_cmd }
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.push(self.msg_type);
        out.push(self.magic);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.uid.to_le_bytes());
        out.extend_from_slice(&self.token.to_le_bytes());
        out.extend_from_slice(&self.cmd.to_le_bytes());
        out.push(self.sub_cmd);
    }
}

fn put_u16_str(out: &mut Vec<u8>, s: &[u8]) {
    let n = u16::try_from(s.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&s[..usize::from(n)]);
}

/// RequestInitZRTP: cmd 11 (caller) / 12 (callee), subCmd 2, sent to every candidate server.
pub fn init_zrtp(role: Role, uid: u32, peer_uid: u32, call_id: u32, sess_id: &str) -> Vec<u8> {
    let cmd = match role {
        Role::Caller => cmd::INIT_CALL_CALLER,
        Role::Callee => cmd::INIT_CALL_CALLEE,
    };
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + 10 + sess_id.len());
    Header::control(MAGIC, uid, 0, cmd, 0x02).write(&mut out);
    out.extend_from_slice(&call_id.to_le_bytes());
    out.extend_from_slice(&peer_uid.to_le_bytes());
    put_u16_str(&mut out, sess_id.as_bytes());
    out
}

/// Ping (cmd 2): magic 1, subCmd 1, u16str sessId. Every 6 s to the server(s) in use.
pub fn ping(uid: u32, token: u32, sess_id: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + 2 + sess_id.len());
    Header::control(0x01, uid, token, cmd::PING, 0x01).write(&mut out);
    put_u16_str(&mut out, sess_id.as_bytes());
    out
}

/// EndCall (cmd 3): to the kept server on hangup, and to every other server once one is chosen.
pub fn end_call(uid: u32, token: u32, call_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + 4);
    Header::control(MAGIC, uid, token, cmd::END_CALL, 0).write(&mut out);
    out.extend_from_slice(&call_id.to_le_bytes());
    out
}

/// ReqForward (cmd 32): relayed to the peer. Sub 10 once a second (status), sub 8 once after start.
pub fn req_forward(uid: u32, token: u32, seq: u32, sub_cmd: u8, payload: &[u8]) -> Vec<u8> {
    let mut h = Header::control(0x01, uid, token, cmd::REQ_FORWARD, sub_cmd);
    h.seq = seq;
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + payload.len());
    h.write(&mut out);
    out.extend_from_slice(payload);
    out
}

/// Payload of ReqForward sub 10: `[20, a, 1, 1, audio packets received last second, b]`.
pub fn req_forward_status(rx_per_second: u32) -> Vec<u8> {
    [20u32, 0, 1, 1, rx_per_second, 0].iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Payload layouts of the group InitZRTP, tried in this order on refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupLayout {
    Zero,
    Sub6,
    CallId,
    CallIdHost,
}

impl GroupLayout {
    pub const ALL: [Self; 4] = [Self::Zero, Self::Sub6, Self::CallId, Self::CallIdHost];

    pub fn name(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::Sub6 => "sub6",
            Self::CallId => "callId",
            Self::CallIdHost => "callIdHost",
        }
    }
}

/// Group InitZRTP (peer of the call): cmd 11 host / 12 member, subCmd 4 (6 for `Sub6`),
/// extra `[0, 5, 1, 1]`.
pub fn group_init_zrtp(host: bool, uid: u32, call_id: u32, host_call: u32, sess: &str, layout: GroupLayout) -> Vec<u8> {
    let cmd = if host { cmd::INIT_CALL_CALLER } else { cmd::INIT_CALL_CALLEE };
    let sub = if layout == GroupLayout::Sub6 { 0x06 } else { 0x04 };
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + 16 + sess.len());
    Header::control(MAGIC, uid, 0, cmd, sub).write(&mut out);
    match layout {
        GroupLayout::Sub6 => {
            out.extend_from_slice(&call_id.to_le_bytes());
            out.extend_from_slice(&[u8::from(host), 5, 0]);
        }
        _ => {
            let a = if layout == GroupLayout::Zero { 0 } else { call_id };
            let b = if layout == GroupLayout::CallIdHost { host_call } else { 0 };
            out.extend_from_slice(&a.to_le_bytes());
            out.extend_from_slice(&b.to_le_bytes());
        }
    }
    put_u16_str(&mut out, sess.as_bytes());
    put_u16_str(&mut out, &[0, 5, 1, 1]);
    out
}

/// InitZRTP of the screen share peer: cmd 12, subCmd 4, extra `[0, ff, 1, 0]`.
pub fn share_init_zrtp(share_uid: u32, sess: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + 16 + sess.len());
    Header::control(MAGIC, share_uid, 0, cmd::INIT_CALL_CALLEE, 0x04).write(&mut out);
    out.extend_from_slice(&[0; 8]);
    put_u16_str(&mut out, sess.as_bytes());
    put_u16_str(&mut out, &[0, 0xff, 1, 0]);
    out
}

/// ZaviPing (cmd 0x33, subCmd 1), the group keepalive. `video` is the "sending
/// camera" byte; `None` is the share peer's ping, which has no extra.
pub fn zavi_ping(uid: u32, token: u32, sess: &str, video: Option<bool>) -> Vec<u8> {
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + 15 + sess.len());
    Header::control(MAGIC, uid, token, cmd::ZAVI_PING, 0x01).write(&mut out);
    out.extend_from_slice(&[0; 8]);
    put_u16_str(&mut out, sess.as_bytes());
    if let Some(on) = video {
        put_u16_str(&mut out, &[0, 5, u8::from(on)]);
    }
    out
}

/// One layer we send, as VidQualConfig announces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerInfo {
    pub id: u8,
    pub kbps: u32,
    pub width: u16,
    pub height: u16,
}

fn group_ctl(uid: u32, token: u32, seq: u32, sub: u8, body: &[u8]) -> Vec<u8> {
    let mut h = Header::control(0x01, uid, token, cmd::REQ_FORWARD, sub);
    h.seq = seq;
    let mut out = Vec::with_capacity(CONTROL_HEADER_LEN + 2 + body.len());
    h.write(&mut out);
    put_u16_str(&mut out, body);
    out
}

/// cmd 32 sub 0x0c VidQualConfig: the layers we send.
pub fn vid_qual_config(uid: u32, token: u32, seq: u32, layers: &[LayerInfo]) -> Vec<u8> {
    let layers = &layers[..layers.len().min(255)];
    let mut body = Vec::with_capacity(1 + 9 * layers.len());
    body.push(u8::try_from(layers.len()).unwrap_or(u8::MAX));
    for l in layers {
        body.push(l.id);
        body.extend_from_slice(&l.kbps.to_le_bytes());
        body.extend_from_slice(&l.width.to_le_bytes());
        body.extend_from_slice(&l.height.to_le_bytes());
    }
    group_ctl(uid, token, seq, 0x0c, &body)
}

/// cmd 32 sub 0x0d VidQualReq: which layer of each member we want (at most 200).
pub fn vid_qual_req(uid: u32, token: u32, seq: u32, entries: &[(u32, u8)]) -> Vec<u8> {
    let entries = &entries[..entries.len().min(200)];
    let mut body = Vec::with_capacity(1 + 5 * entries.len());
    body.push(u8::try_from(entries.len()).unwrap_or(u8::MAX));
    for (member, q) in entries {
        body.extend_from_slice(&member.to_le_bytes());
        body.push(*q);
    }
    group_ctl(uid, token, seq, 0x0d, &body)
}

/// cmd 50 ROOM_UPDATED data: u32 LE UIDs; a length that is not a multiple of 4 is refused.
pub fn parse_room(data: &[u8]) -> Option<Vec<u32>> {
    if !data.len().is_multiple_of(4) {
        return None;
    }
    Some(data.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

/// Wrap an outgoing media packet: type byte + server token + payload.
pub fn wrap_media(msg_type: u8, token: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(MEDIA_HEADER_LEN + payload.len());
    out.push(msg_type);
    out.extend_from_slice(&token.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// A packet received from a relay server, decoded as far as a 1-1 call needs.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming<'a> {
    /// Media from the server: type 4 (audio) / 14 (video) carry RTP right after the type byte.
    Media { msg_type: u8, rtp: &'a [u8] },
    /// Plain RTCP of the peer: type 5 (audio channel) / 15 (video channel), 5-byte header.
    Rtcp { video: bool, data: &'a [u8] },
    /// Answer to InitZRTP. `res` 0 = accepted, with the media token and our public address.
    InitReply { res: u32, call_id: u32, token: u32, public_addr: Option<String> },
    /// Any other control or reply packet.
    Control { msg_type: u8, uid: u32, cmd: u16, sub_cmd: u8, data: &'a [u8] },
    /// P2P or unknown.
    Other { msg_type: u8 },
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

pub fn parse(buf: &[u8]) -> Option<Incoming<'_>> {
    let msg_type = *buf.first()?;
    match msg_type {
        msg::AUDIO_RTP_DOWN | msg::VIDEO_DOWN => Some(Incoming::Media { msg_type, rtp: &buf[1..] }),
        msg::AUDIO_RTCP_A | msg::VIDEO_RTCP if buf.len() > MEDIA_HEADER_LEN => {
            Some(Incoming::Rtcp { video: msg_type == msg::VIDEO_RTCP, data: &buf[MEDIA_HEADER_LEN..] })
        }
        msg::CONTROL | msg::SERVER_REPLY if buf.len() >= CONTROL_HEADER_LEN => {
            let cmd = le16(buf, 18)?;
            let sub_cmd = buf[20];
            let data = &buf[CONTROL_HEADER_LEN..];
            let init = cmd == cmd::INIT_CALL_CALLER || cmd == cmd::INIT_CALL_CALLEE;
            if init && msg_type == msg::SERVER_REPLY && data.len() >= 4 {
                let res = le32(data, 0)?;
                let (mut call_id, mut token, mut public_addr) = (0, 0, None);
                if res == 0 && data.len() >= 12 {
                    call_id = le32(data, 4)?;
                    token = le32(data, 8)?;
                    if let Some(n) = le16(data, 12) {
                        let s = data.get(14..14 + usize::from(n)).unwrap_or(&[]);
                        public_addr = Some(s.iter().map(|&c| char::from(c)).collect());
                    }
                }
                return Some(Incoming::InitReply { res, call_id, token, public_addr });
            }
            Some(Incoming::Control { msg_type, uid: le32(buf, 10)?, cmd, sub_cmd, data })
        }
        _ => Some(Incoming::Other { msg_type }),
    }
}
