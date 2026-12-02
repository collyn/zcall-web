//! Local message store: the extension reads Zalo web's IndexedDB and pushes raw
//! records here, so history survives Zalo pruning it or the user logging out.
//!
//! Layout: `<data dir>/<account uid>/store.sqlite` + `media/<convId>/<mediaId>.<ext>`.
//! The data dir is chosen by the user (`storeSetDir`, saved in a JSON config file)
//! or the per-OS default. Everything here is blocking; the host runs it on
//! blocking threads through [`Jobs`] so a call in the same process is not delayed.
//!
//! Several host processes (call port, sync port) may use the store at once:
//! nothing is cached between ops, SQLite in WAL mode with a busy timeout does the
//! locking.

pub mod backup;
pub mod db;
pub mod fetch;
pub mod jxl;
mod paths;

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::{json, Map, Value};

pub use db::{Kind, Store};

/// Store replies stay under this so they pass the host's 1 MB cap with room to spare.
pub const REPLY_BUDGET: usize = 1_000_000;

pub type R<T> = Result<T, String>;

pub(crate) use paths::{create_private, mkdir_private, tmp_name};

pub(crate) fn s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(crate) fn at(p: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", p.display())
}

// ---------------------------------------------------------------------------
// Names that become paths

/// Account uid: `^\d{5,25}$`.
pub fn valid_account(uid: &str) -> bool {
    (5..=25).contains(&uid.len()) && uid.bytes().all(|b| b.is_ascii_digit())
}

/// Conversation id: `^g?\d{1,25}$`.
pub fn valid_conv(id: &str) -> bool {
    let digits = id.strip_prefix('g').unwrap_or(id);
    (1..=25).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

fn safe_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// File stem for a media id: `[A-Za-z0-9_.-]`, at most 80 chars, never `.`-led.
/// Ids that had to be changed get a hash suffix so two of them do not collide.
pub fn sanitize_media_id(id: &str) -> Option<String> {
    let clean: String = id.chars().map(|c| if safe_char(c) { c } else { '_' }).collect();
    let clean = clean.trim_start_matches('.');
    if clean.is_empty() {
        return None;
    }
    if clean == id && id.len() <= 80 {
        return Some(clean.to_owned());
    }
    // FNV-1a: only needs to separate ids within one conversation
    let h = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let head: String = clean.chars().take(80 - 17).collect();
    Some(format!("{head}-{:016x}", h))
}

/// One path component written by us inside an account dir (`media/<conv>/<file>`).
pub(crate) fn safe_component(c: &str) -> bool {
    !c.is_empty() && c.len() <= 255 && c != "." && c != ".." && c.chars().all(safe_char)
}

// ---------------------------------------------------------------------------
// Private files and dirs

/// Write `body` to `p` through a temp file + rename.
pub(crate) fn write_atomic(p: &Path, body: &[u8]) -> R<()> {
    use std::io::Write as _;
    let tmp = tmp_name(p);
    let r =
        create_private(&tmp).and_then(|mut f| f.write_all(body).and_then(|()| f.sync_all()).map_err(|e| at(&tmp, e)));
    let r = r.and_then(|()| fs::rename(&tmp, p).map_err(|e| at(p, e)));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// Bytes under `p`, symlinks not followed.
pub(crate) fn dir_bytes(p: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

fn copy_dir(from: &Path, to: &Path) -> R<()> {
    mkdir_private(to)?;
    for e in fs::read_dir(from).map_err(|e| at(from, e))? {
        let e = e.map_err(|e| at(from, e))?;
        let t = e.file_type().map_err(|e| at(from, e))?;
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if t.is_dir() {
            copy_dir(&src, &dst)?;
        } else if t.is_file() {
            fs::copy(&src, &dst).map_err(|e| at(&src, e))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Where things live

/// Config file, default data dir and home dir. Tests build their own.
#[derive(Clone, Debug)]
pub struct Env {
    pub config_file: PathBuf,
    pub default_dir: PathBuf,
    pub home: Option<PathBuf>,
}

impl Env {
    pub fn from_os() -> R<Self> {
        let (config_file, default_dir, home) = paths::os_paths()?;
        Ok(Self { config_file, default_dir, home })
    }

    fn config(&self) -> Map<String, Value> {
        match fs::read(&self.config_file) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(Value::Object(m)) => m,
                _ => {
                    log::warn!("{}: not a JSON object, ignored", self.config_file.display());
                    Map::new()
                }
            },
            Err(_) => Map::new(),
        }
    }

    /// The data dir in use: the configured one if it is absolute, else the default.
    pub fn data_dir(&self) -> PathBuf {
        self.config()
            .get("dir")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| self.default_dir.clone())
    }

    fn save_dir(&self, dir: &Path) -> R<()> {
        let mut cfg = self.config();
        cfg.insert("dir".into(), json!(dir.to_string_lossy()));
        if let Some(parent) = self.config_file.parent() {
            mkdir_private(parent)?;
        }
        let body = serde_json::to_vec_pretty(&Value::Object(cfg)).map_err(s)?;
        write_atomic(&self.config_file, &body)
    }

    /// Account dir, created on demand.
    pub fn account_dir(&self, uid: &str) -> R<PathBuf> {
        if !valid_account(uid) {
            return Err("bad account id".into());
        }
        Ok(self.data_dir().join(uid))
    }

    pub fn open(&self, uid: &str) -> R<Store> {
        let dir = self.account_dir(uid)?;
        mkdir_private(&dir)?;
        Store::open(&dir, uid)
    }

    /// Open an account that must already exist (no new folder for a typo).
    pub fn open_existing(&self, uid: &str) -> R<Store> {
        let dir = self.account_dir(uid)?;
        if !dir.join(db::DB_FILE).is_file() {
            return Err(format!("no store for account {uid}"));
        }
        Store::open(&dir, uid)
    }
}

/// Account folders of a data dir (names that are uids and hold a store).
pub fn accounts_in(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| valid_account(n) && dir.join(n).join(db::DB_FILE).is_file())
        .collect();
    out.sort();
    out
}

fn config_json(env: &Env) -> Value {
    let dir = env.data_dir();
    let accounts: Vec<Value> = accounts_in(&dir)
        .into_iter()
        .map(|uid| {
            let bytes = dir_bytes(&dir.join(&uid));
            match Store::open(&dir.join(&uid), &uid).and_then(|st| st.stats()) {
                Ok((messages, media, files)) => {
                    json!({"uid": uid, "messages": messages, "media": media, "mediaFiles": files, "bytes": bytes})
                }
                Err(e) => json!({"uid": uid, "messages": 0, "media": 0, "mediaFiles": 0, "bytes": bytes, "error": e}),
            }
        })
        .collect();
    json!({"op": "storeConfig", "dir": dir, "defaultDir": env.default_dir, "accounts": accounts})
}

// ---------------------------------------------------------------------------
// storeSetDir

pub(crate) fn lexically_clean(p: &Path) -> bool {
    p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// Check `dir` can hold the store; creates it. Refuses roots, the home dir and its parents.
fn check_new_dir(env: &Env, dir: &Path) -> R<()> {
    if !lexically_clean(dir) {
        return Err("the folder must be an absolute path without . or ..".into());
    }
    if dir.parent().is_none() {
        return Err("a filesystem root cannot be the storage folder".into());
    }
    let refuse_home = |d: &Path| match &env.home {
        Some(h) if h.starts_with(d) || same_dir(h, d) => {
            Err("choose a subfolder, not the home folder (or a folder above it)".to_string())
        }
        _ => Ok(()),
    };
    refuse_home(dir)?;
    if dir.exists() && !dir.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    mkdir_private(dir)?;
    let real = fs::canonicalize(dir).map_err(|e| at(dir, e))?;
    if real.parent().is_none() {
        return Err("a filesystem root cannot be the storage folder".into());
    }
    if let Some(h) = env.home.as_ref().and_then(|h| fs::canonicalize(h).ok()) {
        if h.starts_with(&real) {
            return Err("choose a subfolder, not the home folder (or a folder above it)".into());
        }
    }
    let probe = tmp_name(&dir.join("write-test"));
    create_private(&probe).map_err(|e| format!("folder is not writable: {e}"))?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

enum Moved {
    Renamed(String),
    Copied(String, PathBuf),
}

/// Move every account folder of `old` into `new`: rename, or copy + delete across
/// filesystems. All or nothing until the config is saved by the caller.
fn move_accounts(old: &Path, new: &Path) -> R<Vec<Moved>> {
    let uids = accounts_in(old);
    if let Some(u) = uids.iter().find(|u| new.join(u).exists()) {
        return Err(format!("{} already has a folder for account {u}", new.display()));
    }
    let mut done: Vec<Moved> = Vec::new();
    let mut fail = None;
    for uid in &uids {
        let (from, to) = (old.join(uid), new.join(uid));
        if fs::rename(&from, &to).is_ok() {
            done.push(Moved::Renamed(uid.clone()));
            continue;
        }
        let tmp = tmp_name(&to);
        match copy_dir(&from, &tmp) {
            Ok(()) => done.push(Moved::Copied(uid.clone(), tmp)),
            Err(e) => {
                let _ = fs::remove_dir_all(&tmp);
                fail = Some(e);
                break;
            }
        }
    }
    if let Some(e) = fail {
        for m in done {
            match m {
                Moved::Renamed(uid) => {
                    let _ = fs::rename(new.join(&uid), old.join(&uid));
                }
                Moved::Copied(_, tmp) => {
                    let _ = fs::remove_dir_all(tmp);
                }
            }
        }
        return Err(e);
    }
    for m in &done {
        if let Moved::Copied(uid, tmp) = m {
            fs::rename(tmp, new.join(uid)).map_err(|e| at(tmp, e))?;
        }
    }
    Ok(done)
}

pub fn set_dir(env: &Env, v: &Value) -> R<Value> {
    let dir = PathBuf::from(v["dir"].as_str().ok_or("dir missing")?);
    let old = env.data_dir();
    if v["move"].as_bool() == Some(true) && !same_dir(&old, &dir) {
        // a destination inside an account folder would be moved into itself
        if let Ok(rest) = dir.strip_prefix(&old) {
            if rest.components().next().is_some_and(|c| valid_account(&c.as_os_str().to_string_lossy())) {
                return Err("the new folder is inside an account folder".into());
            }
        }
        check_new_dir(env, &dir)?;
        let moved = move_accounts(&old, &dir)?;
        env.save_dir(&dir)?;
        for m in moved {
            if let Moved::Copied(uid, _) = m {
                if let Err(e) = fs::remove_dir_all(old.join(&uid)) {
                    log::warn!("could not remove the old copy of {uid}: {e}");
                }
            }
        }
    } else {
        check_new_dir(env, &dir)?;
        env.save_dir(&dir)?;
    }
    Ok(config_json(env))
}

// ---------------------------------------------------------------------------
// Dispatch

fn account(v: &Value) -> R<&str> {
    v["account"].as_str().filter(|a| valid_account(a)).ok_or_else(|| "bad account id".to_string())
}

/// A number the extension may send as a string.
fn num(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn limit(v: &Value, default: i64, max: i64) -> usize {
    usize::try_from(num(&v["limit"]).unwrap_or(default).clamp(1, max)).unwrap_or(1)
}

pub fn is_store_op(op: &str) -> bool {
    matches!(
        op,
        "storeConfig"
            | "storeSetDir"
            | "storePut"
            | "storeCursor"
            | "storeFetchMedia"
            | "storeQuery"
            | "storeConversations"
            | "storeSearch"
            | "storeUsers"
            | "storeMediaData"
            | "storeBackup"
            | "storeRestore"
    )
}

/// Largest file `storeMediaData` returns: base64 of it must fit the 1 MB reply.
pub const MAX_MEDIA_DATA: u64 = 700 * 1024;
/// Largest JPEG XL it converts (the JPEG made from it is fitted to MAX_MEDIA_DATA).
const MAX_JXL_SOURCE: u64 = 30 * 1024 * 1024;

/// A downloaded media file for the history viewer (the page cannot read local files).
fn media_data(env: &Env, v: &Value) -> R<Value> {
    use base64::Engine as _;
    let id = v["mediaId"].as_str().ok_or("mediaId missing")?;
    let st = env.open_existing(account(v)?)?;
    let rel = st.media_file(id)?.ok_or("not downloaded")?;
    let path = st.account_dir().join(&rel);
    // the stored path came from us, but stay inside the account folder whatever it says
    let real = std::fs::canonicalize(&path).map_err(s)?;
    if !real.starts_with(std::fs::canonicalize(st.account_dir()).map_err(s)?) {
        return Err("media path outside the store".into());
    }
    let size = std::fs::metadata(&real).map_err(s)?.len();
    let ext = real.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let limit = if ext == "jxl" { MAX_JXL_SOURCE } else { MAX_MEDIA_DATA };
    if size > limit {
        return Ok(json!({"op": "storeMediaData", "mediaId": id, "tooLarge": true, "size": size}));
    }
    let bytes = std::fs::read(&real).map_err(s)?;
    if jxl::is_jxl(&bytes) {
        let budget = usize::try_from(MAX_MEDIA_DATA).unwrap_or(usize::MAX);
        let jpeg = jxl::to_jpeg(&bytes, budget)?;
        let d = base64::engine::general_purpose::STANDARD.encode(&jpeg);
        return Ok(
            json!({"op": "storeMediaData", "mediaId": id, "mime": "image/jpeg", "size": size, "converted": "jxl", "d": d}),
        );
    }
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    };
    let d = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!({"op": "storeMediaData", "mediaId": id, "mime": mime, "size": size, "d": d}))
}

/// Ops that may take minutes; they run on their own thread.
fn is_long_op(op: &str) -> bool {
    matches!(op, "storeSetDir" | "storeFetchMedia" | "storeBackup" | "storeRestore")
}

/// Ops that change which folders exist; nothing else may run meanwhile.
fn is_exclusive_op(op: &str) -> bool {
    matches!(op, "storeSetDir" | "storeRestore")
}

fn run_op(env: &Env, op: &str, v: &Value, cancel: &AtomicBool) -> R<Value> {
    match op {
        "storeConfig" => Ok(config_json(env)),
        "storeSetDir" => set_dir(env, v),
        "storePut" => {
            let kind = v["kind"].as_str().and_then(Kind::parse).ok_or("bad kind")?;
            let media_kind = match kind {
                Kind::Media => Some(
                    v["mediaKind"]
                        .as_str()
                        .filter(|k| matches!(*k, "image" | "file" | "link" | "video" | "voice"))
                        .ok_or("mediaKind must be image, file, link, video or voice")?,
                ),
                _ => None,
            };
            let records = v["records"].as_array().ok_or("records missing")?;
            let acc = account(v)?;
            let r = env.open(acc)?.put(kind, media_kind, records)?;
            Ok(json!({
                "op": "storePut", "account": acc, "kind": kind.name(), "inserted": r.inserted,
                "updated": r.updated, "unchanged": r.unchanged, "rejected": r.rejected,
            }))
        }
        "storeCursor" => {
            let acc = account(v)?;
            let (message, media, counts) = env.open(acc)?.cursor()?;
            Ok(json!({"op": "storeCursor", "account": acc, "message": message, "media": media, "counts": counts}))
        }
        "storeQuery" => {
            let conv = v["convId"].as_str().filter(|c| valid_conv(c)).ok_or("bad convId")?;
            let msgs = env.open_existing(account(v)?)?.query(conv, num(&v["before"]), limit(v, 50, 200))?;
            let (msgs, raw_dropped, truncated) = db::fit(msgs, REPLY_BUDGET - 200);
            Ok(
                json!({"op": "storeQuery", "convId": conv, "messages": msgs, "rawDropped": raw_dropped, "truncated": truncated}),
            )
        }
        "storeSearch" => {
            let q =
                v["q"].as_str().map(str::trim).filter(|q| (1..=100).contains(&q.chars().count())).ok_or("bad query")?;
            let conv = match &v["convId"] {
                Value::Null => None,
                c => Some(c.as_str().filter(|c| valid_conv(c)).ok_or("bad convId")?),
            };
            let msgs = env.open_existing(account(v)?)?.search(q, conv, limit(v, 50, 200))?;
            let (msgs, _, truncated) = db::fit(msgs, REPLY_BUDGET - 200);
            Ok(json!({"op": "storeSearch", "q": q, "messages": msgs, "truncated": truncated}))
        }
        "storeMediaData" => media_data(env, v),
        "storeUsers" => {
            let users = env.open_existing(account(v)?)?.users()?;
            let (users, _, truncated) = db::fit(users, REPLY_BUDGET - 200);
            Ok(json!({"op": "storeUsers", "users": users, "truncated": truncated}))
        }
        "storeConversations" => {
            let convs = env.open_existing(account(v)?)?.conversations()?;
            let (convs, _, truncated) = db::fit(convs, REPLY_BUDGET - 200);
            Ok(json!({"op": "storeConversations", "conversations": convs, "truncated": truncated}))
        }
        "storeFetchMedia" => {
            let acc = account(v)?;
            let st = env.open_existing(acc)?;
            let r = fetch::fetch_media(&st, limit(v, 10, 50), cancel)?;
            Ok(
                json!({"op": "storeFetchMedia", "account": acc, "downloaded": r.downloaded, "failed": r.failed, "remaining": r.remaining}),
            )
        }
        "storeBackup" => {
            let path = PathBuf::from(v["path"].as_str().ok_or("path missing")?);
            let acc = match &v["account"] {
                Value::Null => None,
                a => Some(a.as_str().filter(|a| valid_account(a)).ok_or("bad account id")?),
            };
            let bytes = backup::backup(env, &path, acc)?;
            Ok(json!({"op": "storeBackup", "path": path, "bytes": bytes}))
        }
        "storeRestore" => {
            let path = PathBuf::from(v["path"].as_str().ok_or("path missing")?);
            let accounts = backup::restore(env, &path, v["overwrite"].as_bool() == Some(true))?;
            Ok(json!({"op": "storeRestore", "accounts": accounts}))
        }
        other => Err(format!("unknown op {other}")),
    }
}

/// Run one store op to its reply (blocking). `cancel` stops long downloads early.
pub fn handle(env: &Env, v: &Value, cancel: &AtomicBool) -> Value {
    let op = v["op"].as_str().unwrap_or("");
    run_op(env, op, v, cancel).unwrap_or_else(|e| json!({"op": "error", "for": op, "error": e}))
}

// ---------------------------------------------------------------------------
// Running ops off the host's event loop

/// Store ops of one host process. Short ops run in order on one worker thread;
/// long ones each on a blocking thread. `storeSetDir` / `storeRestore` hold the
/// lock exclusively, so no op of this process sees folders half moved.
pub struct Jobs {
    queue: std::sync::mpsc::Sender<Value>,
    reply_tx: tokio::sync::mpsc::Sender<Value>,
    replies: tokio::sync::mpsc::Receiver<Value>,
    lock: Arc<RwLock<()>>,
    fetching: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

/// A panic in one op (a malformed picture, say) becomes that op's error reply instead of
/// taking the worker down and leaving every later op unanswered.
fn guarded(v: &Value, cancel: &AtomicBool) -> Value {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| with_env(v, cancel)))
        .unwrap_or_else(|_| json!({"op": "error", "for": v["op"].as_str().unwrap_or(""), "error": "internal error"}))
}

impl Jobs {
    /// Needs a tokio runtime (blocking pool).
    pub fn start() -> Self {
        let (queue, rx) = std::sync::mpsc::channel::<Value>();
        let (reply_tx, replies) = tokio::sync::mpsc::channel(64);
        let lock = Arc::new(RwLock::new(()));
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let (tx, lock, cancel) = (reply_tx.clone(), lock.clone(), cancel.clone());
            tokio::task::spawn_blocking(move || {
                while let Ok(v) = rx.recv() {
                    let r = {
                        let _g = lock.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                        guarded(&v, &cancel)
                    };
                    if tx.blocking_send(r).is_err() {
                        break;
                    }
                }
            });
        }
        Self { queue, reply_tx, replies, lock, fetching: Arc::new(AtomicBool::new(false)), cancel }
    }

    pub fn submit(&self, v: Value) {
        let op = v["op"].as_str().unwrap_or("").to_owned();
        if !is_long_op(&op) {
            let _ = self.queue.send(v);
            return;
        }
        let fetch = op == "storeFetchMedia";
        if fetch && self.fetching.swap(true, Ordering::AcqRel) {
            let _ = self.reply_tx.try_send(busy(&op, "media download already running"));
            return;
        }
        let (tx, lock, cancel, fetching) =
            (self.reply_tx.clone(), self.lock.clone(), self.cancel.clone(), self.fetching.clone());
        tokio::task::spawn_blocking(move || {
            let r = if is_exclusive_op(&op) {
                match write_lock(&lock) {
                    Some(_g) => guarded(&v, &cancel),
                    None => busy(&op, "another storage job is running"),
                }
            } else {
                let _g = lock.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                guarded(&v, &cancel)
            };
            if fetch {
                fetching.store(false, Ordering::Release);
            }
            let _ = tx.blocking_send(r);
        });
    }

    /// Next reply of a finished op.
    pub async fn next(&mut self) -> Value {
        // never None: self holds a sender
        self.replies.recv().await.unwrap_or(Value::Null)
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        // the port is gone: stop downloads between files, let the rest finish
        self.cancel.store(true, Ordering::Release);
    }
}

/// The exclusive lock, waiting a little for short ops; `None` while a long job holds it.
fn write_lock(lock: &RwLock<()>) -> Option<std::sync::RwLockWriteGuard<'_, ()>> {
    // polled, not blocking: a waiting writer would also stall the short-op worker
    for _ in 0..300 {
        if let Ok(g) = lock.try_write() {
            return Some(g);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

fn busy(op: &str, what: &str) -> Value {
    json!({"op": "error", "for": op, "error": format!("busy: {what}")})
}

fn with_env(v: &Value, cancel: &AtomicBool) -> Value {
    match Env::from_os() {
        Ok(env) => handle(&env, v, cancel),
        Err(e) => json!({"op": "error", "for": v["op"].as_str().unwrap_or(""), "error": e}),
    }
}
