//! H.264 over Zalo's relay, 1-1 calls.
//!
//! The phone's own packetization (when h264 is announced and HEVC is not):
//! - PT 98 key frames (SPS/PPS/IDR), PT 97 the others, one RTP sequence for both;
//! - payload: an Annex-B access unit, whole when it fits, else fragments with a
//!   2-byte header `1c 80` (first), `1c 00` (middle), `1c 40` (last);
//! - the marker bit ends a frame; all its packets share the timestamp (90 kHz).
//!
//! Ported from zalo-for-linux `native/engines/zcall/native-engine/video.js`
//! (BSD-3-Clause, see NOTICE). [`Assembler::group`] is the group-call variant.

use std::collections::{BTreeMap, HashMap};

pub const KEY_PT: u8 = 98;
pub const DELTA_PT: u8 = 97;
/// The phone's fragments carry 1068 bytes (1070 with the header).
pub const MAX_CHUNK: usize = 1068;

const REORDER_FRAMES: usize = 3;
const REORDER_MS: f64 = 200.0;
const MAX_PENDING: usize = 30;
/// Group: packets kept for one frame (a 1 MB frame is ~1000).
const MAX_PARTS: usize = 2048;
/// H.264 SVC units (prefix, subset SPS, extension), dropped so the base layer decodes as AVC.
const SVC_NALS: [u8; 3] = [14, 15, 20];
const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// One access unit -> RTP payloads (the caller sets the marker on the last).
pub fn packetize(annex_b: &[u8], max_chunk: usize) -> Vec<Vec<u8>> {
    if annex_b.len() <= max_chunk {
        return vec![annex_b.to_vec()];
    }
    let mut out = Vec::new();
    let mut off = 0;
    while off < annex_b.len() {
        let end = (off + max_chunk).min(annex_b.len());
        let flag = if off == 0 {
            0x80
        } else if end == annex_b.len() {
            0x40
        } else {
            0x00
        };
        let mut p = Vec::with_capacity(2 + end - off);
        p.extend_from_slice(&[0x1c, flag]);
        p.extend_from_slice(&annex_b[off..end]);
        out.push(p);
        off = end;
    }
    out
}

fn is_fragment(p: &[u8]) -> bool {
    p.len() >= 2 && p[0] == 0x1c && p[1] & 0x3f == 0
}

/// A whole received frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub key: bool,
    pub ts: u32,
    pub data: Vec<u8>,
}

struct Pending {
    parts: BTreeMap<u64, Vec<u8>>,
    key: bool,
    end: Option<u64>,
}

struct Ready {
    key: bool,
    ts: u32,
    data: Vec<u8>,
    last: u64,
    since: f64,
}

#[derive(Default, Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssemblerStats {
    pub frames: u64,
    pub keys: u64,
    pub dropped: u64,
    pub gaps: u64,
}

/// RTP payloads -> whole access units, in order. A frame that is complete but
/// not next waits a little for late packets; then the gap is skipped (the
/// decoder conceals it; waiting for the phone's rare key frames would freeze the
/// picture). Only the very first frame must be a key frame.
#[derive(Default)]
pub struct Assembler {
    pending: HashMap<u32, Pending>,
    pending_order: Vec<u32>,
    ready: BTreeMap<u64, Ready>,
    last_idx: Option<u64>,
    started: bool,
    /// Group: any PT, key frames by NAL type, SVC units dropped, and after a gap
    /// nothing until the next key frame (group keys come ~1/s; WebCodecs errors
    /// on a broken delta and freezes).
    group: bool,
    need_key: bool,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    pub stats: AssemblerStats,
}

/// What [`Assembler::push`] produced.
#[derive(Default)]
pub struct Output {
    pub frames: Vec<Frame>,
    /// A frame went out with packets missing before it: ask the peer for a key frame.
    pub gap: bool,
}

impl Assembler {
    pub fn group() -> Self {
        Self { group: true, ..Self::default() }
    }

    pub fn push(&mut self, ts: u32, pt: u8, marker: bool, payload: &[u8], idx: u64, now_ms: f64) -> Output {
        let mut out = Output::default();
        if (!self.group && pt != KEY_PT && pt != DELTA_PT) || payload.is_empty() {
            return out;
        }
        if self.last_idx.is_some_and(|l| idx <= l) {
            return out; // late or duplicate
        }
        if let std::collections::hash_map::Entry::Vacant(e) = self.pending.entry(ts) {
            e.insert(Pending { parts: BTreeMap::new(), key: false, end: None });
            self.pending_order.push(ts);
            if self.pending_order.len() > MAX_PENDING {
                let old = self.pending_order.remove(0);
                if self.pending.remove(&old).is_some() {
                    self.stats.dropped += 1;
                }
            }
        }
        let f = self.pending.get_mut(&ts).expect("inserted above");
        if f.parts.len() >= MAX_PARTS {
            return out;
        }
        f.parts.insert(idx, payload.to_vec());
        if pt == KEY_PT {
            f.key = true;
        }
        if marker {
            f.end = Some(idx);
        }
        if f.end.is_some() {
            self.complete(ts, now_ms);
        }
        self.flush(now_ms, &mut out);
        out
    }

    fn complete(&mut self, ts: u32, now_ms: f64) {
        let f = &self.pending[&ts];
        let Some(end) = f.end else { return };
        let idxs: Vec<u64> = f.parts.keys().copied().collect();
        let first = &f.parts[&idxs[0]];
        if is_fragment(first) && first[1] != 0x80 {
            return;
        }
        if idxs.windows(2).any(|w| w[1] != w[0] + 1) || *idxs.last().expect("one part") != end {
            return;
        }
        let f = self.pending.remove(&ts).expect("present");
        self.pending_order.retain(|t| *t != ts);
        let mut data = Vec::new();
        for p in f.parts.values() {
            data.extend_from_slice(if is_fragment(p) { &p[2..] } else { p });
        }
        let mut key = f.key;
        if self.group {
            let Some((k, d)) = self.group_frame(&data) else {
                self.stats.dropped += 1;
                return;
            };
            key = k;
            data = d;
        }
        self.ready.insert(idxs[0], Ready { key, ts, data, last: end, since: now_ms });
    }

    /// Key by NAL type (SPS 7 / IDR 5), SVC units out, the last SPS / PPS put on a
    /// key frame that came without them. `None`: nothing left to decode.
    fn group_frame(&mut self, data: &[u8]) -> Option<(bool, Vec<u8>)> {
        let units = nal_units(data);
        let kind = |u: &[u8]| u[0] & 0x1f;
        let key = units.iter().any(|u| matches!(kind(u), 5 | 7));
        let kept: Vec<&[u8]> = units.iter().copied().filter(|u| !SVC_NALS.contains(&kind(u))).collect();
        if kept.is_empty() {
            return None;
        }
        for u in &kept {
            match kind(u) {
                7 => self.sps = Some(u.to_vec()),
                8 => self.pps = Some(u.to_vec()),
                _ => {}
            }
        }
        let has = |t: u8| kept.iter().any(|u| kind(u) == t);
        let mut out = Vec::with_capacity(data.len() + 64);
        if key {
            if let Some(sps) = &self.sps {
                let (has_sps, has_pps) = (has(7), has(8));
                if !has_sps || (!has_pps && self.pps.is_some()) {
                    if !has_sps {
                        out.extend_from_slice(&START_CODE);
                        out.extend_from_slice(sps);
                    }
                    if let (false, Some(pps)) = (has_pps, &self.pps) {
                        out.extend_from_slice(&START_CODE);
                        out.extend_from_slice(pps);
                    }
                }
            }
        }
        if kept.len() == units.len() {
            out.extend_from_slice(data);
        } else {
            for u in kept {
                out.extend_from_slice(&START_CODE);
                out.extend_from_slice(u);
            }
        }
        Some((key, out))
    }

    fn flush(&mut self, now_ms: f64, out: &mut Output) {
        loop {
            let Some((&first_idx, oldest)) = self.ready.iter().next() else { return };
            if let Some(l) = self.last_idx {
                if first_idx == l + 1 {
                    self.emit(first_idx, out);
                    continue;
                }
                if self.ready.len() <= REORDER_FRAMES && now_ms - oldest.since < REORDER_MS {
                    return;
                }
            }
            if !self.started && !oldest.key {
                self.ready.remove(&first_idx);
                self.stats.dropped += 1;
                continue;
            }
            if self.last_idx.is_some() {
                self.stats.gaps += 1;
                out.gap = true;
                self.need_key |= self.group;
            }
            self.emit(first_idx, out);
        }
    }

    fn emit(&mut self, first_idx: u64, out: &mut Output) {
        let fr = self.ready.remove(&first_idx).expect("present");
        self.last_idx = Some(fr.last);
        if self.need_key && !fr.key {
            self.stats.dropped += 1;
            return;
        }
        self.need_key = false;
        let last = fr.last;
        let stale: Vec<u32> = self
            .pending
            .iter()
            .filter(|(_, f)| f.parts.keys().next_back().is_some_and(|m| *m <= last))
            .map(|(t, _)| *t)
            .collect();
        for t in stale {
            self.pending.remove(&t);
            self.pending_order.retain(|x| *x != t);
            self.stats.dropped += 1;
        }
        self.started |= fr.key;
        self.stats.frames += 1;
        if fr.key {
            self.stats.keys += 1;
        }
        out.frames.push(Frame { key: fr.key, ts: fr.ts, data: fr.data });
    }

    /// Frames waiting only on the reorder timer.
    pub fn poll(&mut self, now_ms: f64) -> Output {
        let mut out = Output::default();
        self.flush(now_ms, &mut out);
        out
    }
}

/// NAL units of an Annex-B buffer, without start codes (trailing zeros trimmed).
pub fn nal_units(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 2 < annex_b.len() {
        if annex_b[i] == 0 && annex_b[i + 1] == 0 && annex_b[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &st) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(annex_b.len(), |n| n - 3);
        while end > st && annex_b[end - 1] == 0 {
            end -= 1;
        }
        if end > st {
            out.push(&annex_b[st..end]);
        }
    }
    out
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.b.get(self.pos >> 3)?;
        let v = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Some(u32::from(v))
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |v, _| Some((v << 1) | self.bit()?))
    }
    fn ue(&mut self) -> Option<u32> {
        let mut z = 0;
        while self.bit()? == 0 {
            z += 1;
            if z > 31 {
                return None;
            }
        }
        Some(self.bits(z)?.wrapping_add((1u32 << z).wrapping_sub(1)))
    }
    fn se(&mut self) -> Option<i64> {
        let k = i64::from(self.ue()?);
        Some(if k & 1 == 1 { (k + 1) / 2 } else { -k / 2 })
    }
}

/// Picture size coded in an SPS (with its one-byte NAL header), cropping applied.
/// From video.js `spsSize` (H.264 7.3.2.1.1).
pub fn sps_size(nal: &[u8]) -> Option<(u32, u32)> {
    let mut b = Vec::with_capacity(nal.len());
    for i in 1..nal.len() {
        if i >= 3 && nal[i] == 3 && nal[i - 1] == 0 && nal[i - 2] == 0 {
            continue; // emulation prevention
        }
        b.push(nal[i]);
    }
    let mut r = Bits { b: &b, pos: 0 };
    let profile = r.bits(8)?;
    r.bits(16)?;
    r.ue()?;
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = r.ue()?;
        if chroma == 3 {
            r.bit()?;
        }
        r.ue()?;
        r.ue()?;
        r.bit()?;
        if r.bit()? == 1 {
            for i in 0..(if chroma == 3 { 12 } else { 8 }) {
                if r.bit()? == 0 {
                    continue;
                }
                let (mut last, mut next) = (8i64, 8i64);
                for _ in 0..(if i < 6 { 16 } else { 64 }) {
                    if next != 0 {
                        next = (last + r.se()? + 256).rem_euclid(256);
                    }
                    if next != 0 {
                        last = next;
                    }
                }
            }
        }
    }
    r.ue()?;
    match r.ue()? {
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()?.min(255) {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?;
    r.bit()?;
    let w_mbs = u64::from(r.ue()?) + 1;
    let h_map = u64::from(r.ue()?) + 1;
    let frame_mbs_only = u64::from(r.bit()?);
    if frame_mbs_only == 0 {
        r.bit()?;
    }
    r.bit()?;
    let (mut cl, mut cr, mut ct, mut cb) = (0u64, 0u64, 0u64, 0u64);
    if r.bit()? == 1 {
        cl = u64::from(r.ue()?);
        cr = u64::from(r.ue()?);
        ct = u64::from(r.ue()?);
        cb = u64::from(r.ue()?);
    }
    let cx = if chroma == 0 { 1 } else { 2 };
    let cy = (if chroma == 1 { 2 } else { 1 }) * (2 - frame_mbs_only);
    let w = (w_mbs * 16).checked_sub(cx * (cl + cr))?;
    let h = ((2 - frame_mbs_only) * h_map * 16).checked_sub(cy * (ct + cb))?;
    Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?))
}
