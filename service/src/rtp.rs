//! RTP header of outgoing 1-1 media, as Zalo's client writes it:
//! `90 <pt> | seq | ts | ssrc | be de 00 01 | 51 <tw seq> 00`
//! V=2, X=1, SSRC = local media UID (audio and video share it), one-byte
//! extension id 5 = transport-wide sequence number (one space for audio + video).
//! Audio: PT 112 (opus/16000/1), ts +320 per 20 ms frame. Video: PT 98 key /
//! 97 other, 90 kHz clock, marker on the last packet of a frame.
//! Group calls add their own headers (below).
//! Ported from zalo-for-linux `native/engines/zcall/native-engine/rtp.js` (BSD-3-Clause).

pub const AUDIO_PT: u8 = 112;
pub const FRAME_SAMPLES: u32 = 320;
const TWCC_EXT_ID: u8 = 5;

pub fn header(pt: u8, seq: u16, ts: u32, ssrc: u32, tw_seq: u16, marker: bool) -> [u8; 20] {
    let mut h = [0u8; 20];
    h[0] = 0x90;
    h[1] = if marker { 0x80 } else { 0 } | (pt & 0x7f);
    h[2..4].copy_from_slice(&seq.to_be_bytes());
    h[4..8].copy_from_slice(&ts.to_be_bytes());
    h[8..12].copy_from_slice(&ssrc.to_be_bytes());
    h[12..14].copy_from_slice(&0xbedeu16.to_be_bytes());
    h[14..16].copy_from_slice(&1u16.to_be_bytes());
    h[16] = (TWCC_EXT_ID << 4) | 1;
    h[17..19].copy_from_slice(&tw_seq.to_be_bytes());
    h
}

pub fn audio_header(seq: u16, ts: u32, ssrc: u32, tw_seq: u16, marker: bool) -> [u8; 20] {
    header(AUDIO_PT, seq, ts, ssrc, tw_seq, marker)
}

// ---- group calls ----------------------------------------

const AUDIO_LEVEL_EXT_ID: u8 = 2;
const ABS_SEND_TIME_EXT_ID: u8 = 3;
const CAPTURE_NTP_EXT_ID: u8 = 13;
const NTP_UNIX_OFFSET: f64 = 2_208_988_800.0;
/// Layer byte of the SFU extension; why our only layer goes as 0x03 is not known, but it works.
const SFU_BYTE0: u8 = 0x03;

/// The SFU extension of group video, from `groupcall.codec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sfu {
    /// id 12, 3 data bytes (codec 60 / 61).
    Short,
    /// id 14, 7 data bytes.
    Long,
}

/// id 13 element: low 24 bits of the NTP seconds and the 32-bit fraction of `capture_ms`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn put_capture_ntp(h: &mut [u8], o: usize, capture_ms: f64) {
    h[o] = (CAPTURE_NTP_EXT_ID << 4) | 6;
    let ntp = capture_ms / 1000.0 + NTP_UNIX_OFFSET;
    let sec = ntp.floor();
    let frac = ((ntp - sec) * 4_294_967_296.0).floor() as u64 as u32;
    let sec = sec as u64 as u32;
    h[o + 1..o + 4].copy_from_slice(&sec.to_be_bytes()[1..]);
    h[o + 4..o + 8].copy_from_slice(&frac.to_be_bytes());
}

/// Group audio: 28 bytes, ext id 2 (level, -dBov, 127 = silence) and id 13; no transport-cc.
pub fn group_audio_header(seq: u16, ts: u32, ssrc: u32, level: u8, capture_ms: f64) -> [u8; 28] {
    let mut h = [0u8; 28];
    h[0] = 0x90;
    h[1] = AUDIO_PT;
    h[2..4].copy_from_slice(&seq.to_be_bytes());
    h[4..8].copy_from_slice(&ts.to_be_bytes());
    h[8..12].copy_from_slice(&ssrc.to_be_bytes());
    h[12..14].copy_from_slice(&0xbedeu16.to_be_bytes());
    h[14..16].copy_from_slice(&3u16.to_be_bytes());
    h[16] = AUDIO_LEVEL_EXT_ID << 4;
    h[17] = level.min(127);
    put_capture_ntp(&mut h, 18, capture_ms);
    h
}

/// Fields of one group video packet header.
#[derive(Debug, Clone, Copy)]
pub struct GroupVideo {
    pub pt: u8,
    pub seq: u16,
    pub ts: u32,
    pub ssrc: u32,
    pub tw_seq: u16,
    pub marker: bool,
    /// SFU packet counter of the layer, +1 on every packet.
    pub layer_seq: u16,
    pub capture_ms: f64,
    pub send_ms: f64,
}

/// Group video: ext 3, 5, 12 or 14, 13 in that order; `None` (codec 4) is the 1-1 header.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn group_video_header(v: &GroupVideo, sfu: Option<Sfu>) -> Vec<u8> {
    let Some(sfu) = sfu else {
        return header(v.pt, v.seq, v.ts, v.ssrc, v.tw_seq, v.marker).to_vec();
    };
    let long = sfu == Sfu::Long;
    let data_len = if long { 7 } else { 3 };
    let ext = 4 + 3 + (1 + data_len) + 8;
    let padded = (ext + 3) & !3;
    let mut h = vec![0u8; 16 + padded];
    h[0] = 0x90;
    h[1] = if v.marker { 0x80 } else { 0 } | (v.pt & 0x7f);
    h[2..4].copy_from_slice(&v.seq.to_be_bytes());
    h[4..8].copy_from_slice(&v.ts.to_be_bytes());
    h[8..12].copy_from_slice(&v.ssrc.to_be_bytes());
    h[12..14].copy_from_slice(&0xbedeu16.to_be_bytes());
    h[14..16].copy_from_slice(&((padded / 4) as u16).to_be_bytes());
    h[16] = (ABS_SEND_TIME_EXT_ID << 4) | 2;
    let abs = ((v.send_ms * 262.144).floor() as u64 % 0x100_0000) as u32;
    h[17..20].copy_from_slice(&abs.to_be_bytes()[1..]);
    h[20] = (TWCC_EXT_ID << 4) | 1;
    h[21..23].copy_from_slice(&v.tw_seq.to_be_bytes());
    h[23] = if long { (14 << 4) | 6 } else { (12 << 4) | 2 };
    h[24] = SFU_BYTE0;
    h[25..27].copy_from_slice(&v.layer_seq.to_be_bytes());
    let o = if long { 31 } else { 27 };
    put_capture_ntp(&mut h, o, v.capture_ms);
    h
}

/// RFC 6464 audio level (one-byte extension id 2) of an RTP packet: 0..127 (-dBov).
pub fn audio_level(rtp: &[u8]) -> Option<u8> {
    if rtp.len() < 16 || rtp[0] & 0x10 == 0 {
        return None;
    }
    let mut o = 12 + 4 * usize::from(rtp[0] & 0x0f);
    let words = u16::from_be_bytes(rtp.get(o + 2..o + 4)?.try_into().ok()?);
    if rtp.get(o..o + 2)? != [0xbe, 0xde] {
        return None;
    }
    let end = rtp.len().min(o + 4 + 4 * usize::from(words));
    o += 4;
    while o < end {
        let b = rtp[o];
        if b == 0 {
            o += 1;
            continue;
        }
        let id = b >> 4;
        if id == 15 {
            return None;
        }
        if id == AUDIO_LEVEL_EXT_ID && o + 1 < end {
            return Some(rtp[o + 1] & 0x7f);
        }
        o += 2 + usize::from(b & 0x0f);
    }
    None
}
