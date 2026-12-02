//! RTCP the receiver owes the peer, and the peer's key frame requests.
//!
//! Without feedback the phone's send-side bandwidth estimator sees a dead return
//! path and keeps its video at the lowest profile (240p, 8 fps). What Zalo's
//! client sends, plain (no SRTCP):
//! - audio channel (relay type 0x05): transport-cc every ~50 ms (audio and video
//!   share one transport-wide sequence), SR + SDES about once a second;
//! - video channel (relay type 0x0f): RR + SDES, NACK, PLI.
//!
//! Sender SSRC = our media UID, media SSRC = the peer's. Ported from zalo-for-linux
//! `native/engines/zcall/native-engine/rtcp.js` (BSD-3-Clause, see NOTICE).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

const TWCC_EXT_ID: u8 = 5;
const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
const MAX_TWCC_PACKETS: i64 = 400;

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Transport-wide sequence number (one-byte header extension id 5) of an RTP packet.
pub fn read_tw_seq(rtp: &[u8]) -> Option<u16> {
    if rtp.len() < 16 || rtp[0] & 0x10 == 0 {
        return None;
    }
    let mut o = 12 + 4 * usize::from(rtp[0] & 0x0f);
    if be16(rtp, o)? != 0xbede {
        return None;
    }
    let end = rtp.len().min(o + 4 + 4 * usize::from(be16(rtp, o + 2)?));
    o += 4;
    while o < end {
        let b = rtp[o];
        if b == 0 {
            o += 1;
            continue;
        }
        let id = b >> 4;
        let len = usize::from(b & 0x0f) + 1;
        if id == 15 {
            return None;
        }
        if id == TWCC_EXT_ID && len == 2 && o + 3 <= end {
            return be16(rtp, o + 1);
        }
        o += 1 + len;
    }
    None
}

// ---- transport-cc ------------------------------------------------------------

/// Arrival times of the peer's packets, by unwrapped transport-wide sequence.
#[derive(Default)]
pub struct TwccRecorder {
    arrivals: BTreeMap<i64, i64>, // seq -> arrival in 250 us units
    top: Option<i64>,
    next: Option<i64>,
    fb_count: u8,
}

impl TwccRecorder {
    fn unwrap(&self, seq: u16) -> i64 {
        let s = i64::from(seq);
        let Some(top) = self.top else { return s };
        let mut u = s + (top - (top & 0xffff));
        if u - top > 0x8000 {
            u -= 0x10000;
        } else if top - u > 0x8000 {
            u += 0x10000;
        }
        u
    }

    pub fn add(&mut self, seq: u16, now_ms: f64) {
        let u = self.unwrap(seq);
        if self.next.is_none() {
            self.next = Some(u);
        }
        if u < self.next.unwrap_or(u) || self.arrivals.contains_key(&u) {
            return;
        }
        #[allow(clippy::cast_possible_truncation)]
        self.arrivals.insert(u, (now_ms * 4.0).round() as i64);
        if self.top.is_none_or(|t| u > t) {
            self.top = Some(u);
        }
    }

    /// Feedback packets for what arrived since the last call.
    pub fn build(&mut self, sender_ssrc: u32, media_ssrc: u32) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let (Some(next), Some(top)) = (self.next, self.top) {
            if top < next {
                break;
            }
            let base = next;
            let end = top.min(base + MAX_TWCC_PACKETS - 1);
            if self.arrivals.range(base..=end).next().is_none() {
                self.next = Some(end + 1);
                continue;
            }
            out.push(encode_twcc(sender_ssrc, media_ssrc, base, end, &self.arrivals, self.fb_count));
            self.fb_count = self.fb_count.wrapping_add(1);
            let keys: Vec<i64> = self.arrivals.range(base..=end).map(|(k, _)| *k).collect();
            for k in keys {
                self.arrivals.remove(&k);
            }
            self.next = Some(end + 1);
        }
        out
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn encode_twcc(
    sender_ssrc: u32,
    media_ssrc: u32,
    base: i64,
    end: i64,
    arrivals: &BTreeMap<i64, i64>,
    fb_count: u8,
) -> Vec<u8> {
    let count = end - base + 1;
    let first_q = *arrivals.range(base..=end).next().expect("caller checked").1;
    let ref_units = first_q.div_euclid(256);
    let mut prev_q = ref_units * 256;
    let mut symbols = Vec::with_capacity(count as usize);
    let mut deltas: Vec<i64> = Vec::new();
    for s in base..=end {
        match arrivals.get(&s) {
            None => symbols.push(0u16),
            Some(&q) => {
                let d = q - prev_q;
                prev_q = q;
                if (0..=255).contains(&d) {
                    symbols.push(1);
                    deltas.push(d);
                } else {
                    symbols.push(2);
                    deltas.push(d.clamp(-32768, 32767));
                }
            }
        }
    }
    let mut chunks: Vec<u16> = Vec::new();
    let mut i = 0;
    while i < symbols.len() {
        let mut run = 1;
        while i + run < symbols.len() && symbols[i + run] == symbols[i] && run < 0x1fff {
            run += 1;
        }
        if run >= 8 {
            chunks.push((symbols[i] << 13) | run as u16);
            i += run;
            continue;
        }
        let mut v: u16 = 0xc000;
        for k in 0..7 {
            let sym = symbols.get(i + k).copied().unwrap_or(0);
            v |= sym << (12 - 2 * k);
        }
        chunks.push(v);
        i += 7;
    }
    let delta_bytes: usize = symbols.iter().map(|&s| usize::from(s)).sum();
    let len = 20 + 2 * chunks.len() + delta_bytes;
    let padded = (len + 3) & !3;
    let mut b = vec![0u8; padded];
    b[0] = 0x8f;
    b[1] = 205;
    b[2..4].copy_from_slice(&((padded / 4 - 1) as u16).to_be_bytes());
    b[4..8].copy_from_slice(&sender_ssrc.to_be_bytes());
    b[8..12].copy_from_slice(&media_ssrc.to_be_bytes());
    b[12..14].copy_from_slice(&((base & 0xffff) as u16).to_be_bytes());
    b[14..16].copy_from_slice(&(count as u16).to_be_bytes());
    b[16..19].copy_from_slice(&((ref_units & 0xff_ffff) as u32).to_be_bytes()[1..]);
    b[19] = fb_count;
    let mut o = 20;
    for c in chunks {
        b[o..o + 2].copy_from_slice(&c.to_be_bytes());
        o += 2;
    }
    let mut di = deltas.into_iter();
    for s in symbols {
        match s {
            1 => {
                b[o] = di.next().unwrap_or(0) as u8;
                o += 1;
            }
            2 => {
                b[o..o + 2].copy_from_slice(&(di.next().unwrap_or(0) as i16).to_be_bytes());
                o += 2;
            }
            _ => {}
        }
    }
    b
}

// ---- reports -------------------------------------------------------------------

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn ntp(now_ms: f64) -> (u32, u32) {
    let sec = (now_ms / 1000.0).floor();
    let frac = (((now_ms % 1000.0) / 1000.0) * 4_294_967_296.0).floor();
    (((sec as u64) + NTP_EPOCH_OFFSET) as u32, frac as u32)
}

#[derive(Debug, Clone, Copy)]
pub struct ReportBlock {
    pub ssrc: u32,
    pub fraction_lost: u8,
    pub cum_lost: i32,
    pub ext_high_seq: u32,
    pub jitter: u32,
    pub lsr: u32,
    pub dlsr: u32,
}

fn put_block(b: &mut Vec<u8>, blk: &ReportBlock) {
    b.extend_from_slice(&blk.ssrc.to_be_bytes());
    b.push(blk.fraction_lost);
    #[allow(clippy::cast_sign_loss)]
    b.extend_from_slice(&((blk.cum_lost as u32) & 0xff_ffff).to_be_bytes()[1..]);
    b.extend_from_slice(&blk.ext_high_seq.to_be_bytes());
    b.extend_from_slice(&blk.jitter.to_be_bytes());
    b.extend_from_slice(&blk.lsr.to_be_bytes());
    b.extend_from_slice(&blk.dlsr.to_be_bytes());
}

#[allow(clippy::cast_possible_truncation)]
fn header(count: usize, pt: u8, total_len: usize) -> [u8; 4] {
    let words = (total_len / 4 - 1) as u16;
    let w = words.to_be_bytes();
    [0x80 | (count as u8), pt, w[0], w[1]]
}

/// Sender report (PT 200) with reception blocks.
pub fn build_sr(ssrc: u32, now_ms: f64, rtp_ts: u32, packets: u32, octets: u32, blocks: &[ReportBlock]) -> Vec<u8> {
    let len = 28 + 24 * blocks.len();
    let mut b = Vec::with_capacity(len);
    b.extend_from_slice(&header(blocks.len(), 200, len));
    b.extend_from_slice(&ssrc.to_be_bytes());
    let (msw, lsw) = ntp(now_ms);
    b.extend_from_slice(&msw.to_be_bytes());
    b.extend_from_slice(&lsw.to_be_bytes());
    b.extend_from_slice(&rtp_ts.to_be_bytes());
    b.extend_from_slice(&packets.to_be_bytes());
    b.extend_from_slice(&octets.to_be_bytes());
    for blk in blocks {
        put_block(&mut b, blk);
    }
    b
}

/// Receiver report (PT 201).
pub fn build_rr(ssrc: u32, blocks: &[ReportBlock]) -> Vec<u8> {
    let len = 8 + 24 * blocks.len();
    let mut b = Vec::with_capacity(len);
    b.extend_from_slice(&header(blocks.len(), 201, len));
    b.extend_from_slice(&ssrc.to_be_bytes());
    for blk in blocks {
        put_block(&mut b, blk);
    }
    b
}

/// SDES with an empty CNAME (the 12 bytes Zalo's client appends).
pub fn build_sdes(ssrc: u32) -> Vec<u8> {
    let mut b = vec![0x81, 202, 0, 2];
    b.extend_from_slice(&ssrc.to_be_bytes());
    b.extend_from_slice(&[1, 0, 0, 0]);
    b
}

/// Picture loss indication (PSFB fmt 1).
pub fn build_pli(sender_ssrc: u32, media_ssrc: u32) -> Vec<u8> {
    let mut b = vec![0x81, 206, 0, 2];
    b.extend_from_slice(&sender_ssrc.to_be_bytes());
    b.extend_from_slice(&media_ssrc.to_be_bytes());
    b
}

/// Generic NACK (RTPFB fmt 1); `seqs` oldest first.
#[allow(clippy::cast_possible_truncation)]
pub fn build_nack(sender_ssrc: u32, media_ssrc: u32, seqs: &[u16]) -> Vec<u8> {
    let mut items: Vec<(u16, u16)> = Vec::new();
    let mut i = 0;
    while i < seqs.len() {
        let pid = seqs[i];
        let mut blp: u16 = 0;
        let mut j = i + 1;
        while j < seqs.len() {
            let d = seqs[j].wrapping_sub(pid);
            if !(1..=16).contains(&d) {
                break;
            }
            blp |= 1 << (d - 1);
            j += 1;
        }
        items.push((pid, blp));
        i = j;
    }
    let len = 12 + 4 * items.len();
    let mut b = vec![0x81, 205];
    b.extend_from_slice(&((len / 4 - 1) as u16).to_be_bytes());
    b.extend_from_slice(&sender_ssrc.to_be_bytes());
    b.extend_from_slice(&media_ssrc.to_be_bytes());
    for (pid, blp) in items {
        b.extend_from_slice(&pid.to_be_bytes());
        b.extend_from_slice(&blp.to_be_bytes());
    }
    b
}

/// Does this compound RTCP ask `our_ssrc` for a key frame (PLI or FIR)?
pub fn asks_key_frame(buf: &[u8], our_ssrc: u32) -> bool {
    let mut o = 0;
    while o + 12 <= buf.len() {
        if buf[o] >> 6 != 2 {
            return false;
        }
        let Some(words) = be16(buf, o + 2) else { return false };
        let len = (usize::from(words) + 1) * 4;
        let fmt = buf[o] & 0x1f;
        if buf[o + 1] == 206 {
            let target = match fmt {
                1 => be32(buf, o + 8),
                4 if o + 16 <= buf.len() => be32(buf, o + 12),
                _ => None,
            };
            if target == Some(our_ssrc) {
                return true;
            }
        }
        o += len;
    }
    false
}

// ---- NACK ----------------------------------------------------------------------

const NACK_MAX_HOLE: u16 = 64;
const NACK_RETRY_MS: f64 = 40.0;
const NACK_MAX_TRIES: u32 = 5;
const NACK_DROP_MS: f64 = 400.0;
const NACK_KEEP: usize = 128;

struct Miss {
    at: f64,
    tries: u32,
}

/// Lost video packets of one sender: asked at once, then every 40 ms, 5 times,
/// forgotten after 400 ms. A jump over 64 is a seek: no NACK burst.
#[derive(Default)]
pub struct NackTracker {
    highest: Option<u16>,
    miss: Vec<(u16, Miss)>,
}

impl NackTracker {
    /// One received sequence number. Returns the sequence numbers to NACK now.
    pub fn note(&mut self, seq: u16, now_ms: f64) -> Vec<u16> {
        let Some(high) = self.highest else {
            self.highest = Some(seq);
            return Vec::new();
        };
        let ahead = seq.wrapping_sub(high);
        if ahead == 0 {
            return self.due(now_ms);
        }
        if ahead >= 0x8000 {
            self.miss.retain(|(s, _)| *s != seq);
            return self.due(now_ms);
        }
        if ahead > NACK_MAX_HOLE {
            self.highest = Some(seq);
            self.miss.clear();
            return Vec::new();
        }
        for d in 1..ahead {
            let missing = high.wrapping_add(d);
            if !self.miss.iter().any(|(s, _)| *s == missing) {
                self.miss.push((missing, Miss { at: now_ms, tries: 0 }));
            }
        }
        self.highest = Some(seq);
        self.miss.retain(|(s, _)| *s != seq);
        while self.miss.len() > NACK_KEEP {
            self.miss.remove(0);
        }
        self.due(now_ms)
    }

    fn due(&mut self, now_ms: f64) -> Vec<u16> {
        self.miss.retain(|(_, m)| now_ms - m.at <= NACK_DROP_MS);
        let mut seqs = Vec::new();
        for (s, m) in &mut self.miss {
            if m.tries >= NACK_MAX_TRIES || now_ms < m.at + f64::from(m.tries) * NACK_RETRY_MS {
                continue;
            }
            m.tries += 1;
            seqs.push(*s);
        }
        let high = self.highest.unwrap_or(0);
        seqs.sort_by_key(|s| std::cmp::Reverse(high.wrapping_sub(*s)));
        seqs
    }
}

// ---- reception statistics (RFC 3550 A.1 / A.3) -------------------------------------

pub struct RxStats {
    clock_hz: f64,
    pub ssrc: u32,
    pub started: bool,
    base_seq: u32,
    max_seq: u16,
    cycles: u32,
    pub received: u32,
    expected_prior: u32,
    received_prior: u32,
    jitter: f64,
    transit: Option<f64>,
    seen: HashSet<u32>,
    seen_order: VecDeque<u32>,
    lsr: u32,
    lsr_at: Option<f64>,
}

impl RxStats {
    pub fn new(clock_hz: u32) -> Self {
        Self {
            clock_hz: f64::from(clock_hz),
            ssrc: 0,
            started: false,
            base_seq: 0,
            max_seq: 0,
            cycles: 0,
            received: 0,
            expected_prior: 0,
            received_prior: 0,
            jitter: 0.0,
            transit: None,
            seen: HashSet::new(),
            seen_order: VecDeque::new(),
            lsr: 0,
            lsr_at: None,
        }
    }

    pub fn on_packet(&mut self, rtp: &[u8], now_ms: f64) {
        let (Some(seq), Some(ts), Some(ssrc)) = (be16(rtp, 2), be32(rtp, 4), be32(rtp, 8)) else { return };
        if self.started {
            let d = seq.wrapping_sub(self.max_seq);
            if d != 0 && d < 0x8000 {
                if seq < self.max_seq {
                    self.cycles = self.cycles.wrapping_add(0x10000);
                }
                self.max_seq = seq;
            }
        } else {
            self.started = true;
            self.ssrc = ssrc;
            self.base_seq = u32::from(seq);
            self.max_seq = seq;
        }
        let ext = self.cycles.wrapping_add(u32::from(seq));
        if !self.seen.insert(ext) {
            return;
        }
        self.seen_order.push_back(ext);
        if self.seen_order.len() > 512 {
            if let Some(old) = self.seen_order.pop_front() {
                self.seen.remove(&old);
            }
        }
        self.received += 1;
        let arrival = now_ms * self.clock_hz / 1000.0;
        let transit = arrival - f64::from(ts);
        if let Some(prev) = self.transit {
            let dd = (transit - prev).abs();
            self.jitter += (dd - self.jitter) / 16.0;
        }
        self.transit = Some(transit);
    }

    pub fn on_sr(&mut self, sr: &[u8], now_ms: f64) {
        if let (Some(msw), Some(lsw)) = (be32(sr, 8), be32(sr, 12)) {
            self.lsr = ((msw & 0xffff) << 16) | (lsw >> 16);
            self.lsr_at = Some(now_ms);
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_possible_wrap)]
    pub fn block(&mut self, now_ms: f64) -> Option<ReportBlock> {
        if !self.started {
            return None;
        }
        let ext_high = self.cycles.wrapping_add(u32::from(self.max_seq));
        let expected = ext_high.wrapping_sub(self.base_seq).wrapping_add(1);
        let lost = i64::from(expected) - i64::from(self.received);
        let exp_int = i64::from(expected) - i64::from(self.expected_prior);
        let rec_int = i64::from(self.received) - i64::from(self.received_prior);
        self.expected_prior = expected;
        self.received_prior = self.received;
        let lost_int = exp_int - rec_int;
        let fraction = if exp_int <= 0 || lost_int <= 0 { 0 } else { ((lost_int * 256) / exp_int).min(255) as u8 };
        Some(ReportBlock {
            ssrc: self.ssrc,
            fraction_lost: fraction,
            cum_lost: lost.clamp(-0x80_0000, 0x7f_ffff) as i32,
            ext_high_seq: ext_high,
            jitter: self.jitter.round() as u32,
            lsr: self.lsr,
            dlsr: self.lsr_at.map_or(0, |at| (((now_ms - at) * 65536.0) / 1000.0).round() as u32),
        })
    }
}

/// Everything for one call: feed it the peer's RTP and RTCP, ask what to send.
pub struct Feedback {
    pub local_ssrc: u32,
    pub peer_ssrc: u32,
    pub twcc: TwccRecorder,
    pub audio: RxStats,
    pub video: RxStats,
    pub nack: NackTracker,
    pub counters: HashMap<&'static str, u64>,
}

impl Feedback {
    pub fn new(local_ssrc: u32) -> Self {
        Self {
            local_ssrc,
            peer_ssrc: 0,
            twcc: TwccRecorder::default(),
            audio: RxStats::new(16_000),
            video: RxStats::new(90_000),
            nack: NackTracker::default(),
            counters: HashMap::new(),
        }
    }

    fn count(&mut self, what: &'static str, n: usize) {
        *self.counters.entry(what).or_default() += n as u64;
    }

    /// Any RTP of the peer (the header is not encrypted by SRTP).
    pub fn on_rtp(&mut self, video: bool, rtp: &[u8], now_ms: f64) {
        if rtp.len() < 12 {
            return;
        }
        if self.peer_ssrc == 0 {
            self.peer_ssrc = be32(rtp, 8).unwrap_or(0);
        }
        if let Some(tw) = read_tw_seq(rtp) {
            self.twcc.add(tw, now_ms);
        }
        if video { &mut self.video } else { &mut self.audio }.on_packet(rtp, now_ms);
    }

    /// Compound RTCP of the peer: remember its SR time for our DLSR.
    pub fn on_rtcp(&mut self, video: bool, buf: &[u8], now_ms: f64) {
        let st = if video { &mut self.video } else { &mut self.audio };
        let mut o = 0;
        while o + 4 <= buf.len() {
            if buf[o] >> 6 != 2 {
                return;
            }
            let Some(words) = be16(buf, o + 2) else { return };
            let len = (usize::from(words) + 1) * 4;
            if buf[o + 1] == 200 && o + len <= buf.len() {
                st.on_sr(&buf[o..o + len], now_ms);
            }
            o += len;
        }
    }

    pub fn twcc_packets(&mut self) -> Vec<Vec<u8>> {
        if self.peer_ssrc == 0 {
            return Vec::new();
        }
        let pk = self.twcc.build(self.local_ssrc, self.peer_ssrc);
        self.count("twcc", pk.len());
        pk
    }

    pub fn audio_report(&mut self, now_ms: f64, rtp_ts: u32, packets: u32, octets: u32) -> Vec<u8> {
        let blk = self.audio.block(now_ms);
        self.count("reports", 1);
        let mut b = build_sr(self.local_ssrc, now_ms, rtp_ts, packets, octets, blk.as_slice());
        b.extend(build_sdes(self.local_ssrc));
        b
    }

    pub fn video_report(&mut self, now_ms: f64) -> Option<Vec<u8>> {
        let blk = self.video.block(now_ms)?;
        self.count("reports", 1);
        let mut b = build_rr(self.local_ssrc, &[blk]);
        b.extend(build_sdes(self.local_ssrc));
        Some(b)
    }

    pub fn pli(&mut self) -> Option<Vec<u8>> {
        if !self.video.started {
            return None;
        }
        self.count("pli", 1);
        Some(build_pli(self.local_ssrc, self.video.ssrc))
    }
}
