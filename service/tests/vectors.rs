//! Byte-for-byte checks against vectors produced by zalo-for-linux's zcall JS engine
//! (`tests/vectors.json`, generated with a synthetic session id).

use std::time::{Duration, Instant};

use serde_json::Value;
use zcall_web::rtp;
use zcall_web::session::{Call, CallParams, Event};
use zcall_web::srtp::SessionKeys;
use zcall_web::zrtp::{self, Incoming, Role};

fn v() -> Value {
    serde_json::from_str(include_str!("vectors.json")).unwrap()
}

fn h(v: &Value, k: &str) -> Vec<u8> {
    hex::decode(v[k].as_str().unwrap()).unwrap()
}

#[test]
fn session_keys_match_js() {
    let v = v();
    let k = SessionKeys::from_sess_id(v["sessId"].as_str().unwrap()).unwrap();
    assert_eq!(k.enc.to_vec(), h(&v, "enc"));
    assert_eq!(k.auth.to_vec(), h(&v, "auth"));
    assert_eq!(k.salt.to_vec(), h(&v, "salt"));
}

#[test]
fn rtp_header_matches_js() {
    let v = v();
    assert_eq!(rtp::audio_header(65534, 123_456, 111_111_111, 42, false).to_vec(), h(&v, "rtpHeader"));
    assert_eq!(rtp::audio_header(1, 0, 7, 0, false).to_vec(), h(&v, "rtpHeaderRoc1"));
}

#[test]
fn srtp_protect_and_unprotect_match_js() {
    let v = v();
    let k = SessionKeys::from_sess_id(v["sessId"].as_str().unwrap()).unwrap();
    let opus = h(&v, "opus");
    let p = k.protect(&h(&v, "rtpHeader"), &opus, 65534, 111_111_111, 0);
    assert_eq!(p, h(&v, "protected"));
    let p1 = k.protect(&h(&v, "rtpHeaderRoc1"), &opus, 1, 7, 1);
    assert_eq!(p1, h(&v, "protectedRoc1"));

    let u = k.unprotect(&p, 0).expect("authenticates");
    assert_eq!(u.payload, opus);
    assert_eq!((u.seq, u.ssrc, u.payload_type), (65534, 111_111_111, 112));
    assert!(k.unprotect(&p1, 0).is_none(), "wrong ROC must fail auth");
    let mut bad = p.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert!(k.unprotect(&bad, 0).is_none());
}

#[test]
fn control_packets_match_js() {
    let v = v();
    let s = v["sessId"].as_str().unwrap();
    assert_eq!(zrtp::init_zrtp(Role::Caller, 111_111_111, 222_222_222, 1_789_515_753, s), h(&v, "initCaller"));
    assert_eq!(zrtp::init_zrtp(Role::Callee, 222_222_222, 111_111_111, 846_700_124, s), h(&v, "initCallee"));
    assert_eq!(zrtp::ping(111_111_111, 0xdead_beef, s), h(&v, "ping"));
    assert_eq!(zrtp::end_call(111_111_111, 0x0102_0304, 1_789_515_753), h(&v, "endCall"));
    assert_eq!(zrtp::req_forward(5, 6, 7, 10, &zrtp::req_forward_status(49)), h(&v, "reqFwdStatus"));
    assert_eq!(zrtp::req_forward(5, 6, 0, 8, &[4, 0, 0, 0, 0, 0, 0, 0]), h(&v, "reqFwd8"));
    assert_eq!(zrtp::wrap_media(3, 0xa1b2_c3d4, &[1, 2]), h(&v, "media"));
}

#[test]
fn init_reply_parses_like_js() {
    let v = v();
    let p = &v["initReplyParsed"];
    match zrtp::parse(&h(&v, "initReply")).unwrap() {
        Incoming::InitReply { res, call_id, token, public_addr } => {
            assert_eq!(u64::from(res), p["res"].as_u64().unwrap());
            assert_eq!(u64::from(call_id), p["callId"].as_u64().unwrap());
            assert_eq!(u64::from(token), p["serverToken"].as_u64().unwrap());
            assert_eq!(public_addr.as_deref(), p["publicAddr"].as_str());
        }
        other => panic!("not an init reply: {other:?}"),
    }
}

fn init_reply(token: u32) -> Vec<u8> {
    let mut b = vec![2, 0x7e, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 11, 0, 2];
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&5u32.to_le_bytes());
    b.extend_from_slice(&token.to_le_bytes());
    let addr = b"198.51.100.1|4000";
    b.extend_from_slice(&u16::try_from(addr.len()).unwrap().to_le_bytes());
    b.extend_from_slice(addr);
    b
}

#[test]
fn call_flow_picks_fastest_and_round_trips_audio() {
    let sess = v()["sessId"].as_str().unwrap().to_string();
    let servers = vec!["192.0.2.1:4200".to_string(), "192.0.2.2:4200".to_string(), "192.0.2.3:4200".to_string()];
    let mut c = Call::new(CallParams {
        role: Role::Caller,
        call_id: 5,
        local_uid: 111,
        peer_uid: 222,
        sess_id: sess.clone(),
        servers: servers.clone(),
        srtp_key: None,
    })
    .unwrap();
    let t0 = Instant::now();
    let out = c.prepare(t0);
    assert_eq!(out.len(), 3);

    // server 2 answers first, server 1 later, server 3 never: decided 600 ms after the first.
    assert!(c.on_packet(servers[1].parse().unwrap(), &init_reply(77), t0 + Duration::from_millis(20)).1.is_empty());
    c.on_packet(servers[0].parse().unwrap(), &init_reply(66), t0 + Duration::from_millis(90));
    let (_, ev) = c.tick(t0 + Duration::from_millis(300));
    assert!(ev.is_empty());
    let (_, ev) = c.tick(t0 + Duration::from_millis(700));
    match &ev[..] {
        [Event::Prepared { best: Some(b), answered: 2, .. }] => assert_eq!(b.server.to_string(), servers[1]),
        other => panic!("{other:?}"),
    }

    // the peer picked server 1: EndCall to server 2, Ping to server 1.
    let (kept, out) = c.start(Some(&servers[0]), t0 + Duration::from_secs(2)).unwrap();
    assert_eq!(kept.to_string(), servers[0]);
    assert_eq!(out.len(), 2);

    // audio out: type 3 + token 66, then a peer packet (type 4) decrypts back.
    let (to, pkt) = c.send_audio(b"opus-frame").unwrap();
    assert_eq!(to.to_string(), servers[0]);
    assert_eq!(pkt[0], 3);
    assert_eq!(u32::from_le_bytes(pkt[1..5].try_into().unwrap()), 66);

    let peer_keys = SessionKeys::from_sess_id(&sess).unwrap();
    let hdr = rtp::audio_header(9, 0, 222, 0, false);
    let mut down = vec![4u8];
    down.extend(peer_keys.protect(&hdr, b"hello", 9, 222, 0));
    match &c.on_packet(kept, &down, t0 + Duration::from_secs(3)).1[..] {
        [Event::PeerMedia { .. }, Event::Audio { seq: 9, payload }] => assert_eq!(payload, b"hello"),
        other => panic!("{other:?}"),
    }
    assert_eq!(c.stop().len(), 1);
}

fn started_call(srtp_key: Option<&str>) -> (Call, std::net::SocketAddr, Instant) {
    let server = "192.0.2.1:4200";
    let mut c = Call::new(CallParams {
        role: Role::Caller,
        call_id: 5,
        local_uid: 111,
        peer_uid: 222,
        sess_id: v()["sessId"].as_str().unwrap().to_string(),
        servers: vec![server.to_string()],
        srtp_key: srtp_key.map(str::to_string),
    })
    .unwrap();
    let t0 = Instant::now();
    c.prepare(t0);
    c.on_packet(server.parse().unwrap(), &init_reply(66), t0 + Duration::from_millis(20));
    let (kept, _) = c.start(Some(server), t0 + Duration::from_secs(1)).unwrap();
    (c, kept, t0 + Duration::from_secs(2))
}

fn down_audio(keys: &SessionKeys, seq: u16, roc: u32, payload: &[u8]) -> Vec<u8> {
    let mut down = vec![4u8];
    down.extend(keys.protect(&rtp::audio_header(seq, 0, 222, 0, false), payload, seq, 222, roc));
    down
}

const KEY: &str = "0123456789abcdefghijklmnopqrstuvwxyz";

#[test]
fn srtp_key_of_the_call_config_is_the_key_from_the_start() {
    let peer = SessionKeys::from_group_key(KEY).unwrap();
    let (mut c, kept, now) = started_call(Some(KEY));
    let (_, pkt) = c.send_audio(b"opus-frame").unwrap();
    assert_eq!(peer.unprotect(&pkt[5..], 0).unwrap().payload, b"opus-frame");
    let ev = c.on_packet(kept, &down_audio(&peer, 9, 0, b"hello"), now).1;
    assert!(matches!(&ev[..], [Event::PeerMedia { .. }, Event::Audio { seq: 9, .. }]), "{ev:?}");
    assert_eq!(c.stats.rx_bad_auth, 0);
}

#[test]
fn peer_on_the_sess_id_key_switches_the_call_to_it() {
    let sess = v()["sessId"].as_str().unwrap().to_string();
    let peer = SessionKeys::from_sess_id(&sess).unwrap();
    let (mut c, kept, now) = started_call(Some(KEY));
    let ev = c.on_packet(kept, &down_audio(&peer, 9, 0, b"hello"), now).1;
    assert!(matches!(&ev[..], [Event::Diag(_), Event::PeerMedia { .. }, Event::Audio { seq: 9, .. }]), "{ev:?}");
    assert_eq!(c.stats.rx_bad_auth, 0);
    // what we send from now on opens with the peer's key
    let (_, pkt) = c.send_audio(b"opus-frame").unwrap();
    assert_eq!(peer.unprotect(&pkt[5..], 0).unwrap().payload, b"opus-frame");
}

#[test]
fn unknown_key_is_counted_and_described_once() {
    let other = SessionKeys::from_group_key("zyxwvutsrqponmlkjihgfedcba9876543210").unwrap();
    let (mut c, kept, now) = started_call(None);
    let ev = c.on_packet(kept, &down_audio(&other, 9, 0, b"hello"), now).1;
    match &ev[..] {
        [Event::Diag(line)] => assert!(line.contains("ssrc 222 (peer)") && line.contains("srtpKey none"), "{line}"),
        other => panic!("{other:?}"),
    }
    assert!(c.on_packet(kept, &down_audio(&other, 10, 0, b"hello"), now).1.is_empty());
    assert_eq!(c.stats.rx_bad_auth, 2);
}

#[test]
fn peer_whose_rollover_counter_is_ahead_is_heard() {
    let sess = v()["sessId"].as_str().unwrap().to_string();
    let peer = SessionKeys::from_sess_id(&sess).unwrap();
    let (mut c, kept, now) = started_call(None);
    let ev = c.on_packet(kept, &down_audio(&peer, 3, 1, b"hello"), now).1;
    assert!(matches!(&ev[..], [Event::PeerMedia { .. }, Event::Audio { seq: 3, .. }]), "{ev:?}");
}

// ---- RTCP and video, against zcall's rtcp.js / video.js (tests/vectors2.json) ----

fn v2() -> Value {
    serde_json::from_str(include_str!("vectors2.json")).unwrap()
}

#[test]
fn rtcp_packets_match_js() {
    use std::collections::BTreeMap;
    use zcall_web::rtcp;
    let v = v2();
    let arrivals: BTreeMap<i64, i64> =
        [(1000, 40000), (1001, 40020), (1003, 40100), (1004, 40101), (1010, 45000), (1011, 30000)].into();
    assert_eq!(rtcp::encode_twcc(111, 222, 1000, 1011, &arrivals, 7), h(&v, "twcc"));
    assert_eq!(rtcp::build_pli(111, 222), h(&v, "pli"));
    assert_eq!(rtcp::build_nack(111, 222, &[65534, 65535, 0, 3, 40]), h(&v, "nack"));
    let blk = rtcp::ReportBlock {
        ssrc: 222,
        fraction_lost: 12,
        cum_lost: -3,
        ext_high_seq: 70000,
        jitter: 55,
        lsr: 0x1234_5678,
        dlsr: 99,
    };
    assert_eq!(rtcp::build_rr(111, &[blk]), h(&v, "rr"));
    assert_eq!(rtcp::build_sdes(111), h(&v, "sdes"));
    assert_eq!(rtcp::build_sr(111, 1_796_143_029_992.0, 5, 6, 7, &[]), h(&v, "srNoNtp"));
    let rtp = hex::decode("9070fffe0001e2400bd8c9c6bede000151002a00").unwrap();
    assert_eq!(rtcp::read_tw_seq(&rtp).map(u64::from), v["twSeq"].as_u64());
}

#[test]
fn pli_and_fir_for_us_are_seen() {
    use zcall_web::rtcp;
    let pli = rtcp::build_pli(222, 111);
    assert!(rtcp::asks_key_frame(&pli, 111));
    assert!(!rtcp::asks_key_frame(&pli, 333));
    let mut fir = vec![0x84, 206, 0, 4, 0, 0, 0, 222, 0, 0, 0, 0];
    fir.extend_from_slice(&111u32.to_be_bytes());
    fir.extend_from_slice(&[1, 0, 0, 0]);
    let mut compound = rtcp::build_rr(222, &[]);
    compound.extend(fir);
    assert!(rtcp::asks_key_frame(&compound, 111));
}

#[test]
fn packetize_matches_js_and_reassembles() {
    use zcall_web::video::{packetize, Assembler, DELTA_PT, KEY_PT, MAX_CHUNK};
    let v = v2();
    let big = h(&v, "bigFrame");
    let parts = packetize(&big, MAX_CHUNK);
    let want: Vec<Vec<u8>> =
        v["packetized"].as_array().unwrap().iter().map(|x| hex::decode(x.as_str().unwrap()).unwrap()).collect();
    assert_eq!(parts, want);

    // key frame in 3 packets, out of order; then a small delta frame
    let mut a = Assembler::default();
    assert!(a.push(900, KEY_PT, false, &parts[1], 11, 0.0).frames.is_empty());
    assert!(a.push(900, KEY_PT, true, &parts[2], 12, 1.0).frames.is_empty());
    let out = a.push(900, KEY_PT, false, &parts[0], 10, 2.0);
    assert_eq!(out.frames.len(), 1);
    assert!(out.frames[0].key);
    assert_eq!(out.frames[0].data, big);
    let out = a.push(3900, DELTA_PT, true, &[0, 0, 0, 1, 0x41, 9], 13, 3.0);
    assert_eq!(out.frames.len(), 1);
    assert!(!out.gap);
    // a lost packet (14): frame 15 waits for the reorder timer, then goes with a gap
    assert!(a.push(9900, DELTA_PT, true, &[0, 0, 0, 1, 0x41, 7], 15, 4.0).frames.is_empty());
    let out = a.poll(300.0);
    assert_eq!(out.frames.len(), 1);
    assert!(out.gap);
}

#[test]
fn delta_frames_wait_for_our_first_key_frame() {
    let sess = v()["sessId"].as_str().unwrap().to_string();
    let servers = vec!["192.0.2.1:4200".to_string()];
    let mut c = Call::new(CallParams {
        role: Role::Caller,
        call_id: 5,
        local_uid: 111,
        peer_uid: 222,
        sess_id: sess,
        servers: servers.clone(),
        srtp_key: None,
    })
    .unwrap();
    let t0 = Instant::now();
    c.prepare(t0);
    c.on_packet(servers[0].parse().unwrap(), &init_reply(66), t0);
    c.tick(t0 + Duration::from_millis(1));
    c.start(None, t0 + Duration::from_millis(2)).unwrap();
    let (out, ev) = c.send_video(false, &[0, 0, 0, 1, 0x41], t0 + Duration::from_millis(3));
    assert!(out.is_empty());
    assert!(matches!(ev[..], [Event::KeyFrame { why: "start" }]));
    // a 2500-byte key frame: 3 packets, all at once (<= burst), type 13
    let big = h(&v2(), "bigFrame");
    let (out, ev) = c.send_video(true, &big, t0 + Duration::from_millis(4));
    assert!(ev.is_empty());
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|(_, p)| p[0] == 13));
    // a 20 KB frame is paced: 8 now via tick, the rest 1 ms later
    let (out, _) = c.send_video(false, &vec![7u8; 20_000], t0 + Duration::from_millis(5));
    assert!(out.is_empty());
    let (out, _) = c.tick(t0 + Duration::from_millis(5));
    assert_eq!(out.iter().filter(|(_, p)| p[0] == 13).count(), 8);
}
