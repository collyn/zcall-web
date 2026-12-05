//! One 1-1 call's media path: InitZRTP to the candidate relays, pick the fastest,
//! keep pinging, send and receive SRTP audio and video, and the RTCP feedback.
//!
//! The flow follows zalo-for-linux `backends/zrtc-media.js` (BSD-3-Clause):
//! - prepare: InitZRTP to every server (retry each 1 s, 3 tries); after the first
//!   answer wait 600 ms (or until every server answered) and pick the lowest RTT.
//!   While the phone rings, Ping every 6 s every server that gave a token.
//! - start(server): keep the server the peer chose (`rtpSerIp`), EndCall the others,
//!   Ping it now and every 6 s, ReqForward status every 1 s, ReqForward sub 8 once,
//!   transport-cc every 50 ms, SR / RR every second.
//! - video: our frames go out as type 13 (8 packets per 1 ms tick when a frame is
//!   big); the peer's come as type 14 and are reassembled; holes are NACKed, a
//!   broken frame asks the peer for a key frame (PLI, at most once a second).
//! - stop: EndCall to the kept server.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::rtcp::{self, Feedback};
use crate::rtp;
use crate::srtp::{RocTracker, RtpView, SessionKeys};
use crate::video::{self, Assembler};
use crate::zrtp::{self, msg, Incoming, Role};

pub const INIT_WAIT: Duration = Duration::from_millis(600);
pub const INIT_RETRY: Duration = Duration::from_secs(1);
pub const INIT_TRIES: u32 = 3;
pub const PING_INTERVAL: Duration = Duration::from_secs(6);
pub const STATUS_INTERVAL: Duration = Duration::from_secs(1);
pub const FWD8_DELAY: Duration = Duration::from_millis(200);
pub const TWCC_INTERVAL: Duration = Duration::from_millis(50);
pub const REPORT_INTERVAL: Duration = Duration::from_secs(1);
pub const VIDEO_BURST: usize = 8;
pub const VIDEO_TICK: Duration = Duration::from_millis(1);
pub const PLI_MIN_GAP: Duration = Duration::from_secs(1);
/// Largest Opus packet (RFC 6716).
pub const MAX_OPUS: usize = 1275;
/// Largest H.264 access unit we take from the browser.
pub const MAX_VIDEO_FRAME: usize = 1 << 20;
/// Video packets waiting for the pacer; past this the queue is dropped (and a
/// fresh key frame asked from the encoder) rather than growing without end.
pub const MAX_VIDEO_QUEUE: usize = 4096;
pub(crate) const MAX_SERVERS: usize = 16;

/// A relay the extension may name: IPv4, a real port, and not an address of this
/// machine or its local network (the host must not become a way to send UDP
/// into the LAN). `ZCALL_WEB_ALLOW_LOCAL=1` lifts the address rule for tests.
pub(crate) fn relay_addr(s: &str) -> Option<SocketAddr> {
    let addr: SocketAddr = s.parse().ok()?;
    let SocketAddr::V4(v4) = addr else { return None };
    let ip = v4.ip();
    if v4.port() == 0 {
        return None;
    }
    let local = ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.octets()[0] == 0
        || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64) // 100.64/10 CGNAT
        || (ip.octets()[..3] == [192, 0, 0]) // 192.0.0/24 protocol assignments
        || (ip.octets()[0] == 198 && (ip.octets()[1] & 0xfe) == 18) // 198.18/15 benchmarking
        || ip.octets()[0] >= 240; // 240/4 reserved
    if local && std::env::var_os("ZCALL_WEB_ALLOW_LOCAL").is_none() {
        return None;
    }
    Some(addr)
}

/// Parameters of a call, from the signalling the extension did.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallParams {
    pub role: Role,
    pub call_id: u32,
    /// Our 9-digit media UID (`fromId` of requestcall / `uidTo` of an incoming request).
    pub local_uid: u32,
    /// The peer's media UID (`toId` / `uidFrom`).
    pub peer_uid: u32,
    pub sess_id: String,
    /// `"ip:port"` of the relays (IPv4).
    pub servers: Vec<String>,
    /// `zrtc_config.srtpKey` of the call setup. When Zalo sends one (30 bytes or
    /// more) it is the SRTP master of the call, as in ZaloCall's parseCallConfig;
    /// the `sessId` key is then only the fallback, taken once a packet of the
    /// peer authenticates with it.
    #[serde(default)]
    pub srtp_key: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub server: SocketAddr,
    #[serde(skip)]
    pub token: u32,
    pub rtt_ms: u64,
    /// Our address as the relay sees it, `"ip|port"`.
    pub public_addr: Option<String>,
}

/// Something the connection has to tell the extension.
#[derive(Debug)]
pub enum Event {
    Prepared {
        best: Option<Reply>,
        answered: usize,
        refused: usize,
    },
    /// Decrypted audio from the peer (Opus payload).
    Audio {
        seq: u16,
        payload: Vec<u8>,
    },
    /// A whole H.264 access unit (Annex-B) from the peer.
    Video {
        key: bool,
        ts: u32,
        data: Vec<u8>,
    },
    /// The peer (PLI / FIR) or the start of our video needs a key frame from us.
    KeyFrame {
        why: &'static str,
    },
    /// The first audio of the peer arrived (through `server`): it answered, even
    /// if the `answer` event got lost on the way to the extension.
    PeerMedia {
        server: SocketAddr,
    },
    /// A line for the call log (no key material).
    Diag(String),
}

struct InitState {
    packet: Vec<u8>,
    sent_at: Instant,
    tries: u32,
    next_retry: Instant,
    finish_at: Option<Instant>,
}

#[derive(Default, Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub tx_audio: u64,
    pub rx_audio: u64,
    pub rx_bad_auth: u64,
    pub rx_control: u64,
    /// Datagrams from an address that is not a relay of this call (dropped).
    pub rx_foreign: u64,
    pub tx_video_frames: u64,
    pub tx_video_packets: u64,
    pub rx_video_packets: u64,
    pub rx_video_frames: u64,
    pub rx_video_gaps: u64,
    pub key_requests: u64,
    pub pli_sent: u64,
    pub nack_sent: u64,
    pub twcc_sent: u64,
}

/// Packets to send: (destination, bytes).
pub type Out = Vec<(SocketAddr, Vec<u8>)>;

pub struct Call {
    pub params: CallParams,
    keys: SessionKeys,
    alt_keys: Option<SessionKeys>,
    diag_sent: bool,
    servers: Vec<SocketAddr>,
    replies: Vec<Reply>,
    refused: usize,
    init: Option<InitState>,
    active: Option<(SocketAddr, u32)>,
    clock: (Instant, f64),
    // timers
    ring_ping_at: Option<Instant>,
    ping_at: Option<Instant>,
    status_at: Option<Instant>,
    fwd8_at: Option<Instant>,
    twcc_at: Option<Instant>,
    report_at: Option<Instant>,
    // audio out
    tx_seq: u16,
    tx_roc: u32,
    tx_ts: u32,
    audio_octets: u32,
    tw_seq: u16,
    fwd_seq: u32,
    // video out
    v_seq: u16,
    v_roc: u32,
    v_ts_base: u32,
    v_start: Option<Instant>,
    v_key_sent: bool,
    v_queue: VecDeque<(SocketAddr, Vec<u8>)>,
    v_drain_at: Option<Instant>,
    // in
    rx_roc: RocTracker,
    v_rx_roc: RocTracker,
    assembler: Assembler,
    feedback: Feedback,
    last_pli: Option<Instant>,
    rx_last_second: u32,
    media_from: Option<SocketAddr>,
    pub stats: Stats,
}

impl Call {
    pub fn new(params: CallParams) -> Result<Self, String> {
        if params.sess_id.len() > 512 {
            return Err("sessId too long".into());
        }
        let sess_keys = SessionKeys::from_sess_id(&params.sess_id).ok_or("sessId shorter than 30 bytes")?;
        let config_keys = params
            .srtp_key
            .as_deref()
            .filter(|k| k.len() <= 512 && k.as_bytes().get(..30) != params.sess_id.as_bytes().get(..30))
            .and_then(SessionKeys::from_group_key);
        let (keys, alt_keys) = match config_keys {
            Some(k) => (k, Some(sess_keys)),
            None => (sess_keys, None),
        };
        let mut servers: Vec<SocketAddr> = Vec::new();
        for a in params.servers.iter().take(MAX_SERVERS).filter_map(|s| relay_addr(s)) {
            if !servers.contains(&a) {
                servers.push(a);
            }
        }
        if servers.is_empty() {
            return Err("no usable relay (public IPv4 \"ip:port\")".into());
        }
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        let feedback = Feedback::new(params.local_uid);
        Ok(Self {
            params,
            keys,
            alt_keys,
            diag_sent: false,
            servers,
            replies: Vec::new(),
            refused: 0,
            init: None,
            active: None,
            clock: (Instant::now(), wall),
            ring_ping_at: None,
            ping_at: None,
            status_at: None,
            fwd8_at: None,
            twcc_at: None,
            report_at: None,
            // like zcall / WebRTC: start below 0x8000 so the peer's SRTP never
            // sees a wrap before it learned the sequence
            tx_seq: rand::random::<u16>() & 0x7fff,
            tx_roc: 0,
            tx_ts: rand::random::<u32>() & 0x7fff_ffff,
            audio_octets: 0,
            tw_seq: 1,
            fwd_seq: 0,
            v_seq: rand::random::<u16>() & 0x7fff,
            v_roc: 0,
            v_ts_base: rand::random::<u32>() & 0x7fff_ffff,
            v_start: None,
            v_key_sent: false,
            v_queue: VecDeque::new(),
            v_drain_at: None,
            rx_roc: RocTracker::default(),
            v_rx_roc: RocTracker::default(),
            assembler: Assembler::default(),
            feedback,
            last_pli: None,
            rx_last_second: 0,
            media_from: None,
            stats: Stats::default(),
        })
    }

    fn uid(&self) -> u32 {
        self.params.local_uid
    }

    /// Wall-clock milliseconds for `now` (RTCP times are NTP based).
    fn ms(&self, now: Instant) -> f64 {
        let (base, wall) = self.clock;
        if now >= base {
            wall + now.duration_since(base).as_secs_f64() * 1000.0
        } else {
            wall - base.duration_since(now).as_secs_f64() * 1000.0
        }
    }

    /// Start InitZRTP. Returns the packets to send now.
    pub fn prepare(&mut self, now: Instant) -> Out {
        let p = &self.params;
        let packet = zrtp::init_zrtp(p.role, p.local_uid, p.peer_uid, p.call_id, &p.sess_id);
        let out = self.servers.iter().map(|s| (*s, packet.clone())).collect();
        self.init = Some(InitState { packet, sent_at: now, tries: 1, next_retry: now + INIT_RETRY, finish_at: None });
        out
    }

    /// Keep `server` (the peer's choice) or our best one, and start media.
    pub fn start(&mut self, server: Option<&str>, now: Instant) -> Result<(SocketAddr, Out), String> {
        self.ring_ping_at = None;
        // the peer's choice, else the relay its media already comes through
        let want: Option<SocketAddr> = server.and_then(|s| s.parse().ok()).or(self.media_from);
        let chosen = want
            .and_then(|w| self.replies.iter().find(|r| r.server == w))
            .or_else(|| self.best())
            .cloned()
            .ok_or("no relay answered InitZRTP")?;
        self.active = Some((chosen.server, chosen.token));
        let mut out: Out = self
            .replies
            .iter()
            .filter(|r| r.server != chosen.server)
            .map(|r| (r.server, zrtp::end_call(self.uid(), r.token, self.params.call_id)))
            .collect();
        out.push((chosen.server, zrtp::ping(self.uid(), chosen.token, &self.params.sess_id)));
        self.ping_at = Some(now + PING_INTERVAL);
        self.status_at = Some(now + STATUS_INTERVAL);
        self.fwd8_at = Some(now + FWD8_DELAY);
        self.twcc_at = Some(now + TWCC_INTERVAL);
        self.report_at = Some(now + REPORT_INTERVAL);
        Ok((chosen.server, out))
    }

    /// EndCall to the server in use (or to every server that answered, before start).
    pub fn stop(&mut self) -> Out {
        let call_id = self.params.call_id;
        let uid = self.uid();
        let out = match self.active {
            Some((s, t)) => vec![(s, zrtp::end_call(uid, t, call_id))],
            None => self.replies.iter().map(|r| (r.server, zrtp::end_call(uid, r.token, call_id))).collect(),
        };
        self.active = None;
        self.init = None;
        self.ring_ping_at = None;
        self.ping_at = None;
        self.status_at = None;
        self.fwd8_at = None;
        self.twcc_at = None;
        self.report_at = None;
        self.v_queue.clear();
        self.v_drain_at = None;
        out
    }

    fn best(&self) -> Option<&Reply> {
        self.replies.iter().min_by_key(|r| r.rtt_ms)
    }

    /// One 20 ms Opus frame from the browser.
    pub fn send_audio(&mut self, opus: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        let (server, token) = self.active?;
        if opus.is_empty() || opus.len() > MAX_OPUS {
            return None;
        }
        let header = rtp::audio_header(self.tx_seq, self.tx_ts, self.uid(), self.tw_seq, false);
        let srtp = self.keys.protect(&header, opus, self.tx_seq, self.uid(), self.tx_roc);
        self.tx_seq = self.tx_seq.wrapping_add(1);
        if self.tx_seq == 0 {
            self.tx_roc = self.tx_roc.wrapping_add(1);
        }
        self.tx_ts = self.tx_ts.wrapping_add(rtp::FRAME_SAMPLES);
        self.tw_seq = self.tw_seq.wrapping_add(1);
        self.audio_octets = self.audio_octets.wrapping_add(u32::try_from(opus.len()).unwrap_or(0));
        self.stats.tx_audio += 1;
        Some((server, zrtp::wrap_media(msg::AUDIO_RTP, token, &srtp)))
    }

    /// One H.264 access unit (Annex-B) from the browser. Packets to send now; the
    /// rest of a big frame goes out from [`Call::tick`], `VIDEO_BURST` per ms.
    pub fn send_video(&mut self, key: bool, annex_b: &[u8], now: Instant) -> (Out, Vec<Event>) {
        let Some((server, token)) = self.active else { return (Vec::new(), Vec::new()) };
        if annex_b.is_empty() || annex_b.len() > MAX_VIDEO_FRAME {
            return (Vec::new(), Vec::new());
        }
        if self.v_queue.len() > MAX_VIDEO_QUEUE {
            // the network cannot keep up: start over from a key frame
            self.v_queue.clear();
            self.v_key_sent = false;
            if !key {
                return (Vec::new(), vec![Event::KeyFrame { why: "congestion" }]);
            }
        }
        if !key && !self.v_key_sent {
            // the peer cannot decode anything before a key frame
            return (Vec::new(), vec![Event::KeyFrame { why: "start" }]);
        }
        self.v_key_sent |= key;
        let start = *self.v_start.get_or_insert(now);
        let elapsed_ms = u32::try_from(now.duration_since(start).as_millis()).unwrap_or(u32::MAX);
        let ts = self.v_ts_base.wrapping_add(elapsed_ms.wrapping_mul(90));
        let pt = if key { video::KEY_PT } else { video::DELTA_PT };
        let chunks = video::packetize(annex_b, video::MAX_CHUNK);
        let n = chunks.len();
        let paced = n > VIDEO_BURST || !self.v_queue.is_empty();
        let mut out = Out::new();
        for (i, chunk) in chunks.into_iter().enumerate() {
            let header = rtp::header(pt, self.v_seq, ts, self.uid(), self.tw_seq, i + 1 == n);
            let srtp = self.keys.protect(&header, &chunk, self.v_seq, self.uid(), self.v_roc);
            let pkt = zrtp::wrap_media(msg::VIDEO_RTP, token, &srtp);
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

    /// Ask the peer for a key frame (at most once a second).
    pub fn request_key_frame(&mut self, now: Instant) -> Out {
        if self.last_pli.is_some_and(|t| now.duration_since(t) < PLI_MIN_GAP) {
            return Out::new();
        }
        let Some(pli) = self.feedback.pli() else { return Out::new() };
        self.last_pli = Some(now);
        self.stats.pli_sent += 1;
        self.rtcp_out(true, &pli).into_iter().collect()
    }

    /// Authenticate and decrypt a packet of the peer. Tries the expected rollover
    /// counter, then 0 and its neighbours (the peer restarted its sequence), as
    /// zalo-for-linux does; then the same with the other key (`sessId` when
    /// the call has an `srtpKey`), which becomes the key of the call in both
    /// directions once a packet authenticates with it.
    fn open(&mut self, rtp: &[u8], video: bool, events: &mut Vec<Event>) -> Option<(crate::srtp::Unprotected, u32)> {
        let view = RtpView::parse(rtp)?;
        let guess = if video { self.v_rx_roc.guess(view.seq) } else { self.rx_roc.guess(view.seq) };
        let mut rocs = vec![guess, 0, guess.wrapping_add(1)];
        if guess > 0 {
            rocs.push(guess - 1);
        }
        rocs.dedup();
        for &roc in &rocs {
            if let Some(p) = self.keys.unprotect(rtp, roc) {
                return Some((p, roc));
            }
        }
        let alt = self.alt_keys.as_ref()?;
        for &roc in &rocs {
            if let Some(p) = alt.unprotect(rtp, roc) {
                self.keys = self.alt_keys.take()?;
                events
                    .push(Event::Diag("the peer uses the sessId key, not zrtc_config.srtpKey: switched to it".into()));
                return Some((p, roc));
            }
        }
        None
    }

    /// Once per call: what the first packet that did not authenticate looked like.
    fn diag_bad_auth(&mut self, kind: &str, rtp: &[u8], events: &mut Vec<Event>) {
        if self.diag_sent {
            return;
        }
        self.diag_sent = true;
        let head: String = rtp.iter().take(20).map(|b| format!("{b:02x}")).collect();
        let line = match RtpView::parse(rtp) {
            Some(v) => {
                let who = if v.ssrc == self.params.peer_uid {
                    "peer"
                } else if v.ssrc == self.params.local_uid {
                    "self"
                } else {
                    "other"
                };
                format!(
                    "{kind} packet does not authenticate: {} bytes, header {}, pt {}, seq {}, ssrc {} ({who}), srtpKey {}, head {head}",
                    rtp.len(),
                    v.header_len,
                    v.payload_type,
                    v.seq,
                    v.ssrc,
                    if self.alt_keys.is_some() { "and sessId tried" } else { "none" },
                )
            }
            None => format!("{kind} packet is not RTP: {} bytes, head {head}", rtp.len()),
        };
        events.push(Event::Diag(line));
    }

    /// A UDP datagram from `from`: packets to send back (NACK / PLI) and events.
    pub fn on_packet(&mut self, from: SocketAddr, buf: &[u8], now: Instant) -> (Out, Vec<Event>) {
        let mut out = Out::new();
        let mut events = Vec::new();
        let ms = self.ms(now);
        if !self.servers.contains(&from) {
            self.stats.rx_foreign += 1;
            return (out, events);
        }
        match zrtp::parse(buf) {
            Some(Incoming::InitReply { res, token, public_addr, .. }) => {
                let Some(init) = &mut self.init else { return (out, events) };
                if self.replies.iter().any(|r| r.server == from) {
                    return (out, events);
                }
                if res == 0 {
                    let rtt_ms = u64::try_from(now.duration_since(init.sent_at).as_millis()).unwrap_or(u64::MAX);
                    self.replies.push(Reply { server: from, token, rtt_ms, public_addr });
                } else {
                    self.refused += 1;
                }
                if self.replies.len() + self.refused >= self.servers.len() {
                    init.finish_at = Some(now);
                } else if init.finish_at.is_none() {
                    init.finish_at = Some(now + INIT_WAIT);
                }
            }
            Some(Incoming::Media { msg_type: msg::AUDIO_RTP_DOWN, rtp }) => match self.open(rtp, false, &mut events) {
                Some((p, roc)) => {
                    self.rx_roc.accept(p.seq, roc);
                    self.feedback.on_rtp(false, rtp, ms);
                    self.stats.rx_audio += 1;
                    self.rx_last_second += 1;
                    if self.media_from.is_none() {
                        self.media_from = Some(from);
                        events.push(Event::PeerMedia { server: from });
                    }
                    events.push(Event::Audio { seq: p.seq, payload: p.payload });
                }
                None => {
                    self.stats.rx_bad_auth += 1;
                    self.diag_bad_auth("audio", rtp, &mut events);
                }
            },
            Some(Incoming::Media { msg_type: msg::VIDEO_DOWN, rtp }) => {
                let Some((p, roc)) = self.open(rtp, true, &mut events) else {
                    self.stats.rx_bad_auth += 1;
                    self.diag_bad_auth("video", rtp, &mut events);
                    return (out, events);
                };
                self.v_rx_roc.accept(p.seq, roc);
                self.feedback.on_rtp(true, rtp, ms);
                self.stats.rx_video_packets += 1;
                let lost = self.feedback.nack.note(p.seq, ms);
                if !lost.is_empty() {
                    let nack = rtcp::build_nack(self.uid(), p.ssrc, &lost);
                    out.extend(self.rtcp_out(true, &nack));
                    self.stats.nack_sent += 1;
                }
                let marker = rtp[1] & 0x80 != 0;
                let ts = u32::from_be_bytes([rtp[4], rtp[5], rtp[6], rtp[7]]);
                let idx = (u64::from(roc) << 16) | u64::from(p.seq);
                let asm = self.assembler.push(ts, p.payload_type, marker, &p.payload, idx, ms);
                self.deliver(asm, now, &mut out, &mut events);
            }
            Some(Incoming::Rtcp { video, data }) => {
                self.feedback.on_rtcp(video, data, ms);
                if video && rtcp::asks_key_frame(data, self.uid()) {
                    self.stats.key_requests += 1;
                    events.push(Event::KeyFrame { why: "pli" });
                }
            }
            Some(Incoming::Control { .. }) => self.stats.rx_control += 1,
            _ => {}
        }
        (out, events)
    }

    fn deliver(&mut self, asm: video::Output, now: Instant, out: &mut Out, events: &mut Vec<Event>) {
        if asm.gap {
            self.stats.rx_video_gaps += 1;
            out.extend(self.request_key_frame(now));
        }
        for f in asm.frames {
            self.stats.rx_video_frames += 1;
            events.push(Event::Video { key: f.key, ts: f.ts, data: f.data });
        }
    }

    /// The next moment [`Call::tick`] has work to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let init = self.init.as_ref().map(|i| i.finish_at.unwrap_or(i.next_retry));
        [
            init,
            self.ring_ping_at,
            self.ping_at,
            self.status_at,
            self.fwd8_at,
            self.twcc_at,
            self.report_at,
            self.v_drain_at,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Run the timers that are due.
    pub fn tick(&mut self, now: Instant) -> (Out, Vec<Event>) {
        let mut out = Out::new();
        let mut events = Vec::new();
        let uid = self.uid();
        let sess = self.params.sess_id.clone();
        let ms = self.ms(now);

        if let Some(init) = &mut self.init {
            if init.finish_at.is_some_and(|t| t <= now) {
                self.init = None;
                if !self.replies.is_empty() {
                    self.ring_ping_at = Some(now + PING_INTERVAL);
                }
                events.push(Event::Prepared {
                    best: self.best().cloned(),
                    answered: self.replies.len(),
                    refused: self.refused,
                });
            } else if init.finish_at.is_none() && init.next_retry <= now {
                if init.tries >= INIT_TRIES {
                    self.init = None;
                    events.push(Event::Prepared { best: None, answered: 0, refused: self.refused });
                } else {
                    init.tries += 1;
                    init.sent_at = now;
                    init.next_retry = now + INIT_RETRY;
                    out.extend(self.servers.iter().map(|s| (*s, init.packet.clone())));
                }
            }
        }
        if self.ring_ping_at.is_some_and(|t| t <= now) {
            out.extend(self.replies.iter().map(|r| (r.server, zrtp::ping(uid, r.token, &sess))));
            self.ring_ping_at = Some(now + PING_INTERVAL);
        }
        if let Some((server, token)) = self.active {
            if self.ping_at.is_some_and(|t| t <= now) {
                out.push((server, zrtp::ping(uid, token, &sess)));
                self.ping_at = Some(now + PING_INTERVAL);
            }
            if self.status_at.is_some_and(|t| t <= now) {
                let status = zrtp::req_forward_status(self.rx_last_second);
                self.rx_last_second = 0;
                out.push((server, zrtp::req_forward(uid, token, self.fwd_seq, 10, &status)));
                self.fwd_seq = self.fwd_seq.wrapping_add(1);
                self.status_at = Some(now + STATUS_INTERVAL);
            }
            if self.fwd8_at.is_some_and(|t| t <= now) {
                out.push((server, zrtp::req_forward(uid, token, 0, 8, &[4, 0, 0, 0, 0, 0, 0, 0])));
                self.fwd8_at = None;
            }
            if self.twcc_at.is_some_and(|t| t <= now) {
                for pk in self.feedback.twcc_packets() {
                    self.stats.twcc_sent += 1;
                    out.push((server, zrtp::wrap_media(msg::AUDIO_RTCP_A, token, &pk)));
                }
                self.twcc_at = Some(now + TWCC_INTERVAL);
                // frames held only by the reorder timer
                let asm = self.assembler.poll(ms);
                self.deliver(asm, now, &mut out, &mut events);
            }
            if self.report_at.is_some_and(|t| t <= now) {
                let packets = u32::try_from(self.stats.tx_audio).unwrap_or(u32::MAX);
                let sr = self.feedback.audio_report(ms, self.tx_ts, packets, self.audio_octets);
                out.push((server, zrtp::wrap_media(msg::AUDIO_RTCP_A, token, &sr)));
                if let Some(rr) = self.feedback.video_report(ms) {
                    out.push((server, zrtp::wrap_media(msg::VIDEO_RTCP, token, &rr)));
                }
                self.report_at = Some(now + REPORT_INTERVAL);
            }
        }
        if self.v_drain_at.is_some_and(|t| t <= now) {
            for _ in 0..VIDEO_BURST {
                let Some(p) = self.v_queue.pop_front() else { break };
                out.push(p);
            }
            self.v_drain_at = if self.v_queue.is_empty() { None } else { Some(now + VIDEO_TICK) };
        }
        (out, events)
    }
}

#[cfg(test)]
mod relay_tests {
    use super::relay_addr;

    #[test]
    fn only_public_ipv4_relays() {
        assert!(relay_addr("49.213.118.10:4200").is_some());
        for bad in [
            "127.0.0.1:4200",
            "10.0.0.1:4200",
            "192.168.1.1:4200",
            "100.64.0.1:4200",
            "192.0.0.8:4200",
            "198.18.0.1:4200",
            "240.0.0.1:4200",
            "49.213.118.10:0",
            "[2001:db8::1]:4200",
        ] {
            assert!(relay_addr(bad).is_none(), "{bad}");
        }
    }
}
