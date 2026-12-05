//! Hostile input: the host must neither panic nor send anywhere it should not.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use rand::{Rng, SeedableRng};
use zcall_web::rtp;
use zcall_web::session::{Call, CallParams};
use zcall_web::srtp::SessionKeys;
use zcall_web::zrtp::Role;

const SESS: &str = "zcall-web-test-vector-session-id-robustness";

fn params(servers: &[&str]) -> CallParams {
    CallParams {
        role: Role::Caller,
        call_id: 5,
        local_uid: 111,
        peer_uid: 222,
        sess_id: SESS.into(),
        servers: servers.iter().map(|s| (*s).to_string()).collect(),
        srtp_key: None,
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

fn started(server: &str) -> (Call, Instant) {
    let mut c = Call::new(params(&[server])).unwrap();
    let t0 = Instant::now();
    c.prepare(t0);
    c.on_packet(server.parse().unwrap(), &init_reply(9), t0);
    c.tick(t0 + Duration::from_millis(700));
    c.start(Some(server), t0 + Duration::from_millis(700)).unwrap();
    (c, t0)
}

#[test]
fn refuses_local_and_bad_relays() {
    for bad in [
        "127.0.0.1:4200",
        "10.0.0.1:4200",
        "192.168.1.1:4200",
        "172.16.0.1:4200",
        "169.254.1.1:4200",
        "100.64.0.1:4200",
        "224.0.0.1:4200",
        "255.255.255.255:4200",
        "0.0.0.0:4200",
        "8.8.8.8:0",
        "[2001:db8::1]:4200",
        "example.com:4200",
        "",
    ] {
        assert!(Call::new(params(&[bad])).is_err(), "{bad} accepted");
    }
    assert!(Call::new(params(&["127.0.0.1:4200", "203.0.113.7:4200"])).is_ok());
}

#[test]
fn ignores_datagrams_from_other_addresses() {
    let server = "203.0.113.7:4200";
    let (mut c, t0) = started(server);
    let keys = SessionKeys::from_sess_id(SESS).unwrap();
    let hdr = rtp::audio_header(1, 0, 222, 0, false);
    let mut pkt = vec![4u8];
    pkt.extend(keys.protect(&hdr, b"spoof", 1, 222, 0));
    let stranger: SocketAddr = "198.51.100.66:4200".parse().unwrap();
    let (out, ev) = c.on_packet(stranger, &pkt, t0 + Duration::from_secs(1));
    assert!(out.is_empty() && ev.is_empty());
    assert_eq!(c.stats.rx_foreign, 1);
    assert_eq!(c.stats.rx_audio, 0);
}

#[test]
fn random_datagrams_never_panic() {
    let server = "203.0.113.7:4200";
    let from: SocketAddr = server.parse().unwrap();
    let (mut c, t0) = started(server);
    let keys = SessionKeys::from_sess_id(SESS).unwrap();
    let mut rng = rand::rngs::StdRng::seed_from_u64(7);
    let mut now = t0 + Duration::from_secs(1);
    for i in 0..200_000u32 {
        let len = rng.gen_range(0..1500);
        let mut b: Vec<u8> = (0..len).map(|_| rng.gen()).collect();
        if let Some(first) = b.first_mut() {
            *first = [1, 2, 3, 4, 5, 7, 13, 14, 15, 0x7f][rng.gen_range(0..10)];
        }
        if i % 4 == 0 && len > 30 {
            // a genuine SRTP packet with a hostile payload, so the parsers behind auth run too
            let pt = [112u8, 97, 98][rng.gen_range(0..3)];
            let seq: u16 = rng.gen();
            let hdr = rtp::header(pt, seq, rng.gen(), 222, rng.gen(), rng.gen());
            let mut p = vec![if pt == 112 { 4u8 } else { 14 }];
            p.extend(keys.protect(&hdr, &b[20..], seq, 222, 0));
            b = p;
        }
        c.on_packet(from, &b, now);
        if i % 50 == 0 {
            now += Duration::from_millis(20);
            c.tick(now);
        }
    }
}

#[test]
fn oversized_media_from_the_browser_is_dropped() {
    let (mut c, t0) = started("203.0.113.7:4200");
    assert!(c.send_audio(&vec![0u8; 5000]).is_none());
    assert!(c.send_audio(&[]).is_none());
    assert!(c.send_audio(&[1, 2, 3]).is_some());
    let (out, ev) = c.send_video(true, &vec![0u8; (1 << 20) + 1], t0);
    assert!(out.is_empty() && ev.is_empty());
}

// ---- group calls ----

use zcall_web::group::{GroupCall, GroupParams, MAX_MEMBERS};

const GROUP_KEY: &str = "zcall-web-robustness-group-srtp-key";

fn group_started(server: &str, config: serde_json::Value) -> (GroupCall, Instant) {
    let mut g = GroupCall::new(GroupParams {
        role: Role::Callee,
        call_id: 5,
        local_uid: 111,
        host_call: 222,
        sess_id: "s".into(),
        servers: vec![server.into()],
        zrtc_config: config,
    })
    .unwrap();
    let t0 = Instant::now();
    let from: SocketAddr = server.parse().unwrap();
    g.prepare(t0);
    let mut reply = vec![2, 0x7e, 0, 0, 0, 0, 0, 0, 0, 0, 111, 0, 0, 0, 0, 0, 0, 0, 12, 0, 4];
    reply.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0]);
    g.on_packet(from, &reply, t0);
    g.tick(t0 + Duration::from_millis(700));
    g.start(None, t0 + Duration::from_millis(700)).unwrap();
    g.share_start(999, None, t0).unwrap();
    let mut share_reply = reply.clone();
    share_reply[10..14].copy_from_slice(&999u32.to_le_bytes());
    g.on_share_packet(from, &share_reply, t0);
    (g, t0)
}

#[test]
fn group_random_datagrams_never_panic() {
    let server = "203.0.113.7:3000";
    let from: SocketAddr = server.parse().unwrap();
    let configs = [
        serde_json::json!({"srtpKey": GROUP_KEY, "groupcall": {"codec": 60, "temporalNum": 3,
            "spatialLayers": [{"factorNum": 1, "factorDen": 2, "bitrateKbps": 300, "fps": 12}]}}),
        serde_json::json!({"srtpKey": GROUP_KEY, "srtpNoSeq": 1}),
        serde_json::json!({}),
    ];
    let keys = SessionKeys::from_group_key(GROUP_KEY).unwrap();
    let mut rng = rand::rngs::StdRng::seed_from_u64(11);
    for config in configs {
        let (mut g, t0) = group_started(server, config);
        let mut now = t0 + Duration::from_secs(1);
        for i in 0..100_000u32 {
            let len = rng.gen_range(0..1500);
            let mut b: Vec<u8> = (0..len).map(|_| rng.gen()).collect();
            if let Some(first) = b.first_mut() {
                *first = [1, 2, 4, 5, 14, 15][rng.gen_range(0..6)];
            }
            if i % 4 == 0 && len > 40 {
                // valid SRTP from one of many SSRCs, hostile payload
                let ssrc = rng.gen_range(1..(MAX_MEMBERS as u32 * 2));
                let seq: u16 = rng.gen();
                let video = rng.gen_bool(0.5);
                let hdr = rtp::header(rng.gen(), seq, rng.gen(), ssrc, rng.gen(), rng.gen());
                let mut p = vec![if video { 14u8 } else { 4 }];
                p.extend(keys.protect(&hdr, &b[20..], seq, ssrc, 0));
                b = p;
            } else if i % 4 == 1 && len > 30 {
                // a control reply with the room / end-call commands
                b[0] = 2;
                b[10..14].copy_from_slice(&111u32.to_le_bytes());
                b[18..20].copy_from_slice(&[[3u16, 50, 32, 0x33][rng.gen_range(0..4)] as u8, 0]);
            }
            g.on_packet(from, &b, now);
            g.on_share_packet(from, &b, now);
            if i % 50 == 0 {
                now += Duration::from_millis(20);
                g.tick(now);
                g.take_share_out();
            }
        }
        assert!(g.stats.audio_members <= MAX_MEMBERS as u64);
        assert!(g.stats.video_members <= MAX_MEMBERS as u64);
    }
}

#[test]
fn group_oversized_media_from_the_browser_is_dropped() {
    let (mut g, t0) = group_started("203.0.113.7:3000", serde_json::json!({}));
    assert!(g.send_audio(&vec![0u8; 5000], 127, t0).is_none());
    assert!(g.send_audio(&[], 127, t0).is_none());
    assert!(g.send_audio(&[1, 2, 3], 127, t0).is_some());
    let (out, ev) = g.send_video(true, &vec![0u8; (1 << 20) + 1], t0);
    assert!(out.is_empty() && ev.is_empty());
    assert!(g.share_video(true, &vec![0u8; (1 << 20) + 1], None, t0).is_empty());
    assert!(g.share_start(111, None, t0).is_err(), "our own uid is not a share id");
}
