//! Native Messaging host: the browser starts `zcall-web` when the call window
//! calls `runtime.connectNative("zalo_web_call")` and closes its stdin when the
//! port goes away, which ends the process (and the call: EndCall first).
//!
//! Framing (Chrome and Firefox): u32 length in native byte order + UTF-8 JSON,
//! both ways. Host -> browser messages are capped at 1 MB; media goes base64.
//!
//! Messages (see docs/ARCHITECTURE.md):
//! - in:  hello, prepare, start, stop, pli, audio {d}, video {key, d}
//! - out: hello, prepared, started, stopped, error, stats, audio {seq, d},
//!   video {key, ts, d}, keyframe {why}, peerMedia {server}
//! - group (`prepare` with `"group": true`), in: camera, tile, pli {ssrc},
//!   shareStart, shareStop, shareVideo; out: plan, roster, memberLeft, removed,
//!   shareStarted, audio / video with `ssrc`, keyframe with `for`.
//! - message store (`store*`, see `store`): run on blocking threads, need no call,
//!   replies come back in the order the ops finish.

use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::group::{GroupCall, GroupEvent, GroupParams};
use crate::session::{Call, CallParams, Event, Out};
use crate::store;

const STATS_INTERVAL: Duration = Duration::from_secs(5);
/// Chrome's limit for one message from the host.
const MAX_OUT: usize = 1024 * 1024;
/// What we accept from the browser (its own limit is 64 MB).
const MAX_IN: usize = 8 * 1024 * 1024;

async fn read_messages(tx: mpsc::Sender<Value>) {
    let mut stdin = tokio::io::stdin();
    loop {
        let mut len = [0u8; 4];
        if stdin.read_exact(&mut len).await.is_err() {
            return; // browser closed the port
        }
        let n = u32::from_ne_bytes(len) as usize;
        if n > MAX_IN {
            log::error!("message of {n} bytes refused");
            return;
        }
        let mut buf = vec![0u8; n];
        if stdin.read_exact(&mut buf).await.is_err() {
            return;
        }
        match serde_json::from_slice(&buf) {
            Ok(v) => {
                if tx.send(v).await.is_err() {
                    return;
                }
            }
            Err(e) => log::warn!("bad JSON from browser: {e}"),
        }
    }
}

struct Writer {
    out: tokio::io::Stdout,
}

impl Writer {
    async fn send(&mut self, v: &Value) -> std::io::Result<()> {
        let body = serde_json::to_vec(v)?;
        if body.len() > MAX_OUT {
            log::warn!("dropped a {} byte message (over 1 MB)", body.len());
            return Ok(());
        }
        let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
        self.out.write_all(&len.to_ne_bytes()).await?;
        self.out.write_all(&body).await?;
        self.out.flush().await
    }
}

fn send_udp(udp: &UdpSocket, out: Out) {
    for (to, pkt) in out {
        if let Err(e) = udp.try_send_to(&pkt, to) {
            log::debug!("udp send to {to}: {e}");
        }
    }
}

fn event_json(ev: Event) -> Value {
    match ev {
        Event::Prepared { best, answered, refused } => {
            json!({"op": "prepared", "ok": best.is_some(), "best": best, "answered": answered, "refused": refused})
        }
        Event::Audio { seq, payload } => json!({"op": "audio", "seq": seq, "d": B64.encode(payload)}),
        Event::Video { key, ts, data } => json!({"op": "video", "key": key, "ts": ts, "d": B64.encode(data)}),
        Event::KeyFrame { why } => json!({"op": "keyframe", "why": why}),
        Event::PeerMedia { server } => json!({"op": "peerMedia", "server": server.to_string()}),
        Event::Diag(line) => json!({"op": "diag", "d": line}),
    }
}

pub fn group_event_json(ev: GroupEvent) -> Value {
    match ev {
        GroupEvent::Prepared { best, answered, refused, layout, encrypted } => json!({
            "op": "prepared", "ok": best.is_some(), "best": best, "answered": answered,
            "refused": refused, "layout": layout, "encrypted": encrypted,
        }),
        GroupEvent::Audio { ssrc, seq, payload, level } => {
            json!({"op": "audio", "ssrc": ssrc, "seq": seq, "d": B64.encode(payload), "level": level})
        }
        GroupEvent::Video { ssrc, key, ts, data } => {
            json!({"op": "video", "ssrc": ssrc, "key": key, "ts": ts, "d": B64.encode(data)})
        }
        GroupEvent::Roster { uids } => json!({"op": "roster", "uids": uids}),
        GroupEvent::MemberLeft { uid } => json!({"op": "memberLeft", "uid": uid}),
        GroupEvent::Removed { reason } => json!({"op": "removed", "reason": reason}),
        GroupEvent::KeyFrame { why, target } => json!({"op": "keyframe", "why": why, "for": target}),
        GroupEvent::ShareStarted { ok } => json!({"op": "shareStarted", "ok": ok}),
    }
}

/// The call of this host process: 1-1 or group.
pub enum Session {
    One(Box<Call>),
    Group(Box<GroupCall>),
}

impl Session {
    fn next_deadline(&self) -> Option<Instant> {
        match self {
            Self::One(c) => c.next_deadline(),
            Self::Group(g) => g.next_deadline(),
        }
    }

    fn stop(&mut self) -> Out {
        match self {
            Self::One(c) => c.stop(),
            Self::Group(g) => g.stop(),
        }
    }

    fn stats(&self) -> Value {
        match self {
            Self::One(c) => json!(c.stats),
            Self::Group(g) => json!(g.stats),
        }
    }
}

/// The share peer's own UDP socket: one per share, open while it lasts.
#[derive(Default)]
struct ShareSocket {
    sock: Option<UdpSocket>,
    gen: u64,
}

impl ShareSocket {
    /// Send what the group call queued for the share peer; open / close the socket to match.
    fn flush(&mut self, session: &mut Option<Session>) {
        let Some(Session::Group(g)) = session else {
            self.sock = None;
            return;
        };
        let (ended, current) = g.take_share_out();
        if let Some(s) = &self.sock {
            send_udp(s, ended);
        }
        let gen = g.share_generation();
        if !g.share_active() || gen != self.gen {
            self.sock = None;
        }
        if !g.share_active() {
            return;
        }
        if self.sock.is_none() {
            self.gen = gen;
            match std::net::UdpSocket::bind("0.0.0.0:0")
                .and_then(|s| s.set_nonblocking(true).map(|()| s))
                .and_then(UdpSocket::from_std)
            {
                Ok(s) => self.sock = Some(s),
                Err(e) => log::warn!("share socket: {e}"),
            }
        }
        if let Some(s) = &self.sock {
            send_udp(s, current);
        }
    }

    async fn recv(&self, buf: &mut [u8]) -> std::io::Result<(usize, std::net::SocketAddr)> {
        match &self.sock {
            Some(s) => s.recv_from(buf).await,
            None => std::future::pending().await,
        }
    }
}

/// Run until the browser closes the port.
pub async fn run() -> std::io::Result<()> {
    let (tx, mut rx) = mpsc::channel::<Value>(256);
    tokio::spawn(read_messages(tx));
    let mut w = Writer { out: tokio::io::stdout() };
    let udp = UdpSocket::bind("0.0.0.0:0").await?;
    let mut share = ShareSocket::default();
    let mut session: Option<Session> = None;
    let mut store_jobs = store::Jobs::start();
    let mut buf = vec![0u8; 2048];
    let mut share_buf = vec![0u8; 2048];
    let mut stats_at = Instant::now() + STATS_INTERVAL;
    log::info!("native messaging host started");

    loop {
        let deadline = session.as_ref().and_then(Session::next_deadline).map_or(stats_at, |d| d.min(stats_at));
        let mut replies = Vec::new();
        tokio::select! {
            m = rx.recv() => {
                let Some(v) = m else { break };
                if store::is_store_op(v["op"].as_str().unwrap_or("")) {
                    store_jobs.submit(v);
                } else {
                    let (out, r) = on_message(&v, &mut session, Instant::now());
                    send_udp(&udp, out);
                    replies = r;
                }
            }
            r = store_jobs.next() => replies.push(r),
            r = udp.recv_from(&mut buf) => {
                let (n, from) = match r {
                    Ok(x) => x,
                    // Windows reports an ICMP "port unreachable" from a dead relay as a reset
                    // on the next receive: not a reason to end the call.
                    Err(e) if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionRefused
                            | std::io::ErrorKind::Interrupted
                            | std::io::ErrorKind::WouldBlock
                    ) => continue,
                    Err(e) => return Err(e),
                };
                let now = Instant::now();
                match session.as_mut() {
                    Some(Session::One(c)) => {
                        let (out, events) = c.on_packet(from, &buf[..n], now);
                        send_udp(&udp, out);
                        replies.extend(events.into_iter().map(event_json));
                    }
                    Some(Session::Group(g)) => {
                        let (out, events) = g.on_packet(from, &buf[..n], now);
                        send_udp(&udp, out);
                        replies.extend(events.into_iter().map(group_event_json));
                    }
                    None => {}
                }
            }
            r = share.recv(&mut share_buf) => {
                // a socket error here only ends the share, not the call
                if let (Ok((n, from)), Some(Session::Group(g))) = (r, session.as_mut()) {
                    let events = g.on_share_packet(from, &share_buf[..n], Instant::now());
                    replies.extend(events.into_iter().map(group_event_json));
                }
            }
            () = tokio::time::sleep_until(deadline.into()) => {
                let now = Instant::now();
                match session.as_mut() {
                    Some(Session::One(c)) => {
                        let (out, events) = c.tick(now);
                        send_udp(&udp, out);
                        replies.extend(events.into_iter().map(event_json));
                    }
                    Some(Session::Group(g)) => {
                        let (out, events) = g.tick(now);
                        send_udp(&udp, out);
                        replies.extend(events.into_iter().map(group_event_json));
                    }
                    None => {}
                }
                if stats_at <= now {
                    stats_at = now + STATS_INTERVAL;
                    if let Some(s) = session.as_ref() {
                        replies.push(json!({"op": "stats", "stats": s.stats()}));
                    }
                }
            }
        }
        share.flush(&mut session);
        if matches!(&session, Some(Session::Group(g)) if g.is_stopped()) {
            session = None;
        }
        for r in replies {
            w.send(&r).await?;
        }
    }
    if let Some(mut s) = session.take() {
        send_udp(&udp, s.stop());
        share.flush(&mut Some(s));
    }
    log::info!("browser closed the port");
    Ok(())
}

fn err(for_op: &str, e: impl std::fmt::Display) -> Value {
    json!({"op": "error", "for": for_op, "error": e.to_string()})
}

fn plan_json(g: &GroupCall) -> Value {
    let e = g.encode();
    json!({
        "op": "plan", "width": e.width, "height": e.height, "fps": e.fps, "kbps": e.kbps,
        "keyMs": e.key_ms, "shareKbps": g.share_kbps(),
    })
}

fn u32_field(v: &Value, k: &str) -> Option<u32> {
    v[k].as_u64().and_then(|n| u32::try_from(n).ok())
}

/// Optional `width` / `height` of a screen message.
fn size_field(v: &Value) -> Option<(u32, u32)> {
    Some((u32_field(v, "width")?, u32_field(v, "height")?))
}

/// One message from the browser: packets to send and replies.
pub fn on_message(v: &Value, session: &mut Option<Session>, now: Instant) -> (Out, Vec<Value>) {
    let mut out = Out::new();
    let mut replies = Vec::new();
    let op = v["op"].as_str().unwrap_or("");
    match (op, session.as_mut()) {
        ("hello", _) => replies.push(json!({"op": "hello", "ok": true, "version": env!("CARGO_PKG_VERSION")})),
        ("ping", _) => replies.push(json!({"op": "pong"})),
        ("prepare", _) => {
            if let Some(mut old) = session.take() {
                out.extend(old.stop());
            }
            if v["group"].as_bool() == Some(true) {
                match serde_json::from_value::<GroupParams>(v.clone())
                    .map_err(|e| e.to_string())
                    .and_then(GroupCall::new)
                {
                    Ok(mut g) => {
                        out.extend(g.prepare(now));
                        replies.push(plan_json(&g));
                        *session = Some(Session::Group(Box::new(g)));
                    }
                    Err(e) => replies.push(err(op, e)),
                }
            } else {
                match serde_json::from_value::<CallParams>(v.clone()).map_err(|e| e.to_string()).and_then(Call::new) {
                    Ok(mut c) => {
                        out.extend(c.prepare(now));
                        *session = Some(Session::One(Box::new(c))); // "prepared" comes when the relays answered
                    }
                    Err(e) => replies.push(err(op, e)),
                }
            }
        }
        ("start", None) => replies.push(err(op, "no call")),
        ("start", Some(s)) => {
            let r = match s {
                Session::One(c) => c.start(v["server"].as_str(), now),
                Session::Group(g) => g.start(v["server"].as_str(), now),
            };
            match r {
                Ok((server, o)) => {
                    out.extend(o);
                    replies.push(json!({"op": "started", "server": server.to_string()}));
                }
                Err(e) => replies.push(err(op, e)),
            }
        }
        ("stop", _) => {
            // a group call's share EndCall is still queued in it: the host flushes it
            if let Some(s) = session.as_mut() {
                out.extend(s.stop());
            }
            if matches!(session, Some(Session::One(_))) {
                *session = None;
            }
            replies.push(json!({"op": "stopped"}));
        }
        ("pli", Some(Session::One(c))) => out.extend(c.request_key_frame(now)),
        ("pli", Some(Session::Group(g))) => out.extend(g.request_key_frame(u32_field(v, "ssrc"), now)),
        ("audio", Some(s)) => {
            if let Some(opus) = v["d"].as_str().and_then(|d| B64.decode(d).ok()) {
                match s {
                    Session::One(c) => out.extend(c.send_audio(&opus)),
                    Session::Group(g) => {
                        let level = v["level"].as_u64().map_or(127, |l| u8::try_from(l.min(127)).unwrap_or(127));
                        out.extend(g.send_audio(&opus, level, now));
                    }
                }
            }
        }
        ("video", Some(s)) => {
            if let Some(data) = v["d"].as_str().and_then(|d| B64.decode(d).ok()) {
                let key = v["key"].as_bool().unwrap_or(false);
                match s {
                    Session::One(c) => {
                        let (o, events) = c.send_video(key, &data, now);
                        out.extend(o);
                        replies.extend(events.into_iter().map(event_json));
                    }
                    Session::Group(g) => {
                        let (o, events) = g.send_video(key, &data, now);
                        out.extend(o);
                        replies.extend(events.into_iter().map(group_event_json));
                    }
                }
            }
        }
        ("camera", Some(Session::Group(g))) => g.set_camera(v["on"].as_bool().unwrap_or(false)),
        ("tile", Some(Session::Group(g))) => {
            if let (Some(ssrc), Some(width)) = (u32_field(v, "ssrc"), u32_field(v, "width")) {
                out.extend(g.set_tile(ssrc, width));
            }
        }
        ("shareStart", Some(Session::Group(g))) => match u32_field(v, "shareId") {
            None => replies.push(err(op, "shareId missing")),
            Some(id) => {
                if let Err(e) = g.share_start(id, size_field(v), now) {
                    replies.push(err(op, e));
                }
            }
        },
        ("shareStop", Some(Session::Group(g))) => g.share_stop(),
        ("shareVideo", Some(Session::Group(g))) => {
            if let Some(data) = v["d"].as_str().and_then(|d| B64.decode(d).ok()) {
                let events = g.share_video(v["key"].as_bool().unwrap_or(false), &data, size_field(v), now);
                replies.extend(events.into_iter().map(group_event_json));
            }
        }
        ("camera" | "tile" | "shareStart" | "shareStop" | "shareVideo", _) => replies.push(err(op, "no group call")),
        ("pli" | "audio" | "video", None) => {}
        (other, _) => replies.push(json!({"op": "error", "error": format!("unknown op {other}")})),
    }
    (out, replies)
}
