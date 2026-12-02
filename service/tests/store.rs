//! Message store: upserts, cursor, queries, paths, setDir, backup / restore, URL allowlist.
//! No network: media downloads are only checked through the URL allowlist.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde_json::{json, Value};
use zcall_web::store::backup::check_entry;
use zcall_web::store::db::message_conv;
use zcall_web::store::fetch::allowed_url;
use zcall_web::store::{handle, sanitize_media_id, valid_account, valid_conv, Env};

const ACC: &str = "1000000001";

struct T {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    env: Env,
}

fn setup() -> T {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let env = Env {
        config_file: home.join(".config/zalo-web-call/config.json"),
        default_dir: home.join(".local/share/zalo-web-call"),
        home: Some(home),
    };
    T { _tmp: tmp, root, env }
}

fn call(t: &T, v: Value) -> Value {
    handle(&t.env, &v, &AtomicBool::new(false))
}

fn put(t: &T, kind: &str, records: Value) -> Value {
    call(t, json!({"op": "storePut", "account": ACC, "kind": kind, "records": records}))
}

fn counts(r: &Value) -> [u64; 4] {
    ["inserted", "updated", "unchanged", "rejected"].map(|k| r[k].as_u64().unwrap_or_else(|| panic!("{r}")))
}

fn msg(id: u64, from: &str, to: &str, ts: u64, text: &str) -> Value {
    json!({"msgId": id.to_string(), "cliMsgId": format!("c{id}"), "fromUid": from, "toUid": to,
           "msgType": "1", "sendDttm": ts.to_string(), "message": text})
}

#[test]
fn put_counts_and_upsert() {
    let t = setup();
    let batch = json!([msg(1, "200", ACC, 1000, "a"), msg(2, ACC, "200", 2000, "b")]);
    assert_eq!(counts(&put(&t, "message", batch.clone())), [2, 0, 0, 0]);
    assert_eq!(counts(&put(&t, "message", batch)), [0, 0, 2, 0]);
    let changed = json!([msg(1, "200", ACC, 1000, "a edited"), msg(3, "200", ACC, 3000, "c")]);
    assert_eq!(counts(&put(&t, "message", changed)), [1, 1, 0, 0]);
    // missing primary key, not an object
    assert_eq!(counts(&put(&t, "message", json!([{"fromUid": "1"}, "x", 5]))), [0, 0, 0, 3]);

    let r = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "200", "before": null, "limit": 10}));
    let m = r["messages"].as_array().unwrap();
    assert_eq!(m.len(), 3);
    assert_eq!(m[2]["text"], "a edited");
    assert_eq!(m[0]["msgType"], 1);
    assert_eq!(m[0]["sendTs"], 3000);
    assert_eq!(m[0]["raw"]["cliMsgId"], "c3");

    // every kind lands in its table
    for (kind, rec) in [
        ("conversation", json!({"userId": "200", "isGroup": 0})),
        ("user", json!({"userId": "200", "displayName": "An", "zaloName": "an", "avatar": "https://a"})),
        ("group", json!({"userId": "g300", "displayName": "Nhóm", "avatar": "https://g"})),
        ("reaction", json!({"rMsgId": "1", "rType": 5})),
        ("quote", json!({"msgId": "1", "content": "q"})),
    ] {
        assert_eq!(counts(&put(&t, kind, json!([rec]))), [1, 0, 0, 0], "{kind}");
    }
    let r = call(
        &t,
        json!({"op": "storePut", "account": ACC, "kind": "media", "mediaKind": "image",
        "records": [{"mediaId": "m1", "convId": "200", "cliMsgId": "c1", "fromUid": "200", "sendDttm": 1500,
                     "src": "https://f1.zadn.vn/a.jpg"}]}),
    );
    assert_eq!(counts(&r), [1, 0, 0, 0]);
    let r = call(&t, json!({"op": "storePut", "account": ACC, "kind": "media", "records": []}));
    assert_eq!(r["op"], "error");
    let r = call(&t, json!({"op": "storePut", "account": ACC, "kind": "bogus", "records": []}));
    assert_eq!((r["op"].as_str(), r["for"].as_str()), (Some("error"), Some("storePut")));

    let c = call(&t, json!({"op": "storeConversations", "account": ACC}));
    let convs = c["conversations"].as_array().unwrap();
    assert_eq!(convs[0]["convId"], "200");
    assert_eq!(convs[0]["name"], "An");
    assert_eq!(convs[0]["count"], 3);
    assert_eq!(convs[0]["lastTs"], 3000);
}

#[test]
fn batch_limits_and_key_material() {
    let t = setup();
    let many: Vec<Value> = (0..5003).map(|i| msg(i + 1, "200", ACC, 1000 + i, "x")).collect();
    assert_eq!(counts(&put(&t, "message", json!(many))), [5000, 0, 0, 3]);

    let big = "x".repeat(256 * 1024);
    assert_eq!(counts(&put(&t, "message", json!([msg(9_000_001, "200", ACC, 1, &big)])))[3], 1);

    let bad = [
        json!({"msgId": "k1", "keyPair": {"pub": "x"}}),
        json!({"msgId": "k2", "extra": {"privKey": "x"}}),
        json!({"msgId": "k3", "list": [{"refresh_token": "x"}]}),
        json!({"msgId": "k4", "e2ee_x": 1, "identityKey": "x"}),
        json!({"msgId": "k5", "nested": {"a": {"PRIVATE_KEY": "x"}}}),
    ];
    assert_eq!(counts(&put(&t, "message", json!(bad))), [0, 0, 0, 5]);
    // values are not keys, and flags that merely mention e2ee are ordinary (Zalo groups carry `e2ee: 0`)
    assert_eq!(counts(&put(&t, "message", json!([{"msgId": "k6", "message": "my keyPair is e2ee"}])))[0], 1);
    assert_eq!(
        counts(&put(&t, "group", json!([{"userId": "g7", "displayName": "n", "e2ee": 0, "e2eeStatus": 1}])))[0],
        1
    );
}

#[test]
fn conversation_id_derivation() {
    let a = ACC;
    assert_eq!(message_conv(&json!({"userId": "77", "fromUid": "1", "toUid": "2"}), a).as_deref(), Some("77"));
    assert_eq!(message_conv(&json!({"fromUid": "5", "toUid": "g99"}), a).as_deref(), Some("g99"));
    assert_eq!(message_conv(&json!({"fromUid": "5", "toUid": "99", "isGroup": true}), a).as_deref(), Some("99"));
    assert_eq!(message_conv(&json!({"fromUid": "5", "toUid": a}), a).as_deref(), Some("5"));
    assert_eq!(message_conv(&json!({"fromUid": a, "toUid": "6"}), a).as_deref(), Some("6"));
    assert_eq!(message_conv(&json!({"toUid": "6"}), a).as_deref(), Some("6"));
    assert_eq!(message_conv(&json!({"fromUid": 5, "toUid": 1000000001_u64}), a).as_deref(), Some("5"));
    assert_eq!(message_conv(&json!({}), a), None);
}

#[test]
fn message_text_extraction() {
    let t = setup();
    let long = "é".repeat(5000);
    let recs = json!([
        {"msgId": "1", "toUid": "9", "sendDttm": 1, "message": {"title": "T", "description": "D"}},
        {"msgId": "2", "toUid": "9", "sendDttm": 2, "message": {"description": "D"}},
        {"msgId": "3", "toUid": "9", "sendDttm": 3, "message": {"href": "h"}},
        {"msgId": "4", "toUid": "9", "sendDttm": 4, "message": long},
        {"msgId": "5", "toUid": "9", "sendDttm": "bad"},
    ]);
    assert_eq!(counts(&put(&t, "message", recs)), [5, 0, 0, 0]);
    let r = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "9", "limit": 10}));
    let by_id = |id: &str| r["messages"].as_array().unwrap().iter().find(|m| m["msgId"] == id).unwrap().clone();
    assert_eq!(by_id("1")["text"], "T");
    assert_eq!(by_id("2")["text"], "D");
    assert_eq!(by_id("3")["text"], r#"{"href":"h"}"#);
    let t4 = by_id("4")["text"].as_str().unwrap().to_owned();
    assert!(t4.len() <= 4096 && t4.len() > 4000);
    assert_eq!(by_id("5")["sendTs"], Value::Null);
    assert_eq!(by_id("5")["text"], Value::Null);
}

#[test]
fn cursor() {
    let t = setup();
    let r = call(&t, json!({"op": "storeCursor", "account": ACC}));
    assert_eq!((r["message"].as_i64(), r["media"].as_i64()), (Some(0), Some(0)));
    put(&t, "message", json!([msg(1, "2", ACC, 500, "a"), msg(2, "2", ACC, 900, "b")]));
    call(
        &t,
        json!({"op": "storePut", "account": ACC, "kind": "media", "mediaKind": "file",
        "records": [{"mediaId": "x", "convId": "2", "sendDttm": "700"}]}),
    );
    let r = call(&t, json!({"op": "storeCursor", "account": ACC}));
    assert_eq!(r["account"], ACC);
    assert_eq!((r["message"].as_i64(), r["media"].as_i64()), (Some(900), Some(700)));
    assert_eq!(r["counts"]["message"], 2);
    assert_eq!(r["counts"]["media"], 1);
    assert_eq!(r["counts"]["group"], 0);
}

#[test]
fn query_paging_and_trimming() {
    let t = setup();
    let recs: Vec<Value> = (1..=250).map(|i| msg(i, "42", ACC, i * 10, &format!("m{i}"))).collect();
    put(&t, "message", json!(recs));
    let q = |before: Value, limit: u64| {
        call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "42", "before": before, "limit": limit}))
    };
    let p1 = q(Value::Null, 500); // clamped to 200
    let m1 = p1["messages"].as_array().unwrap();
    assert_eq!(m1.len(), 200);
    assert_eq!(m1[0]["sendTs"], 2500);
    let last = m1[199]["sendTs"].as_i64().unwrap();
    assert_eq!(last, 510);
    let p2 = q(json!(last), 200);
    let m2 = p2["messages"].as_array().unwrap();
    assert_eq!(m2.len(), 50);
    assert_eq!(m2[0]["sendTs"], 500);
    assert_eq!(q(json!(last.to_string()), 200)["messages"], p2["messages"], "before as a string");

    // 200 messages of ~200 KB raw each: raw dropped from the oldest until it fits
    let t = setup();
    let fat = "y".repeat(200 * 1024);
    let recs: Vec<Value> = (1..=20)
        .map(|i| {
            let mut m = msg(i, "42", ACC, i, "short");
            m["blob"] = json!(fat);
            m
        })
        .collect();
    assert_eq!(counts(&put(&t, "message", json!(recs)))[0], 20);
    let r = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "42", "limit": 200}));
    let body = serde_json::to_vec(&r).unwrap();
    assert!(body.len() < 1024 * 1024, "{}", body.len());
    let m = r["messages"].as_array().unwrap();
    assert_eq!(m.len(), 20, "messages kept, only raw dropped");
    assert!(m[0].get("raw").is_some(), "newest keeps raw");
    assert!(m[19].get("raw").is_none(), "oldest lost raw");
    assert_eq!(r["rawDropped"].as_u64().unwrap() as usize, m.iter().filter(|x| x.get("raw").is_none()).count());
    assert_eq!(r["truncated"], false);
}

#[test]
fn ids_and_paths_are_sanitised() {
    let t = setup();
    for bad in ["../1000000001", "/etc", "1234", "12345678901234567890123456", "1000000001/..", "", "１２３４５６"]
    {
        let r = call(&t, json!({"op": "storePut", "account": bad, "kind": "message", "records": []}));
        assert_eq!(r["op"], "error", "{bad}");
        let r = call(&t, json!({"op": "storeCursor", "account": bad}));
        assert_eq!(r["op"], "error", "{bad}");
    }
    assert!(!t.root.join("etc").exists());
    assert!(valid_account("12345") && !valid_account("1234"));
    assert!(valid_conv("g123") && valid_conv("1") && !valid_conv("g") && !valid_conv("../1") && !valid_conv("gg1"));
    put(&t, "message", json!([msg(1, "2", ACC, 5, "a")]));
    let r = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "../2"}));
    assert_eq!(r["op"], "error");

    assert_eq!(sanitize_media_id("abc_1.2-3").as_deref(), Some("abc_1.2-3"));
    for bad in ["../../etc/passwd", "/abs", "..", "a/b", "C:\\x", "..\\..\\x"] {
        let s = sanitize_media_id(bad).unwrap_or_default();
        assert!(!s.contains('/') && !s.contains('\\') && !s.starts_with('.'), "{bad} -> {s}");
    }
    assert_eq!(sanitize_media_id("..."), None);
    let long = sanitize_media_id(&"a".repeat(200)).unwrap();
    assert!(long.len() <= 80);
    assert_ne!(sanitize_media_id("a/b"), sanitize_media_id("a?b"));
}

fn config(t: &T) -> Value {
    call(t, json!({"op": "storeConfig"}))
}

#[test]
fn set_dir_validation_and_move() {
    let t = setup();
    let c = config(&t);
    assert_eq!(c["dir"], json!(t.env.default_dir));
    assert_eq!(c["defaultDir"], json!(t.env.default_dir));
    assert_eq!(c["accounts"], json!([]));

    put(&t, "message", json!([msg(1, "2", ACC, 5, "a")]));
    let media_dir = t.env.default_dir.join(ACC).join("media/2");
    fs::create_dir_all(&media_dir).unwrap();
    fs::write(media_dir.join("m.jpg"), b"jpeg").unwrap();
    let c = config(&t);
    assert_eq!(c["accounts"][0]["uid"], ACC);
    assert_eq!(c["accounts"][0]["messages"], 1);
    assert!(c["accounts"][0]["bytes"].as_u64().unwrap() > 4);

    let home = t.env.home.clone().unwrap();
    let file = t.root.join("file");
    fs::write(&file, b"x").unwrap();
    let set = |dir: &Path, mv: bool| call(&t, json!({"op": "storeSetDir", "dir": dir, "move": mv}));
    for bad in [
        PathBuf::from("relative/dir"),
        PathBuf::from("/"),
        home.clone(),
        t.root.clone(), // a parent of home
        file.clone(),
        home.join("a/../b"),
    ] {
        let r = set(&bad, false);
        assert_eq!((r["op"].as_str(), r["for"].as_str()), (Some("error"), Some("storeSetDir")), "{}", bad.display());
    }
    // inside the account folder it would move into itself
    let r = set(&t.env.default_dir.join(ACC).join("sub"), true);
    assert_eq!(r["op"], "error");

    let new = home.join("Zalo backup");
    let r = set(&new, true);
    assert_eq!(r["op"], "storeConfig", "{r}");
    assert_eq!(r["dir"], json!(new));
    assert_eq!(r["accounts"][0]["uid"], ACC);
    assert!(new.join(ACC).join("store.sqlite").is_file());
    assert_eq!(fs::read(new.join(ACC).join("media/2/m.jpg")).unwrap(), b"jpeg");
    assert!(!t.env.default_dir.join(ACC).exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&new), 0o700);
        assert_eq!(mode(&new.join(ACC)), 0o700);
        assert_eq!(mode(&new.join(ACC).join("store.sqlite")), 0o600);
        assert_eq!(mode(&t.env.config_file), 0o600);
    }
    let c = config(&t);
    assert_eq!(c["dir"], json!(new));
    let q = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "2"}));
    assert_eq!(q["messages"].as_array().unwrap().len(), 1);

    // switch without moving: the account stays behind, a conflicting move is refused
    let other = home.join("other");
    assert_eq!(set(&other, false)["accounts"], json!([]));
    put(&t, "message", json!([msg(2, "2", ACC, 6, "b")]));
    let r = set(&new, true);
    assert_eq!(r["op"], "error", "{r}");
    assert!(other.join(ACC).exists());
}

fn seed_with_media(t: &T) {
    put(t, "message", json!([msg(1, "2", ACC, 5, "xin chào"), msg(2, ACC, "2", 6, "chào")]));
    let r = call(
        t,
        json!({"op": "storePut", "account": ACC, "kind": "media", "mediaKind": "image",
        "records": [{"mediaId": "m1", "convId": "2", "src": "https://f.zadn.vn/x.jpg", "sendDttm": 5}]}),
    );
    assert_eq!(counts(&r)[0], 1);
    let d = t.env.default_dir.join(ACC).join("media/2");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("m1.jpg"), vec![7u8; 10_000]).unwrap();
    fs::write(d.join(".m1.jpg.tmp-1-0"), b"partial").unwrap();
}

#[test]
fn backup_restore_round_trip() {
    let t = setup();
    seed_with_media(&t);
    let zip = t.root.join("backup.zip");
    let r = call(&t, json!({"op": "storeBackup", "path": zip, "account": ACC}));
    assert_eq!(r["op"], "storeBackup", "{r}");
    assert_eq!(r["bytes"].as_u64().unwrap(), fs::metadata(&zip).unwrap().len());
    // all accounts
    let zip_all = t.root.join("all.ZIP");
    assert_eq!(call(&t, json!({"op": "storeBackup", "path": zip_all, "account": null}))["op"], "storeBackup");

    // refused targets
    for bad in [json!("rel.zip"), json!(t.root.join("x.tar")), json!(t.env.default_dir.join(ACC).join("b.zip"))] {
        let r = call(&t, json!({"op": "storeBackup", "path": bad, "account": ACC}));
        assert_eq!(r["op"], "error", "{bad}");
    }

    // restore over an existing account needs overwrite
    let r = call(&t, json!({"op": "storeRestore", "path": zip, "overwrite": false}));
    assert_eq!(r["op"], "error");
    // wipe and restore
    fs::remove_dir_all(t.env.default_dir.join(ACC)).unwrap();
    let r = call(&t, json!({"op": "storeRestore", "path": zip, "overwrite": false}));
    assert_eq!(r, json!({"op": "storeRestore", "accounts": [ACC]}));
    let q = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "2"}));
    assert_eq!(q["messages"].as_array().unwrap().len(), 2);
    assert_eq!(q["messages"][1]["text"], "xin chào");
    let acc = t.env.default_dir.join(ACC);
    assert_eq!(fs::read(acc.join("media/2/m1.jpg")).unwrap(), vec![7u8; 10_000]);
    assert!(!acc.join("media/2/.m1.jpg.tmp-1-0").exists(), "temp files are not backed up");

    // overwrite replaces what changed since
    put(&t, "message", json!([msg(3, "2", ACC, 7, "after backup")]));
    let r = call(&t, json!({"op": "storeRestore", "path": zip_all, "overwrite": true}));
    assert_eq!(r["accounts"], json!([ACC]));
    let q = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "2"}));
    assert_eq!(q["messages"].as_array().unwrap().len(), 2);
    // no staging leftovers
    let left: Vec<_> = fs::read_dir(&t.env.default_dir).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, vec![std::ffi::OsString::from(ACC)]);
}

fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut z = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (name, body) in entries {
        if name.ends_with('/') {
            z.add_directory(*name, opts).unwrap();
        } else {
            z.start_file(*name, opts).unwrap();
            z.write_all(body).unwrap();
        }
    }
    z.finish().unwrap();
}

#[test]
fn restore_rejects_bad_archives() {
    let t = setup();
    let db = {
        // a real store to pair with the bad entries
        seed_with_media(&t);
        let zip = t.root.join("good.zip");
        call(&t, json!({"op": "storeBackup", "path": zip, "account": ACC}));
        let mut a = zip::ZipArchive::new(fs::File::open(&zip).unwrap()).unwrap();
        let mut f = a.by_name(&format!("{ACC}/store.sqlite")).unwrap();
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut v).unwrap();
        v
    };
    fs::remove_dir_all(t.env.default_dir.join(ACC)).unwrap();
    let db_name = format!("{ACC}/store.sqlite");
    let bad_names = [
        "../evil".to_string(),
        format!("{ACC}/../../evil"),
        "/etc/passwd".into(),
        format!("{ACC}/media/../../x"),
        format!("{ACC}\\media\\x"),
        format!("{ACC}/notes.txt"),
        format!("{ACC}/media/2/./x"),
        "C:/x".into(),
        "123/store.sqlite".into(),
        format!("{ACC}/store.sqlite/"),
        format!("{ACC}//store.sqlite"),
    ];
    for (i, bad) in bad_names.iter().enumerate() {
        let zip = t.root.join(format!("bad{i}.zip"));
        make_zip(&zip, &[(db_name.as_str(), &db), (bad.as_str(), b"x")]);
        let r = call(&t, json!({"op": "storeRestore", "path": zip, "overwrite": true}));
        assert_eq!((r["op"].as_str(), r["for"].as_str()), (Some("error"), Some("storeRestore")), "{bad}");
        assert!(check_entry(bad).is_err(), "{bad}");
    }
    assert!(!t.root.join("evil").exists() && !t.env.default_dir.join(ACC).exists());

    // an account without its database
    let zip = t.root.join("nodb.zip");
    make_zip(&zip, &[(&format!("{ACC}/media/2/a.jpg"), b"x")]);
    assert_eq!(call(&t, json!({"op": "storeRestore", "path": zip, "overwrite": true}))["op"], "error");
    // a database of another account under this uid
    let zip = t.root.join("wrong.zip");
    make_zip(&zip, &[("1000000002/store.sqlite", &db)]);
    let r = call(&t, json!({"op": "storeRestore", "path": zip, "overwrite": true}));
    assert_eq!(r["op"], "error", "{r}");
    assert!(!t.env.default_dir.join("1000000002").exists());
    // not a zip
    let zip = t.root.join("junk.zip");
    fs::write(&zip, b"not a zip").unwrap();
    assert_eq!(call(&t, json!({"op": "storeRestore", "path": zip, "overwrite": true}))["op"], "error");

    // good names
    for ok in [format!("{ACC}/"), format!("{ACC}/media/"), format!("{ACC}/media/g12/a-b_c.1.jpg"), db_name.clone()] {
        assert!(check_entry(&ok).is_ok(), "{ok}");
    }
    let staging_left = fs::read_dir(&t.env.default_dir).map(|d| d.count()).unwrap_or(0);
    assert_eq!(staging_left, 0);
}

#[test]
fn url_allowlist() {
    for ok in [
        "https://f21-zpc.zdn.vn/jpg/123/abc.jpg",
        "https://s120-ava-talk.zadn.vn/a/b.jpg",
        "https://cover.talk.zalo.me/x",
        "https://res-zaloapp-aka.zaloapp.com/f.png?x=1",
        "HTTPS://F.ZADN.VN/x",
        "https://f.zdn.vn:443/x",
        "https://video-stal-12.dlmd.me/v.mp4",
        "https://file-stal-6.dlfl.vn/f.pdf",
    ] {
        assert!(allowed_url(ok).is_some(), "{ok}");
    }
    for bad in [
        "http://f.zdn.vn/x",
        "https://zalo.me/x",
        "https://evilzalo.me/x",
        "https://f.zdn.vn.evil.com/x",
        "https://f.zdn.vn./x",
        "https://f.zdn.vn:8443/x",
        "https://user:pw@f.zdn.vn/x",
        "https://1.2.3.4/x",
        "https://[::1]/x",
        "https://127.0.0.1/x",
        "ftp://f.zdn.vn/x",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "//f.zdn.vn/x",
        "",
    ] {
        assert!(allowed_url(bad).is_none(), "{bad}");
    }
}

#[test]
fn fetch_media_marks_unfetchable_rows_without_network() {
    let t = setup();
    let r = call(
        &t,
        json!({"op": "storePut", "account": ACC, "kind": "media", "mediaKind": "link",
        "records": [
            {"mediaId": "a", "convId": "2", "src": "https://evil.example/x.jpg", "sendDttm": 1},
            {"mediaId": "b", "convId": "../2", "src": "https://f.zdn.vn/x.jpg", "sendDttm": 2},
            {"mediaId": "c", "convId": "2", "src": "http://f.zdn.vn/x.jpg", "sendDttm": 3},
            {"mediaId": "d", "convId": "2", "sendDttm": 4},
        ]}),
    );
    assert_eq!(counts(&r)[0], 4);
    let r = call(&t, json!({"op": "storeFetchMedia", "account": ACC, "limit": 5}));
    assert_eq!(r["op"], "storeFetchMedia", "{r}");
    assert_eq!((r["downloaded"].as_u64(), r["failed"].as_u64(), r["remaining"].as_i64()), (Some(0), Some(3), Some(0)));
    let r = call(&t, json!({"op": "storeFetchMedia", "account": ACC, "limit": 5}));
    assert_eq!(r["failed"], 0);
    // unknown account: no folder made
    let r = call(&t, json!({"op": "storeFetchMedia", "account": "1000000009", "limit": 5}));
    assert_eq!(r["op"], "error");
    assert!(!t.env.default_dir.join("1000000009").exists());
}

#[test]
fn unknown_and_malformed_ops() {
    let t = setup();
    let r = call(&t, json!({"op": "storeNope"}));
    assert_eq!(r["for"], "storeNope");
    let r = call(&t, json!({"op": "storeSetDir"}));
    assert_eq!(r["op"], "error");
    let r = call(&t, json!({"op": "storeRestore", "path": "/nonexistent/x.zip", "overwrite": false}));
    assert_eq!(r["op"], "error");
}

#[test]
fn video_media_and_v1_cleanup() {
    let t = setup();
    let media = |kind: &str, id: &str, src: &str| {
        call(
            &t,
            json!({"op": "storePut", "account": ACC, "kind": "media", "mediaKind": kind,
            "records": [{"mediaId": id, "convId": "200", "cliMsgId": id, "sendDttm": 5, "src": src}]}),
        )
    };
    assert_eq!(counts(&media("video", "v1", "https://video-stal-12.dlmd.me/v.mp4"))[0], 1);
    assert_eq!(counts(&media("image", "old", "001001"))[0], 1); // what the encrypted media stores gave
    assert!(media("sticker", "s1", "https://f.zdn.vn/x")["error"].is_string());

    // a store written by schema 1 loses its URL-less media rows on the next open
    let db = t.env.default_dir.join(ACC).join("store.sqlite");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("UPDATE meta SET value='1' WHERE key='schema_version'", []).unwrap();
    conn.execute("UPDATE media SET fail_count=3 WHERE media_id='v1'", []).unwrap(); // given up before v3
    drop(conn);
    put(&t, "message", json!([msg(1, "200", ACC, 10, "hi")]));
    let conn = rusqlite::Connection::open(&db).unwrap();
    let ids: Vec<String> = conn
        .prepare("SELECT media_id FROM media")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(ids, ["v1"]);
    let fails: i64 = conn.query_row("SELECT fail_count FROM media WHERE media_id='v1'", [], |r| r.get(0)).unwrap();
    assert_eq!(fails, 0);
    let v: String = conn.query_row("SELECT value FROM meta WHERE key='schema_version'", [], |r| r.get(0)).unwrap();
    assert_eq!(v, zcall_web::store::db::SCHEMA_VERSION.to_string());
}

#[test]
fn search_media_join_and_media_data() {
    let t = setup();
    put(
        &t,
        "message",
        json!([
            msg(1, "200", ACC, 10, "Hẹn 50% giảm giá"),
            msg(2, "200", ACC, 20, "hello world"),
            msg(3, "300", ACC, 30, "x_y")
        ]),
    );
    let found = call(&t, json!({"op": "storeSearch", "account": ACC, "q": "50%"}));
    assert_eq!(found["messages"].as_array().unwrap().len(), 1, "{found}");
    assert_eq!(
        call(&t, json!({"op": "storeSearch", "account": ACC, "q": "_"}))["messages"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        call(&t, json!({"op": "storeSearch", "account": ACC, "q": "HELLO", "convId": "200"}))["messages"][0]["msgId"],
        "2"
    );
    assert!(call(&t, json!({"op": "storeSearch", "account": ACC, "q": ""}))["error"].is_string());

    // a downloaded picture attached to message 2
    call(
        &t,
        json!({"op": "storePut", "account": ACC, "kind": "media", "mediaKind": "image",
        "records": [{"mediaId": "2", "convId": "200", "cliMsgId": "2", "sendDttm": 20, "src": "https://f.zdn.vn/a.jpg"}]}),
    );
    let acc_dir = t.env.default_dir.join(ACC);
    fs::create_dir_all(acc_dir.join("media/200")).unwrap();
    fs::write(acc_dir.join("media/200/2.jpg"), b"\xff\xd8jpeg").unwrap();
    let conn = rusqlite::Connection::open(acc_dir.join("store.sqlite")).unwrap();
    conn.execute("UPDATE media SET file='media/200/2.jpg', size=6 WHERE media_id='2'", []).unwrap();
    conn.execute("INSERT INTO media(media_id, kind, conv_id, msg_id, file, raw, updated_at) VALUES('evil', 'image', '200', '1', '../../../etc/passwd', '{}', 0)", []).unwrap();
    drop(conn);

    let q = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "200"}));
    let by_id = |id: &str| q["messages"].as_array().unwrap().iter().find(|m| m["msgId"] == id).unwrap().clone();
    assert_eq!(by_id("2")["media"]["local"], true);
    assert_eq!(by_id("2")["media"]["kind"], "image");

    let d = call(&t, json!({"op": "storeMediaData", "account": ACC, "mediaId": "2"}));
    assert_eq!(d["mime"], "image/jpeg", "{d}");
    assert_eq!(d["d"], "/9hqcGVn");
    assert!(call(&t, json!({"op": "storeMediaData", "account": ACC, "mediaId": "evil"}))["error"].is_string());
    assert!(call(&t, json!({"op": "storeMediaData", "account": ACC, "mediaId": "nope"}))["error"].is_string());
}

#[test]
fn every_store_op_reaches_the_store() {
    // host.rs routes by is_store_op; an op missing there answers "unknown op"
    for op in [
        "storeConfig",
        "storeSetDir",
        "storePut",
        "storeCursor",
        "storeFetchMedia",
        "storeQuery",
        "storeConversations",
        "storeSearch",
        "storeMediaData",
        "storeBackup",
        "storeRestore",
    ] {
        assert!(zcall_web::store::is_store_op(op), "{op}");
    }
}

#[test]
fn users_for_the_viewer() {
    let t = setup();
    put(
        &t,
        "user",
        json!([{"userId": "300", "displayName": "An", "avatar": "https://s.zdn.vn/a.jpg"},
                           {"userId": "301", "displayName": "", "zaloName": "Bình"}, {"userId": "302"}]),
    );
    let r = call(&t, json!({"op": "storeUsers", "account": ACC}));
    let mut names: Vec<String> =
        r["users"].as_array().unwrap().iter().map(|u| u["name"].as_str().unwrap().to_owned()).collect();
    names.sort();
    assert_eq!(names, ["An", "Bình"], "{r}");
}

#[test]
fn own_messages_with_sender_zero_belong_to_the_peer() {
    let t = setup();
    put(&t, "message", json!([{"msgId": "z1", "fromUid": "0", "toUid": "500", "sendDttm": 1, "message": "hi"}]));
    let q = call(&t, json!({"op": "storeQuery", "account": ACC, "convId": "500"}));
    assert_eq!(q["messages"].as_array().unwrap().len(), 1, "{q}");
}

#[test]
fn conversation_name_falls_back_to_the_senders_dname() {
    let t = setup();
    put(
        &t,
        "message",
        json!([{"msgId": "d1", "fromUid": "700", "toUid": ACC, "sendDttm": 1, "message": "hi", "dName": "Shop A"},
                              {"msgId": "d2", "fromUid": "0", "toUid": "700", "sendDttm": 2, "message": "ok", "dName": ""}]),
    );
    let r = call(&t, json!({"op": "storeConversations", "account": ACC}));
    let c = r["conversations"].as_array().unwrap().iter().find(|c| c["convId"] == "700").unwrap().clone();
    assert_eq!(c["dName"], "Shop A", "{r}");
}
