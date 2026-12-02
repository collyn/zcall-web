//! Group calls: packets byte for byte against zalo-for-linux's zcall JS
//! (`tests/group_vectors.json`, synthetic ids and keys), and the call flow.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};
use zcall_web::group::{group_video_plan, select_quality_id, GroupCall, GroupEvent, PlanLayer};
use zcall_web::host::{on_message, Session};
use zcall_web::rtcp;
use zcall_web::rtp::{self, GroupVideo, Sfu};
use zcall_web::srtp::SessionKeys;
use zcall_web::video::{nal_units, sps_size, Assembler, Frame};
use zcall_web::zrtp::{self, GroupLayout, LayerInfo};

fn v() -> Value {
    serde_json::from_str(include_str!("group_vectors.json")).unwrap()
}

fn h(v: &Value, k: &str) -> Vec<u8> {
    hex::decode(v[k].as_str().unwrap()).unwrap()
}

#[test]
fn group_rtp_headers_match_js() {
    let v = v();
    let cap = v["capMs"].as_f64().unwrap();
    let send = v["sendMs"].as_f64().unwrap();
    assert_eq!(rtp::group_audio_header(0x1234, 0xdead_beef, 111_111_111, 42, cap).to_vec(), h(&v, "audioHdr"));
    assert_eq!(rtp::group_audio_header(1, 2, 3, 127, cap).to_vec(), h(&v, "audioHdrSilent"));
    let short = GroupVideo {
        pt: 98,
        seq: 0xfffe,
        ts: 900_000,
        ssrc: 111_111_111,
        tw_seq: 77,
        marker: true,
        layer_seq: 513,
        capture_ms: cap,
        send_ms: send,
    };
    assert_eq!(rtp::group_video_header(&short, Some(Sfu::Short)), h(&v, "videoShort"));
    let long = GroupVideo {
        pt: 97,
        seq: 5,
        ts: 1,
        ssrc: 222_222_222,
        tw_seq: 1,
        marker: false,
        layer_seq: 1,
        capture_ms: cap,
        send_ms: send,
    };
    assert_eq!(rtp::group_video_header(&long, Some(Sfu::Long)), h(&v, "videoLong"));
    // codec 4: the 1-1 header
    assert_eq!(rtp::group_video_header(&long, None), rtp::header(97, 5, 1, 222_222_222, 1, false).to_vec());
    assert_eq!(rtp::audio_level(&h(&v, "audioHdr")), Some(42));
    assert_eq!(rtp::audio_level(&rtp::header(112, 1, 2, 3, 4, false)), None);
}

#[test]
fn no_seq_keystream_matches_js() {
    let v = v();
    let keys = SessionKeys::from_group_key(v["srtpKey"].as_str().unwrap()).unwrap();
    let payload = h(&v, "payload");
    let hdr = h(&v, "audioHdr");
    let p = keys.protect_no_seq(&hdr, &payload, 111_111_111);
    assert_eq!(p, h(&v, "noSeqAudio"));
    // same SSRC, other seq / ROC: the same keystream
    let other = h(&v, "noSeqAudioOther");
    assert_eq!(other[28..], p[28..]);
    let u = keys.unprotect_no_seq(&p).unwrap();
    assert_eq!((u.payload, u.seq, u.ssrc), (payload.clone(), 0x1234, 111_111_111));
    // normal mode still is 1-1 SRTP
    let s = keys.protect(&hdr, &payload, 0x1234, 111_111_111, 2);
    assert_eq!(s, h(&v, "srtpAudio"));
    assert_eq!(keys.unprotect(&s, 2).unwrap().payload, payload);
    assert!(SessionKeys::from_group_key("short").is_none());
}

#[test]
fn group_control_packets_match_js() {
    let v = v();
    let sess = v["sess"].as_str().unwrap();
    for layout in GroupLayout::ALL {
        let n = layout.name();
        let host = zrtp::group_init_zrtp(true, 111_111_111, 1_234_567_890, 111_111_111, sess, layout);
        assert_eq!(host, h(&v, &format!("init_{n}_host")), "{n} host");
        let member = zrtp::group_init_zrtp(false, 222_222_222, 1_234_567_890, 111_111_111, sess, layout);
        assert_eq!(member, h(&v, &format!("init_{n}_member")), "{n} member");
    }
    assert_eq!(zrtp::share_init_zrtp(333_333_333, sess), h(&v, "shareInit"));
    assert_eq!(zrtp::zavi_ping(333_333_333, 0x0a0b_0c0d, sess, None), h(&v, "shareZaviPing"));
    assert_eq!(zrtp::zavi_ping(111_111_111, 0x13e6_df28, sess, Some(true)), h(&v, "zaviPingOn"));
    assert_eq!(zrtp::zavi_ping(111_111_111, 0x13e6_df28, sess, Some(false)), h(&v, "zaviPingOff"));
    let layer = LayerInfo { id: 0, kbps: 300, width: 720, height: 360 };
    assert_eq!(zrtp::vid_qual_config(111_111_111, 0x13e6_df28, 7, &[layer]), h(&v, "vidQualConfig"));
    let req = zrtp::vid_qual_req(111_111_111, 0x13e6_df28, 8, &[(222_222_222, 3), (444_444_444, 0)]);
    assert_eq!(req, h(&v, "vidQualReq"));
    assert_eq!(zrtp::end_call(333_333_333, 0x0a0b_0c0d, 1_234_567_890), h(&v, "endCall"));
    let many: Vec<(u32, u8)> = (0..300).map(|i| (i, 0)).collect();
    assert_eq!(zrtp::vid_qual_req(1, 2, 3, &many)[23], 200);
}

#[test]
fn room_update_parses_like_js() {
    let v = v();
    let room: Vec<u32> = serde_json::from_value(v["room"].clone()).unwrap();
    assert_eq!(zrtp::parse_room(&hex::decode("c76b9f068ed73e0d01000000").unwrap()), Some(room));
    assert_eq!(zrtp::parse_room(&[1, 2, 3]), None);
    assert_eq!(zrtp::parse_room(&[]), Some(vec![]));
}

fn js_layers(v: &Value) -> Vec<PlanLayer> {
    v["layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| PlanLayer {
            id: l["id"].as_u64().unwrap() as u32,
            kbps: l["a"].as_u64().unwrap() as u32,
            width: l["b"].as_u64().unwrap() as u32,
            height: l["c"].as_u64().unwrap() as u32,
        })
        .collect()
}

#[test]
fn video_plan_and_quality_match_js() {
    let v = v();
    for (cfg, plan) in [("config", "plan"), ("config2", "plan2"), ("config3", "plan3")] {
        let js = &v[plan];
        let p = group_video_plan(&v[cfg], 1).unwrap();
        assert_eq!(p.layers, js_layers(js), "{plan}");
        let e = &js["encode"];
        assert_eq!(
            (p.encode.width, p.encode.height, p.encode.fps, u64::from(p.encode.kbps) * 1000, p.encode.key_ms),
            (
                e["width"].as_u64().unwrap() as u32,
                e["height"].as_u64().unwrap() as u32,
                e["fps"].as_u64().unwrap() as u32,
                e["bitrate"].as_u64().unwrap(),
                e["keyMs"].as_u64().unwrap() as u32
            ),
            "{plan}"
        );
        let sfu = match &js["sfu"] {
            Value::Null => None,
            s if s["long"] == true => Some(Sfu::Long),
            _ => Some(Sfu::Short),
        };
        assert_eq!(p.sfu, sfu, "{plan}");
    }
    let layers = js_layers(&v["plan"]);
    for (w, q) in v["quality"].as_object().unwrap() {
        assert_eq!(u64::from(select_quality_id(&layers, w.parse().unwrap())), q.as_u64().unwrap(), "tile {w}");
    }
    assert_eq!(select_quality_id(&[], 500), 0xff);
    assert!(group_video_plan(&json!({}), 1).is_none());
    assert!(group_video_plan(&json!({"groupcall": {"temporalNum": 0, "spatialLayers": []}}), 1).is_none());
}

#[test]
fn sps_size_matches_js() {
    for (sps, w, h) in [
        ("67640016acd940b42ff97011000003000100000300020f162d96", 720, 360),
        ("6764001facd9405005beab011000000300100000030020f1831960", 1278, 718),
        ("6742c00bd901419f9f011000000300100000030020f142a480", 320, 180),
    ] {
        assert_eq!(sps_size(&hex::decode(sps).unwrap()), Some((w, h)));
    }
    assert_eq!(sps_size(&[0x67]), None);
}

fn annex_b(units: &[&[u8]]) -> Vec<u8> {
    units.iter().flat_map(|u| [&[0, 0, 0, 1][..], u].concat()).collect()
}

#[test]
fn group_assembler_drops_svc_and_waits_for_key_after_gap() {
    let sps: &[u8] = &[0x67, 1, 2];
    let pps: &[u8] = &[0x68, 3];
    let idr: &[u8] = &[0x65, 4, 4];
    let svc: &[u8] = &[0x0e, 9];
    let delta: &[u8] = &[0x41, 5];
    let mut a = Assembler::group();
    // any PT; key told by the NAL types; the SVC prefix goes
    let out = a.push(100, 96, true, &annex_b(&[svc, sps, pps, idr]), 1, 0.0);
    assert_eq!(out.frames, vec![Frame { key: true, ts: 100, data: annex_b(&[sps, pps, idr]) }]);
    let out = a.push(200, 98, true, &annex_b(&[delta]), 2, 1.0);
    assert!(!out.frames[0].key, "PT 98 alone is not a key frame");
    // packet 3 lost: the next delta goes after the reorder wait, then nothing until a key
    assert!(a.push(300, 97, true, &annex_b(&[delta]), 4, 2.0).frames.is_empty());
    let out = a.poll(300.0);
    assert!(out.gap && out.frames.is_empty());
    assert!(a.push(400, 97, true, &annex_b(&[delta]), 5, 301.0).frames.is_empty());
    // a key frame without SPS / PPS gets the last ones
    let out = a.push(500, 97, true, &annex_b(&[idr]), 6, 302.0);
    assert_eq!(out.frames, vec![Frame { key: true, ts: 500, data: annex_b(&[sps, pps, idr]) }]);
    // a frame of SVC units only is dropped
    assert!(a.push(600, 97, true, &annex_b(&[svc]), 7, 303.0).frames.is_empty());
    assert_eq!(nal_units(&[0, 0, 1, 0x41, 0, 0, 0, 0, 1, 0x65, 0]), vec![&[0x41][..], &[0x65][..]]);
}

// ---- the call ------------------------------------------------------------------

const UID: u32 = 111_111_111;
const A: &str = "192.0.2.1:3000";
const B: &str = "192.0.2.2:3000";

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

/// A reply of the SFU (type 2): `uid` in the header, `data` after it.
fn reply(uid: u32, cmd: u16, sub: u8, data: &[u8]) -> Vec<u8> {
    let mut b = vec![2, 0x7e, 0, 0, 0, 0, 0, 0, 0, 0];
    b.extend_from_slice(&uid.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&cmd.to_le_bytes());
    b.push(sub);
    b.extend_from_slice(data);
    b
}

fn init_reply(cmd: u16, res: u32, token: u32) -> Vec<u8> {
    let data: Vec<u8> = [res, 0, token].iter().flat_map(|x| x.to_le_bytes()).collect();
    reply(UID, cmd, 4, if res == 0 { &data } else { &data[..4] })
}

fn prepare_msg(config: Value) -> Value {
    json!({
        "op": "prepare", "group": true, "role": "caller", "callId": -5, "localUid": UID, "hostCall": UID,
        "sessId": "group-test-session", "servers": [A, B], "zrtcConfig": config,
    })
}

fn group(s: &mut Option<Session>) -> &mut GroupCall {
    match s {
        Some(Session::Group(g)) => g,
        _ => panic!("not a group call"),
    }
}

fn config() -> Value {
    let mut c = v()["config"].clone();
    c["srtpKey"] = v()["srtpKey"].clone();
    c["maxShrScreenBr"] = json!("1200");
    c
}

fn member_audio(keys: &SessionKeys, ssrc: u32, seq: u16, level: u8) -> Vec<u8> {
    let hdr = rtp::group_audio_header(seq, 0, ssrc, level, 0.0);
    let mut p = vec![4u8];
    p.extend(keys.protect(&hdr, format!("opus-{ssrc}-{seq}").as_bytes(), seq, ssrc, 0));
    p
}

fn member_video(keys: &SessionKeys, ssrc: u32, seq: u16, tw: u16, frame: &[u8]) -> Vec<u8> {
    let f = GroupVideo {
        pt: 98,
        seq,
        ts: 9000,
        ssrc,
        tw_seq: tw,
        marker: true,
        layer_seq: 1,
        capture_ms: 0.0,
        send_ms: 0.0,
    };
    let mut p = vec![14u8];
    p.extend(keys.protect(&rtp::group_video_header(&f, Some(Sfu::Short)), frame, seq, ssrc, 0));
    p
}

/// Prepared on server A with layout `sub6` (A and B refused `zero`), then started.
fn started() -> (Option<Session>, Instant) {
    let mut s = None;
    let t0 = Instant::now();
    let (out, replies) = on_message(&prepare_msg(config()), &mut s, t0);
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|(_, p)| p[18] == 11 && p[20] == 4), "cmd 11 subCmd 4");
    assert_eq!(
        replies,
        vec![
            json!({"op": "plan", "width": 720, "height": 360, "fps": 12, "kbps": 150, "keyMs": 2000, "shareKbps": 1200})
        ]
    );
    let g = group(&mut s);
    g.on_packet(addr(A), &init_reply(11, 1, 0), t0 + Duration::from_millis(10));
    g.on_packet(addr(B), &init_reply(11, 7, 0), t0 + Duration::from_millis(20));
    let (out, ev) = g.tick(t0 + Duration::from_millis(20));
    assert!(ev.is_empty());
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|(_, p)| p[20] == 6), "next layout: sub6");
    g.on_packet(addr(A), &init_reply(11, 0, 0x13e6_df28), t0 + Duration::from_millis(50));
    assert!(g.tick(t0 + Duration::from_millis(500)).1.is_empty());
    let (_, ev) = g.tick(t0 + Duration::from_millis(650));
    match &ev[..] {
        [GroupEvent::Prepared { best: Some(b), answered: 1, layout: Some("sub6"), .. }] => {
            assert_eq!((b.server, b.token, b.rtt_ms, b.public_addr.clone()), (addr(A), 0x13e6_df28, 30, None));
        }
        other => panic!("{other:?}"),
    }
    let (out, replies) = on_message(&json!({"op": "start", "server": null}), &mut s, t0 + Duration::from_secs(1));
    assert_eq!(replies, vec![json!({"op": "started", "server": A})]);
    // ZaviPing with the camera off, then VidQualConfig (nobody to ask video of yet)
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].1, zrtp::zavi_ping(UID, 0x13e6_df28, "group-test-session", Some(false)));
    let layer = LayerInfo { id: 0, kbps: 150, width: 720, height: 360 };
    assert_eq!(out[1].1, zrtp::vid_qual_config(UID, 0x13e6_df28, 0, &[layer]));
    (s, t0 + Duration::from_secs(1))
}

#[test]
fn group_flow_audio_round_trip_with_two_members() {
    let (mut s, t) = started();
    let keys = SessionKeys::from_group_key(v()["srtpKey"].as_str().unwrap()).unwrap();

    // our audio: type 3 + token, 28-byte header with the level, SRTP with the group key
    let msg = json!({"op": "audio", "d": B64.encode(b"our-opus"), "level": 30});
    let (out, _) = on_message(&msg, &mut s, t);
    let (to, pkt) = &out[0];
    assert_eq!((*to, pkt[0], &pkt[1..5]), (addr(A), 3, &0x13e6_df28u32.to_le_bytes()[..]));
    let rtp_pkt = &pkt[5..];
    assert_eq!((&rtp_pkt[12..18], rtp::audio_level(rtp_pkt)), (&[0xbe, 0xde, 0, 3, 0x20, 30][..], Some(30)));
    assert_eq!(keys.unprotect(rtp_pkt, 0).unwrap().payload, b"our-opus");

    let g = group(&mut s);
    let mut heard = Vec::new();
    for (ssrc, seq) in [(222_222_222, 10), (333_333_333, 500), (222_222_222, 11), (222_222_222, 11), (UID, 3)] {
        for ev in g.on_packet(addr(A), &member_audio(&keys, ssrc, seq, 45), t).1 {
            match ev {
                GroupEvent::Audio { ssrc, seq, payload, level } => {
                    assert_eq!(payload, format!("opus-{ssrc}-{seq}").into_bytes());
                    assert_eq!(level, Some(45));
                    heard.push((ssrc, seq));
                }
                other => panic!("{other:?}"),
            }
        }
    }
    // the duplicate and our own SSRC are dropped
    assert_eq!(heard, vec![(222_222_222, 10), (333_333_333, 500), (222_222_222, 11)]);
    assert_eq!((g.stats.rx_audio, g.stats.rx_audio_dup, g.stats.audio_members), (3, 1, 2));

    // a stranger's datagram is dropped
    let (out, ev) = g.on_packet(addr("198.51.100.9:3000"), &member_audio(&keys, 444, 1, 1), t);
    assert!(out.is_empty() && ev.is_empty());
    assert_eq!(g.stats.rx_foreign, 1);
}

#[test]
fn group_flow_room_video_rtcp_and_share() {
    let (mut s, t) = started();
    let keys = SessionKeys::from_group_key(v()["srtpKey"].as_str().unwrap()).unwrap();
    let g = group(&mut s);
    let token = 0x13e6_df28u32;

    // cmd 50 (header uid = ours) and cmd 3
    let room: Vec<u8> = [UID, 222_222_222].iter().flat_map(|u| u.to_le_bytes()).collect();
    assert!(
        matches!(&g.on_packet(addr(A), &reply(UID, 50, 0, &room), t).1[..], [GroupEvent::Roster { uids }] if *uids == [UID, 222_222_222])
    );
    assert!(g.on_packet(addr(A), &reply(UID, 50, 0, &room[..5]), t).1.is_empty());
    assert!(matches!(
        g.on_packet(addr(A), &reply(222_222_222, 3, 0, &[]), t).1[..],
        [GroupEvent::MemberLeft { uid: 222_222_222 }]
    ));
    assert!(g.on_packet(addr(A), &reply(UID, 3, 0x62, &[]), t).1.is_empty());
    assert!(matches!(g.on_packet(addr(A), &reply(UID, 3, 2, &[]), t).1[..], [GroupEvent::Removed { reason: 2 }]));
    // only from the server in use
    assert!(g.on_packet(addr(B), &reply(UID, 3, 1, &[]), t).1.is_empty());

    // a member's key frame: delivered, and asked for (lowest layer: no tile yet)
    let frame = annex_b(&[&[0x67, 1], &[0x68, 2], &[0x65, 3, 3]]);
    let (out, ev) = g.on_packet(addr(A), &member_video(&keys, 222_222_222, 7, 1, &frame), t);
    assert!(matches!(&ev[..], [GroupEvent::Video { ssrc: 222_222_222, key: true, ts: 9000, data }] if *data == frame));
    assert_eq!(out, vec![(addr(A), zrtp::vid_qual_req(UID, token, 1, &[(222_222_222, 0)]))]);
    // a 400 px tile: layer 3 (720x360)
    let (out, _) = on_message(&json!({"op": "tile", "ssrc": 222_222_222, "width": 400}), &mut s, t);
    assert_eq!(out, vec![(addr(A), zrtp::vid_qual_req(UID, token, 2, &[(222_222_222, 3)]))]);
    let (out, _) = on_message(&json!({"op": "tile", "ssrc": 222_222_222, "width": 401}), &mut s, t);
    assert!(out.is_empty(), "same layer: nothing to ask");

    // transport-cc for the SFU's numbers (media SSRC = first member heard), on the audio channel
    let g = group(&mut s);
    let (out, _) = g.tick(t + Duration::from_millis(60));
    let twcc: Vec<_> = out.iter().filter(|(_, p)| p[0] == 5).collect();
    assert_eq!(twcc.len(), 1);
    assert_eq!(&twcc[0].1[5..6], &[0x8f]);
    assert_eq!(&twcc[0].1[13..17], &222_222_222u32.to_be_bytes());

    // PLI to a member, at most once a second; and a PLI for our camera
    let (out, _) = on_message(&json!({"op": "pli", "ssrc": 222_222_222}), &mut s, t);
    assert_eq!(out, vec![(addr(A), zrtp::wrap_media(15, token, &rtcp::build_pli(UID, 222_222_222)))]);
    assert!(on_message(&json!({"op": "pli", "ssrc": 222_222_222}), &mut s, t).0.is_empty());
    let mut pli = vec![15u8, 0, 0, 0, 0];
    pli.extend(rtcp::build_pli(222_222_222, UID));
    let g = group(&mut s);
    assert!(matches!(g.on_packet(addr(A), &pli, t).1[..], [GroupEvent::KeyFrame { why: "pli", target: "camera" }]));

    // our camera: no delta before a key frame; the ZaviPing byte follows "camera"
    let (_, r) = on_message(&json!({"op": "video", "key": false, "d": B64.encode([0, 0, 0, 1, 0x41])}), &mut s, t);
    assert_eq!(r, vec![json!({"op": "keyframe", "why": "start", "for": "camera"})]);
    let (out, _) = on_message(&json!({"op": "video", "key": true, "d": B64.encode(&frame)}), &mut s, t);
    let p = &out[0].1;
    assert_eq!((p[0], p.len()), (13, 5 + 36 + frame.len() + 10));
    assert_eq!(&p[5 + 23..5 + 27], &[0xc2, 0x03, 0, 1], "SFU id 12, layerSeq 1");
    on_message(&json!({"op": "camera", "on": true}), &mut s, t);
    let (out, _) = group(&mut s).tick(t + Duration::from_secs(5));
    assert!(out.contains(&(addr(A), zrtp::zavi_ping(UID, token, "group-test-session", Some(true)))));

    // screen share: its own peer
    let (out, r) = on_message(&json!({"op": "shareStart", "shareId": 999_000_001}), &mut s, t);
    assert!(out.is_empty() && r.is_empty());
    let g = group(&mut s);
    let (ended, cur) = g.take_share_out();
    assert!(ended.is_empty());
    assert_eq!(cur, vec![(addr(A), zrtp::share_init_zrtp(999_000_001, "group-test-session"))]);
    let ev = g.on_share_packet(addr(A), &init_reply(12, 0, 0x0a0b_0c0d), t);
    assert!(matches!(
        ev[..],
        [GroupEvent::ShareStarted { ok: true }, GroupEvent::KeyFrame { why: "start", target: "share" }]
    ));
    let (_, cur) = g.take_share_out();
    assert_eq!(cur, vec![(addr(A), zrtp::zavi_ping(999_000_001, 0x0a0b_0c0d, "group-test-session", None))]);
    // a 720x360 key frame of 10 packets: VidQualConfig (size from the SPS), 6 packets now, 4 a ms later
    let sps = hex::decode("67640016acd940b42ff97011000003000100000300020f162d96").unwrap();
    let mut big = annex_b(&[&sps, &[0x68, 1]]);
    big.extend(annex_b(&[&vec![0x65; 10_000]]));
    let msg = json!({"op": "shareVideo", "key": true, "d": B64.encode(&big)});
    assert!(on_message(&msg, &mut s, t).1.is_empty());
    let g = group(&mut s);
    let (_, cur) = g.take_share_out();
    let cfg = LayerInfo { id: 0, kbps: 1200, width: 720, height: 360 };
    assert_eq!(cur[0], (addr(A), zrtp::vid_qual_config(999_000_001, 0x0a0b_0c0d, 0, &[cfg])));
    assert_eq!(cur[1..].len(), 6);
    assert!(cur[1..].iter().all(|(_, p)| p[0] == 13 && p[1..5] == 0x0a0b_0c0du32.to_le_bytes()));
    g.tick(t + Duration::from_millis(1));
    assert_eq!(g.take_share_out().1.len(), 4);
    // our own screen coming back is not a member
    assert!(g.on_packet(addr(A), &member_audio(&keys, 999_000_001, 1, 1), t).1.is_empty());

    // stop: EndCall on both peers
    let (out, r) = on_message(&json!({"op": "stop"}), &mut s, t);
    assert_eq!(r, vec![json!({"op": "stopped"})]);
    assert_eq!(out, vec![(addr(A), zrtp::end_call(UID, token, (-5i32) as u32))]);
    let g = group(&mut s);
    assert!(g.is_stopped() && !g.share_active());
    assert_eq!(g.take_share_out().0, vec![(addr(A), zrtp::end_call(999_000_001, 0x0a0b_0c0d, (-5i32) as u32))]);
}

#[test]
fn plain_rtp_without_srtp_key_and_no_table_fallback() {
    let mut s = None;
    let t0 = Instant::now();
    let (_, r) = on_message(&prepare_msg(json!({})), &mut s, t0);
    assert_eq!(r[0]["width"], 640);
    assert_eq!(r[0]["kbps"], 300);
    let g = group(&mut s);
    g.on_packet(addr(A), &init_reply(11, 0, 9), t0);
    g.on_packet(addr(B), &init_reply(11, 0, 8), t0);
    g.tick(t0);
    let (_, out) = g.start(Some(B), t0).unwrap();
    // EndCall to A, ZaviPing to B; no VidQualConfig without a table
    assert_eq!(out.len(), 2);
    let (_, pkt) = g.send_audio(b"plain", 127, t0).unwrap();
    assert_eq!(&pkt[5 + 28..], b"plain");
    let mut down = vec![4u8];
    down.extend(rtp::group_audio_header(1, 0, 222, 127, 0.0));
    down.extend_from_slice(b"hi");
    assert!(matches!(&g.on_packet(addr(B), &down, t0).1[..], [GroupEvent::Audio { payload, .. }] if payload == b"hi"));
}

#[test]
fn no_answer_and_refusals_fail_prepare() {
    let mut s = None;
    let t0 = Instant::now();
    on_message(&prepare_msg(json!({})), &mut s, t0);
    let g = group(&mut s);
    let mut t = t0;
    for _ in 0..3 {
        t += Duration::from_secs(1);
        let (_, ev) = g.tick(t);
        if let [GroupEvent::Prepared { best: None, refused: 0, layout: None, .. }] = ev[..] {
            return;
        }
    }
    panic!("no prepared after the retries");
}

#[test]
fn every_layout_refused() {
    let mut s = None;
    let t0 = Instant::now();
    on_message(&prepare_msg(json!({})), &mut s, t0);
    let g = group(&mut s);
    for i in 0..4 {
        g.on_packet(addr(A), &init_reply(11, 1, 0), t0);
        g.on_packet(addr(B), &init_reply(11, 1, 0), t0);
        let (out, ev) = g.tick(t0);
        if i < 3 {
            assert!(ev.is_empty());
            assert_eq!(out[0].1[20], [6u8, 4, 4][i]);
        } else {
            assert!(matches!(ev[..], [GroupEvent::Prepared { best: None, refused: 2, .. }]));
        }
    }
}

#[test]
fn group_prepare_rejects_bad_input() {
    let mut s = None;
    let mut m = prepare_msg(json!({}));
    m["servers"] = json!(["10.0.0.1:3000", "8.8.8.8:0"]);
    let (out, r) = on_message(&m, &mut s, Instant::now());
    assert!(out.is_empty() && r[0]["op"] == "error");
    let mut m = prepare_msg(json!({}));
    m["localUid"] = json!(0);
    assert_eq!(on_message(&m, &mut s, Instant::now()).1[0]["op"], "error");
    // 1-1 messages still reach a 1-1 call
    let (_, r) = on_message(&json!({"op": "tile", "ssrc": 1, "width": 1}), &mut s, Instant::now());
    assert_eq!(r[0]["error"], "no group call");
}
