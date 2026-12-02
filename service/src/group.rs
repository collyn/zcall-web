//! One group call's media path: the SFU instead of a relay.
//!
//! The flow follows zalo-for-linux `backends/zrtc-media.js` (BSD-3-Clause):
//! - prepare: group InitZRTP (cmd 11 host / 12 member, subCmd 4) to every server,
//!   timing as 1-1; a refusal (res != 0) moves on to the next payload layout.
//!   The SFU answers with 12 bytes: no public address.
//! - start(server): EndCall the other servers, then ZaviPing + VidQualReq +
//!   VidQualConfig now and every 5 s, transport-cc every 50 ms. No SR / RR, no
//!   Ping cmd 2, no ReqForward sub 10 / 8.
//! - every member is an SSRC (= its media UID) under one SRTP key (or plain RTP);
//!   audio is handed on per SSRC, video reassembled per SSRC.
//! - the screen share is a second peer with its own UDP socket: its packets
//!   go to [`GroupCall::take_share_out`], the host sends them from that socket.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::rtcp::{self, NackTracker, TwccRecorder};
use crate::rtp::{self, GroupVideo, Sfu};
use crate::session::{
    relay_addr, Out, Reply, INIT_RETRY, INIT_TRIES, INIT_WAIT, MAX_OPUS, MAX_SERVERS, MAX_VIDEO_FRAME, MAX_VIDEO_QUEUE,
    PLI_MIN_GAP, TWCC_INTERVAL, VIDEO_BURST, VIDEO_TICK,
};
use crate::srtp::{RocTracker, RtpView, SessionKeys, Unprotected};
use crate::video::{self, Assembler};
use crate::zrtp::{self, msg, GroupLayout, Incoming, LayerInfo, Role};

pub const ZAVI_PING_INTERVAL: Duration = Duration::from_secs(5);
/// Screen packets per 1 ms tick: a 720p key frame sent at once loses its tail.
pub const SHARE_BURST: usize = 6;
/// SSRCs we keep state for (members + their screen shares).
pub const MAX_MEMBERS: usize = 64;
const AUDIO_DEDUP: usize = 256;
const MAX_LAYERS: usize = 64;

/// What the extension sends with `prepare` for a group call.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupParams {
    pub role: Role,
    #[serde(deserialize_with = "wrap_u32")]
    pub call_id: u32,
    #[serde(deserialize_with = "wrap_u32")]
    pub local_uid: u32,
    #[serde(default, deserialize_with = "wrap_u32")]
    pub host_call: u32,
    /// `callSetting.session`.
    pub sess_id: String,
    pub servers: Vec<String>,
    #[serde(default)]
    pub zrtc_config: Value,
}

/// callId is a signed int32 in Zalo's signalling: take it as the same 32 bits.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn wrap_u32<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let v = <i64 as serde::Deserialize>::deserialize(d)?;
    if v < i64::from(i32::MIN) || v > i64::from(u32::MAX) {
        return Err(serde::de::Error::custom("not a 32-bit number"));
    }
    Ok(v as u32)
}

// ---- zrtcConfig ----------------------------------------------------------------

/// JS `Number(x)`, near enough for config values. A missing key is NaN.
fn num(obj: &Value, key: &str) -> f64 {
    match obj.get(key) {
        None => f64::NAN,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) if s.trim().is_empty() => 0.0,
        Some(Value::String(s)) => s.trim().parse().unwrap_or(f64::NAN),
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Null) => 0.0,
        Some(_) => f64::NAN,
    }
}

/// JS ToInt32.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_possible_wrap)]
fn to_int32(x: f64) -> i32 {
    if x.is_finite() {
        x.trunc().rem_euclid(4_294_967_296.0) as u64 as u32 as i32
    } else {
        0
    }
}

#[allow(clippy::cast_sign_loss)]
fn to_uint32(x: f64) -> u32 {
    to_int32(x) as u32
}

/// `n > 0 ? trunc(n) : default`, as u32.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn positive(obj: &Value, key: &str, default: u32) -> u32 {
    let n = num(obj, key);
    if n > 0.0 {
        n.trunc().min(f64::from(u32::MAX)) as u32
    } else {
        default
    }
}

/// One row of the call's layer table: id = spatial * 3 + temporal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanLayer {
    pub id: u32,
    pub kbps: u32,
    pub width: u32,
    pub height: u32,
}

/// The camera layer the extension encodes (announced to the SFU as id 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Encode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub key_ms: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoPlan {
    /// Every layer of `groupcall.spatialLayers` (empty: no table).
    pub layers: Vec<PlanLayer>,
    pub encode: Encode,
    pub sfu: Option<Sfu>,
}

fn sfu_for(gc: &Value) -> Option<Sfu> {
    let codec = num(gc, "codec");
    if codec == 60.0 || codec == 61.0 {
        Some(Sfu::Short)
    } else if codec == 4.0 {
        None
    } else {
        Some(Sfu::Long)
    }
}

/// `groupVideoPlan` of zrtp-packet.js: `None` when the config has no usable
/// table. `cam_layer` is the spatial row to encode (1 by default, the lower one if absent).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn group_video_plan(config: &Value, cam_layer: usize) -> Option<VideoPlan> {
    let gc = config.get("groupcall").filter(|g| g.is_object())?;
    let spatial_layers = gc.get("spatialLayers")?.as_array()?;
    let t = num(gc, "temporalNum");
    let temporal = if t.is_finite() { (to_int32(t) & 0xff) as u32 } else { 0 };
    if temporal == 0 {
        return None;
    }
    let max_w = f64::from(positive(config, "maxWidth", 1280));
    let max_h = f64::from(positive(config, "maxHeight", 720));
    let key_ms = positive(config, "keyFrameIntervalMs", 1000);
    let mut layers = Vec::new();
    let mut rows: Vec<Encode> = Vec::new();
    let mut spatial = 0u32;
    for raw in spatial_layers.iter().take(MAX_LAYERS) {
        if !raw.is_object() {
            continue;
        }
        let (fnum, fden) = (num(raw, "factorNum"), num(raw, "factorDen"));
        if !fnum.is_finite() || !fden.is_finite() {
            continue;
        }
        let n = f64::from(to_int32(fnum) & 0xff);
        let d = f64::from(to_int32(fden) & 0xff);
        let kbps = num(raw, "bitrateKbps");
        let fps = num(raw, "fps");
        if d == 0.0 || !kbps.is_finite() || !fps.is_finite() || fps <= 0.0 {
            continue;
        }
        let width = to_int32((max_w * n / d).trunc()) & !1;
        let height = to_int32((max_h * n / d).trunc()) & !1;
        if width <= 0 || height <= 0 {
            continue;
        }
        let divided = kbps.trunc();
        for t in 0..temporal {
            let div = f64::from(1i32.wrapping_shl((temporal - 1 - t) & 31));
            let wire = to_uint32((divided / div).trunc());
            let row = PlanLayer { id: spatial * 3 + t, kbps: wire, width: width as u32, height: height as u32 };
            layers.push(row);
            if t == 0 {
                let fps = fps.trunc().min(f64::from(u32::MAX)) as u32;
                rows.push(Encode { width: row.width, height: row.height, fps, kbps: wire, key_ms });
            }
        }
        spatial += 1;
    }
    let mut encode = *rows.get(cam_layer.min(rows.len().checked_sub(1)?))?;
    // What the encoder is asked for comes from the server / inviter: keep it to something a
    // camera and an uplink can do.
    encode.width = encode.width.min(1920) & !1;
    encode.height = encode.height.min(1080) & !1;
    encode.fps = encode.fps.clamp(1, 60);
    encode.kbps = encode.kbps.clamp(1, 8000);
    encode.key_ms = encode.key_ms.clamp(200, 60_000);
    Some(VideoPlan { layers, encode, sfu: sfu_for(gc) })
}

/// The layer of a member to ask the SFU for (`selectQualityId`): from the
/// top, the first size whose shorter side fits the tile; with 3+ sizes the top
/// one only when the tile is as wide as its longer side. No tile: the lowest.
pub fn select_quality_id(layers: &[PlanLayer], tile_width: u32) -> u8 {
    let mut spatial: Vec<&PlanLayer> = Vec::new();
    let mut seen = HashSet::new();
    for l in layers {
        if seen.insert(l.id / 3) {
            spatial.push(l);
        }
    }
    let Some(&first) = spatial.first() else { return 0xff };
    let low = |l: &PlanLayer| (l.id & 0xff) as u8;
    if tile_width == 0 {
        return low(first);
    }
    let mut top = spatial.len();
    if let (true, Some(hi)) = (spatial.len() >= 3, spatial.last()) {
        if tile_width < hi.width.max(hi.height) {
            top -= 1;
        }
    }
    spatial[..top].iter().rev().find(|l| l.width.min(l.height) <= tile_width).map_or(low(first), |&l| low(l))
}

enum Crypto {
    Plain,
    Srtp { keys: Box<SessionKeys>, no_seq_audio: bool, no_seq_video: bool },
}

impl Crypto {
    fn from_config(cfg: &Value) -> Self {
        let Some(keys) = cfg.get("srtpKey").and_then(Value::as_str).and_then(SessionKeys::from_group_key) else {
            return Self::Plain;
        };
        let v = num(cfg, "srtpNoSeq");
        let no_seq_video = v.is_finite() && v != 0.0;
        let no_seq_audio = match cfg.get("audSrtpNoSeq") {
            None => no_seq_video,
            Some(_) => {
                let a = num(cfg, "audSrtpNoSeq");
                a.is_finite() && a != 0.0
            }
        };
        Self::Srtp { keys: Box::new(keys), no_seq_audio, no_seq_video }
    }

    fn mode(&self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Srtp { no_seq_audio: false, no_seq_video: false, .. } => "srtp",
            Self::Srtp { .. } => "srtp-noseq",
        }
    }

    fn protect(&self, video: bool, header: &[u8], payload: &[u8], seq: u16, ssrc: u32, roc: u32) -> Vec<u8> {
        match self {
            Self::Plain => [header, payload].concat(),
            Self::Srtp { keys, no_seq_audio, no_seq_video } => {
                if if video { *no_seq_video } else { *no_seq_audio } {
                    keys.protect_no_seq(header, payload, ssrc)
                } else {
                    keys.protect(header, payload, seq, ssrc, roc)
                }
            }
        }
    }

    /// Decrypt with the member's ROC guess, then 0, +1, -1 (zrtc-media.js `unprotectWithTracker`).
    fn open(&self, video: bool, rtp: &[u8], tracker: &RocTracker) -> Option<(Unprotected, u32)> {
        let view = RtpView::parse(rtp)?;
        let guess = tracker.guess(view.seq);
        match self {
            Self::Plain => {
                if rtp[0] >> 6 != 2 || view.header_len >= rtp.len() {
                    return None;
                }
                let p = Unprotected {
                    seq: view.seq,
                    ssrc: view.ssrc,
                    payload_type: view.payload_type,
                    payload: rtp[view.header_len..].to_vec(),
                };
                Some((p, guess))
            }
            Self::Srtp { keys, no_seq_audio, no_seq_video } => {
                if if video { *no_seq_video } else { *no_seq_audio } {
                    return keys.unprotect_no_seq(rtp).map(|p| (p, guess));
                }
                let mut tries = vec![guess, 0, guess.wrapping_add(1)];
                if guess > 0 {
                    tries.push(guess - 1);
                }
                let mut seen = Vec::with_capacity(4);
                for roc in tries {
                    if seen.contains(&roc) {
                        continue;
                    }
                    seen.push(roc);
                    if let Some(p) = keys.unprotect(rtp, roc) {
                        return Some((p, roc));
                    }
                }
                None
            }
        }
    }
}

// ---- the call --------------------------------------------------------------------

/// Something the group call has to tell the extension.
#[derive(Debug)]
pub enum GroupEvent {
    Prepared {
        best: Option<Reply>,
        answered: usize,
        refused: usize,
        layout: Option<&'static str>,
        /// false when the call's config carried no SRTP key: media goes unencrypted
        encrypted: bool,
    },
    Audio {
        ssrc: u32,
        seq: u16,
        payload: Vec<u8>,
        level: Option<u8>,
    },
    Video {
        ssrc: u32,
        key: bool,
        ts: u32,
        data: Vec<u8>,
    },
    /// cmd 50: everyone in the room, us included.
    Roster {
        uids: Vec<u32>,
    },
    MemberLeft {
        uid: u32,
    },
    /// cmd 3 about us: 1 the host ended the call, 2 we were removed.
    Removed {
        reason: u8,
    },
    /// `target` is "camera" or "share".
    KeyFrame {
        why: &'static str,
        target: &'static str,
    },
    ShareStarted {
        ok: bool,
    },
}

#[derive(Default, Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupStats {
    pub tx_audio: u64,
    pub rx_audio: u64,
    pub rx_audio_dup: u64,
    pub rx_bad_auth: u64,
    pub rx_control: u64,
    pub rx_foreign: u64,
    /// Packets of an SSRC past [`MAX_MEMBERS`] (dropped).
    pub rx_too_many: u64,
    pub tx_video_frames: u64,
    pub tx_video_packets: u64,
    pub rx_video_packets: u64,
    pub rx_video_frames: u64,
    pub rx_video_gaps: u64,
    pub key_requests: u64,
    pub pli_sent: u64,
    pub nack_sent: u64,
    pub twcc_sent: u64,
    pub zavi_pings: u64,
    pub vid_qual_req: u64,
    pub vid_qual_config: u64,
    pub audio_members: u64,
    pub video_members: u64,
    pub roster_updates: u64,
    pub tx_share_frames: u64,
    pub tx_share_packets: u64,
    pub share_key_requests: u64,
}

struct InitState {
    layout: usize,
    packet: Vec<u8>,
    sent_at: Instant,
    tries: u32,
    next_retry: Instant,
    finish_at: Option<Instant>,
    heard: Vec<SocketAddr>,
}

struct Member {
    roc: RocTracker,
    asm: Assembler,
    nack: NackTracker,
}

struct Share {
    uid: u32,
    server: SocketAddr,
    token: Option<u32>,
    init: Vec<u8>,
    tries: u32,
    retry_at: Option<Instant>,
    ping_at: Option<Instant>,
    seq: u16,
    tw_seq: u16,
    layer_seq: u16,
    ctl_seq: u32,
    key_sent: bool,
    queue: VecDeque<Vec<u8>>,
    drain_at: Option<Instant>,
    ts_base: u32,
    start: Instant,
    size: Option<(u16, u16)>,
}

pub struct GroupCall {
    pub params: GroupParams,
    crypto: Crypto,
    plan: VideoPlan,
    /// The plan came from the config's table (else the 640x360 fallback, no VidQualConfig).
    table: bool,
    share_kbps: u32,
    servers: Vec<SocketAddr>,
    replies: Vec<Reply>,
    refused: usize,
    init: Option<InitState>,
    layout: Option<GroupLayout>,
    active: Option<(SocketAddr, u32)>,
    clock: (Instant, f64),
    ping_at: Option<Instant>,
    twcc_at: Option<Instant>,
    // audio out
    a_seq: u16,
    a_roc: u32,
    a_ts: u32,
    // camera out
    v_seq: u16,
    v_roc: u32,
    v_ts_base: u32,
    v_start: Option<Instant>,
    v_key_sent: bool,
    tw_seq: u16,
    layer_seq: u16,
    v_queue: VecDeque<(SocketAddr, Vec<u8>)>,
    v_drain_at: Option<Instant>,
    ctl_seq: u32,
    camera_on: bool,
    // in
    audio_rocs: HashMap<u32, RocTracker>,
    seen_audio: HashSet<(u32, u32)>,
    seen_order: VecDeque<(u32, u32)>,
    video: HashMap<u32, Member>,
    twcc: TwccRecorder,
    twcc_media: u32,
    vid_wanted: Vec<u32>,
    vid_asked: HashMap<u32, u8>,
    tile: HashMap<u32, u32>,
    pli_at: HashMap<u32, Instant>,
    // screen share peer
    share: Option<Share>,
    share_ids: Vec<u32>,
    share_gen: u64,
    stopped: bool,
    share_out: Out,
    share_end_out: Out,
    pub stats: GroupStats,
}

fn ms_between(a: Instant, b: Instant) -> u64 {
    u64::try_from(b.saturating_duration_since(a).as_millis()).unwrap_or(u64::MAX)
}

impl GroupCall {
    pub fn new(mut params: GroupParams) -> Result<Self, String> {
        if params.sess_id.len() > 512 {
            return Err("sessId too long".into());
        }
        if params.local_uid == 0 {
            return Err("localUid missing".into());
        }
        if let Value::String(s) = &params.zrtc_config {
            params.zrtc_config = serde_json::from_str(s).unwrap_or(Value::Null);
        }
        let mut servers: Vec<SocketAddr> = Vec::new();
        for a in params.servers.iter().take(MAX_SERVERS).filter_map(|s| relay_addr(s)) {
            if !servers.contains(&a) {
                servers.push(a);
            }
        }
        if servers.is_empty() {
            return Err("no usable SFU (public IPv4 \"ip:port\")".into());
        }
        let cfg = &params.zrtc_config;
        let crypto = Crypto::from_config(cfg);
        let (plan, table) = match group_video_plan(cfg, 1) {
            Some(p) => (p, true),
            None => {
                let sfu = cfg.get("groupcall").filter(|g| g.is_object()).map_or(Some(Sfu::Short), sfu_for);
                let key_ms = positive(cfg, "keyFrameIntervalMs", 1000).clamp(200, 60_000);
                let encode = Encode { width: 640, height: 360, fps: 15, kbps: 300, key_ms };
                (VideoPlan { layers: Vec::new(), encode, sfu }, false)
            }
        };
        let share_kbps = positive(cfg, "maxShrScreenBr", 1500);
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        log::info!(
            "group call: {} server(s), media {}, encode {}x{} {} kbps, table {}",
            servers.len(),
            crypto.mode(),
            plan.encode.width,
            plan.encode.height,
            plan.encode.kbps,
            table
        );
        Ok(Self {
            params,
            crypto,
            plan,
            table,
            share_kbps,
            servers,
            replies: Vec::new(),
            refused: 0,
            init: None,
            layout: None,
            active: None,
            clock: (Instant::now(), wall),
            ping_at: None,
            twcc_at: None,
            a_seq: rand::random::<u16>() & 0x7fff,
            a_roc: 0,
            a_ts: rand::random::<u32>() & 0x7fff_ffff,
            v_seq: rand::random::<u16>() & 0x7fff,
            v_roc: 0,
            v_ts_base: rand::random::<u32>() & 0x7fff_ffff,
            v_start: None,
            v_key_sent: false,
            tw_seq: 1,
            layer_seq: 0,
            v_queue: VecDeque::new(),
            v_drain_at: None,
            ctl_seq: 0,
            camera_on: false,
            audio_rocs: HashMap::new(),
            seen_audio: HashSet::new(),
            seen_order: VecDeque::new(),
            video: HashMap::new(),
            twcc: TwccRecorder::default(),
            twcc_media: 0,
            vid_wanted: Vec::new(),
            vid_asked: HashMap::new(),
            tile: HashMap::new(),
            pli_at: HashMap::new(),
            share: None,
            share_ids: Vec::new(),
            share_gen: 0,
            stopped: false,
            share_out: Out::new(),
            share_end_out: Out::new(),
            stats: GroupStats::default(),
        })
    }

    fn uid(&self) -> u32 {
        self.params.local_uid
    }

    fn ms(&self, now: Instant) -> f64 {
        let (base, wall) = self.clock;
        if now >= base {
            wall + now.duration_since(base).as_secs_f64() * 1000.0
        } else {
            wall - base.duration_since(now).as_secs_f64() * 1000.0
        }
    }

    /// The camera layer to encode, for the extension's `plan` message.
    pub fn encode(&self) -> Encode {
        self.plan.encode
    }

    pub fn share_kbps(&self) -> u32 {
        self.share_kbps
    }

    /// SSRCs that are ours: the camera and every screen share id we used.
    fn ours(&self, ssrc: u32) -> bool {
        ssrc == 0 || ssrc == self.uid() || self.share_ids.contains(&ssrc)
    }

    fn init_packet(&self, layout: GroupLayout) -> Vec<u8> {
        let p = &self.params;
        zrtp::group_init_zrtp(p.role == Role::Caller, p.local_uid, p.call_id, p.host_call, &p.sess_id, layout)
    }

    /// Start InitZRTP with the first layout. Returns the packets to send now.
    pub fn prepare(&mut self, now: Instant) -> Out {
        let packet = self.init_packet(GroupLayout::ALL[0]);
        let out = self.servers.iter().map(|s| (*s, packet.clone())).collect();
        self.init = Some(InitState {
            layout: 0,
            packet,
            sent_at: now,
            tries: 1,
            next_retry: now + INIT_RETRY,
            finish_at: None,
            heard: Vec::new(),
        });
        out
    }

    fn best(&self) -> Option<&Reply> {
        self.replies.iter().min_by_key(|r| r.rtt_ms)
    }

    /// Init round over: a reply ends it; refusals only move on to the next layout.
    fn finish_init(&mut self, now: Instant, out: &mut Out, events: &mut Vec<GroupEvent>) {
        let Some(init) = self.init.take() else { return };
        let layout = GroupLayout::ALL[init.layout];
        if !self.replies.is_empty() {
            self.layout = Some(layout);
            log::info!("group InitZRTP accepted with layout {}", layout.name());
            events.push(GroupEvent::Prepared {
                best: self.best().cloned(),
                answered: self.replies.len(),
                refused: self.refused,
                layout: Some(layout.name()),
                encrypted: !matches!(self.crypto, Crypto::Plain),
            });
            return;
        }
        if self.refused > 0 && init.layout + 1 < GroupLayout::ALL.len() {
            let next = init.layout + 1;
            log::info!("group InitZRTP layout {} refused, trying {}", layout.name(), GroupLayout::ALL[next].name());
            let packet = self.init_packet(GroupLayout::ALL[next]);
            out.extend(self.servers.iter().map(|s| (*s, packet.clone())));
            self.refused = 0;
            self.init = Some(InitState {
                layout: next,
                packet,
                sent_at: now,
                tries: 1,
                next_retry: now + INIT_RETRY,
                finish_at: None,
                heard: Vec::new(),
            });
            return;
        }
        events.push(GroupEvent::Prepared {
            best: None,
            answered: 0,
            refused: self.refused,
            layout: None,
            encrypted: !matches!(self.crypto, Crypto::Plain),
        });
    }

    /// Keep `server` (or the fastest), EndCall the others, start the group timers.
    pub fn start(&mut self, server: Option<&str>, now: Instant) -> Result<(SocketAddr, Out), String> {
        self.init = None;
        let want: Option<SocketAddr> = server.and_then(|s| s.parse().ok());
        let chosen = want
            .and_then(|w| self.replies.iter().find(|r| r.server == w))
            .or_else(|| self.best())
            .cloned()
            .ok_or("no SFU answered InitZRTP")?;
        self.active = Some((chosen.server, chosen.token));
        let (uid, call_id) = (self.uid(), self.params.call_id);
        let mut out: Out = self
            .replies
            .iter()
            .filter(|r| r.server != chosen.server)
            .map(|r| (r.server, zrtp::end_call(uid, r.token, call_id)))
            .collect();
        self.zavi_tick(&mut out);
        self.ping_at = Some(now + ZAVI_PING_INTERVAL);
        self.twcc_at = Some(now + TWCC_INTERVAL);
        Ok((chosen.server, out))
    }

    /// EndCall (and the share peer's). Share packets go to [`GroupCall::take_share_out`].
    pub fn stop(&mut self) -> Out {
        let (uid, call_id) = (self.uid(), self.params.call_id);
        let out = match self.active {
            Some((s, t)) => vec![(s, zrtp::end_call(uid, t, call_id))],
            None => self.replies.iter().map(|r| (r.server, zrtp::end_call(uid, r.token, call_id))).collect(),
        };
        self.share_stop();
        self.stopped = true;
        self.active = None;
        self.init = None;
        self.ping_at = None;
        self.twcc_at = None;
        self.v_queue.clear();
        self.v_drain_at = None;
        out
    }

    fn zavi_tick(&mut self, out: &mut Out) {
        let Some((server, token)) = self.active else { return };
        out.push((server, zrtp::zavi_ping(self.uid(), token, &self.params.sess_id, Some(self.camera_on))));
        self.stats.zavi_pings += 1;
        out.extend(self.vid_qual_req());
        out.extend(self.vid_qual_config());
    }

    fn vid_qual_config(&mut self) -> Option<(SocketAddr, Vec<u8>)> {
        let (server, token) = self.active?;
        if !self.table {
            return None;
        }
        let e = self.plan.encode;
        let layer = LayerInfo {
            id: 0,
            kbps: e.kbps,
            width: u16::try_from(e.width).unwrap_or(u16::MAX),
            height: u16::try_from(e.height).unwrap_or(u16::MAX),
        };
        let pkt = zrtp::vid_qual_config(self.uid(), token, self.ctl_seq, &[layer]);
        self.ctl_seq = self.ctl_seq.wrapping_add(1);
        self.stats.vid_qual_config += 1;
        Some((server, pkt))
    }

    fn quality_for(&self, uid: u32) -> u8 {
        if self.share_ids.contains(&uid) || !self.table {
            return 0xff;
        }
        select_quality_id(&self.plan.layers, self.tile.get(&uid).copied().unwrap_or(0))
    }

    fn vid_qual_req(&mut self) -> Option<(SocketAddr, Vec<u8>)> {
        let (server, token) = self.active?;
        if self.vid_wanted.is_empty() {
            return None;
        }
        let entries: Vec<(u32, u8)> = self.vid_wanted.iter().map(|&u| (u, self.quality_for(u))).collect();
        for &(u, q) in &entries {
            self.vid_asked.insert(u, q);
        }
        let pkt = zrtp::vid_qual_req(self.uid(), token, self.ctl_seq, &entries);
        self.ctl_seq = self.ctl_seq.wrapping_add(1);
        self.stats.vid_qual_req += 1;
        Some((server, pkt))
    }

    /// The "sending video" byte of ZaviPing; goes out with the next ping.
    pub fn set_camera(&mut self, on: bool) {
        self.camera_on = on;
    }

    /// The extension drew this member's tile `width` px wide.
    pub fn set_tile(&mut self, ssrc: u32, width: u32) -> Out {
        if self.ours(ssrc) || (!self.tile.contains_key(&ssrc) && self.tile.len() >= MAX_MEMBERS) {
            return Out::new();
        }
        if self.tile.insert(ssrc, width) == Some(width) {
            return Out::new();
        }
        if self.vid_wanted.contains(&ssrc) && self.vid_asked.get(&ssrc) != Some(&self.quality_for(ssrc)) {
            return self.vid_qual_req().into_iter().collect();
        }
        Out::new()
    }

    /// One 20 ms Opus frame; `level` is -dBov (127 = silence).
    pub fn send_audio(&mut self, opus: &[u8], level: u8, now: Instant) -> Option<(SocketAddr, Vec<u8>)> {
        let (server, token) = self.active?;
        if opus.is_empty() || opus.len() > MAX_OPUS {
            return None;
        }
        let header = rtp::group_audio_header(self.a_seq, self.a_ts, self.uid(), level, self.ms(now));
        let pkt = self.crypto.protect(false, &header, opus, self.a_seq, self.uid(), self.a_roc);
        self.a_seq = self.a_seq.wrapping_add(1);
        if self.a_seq == 0 {
            self.a_roc = self.a_roc.wrapping_add(1);
        }
        self.a_ts = self.a_ts.wrapping_add(rtp::FRAME_SAMPLES);
        self.stats.tx_audio += 1;
        Some((server, zrtp::wrap_media(msg::AUDIO_RTP, token, &pkt)))
    }

    /// One camera access unit (Annex-B); big frames are paced like 1-1.
    pub fn send_video(&mut self, key: bool, annex_b: &[u8], now: Instant) -> (Out, Vec<GroupEvent>) {
        let Some((server, token)) = self.active else { return (Out::new(), Vec::new()) };
        if annex_b.is_empty() || annex_b.len() > MAX_VIDEO_FRAME {
            return (Out::new(), Vec::new());
        }
        let ask_key = vec![GroupEvent::KeyFrame { why: "start", target: "camera" }];
        if self.v_queue.len() > MAX_VIDEO_QUEUE {
            self.v_queue.clear();
            self.v_key_sent = false;
            if !key {
                return (Out::new(), ask_key);
            }
        }
        if !key && !self.v_key_sent {
            return (Out::new(), ask_key);
        }
        self.v_key_sent |= key;
        let start = *self.v_start.get_or_insert(now);
        let elapsed_ms = u32::try_from(now.duration_since(start).as_millis()).unwrap_or(u32::MAX);
        let ts = self.v_ts_base.wrapping_add(elapsed_ms.wrapping_mul(90));
        let pt = if key { video::KEY_PT } else { video::DELTA_PT };
        let ms = self.ms(now);
        let chunks = video::packetize(annex_b, video::MAX_CHUNK);
        let n = chunks.len();
        let paced = n > VIDEO_BURST || !self.v_queue.is_empty();
        let mut out = Out::new();
        for (i, chunk) in chunks.into_iter().enumerate() {
            if self.plan.sfu.is_some() {
                self.layer_seq = self.layer_seq.wrapping_add(1);
            }
            let fields = GroupVideo {
                pt,
                seq: self.v_seq,
                ts,
                ssrc: self.uid(),
                tw_seq: self.tw_seq,
                marker: i + 1 == n,
                layer_seq: self.layer_seq,
                capture_ms: ms,
                send_ms: ms,
            };
            let header = rtp::group_video_header(&fields, self.plan.sfu);
            let body = self.crypto.protect(true, &header, &chunk, self.v_seq, self.uid(), self.v_roc);
            let pkt = zrtp::wrap_media(msg::VIDEO_RTP, token, &body);
            if paced {
                self.v_queue.push_back((server, pkt));
            } else {
                out.push((server, pkt));
            }
            self.v_seq = self.v_seq.wrapping_add(1);
            if self.v_seq == 0 {
                self.v_roc = self.v_roc.wrapping_add(1);
            }
            self.tw_seq = self.tw_seq.wrapping_add(1);
            self.stats.tx_video_packets += 1;
        }
        self.stats.tx_video_frames += 1;
        if paced && self.v_drain_at.is_none() {
            self.v_drain_at = Some(now);
        }
        (out, Vec::new())
    }

    fn rtcp_out(&self, video: bool, payload: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        let (server, token) = self.active?;
        let t = if video { msg::VIDEO_RTCP } else { msg::AUDIO_RTCP_A };
        Some((server, zrtp::wrap_media(t, token, payload)))
    }

    /// PLI to one member (at most once a second each); `None`: every member we get video from.
    pub fn request_key_frame(&mut self, ssrc: Option<u32>, now: Instant) -> Out {
        let targets: Vec<u32> = match ssrc {
            Some(s) => vec![s],
            None => self.video.keys().copied().collect(),
        };
        let mut out = Out::new();
        for s in targets {
            if self.ours(s) || self.pli_at.get(&s).is_some_and(|t| now.duration_since(*t) < PLI_MIN_GAP) {
                continue;
            }
            let Some(p) = self.rtcp_out(true, &rtcp::build_pli(self.uid(), s)) else { continue };
            if self.pli_at.len() >= MAX_MEMBERS * 2 {
                self.pli_at.retain(|_, t| now.duration_since(*t) < PLI_MIN_GAP);
            }
            self.pli_at.insert(s, now);
            self.stats.pli_sent += 1;
            out.push(p);
        }
        out
    }

    fn note_twcc(&mut self, rtp: &[u8], ssrc: u32, ms: f64) {
        if self.twcc_media == 0 {
            self.twcc_media = ssrc;
        }
        if let Some(tw) = rtcp::read_tw_seq(rtp) {
            self.twcc.add(tw, ms);
        }
    }

    /// A datagram on the main socket.
    pub fn on_packet(&mut self, from: SocketAddr, buf: &[u8], now: Instant) -> (Out, Vec<GroupEvent>) {
        let mut out = Out::new();
        let mut events = Vec::new();
        if !self.servers.contains(&from) {
            self.stats.rx_foreign += 1;
            return (out, events);
        }
        match zrtp::parse(buf) {
            Some(Incoming::InitReply { res, token, .. }) => self.on_init_reply(from, res, token, now),
            Some(Incoming::Media { msg_type: msg::AUDIO_RTP_DOWN, rtp }) => self.on_audio(rtp, now, &mut events),
            Some(Incoming::Media { msg_type: msg::VIDEO_DOWN, rtp }) => {
                self.on_video(rtp, now, &mut out, &mut events);
            }
            Some(Incoming::Rtcp { video: true, data }) if self.active.is_some() => {
                if rtcp::asks_key_frame(data, self.uid()) {
                    self.stats.key_requests += 1;
                    events.push(GroupEvent::KeyFrame { why: "pli", target: "camera" });
                }
                if self.share.as_ref().is_some_and(|s| rtcp::asks_key_frame(data, s.uid)) {
                    self.stats.share_key_requests += 1;
                    events.push(GroupEvent::KeyFrame { why: "pli", target: "share" });
                }
            }
            Some(Incoming::Control { msg_type: msg::SERVER_REPLY, uid, cmd, sub_cmd, data })
                if (cmd == zrtp::cmd::ROOM_UPDATED || cmd == zrtp::cmd::END_CALL)
                    && self.active.is_some_and(|(s, _)| s == from) =>
            {
                self.on_room(uid, cmd, sub_cmd, data, &mut events);
            }
            Some(Incoming::Control { .. }) => self.stats.rx_control += 1,
            _ => {}
        }
        (out, events)
    }

    fn on_init_reply(&mut self, from: SocketAddr, res: u32, token: u32, now: Instant) {
        let Some(init) = &mut self.init else { return };
        if init.heard.contains(&from) {
            return;
        }
        init.heard.push(from);
        if res == 0 {
            let rtt_ms = ms_between(init.sent_at, now);
            self.replies.push(Reply { server: from, token, rtt_ms, public_addr: None });
        } else {
            log::info!("group InitZRTP refused by {from}, res {res}");
            self.refused += 1;
        }
        if init.heard.len() >= self.servers.len() {
            init.finish_at = Some(now);
        } else if init.finish_at.is_none() {
            init.finish_at = Some(now + INIT_WAIT);
        }
    }

    // cmd 50 / cmd 3 from the SFU.
    fn on_room(&mut self, uid: u32, cmd: u16, reason: u8, data: &[u8], events: &mut Vec<GroupEvent>) {
        let ours = self.uid();
        if cmd == zrtp::cmd::ROOM_UPDATED {
            if uid != ours {
                return;
            }
            if let Some(uids) = zrtp::parse_room(data) {
                self.stats.roster_updates += 1;
                events.push(GroupEvent::Roster { uids });
            }
        } else if uid == ours {
            // reason 0 / 0x62 about us is ignored, as ZaloCall does
            if reason == 1 || reason == 2 {
                events.push(GroupEvent::Removed { reason });
            }
        } else if !self.share_ids.contains(&uid) {
            events.push(GroupEvent::MemberLeft { uid });
        }
    }

    fn on_audio(&mut self, rtp: &[u8], now: Instant, events: &mut Vec<GroupEvent>) {
        let Some(view) = RtpView::parse(rtp) else { return };
        let ssrc = view.ssrc;
        if self.ours(ssrc) {
            return;
        }
        if !self.audio_rocs.contains_key(&ssrc) && self.audio_rocs.len() >= MAX_MEMBERS {
            self.stats.rx_too_many += 1;
            return;
        }
        let fresh = RocTracker::default();
        let Some((p, roc)) = self.crypto.open(false, rtp, self.audio_rocs.get(&ssrc).unwrap_or(&fresh)) else {
            self.stats.rx_bad_auth += 1;
            return;
        };
        self.audio_rocs.entry(ssrc).or_default().accept(p.seq, roc);
        if p.payload.is_empty() {
            return;
        }
        let ext = (roc << 16) | u32::from(p.seq);
        if !self.seen_audio.insert((ssrc, ext)) {
            self.stats.rx_audio_dup += 1;
            return;
        }
        self.seen_order.push_back((ssrc, ext));
        if self.seen_order.len() > AUDIO_DEDUP {
            if let Some(old) = self.seen_order.pop_front() {
                self.seen_audio.remove(&old);
            }
        }
        self.stats.audio_members = self.audio_rocs.len() as u64;
        self.stats.rx_audio += 1;
        let ms = self.ms(now);
        self.note_twcc(rtp, ssrc, ms);
        events.push(GroupEvent::Audio { ssrc, seq: p.seq, payload: p.payload, level: rtp::audio_level(rtp) });
    }

    fn on_video(&mut self, rtp: &[u8], now: Instant, out: &mut Out, events: &mut Vec<GroupEvent>) {
        let Some(view) = RtpView::parse(rtp) else { return };
        let ssrc = view.ssrc;
        if self.ours(ssrc) {
            return;
        }
        if !self.video.contains_key(&ssrc) && self.video.len() >= MAX_MEMBERS {
            self.stats.rx_too_many += 1;
            return;
        }
        let ms = self.ms(now);
        let fresh = RocTracker::default();
        let Some((p, roc)) = self.crypto.open(true, rtp, self.video.get(&ssrc).map_or(&fresh, |m| &m.roc)) else {
            self.stats.rx_bad_auth += 1;
            return;
        };
        let member = self.video.entry(ssrc).or_insert_with(|| Member {
            roc: RocTracker::default(),
            asm: Assembler::group(),
            nack: NackTracker::default(),
        });
        member.roc.accept(p.seq, roc);
        let lost = member.nack.note(p.seq, ms);
        let marker = rtp[1] & 0x80 != 0;
        let ts = u32::from_be_bytes([rtp[4], rtp[5], rtp[6], rtp[7]]);
        let idx = (u64::from(roc) << 16) | u64::from(p.seq);
        let asm = member.asm.push(ts, p.payload_type, marker, &p.payload, idx, ms);
        self.stats.rx_video_packets += 1;
        self.stats.video_members = self.video.len() as u64;
        self.note_twcc(rtp, ssrc, ms);
        if !lost.is_empty() {
            let nack = rtcp::build_nack(self.uid(), ssrc, &lost);
            out.extend(self.rtcp_out(true, &nack));
            self.stats.nack_sent += 1;
        }
        self.deliver(ssrc, asm, now, out, events);
        if !self.vid_wanted.contains(&ssrc) && self.active.is_some() {
            self.vid_wanted.push(ssrc);
            out.extend(self.vid_qual_req());
        }
    }

    fn deliver(&mut self, ssrc: u32, asm: video::Output, now: Instant, out: &mut Out, events: &mut Vec<GroupEvent>) {
        if asm.gap {
            self.stats.rx_video_gaps += 1;
            out.extend(self.request_key_frame(Some(ssrc), now));
        }
        for f in asm.frames {
            self.stats.rx_video_frames += 1;
            events.push(GroupEvent::Video { ssrc, key: f.key, ts: f.ts, data: f.data });
        }
    }

    // ---- screen share peer ----

    /// Start the share peer as `share_uid` (the shareScreenId of 12044) on the server in use.
    pub fn share_start(&mut self, share_uid: u32, size: Option<(u32, u32)>, now: Instant) -> Result<(), String> {
        let Some((server, _)) = self.active else { return Err("call not started".into()) };
        if share_uid == 0 || share_uid == self.uid() {
            return Err("bad shareId".into());
        }
        if self.share.as_ref().is_some_and(|s| s.uid == share_uid) {
            return Ok(());
        }
        self.share_stop();
        if !self.share_ids.contains(&share_uid) {
            if self.share_ids.len() >= 8 {
                self.share_ids.remove(0);
            }
            self.share_ids.push(share_uid);
        }
        self.vid_wanted.retain(|u| *u != share_uid);
        self.share_gen += 1;
        let init = zrtp::share_init_zrtp(share_uid, &self.params.sess_id);
        self.share_out.push((server, init.clone()));
        self.share = Some(Share {
            uid: share_uid,
            server,
            token: None,
            init,
            tries: 1,
            retry_at: Some(now + INIT_RETRY),
            ping_at: None,
            seq: rand::random::<u16>() & 0x7fff,
            tw_seq: 1,
            layer_seq: 0,
            ctl_seq: 0,
            key_sent: false,
            queue: VecDeque::new(),
            drain_at: None,
            ts_base: rand::random::<u32>() & 0x7fff_ffff,
            start: now,
            size: None,
        });
        if let Some((w, h)) = size {
            self.share_size(w, h);
        }
        Ok(())
    }

    /// EndCall from the share socket; the host closes it once that is sent.
    pub fn share_stop(&mut self) {
        let Some(sh) = self.share.take() else { return };
        self.share_out.clear();
        if let Some(token) = sh.token {
            self.share_end_out.push((sh.server, zrtp::end_call(sh.uid, token, self.params.call_id)));
        }
    }

    pub fn share_active(&self) -> bool {
        self.share.is_some()
    }

    /// After [`GroupCall::stop`]: drop it once its share packets are sent.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Changes with every [`GroupCall::share_start`]: each share gets a fresh socket.
    pub fn share_generation(&self) -> u64 {
        self.share_gen
    }

    /// (packets of a share that ended, to send before closing its socket; packets of the current share)
    pub fn take_share_out(&mut self) -> (Out, Out) {
        (std::mem::take(&mut self.share_end_out), std::mem::take(&mut self.share_out))
    }

    fn share_vid_qual_config(&mut self) {
        let kbps = self.share_kbps;
        let Some(sh) = &mut self.share else { return };
        let (Some(token), Some((w, h))) = (sh.token, sh.size) else { return };
        let layer = LayerInfo { id: 0, kbps, width: w, height: h };
        let pkt = zrtp::vid_qual_config(sh.uid, token, sh.ctl_seq, &[layer]);
        sh.ctl_seq = sh.ctl_seq.wrapping_add(1);
        self.share_out.push((sh.server, pkt));
    }

    /// The screen's encoded size; VidQualConfig again when it changed.
    fn share_size(&mut self, w: u32, h: u32) {
        let (Ok(w), Ok(h)) = (u16::try_from(w), u16::try_from(h)) else { return };
        let Some(sh) = &mut self.share else { return };
        if w == 0 || h == 0 || sh.size == Some((w, h)) {
            return;
        }
        sh.size = Some((w, h));
        self.share_vid_qual_config();
    }

    fn share_ping(&mut self) {
        let Some(sh) = &self.share else { return };
        let Some(token) = sh.token else { return };
        let ping = zrtp::zavi_ping(sh.uid, token, &self.params.sess_id, None);
        self.share_out.push((sh.server, ping));
        self.share_vid_qual_config();
    }

    /// A datagram on the share socket.
    pub fn on_share_packet(&mut self, from: SocketAddr, buf: &[u8], now: Instant) -> Vec<GroupEvent> {
        let mut events = Vec::new();
        let Some(sh) = &mut self.share else { return events };
        if from != sh.server {
            self.stats.rx_foreign += 1;
            return events;
        }
        match zrtp::parse(buf) {
            Some(Incoming::InitReply { res, token, .. }) if sh.token.is_none() => {
                if res != 0 || token == 0 {
                    log::info!("share InitZRTP refused, res {res}");
                    self.share = None;
                    events.push(GroupEvent::ShareStarted { ok: false });
                    return events;
                }
                sh.token = Some(token);
                sh.start = now;
                sh.retry_at = None;
                sh.ping_at = Some(now + ZAVI_PING_INTERVAL);
                self.share_ping();
                events.push(GroupEvent::ShareStarted { ok: true });
                events.push(GroupEvent::KeyFrame { why: "start", target: "share" });
            }
            Some(Incoming::Rtcp { video: true, data }) if rtcp::asks_key_frame(data, sh.uid) => {
                self.stats.share_key_requests += 1;
                events.push(GroupEvent::KeyFrame { why: "pli", target: "share" });
            }
            _ => {}
        }
        events
    }

    /// One screen access unit: paced `SHARE_BURST` per ms, ROC always 0.
    pub fn share_video(
        &mut self,
        key: bool,
        annex_b: &[u8],
        size: Option<(u32, u32)>,
        now: Instant,
    ) -> Vec<GroupEvent> {
        if annex_b.is_empty() || annex_b.len() > MAX_VIDEO_FRAME {
            return Vec::new();
        }
        if self.share.as_ref().is_none_or(|s| s.token.is_none()) {
            return Vec::new();
        }
        let size = size.or_else(|| {
            let units = video::nal_units(annex_b);
            key.then(|| units.into_iter().find(|u| u[0] & 0x1f == 7).and_then(video::sps_size)).flatten()
        });
        if let Some((w, h)) = size {
            self.share_size(w, h);
        }
        let ms = self.ms(now);
        let sfu = if self.table { self.plan.sfu.unwrap_or(Sfu::Short) } else { Sfu::Short };
        let Some(sh) = &mut self.share else { return Vec::new() };
        let Some(token) = sh.token else { return Vec::new() };
        let ask_key = vec![GroupEvent::KeyFrame { why: "start", target: "share" }];
        if sh.queue.len() > MAX_VIDEO_QUEUE {
            sh.queue.clear();
            sh.key_sent = false;
        }
        if !key && !sh.key_sent {
            return ask_key;
        }
        sh.key_sent |= key;
        let elapsed_ms = u32::try_from(now.duration_since(sh.start).as_millis()).unwrap_or(u32::MAX);
        let ts = sh.ts_base.wrapping_add(elapsed_ms.wrapping_mul(90));
        let pt = if key { video::KEY_PT } else { video::DELTA_PT };
        let chunks = video::packetize(annex_b, video::MAX_CHUNK);
        let n = chunks.len();
        for (i, chunk) in chunks.into_iter().enumerate() {
            sh.layer_seq = sh.layer_seq.wrapping_add(1);
            let fields = GroupVideo {
                pt,
                seq: sh.seq,
                ts,
                ssrc: sh.uid,
                tw_seq: sh.tw_seq,
                marker: i + 1 == n,
                layer_seq: sh.layer_seq,
                capture_ms: ms,
                send_ms: ms,
            };
            let header = rtp::group_video_header(&fields, Some(sfu));
            let body = self.crypto.protect(true, &header, &chunk, sh.seq, sh.uid, 0);
            sh.queue.push_back(zrtp::wrap_media(msg::VIDEO_RTP, token, &body));
            sh.seq = sh.seq.wrapping_add(1);
            sh.tw_seq = sh.tw_seq.wrapping_add(1);
            self.stats.tx_share_packets += 1;
        }
        self.stats.tx_share_frames += 1;
        if sh.drain_at.is_none() {
            sh.drain_at = Some(now);
            self.drain_share(now);
        }
        Vec::new()
    }

    fn drain_share(&mut self, now: Instant) {
        let Some(sh) = &mut self.share else { return };
        for _ in 0..SHARE_BURST {
            let Some(p) = sh.queue.pop_front() else { break };
            self.share_out.push((sh.server, p));
        }
        sh.drain_at = if sh.queue.is_empty() { None } else { Some(now + VIDEO_TICK) };
    }

    // ---- timers ----

    pub fn next_deadline(&self) -> Option<Instant> {
        let init = self.init.as_ref().map(|i| i.finish_at.unwrap_or(i.next_retry));
        let share = self.share.as_ref().map_or([None; 3], |s| [s.retry_at, s.ping_at, s.drain_at]);
        [init, self.ping_at, self.twcc_at, self.v_drain_at].into_iter().chain(share).flatten().min()
    }

    pub fn tick(&mut self, now: Instant) -> (Out, Vec<GroupEvent>) {
        let mut out = Out::new();
        let mut events = Vec::new();
        if let Some(init) = &mut self.init {
            if init.finish_at.is_some_and(|t| t <= now) {
                self.finish_init(now, &mut out, &mut events);
            } else if init.finish_at.is_none() && init.next_retry <= now {
                if init.tries >= INIT_TRIES {
                    self.finish_init(now, &mut out, &mut events);
                } else {
                    init.tries += 1;
                    init.sent_at = now;
                    init.next_retry = now + INIT_RETRY;
                    let heard = &init.heard;
                    out.extend(self.servers.iter().filter(|s| !heard.contains(s)).map(|s| (*s, init.packet.clone())));
                }
            }
        }
        if self.ping_at.is_some_and(|t| t <= now) {
            self.zavi_tick(&mut out);
            self.ping_at = Some(now + ZAVI_PING_INTERVAL);
        }
        if self.twcc_at.is_some_and(|t| t <= now) {
            if self.twcc_media != 0 {
                for pk in self.twcc.build(self.uid(), self.twcc_media) {
                    self.stats.twcc_sent += 1;
                    out.extend(self.rtcp_out(false, &pk));
                }
            }
            self.twcc_at = Some(now + TWCC_INTERVAL);
            // frames held only by the reorder timer
            let ms = self.ms(now);
            let polled: Vec<(u32, video::Output)> = self.video.iter_mut().map(|(s, m)| (*s, m.asm.poll(ms))).collect();
            for (ssrc, asm) in polled {
                self.deliver(ssrc, asm, now, &mut out, &mut events);
            }
        }
        if self.v_drain_at.is_some_and(|t| t <= now) {
            for _ in 0..VIDEO_BURST {
                let Some(p) = self.v_queue.pop_front() else { break };
                out.push(p);
            }
            self.v_drain_at = if self.v_queue.is_empty() { None } else { Some(now + VIDEO_TICK) };
        }
        self.tick_share(now, &mut events);
        (out, events)
    }

    fn tick_share(&mut self, now: Instant, events: &mut Vec<GroupEvent>) {
        let Some(sh) = &mut self.share else { return };
        if sh.retry_at.is_some_and(|t| t <= now) {
            if sh.tries >= INIT_TRIES {
                log::info!("share peer: no answer to InitZRTP");
                self.share = None;
                events.push(GroupEvent::ShareStarted { ok: false });
                return;
            }
            sh.tries += 1;
            sh.retry_at = Some(now + INIT_RETRY);
            self.share_out.push((sh.server, sh.init.clone()));
        }
        if sh.ping_at.is_some_and(|t| t <= now) {
            sh.ping_at = Some(now + ZAVI_PING_INTERVAL);
            self.share_ping();
        }
        if self.share.as_ref().is_some_and(|s| s.drain_at.is_some_and(|t| t <= now)) {
            self.drain_share(now);
        }
    }
}
