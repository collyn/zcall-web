//! SQLite schema of one account and the record → row mapping.
//!
//! Every table keeps `raw`, the record as the extension sent it, so a field we do
//! not extract today is not lost. Extraction is tolerant: a missing field is NULL,
//! numbers may come as strings.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use super::{create_private, s, R};

pub const DB_FILE: &str = "store.sqlite";
/// 2: media rows copied from Zalo web's encrypted media stores (no usable URL) are dropped;
/// media now comes from the decrypted messages.
/// 3: failures counted before more CDNs were allowed (dlfl.vn) and before per-step timeouts are forgotten.
/// 4: our own messages without `userId` (sender "0") were filed under conversation "0".
pub const SCHEMA_VERSION: i64 = 4;
pub const MAX_BATCH: usize = 5000;
pub const MAX_RAW: usize = 256 * 1024;
const MAX_TEXT: usize = 4096;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS message(msg_id TEXT PRIMARY KEY, cli_msg_id TEXT, conv_id TEXT, from_uid TEXT,
  to_uid TEXT, msg_type INTEGER, send_ts INTEGER, text TEXT, raw TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS message_conv_ts ON message(conv_id, send_ts);
CREATE INDEX IF NOT EXISTS message_ts ON message(send_ts);
CREATE TABLE IF NOT EXISTS conversation(conv_id TEXT PRIMARY KEY, is_group INTEGER, raw TEXT NOT NULL,
  updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS user(uid TEXT PRIMARY KEY, display_name TEXT, zalo_name TEXT, avatar TEXT,
  raw TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS grp(group_id TEXT PRIMARY KEY, name TEXT, avatar TEXT, raw TEXT NOT NULL,
  updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reaction(msg_id TEXT PRIMARY KEY, raw TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS quote(msg_id TEXT PRIMARY KEY, raw TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS media(media_id TEXT PRIMARY KEY, kind TEXT, conv_id TEXT, msg_id TEXT, from_uid TEXT,
  send_ts INTEGER, src TEXT, file TEXT, size INTEGER, fail_count INTEGER NOT NULL DEFAULT 0, raw TEXT NOT NULL,
  updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS media_ts ON media(send_ts);
";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Message,
    Conversation,
    User,
    Group,
    Reaction,
    Media,
    Quote,
}

impl Kind {
    pub const ALL: [Self; 7] =
        [Self::Message, Self::Conversation, Self::User, Self::Group, Self::Reaction, Self::Media, Self::Quote];

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Conversation => "conversation",
            Self::User => "user",
            Self::Group => "group",
            Self::Reaction => "reaction",
            Self::Media => "media",
            Self::Quote => "quote",
        }
    }

    fn table(self) -> &'static str {
        match self {
            Self::Group => "grp",
            k => k.name(),
        }
    }

    /// Extracted columns, primary key first (`raw`, `updated_at` follow).
    fn columns(self) -> &'static [&'static str] {
        match self {
            Self::Message => &["msg_id", "cli_msg_id", "conv_id", "from_uid", "to_uid", "msg_type", "send_ts", "text"],
            Self::Conversation => &["conv_id", "is_group"],
            Self::User => &["uid", "display_name", "zalo_name", "avatar"],
            Self::Group => &["group_id", "name", "avatar"],
            Self::Reaction | Self::Quote => &["msg_id"],
            Self::Media => &["media_id", "kind", "conv_id", "msg_id", "from_uid", "send_ts", "src"],
        }
    }

    fn upsert_sql(self) -> String {
        let cols = self.columns();
        let all: Vec<&str> = cols.iter().copied().chain(["raw", "updated_at"]).collect();
        let marks: Vec<String> = (1..=all.len()).map(|i| format!("?{i}")).collect();
        let mut set: Vec<String> = all[1..].iter().map(|c| format!("{c}=excluded.{c}")).collect();
        if self == Self::Media {
            // a new URL deserves new download attempts; file / size stay
            set.push("fail_count=CASE WHEN media.src IS excluded.src THEN media.fail_count ELSE 0 END".into());
        }
        format!(
            "INSERT INTO {t}({c}) VALUES({m}) ON CONFLICT({pk}) DO UPDATE SET {s}",
            t = self.table(),
            c = all.join(","),
            m = marks.join(","),
            pk = cols[0],
            s = set.join(","),
        )
    }
}

// ---------------------------------------------------------------------------
// Tolerant field access

fn text(v: &Value, k: &str) -> Option<String> {
    match &v[k] {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn int(v: &Value, k: &str) -> Option<i64> {
    match &v[k] {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => matches!(s.as_str(), "1" | "true"),
        _ => false,
    }
}

fn opt_text(o: Option<String>) -> Sql {
    o.map_or(Sql::Null, Sql::Text)
}

fn opt_int(o: Option<i64>) -> Sql {
    o.map_or(Sql::Null, Sql::Integer)
}

fn cut(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut i = max;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        s.truncate(i);
    }
    s
}

/// Conversation of a message record (see the contract in ARCHITECTURE.md).
pub fn message_conv(r: &Value, account: &str) -> Option<String> {
    if let Some(u) = text(r, "userId") {
        return Some(u);
    }
    let to = text(r, "toUid");
    if to.as_deref().is_some_and(|t| t.starts_with('g')) || truthy(&r["isGroup"]) {
        return to;
    }
    // Zalo records our own messages with sender "0"
    match text(r, "fromUid") {
        Some(f) if f == account || f == "0" => to,
        Some(f) => Some(f),
        None => to,
    }
}

fn message_text(r: &Value) -> Option<String> {
    let t = match &r["message"] {
        Value::String(s) => s.clone(),
        Value::Null => return None,
        m @ Value::Object(_) => match (m["title"].as_str(), m["description"].as_str()) {
            (Some(t), _) if !t.is_empty() => t.to_owned(),
            (_, Some(d)) if !d.is_empty() => d.to_owned(),
            _ => m.to_string(),
        },
        other => other.to_string(),
    };
    Some(cut(t, MAX_TEXT))
}

fn extract(kind: Kind, account: &str, media_kind: Option<&str>, r: &Value) -> Option<Vec<Sql>> {
    let pk = |k: &str| text(r, k).map(Sql::Text);
    Some(match kind {
        Kind::Message => vec![
            pk("msgId")?,
            opt_text(text(r, "cliMsgId")),
            opt_text(message_conv(r, account)),
            opt_text(text(r, "fromUid")),
            opt_text(text(r, "toUid")),
            opt_int(int(r, "msgType")),
            opt_int(int(r, "sendDttm")),
            opt_text(message_text(r)),
        ],
        Kind::Conversation => vec![pk("userId")?, Sql::Integer(i64::from(truthy(&r["isGroup"])))],
        Kind::User => vec![
            pk("userId")?,
            opt_text(text(r, "displayName")),
            opt_text(text(r, "zaloName")),
            opt_text(text(r, "avatar")),
        ],
        Kind::Group => vec![pk("userId")?, opt_text(text(r, "displayName")), opt_text(text(r, "avatar"))],
        Kind::Reaction => vec![pk("rMsgId")?],
        Kind::Quote => vec![pk("msgId")?],
        Kind::Media => vec![
            pk("mediaId")?,
            opt_text(media_kind.map(str::to_owned)),
            opt_text(text(r, "convId")),
            opt_text(text(r, "cliMsgId")),
            opt_text(text(r, "fromUid")),
            opt_int(int(r, "sendDttm")),
            opt_text(text(r, "src")),
        ],
    })
}

/// A key that looks like key material or a session token anywhere in the record.
pub fn has_key_material(v: &Value) -> bool {
    fn walk(v: &Value, depth: u32) -> bool {
        if depth > 64 {
            return true; // deeper than any Zalo record; refuse rather than guess
        }
        match v {
            Value::Object(m) => m.iter().any(|(k, v)| bad_key(k) || walk(v, depth + 1)),
            Value::Array(a) => a.iter().any(|v| walk(v, depth + 1)),
            _ => false,
        }
    }
    walk(v, 0)
}

/// Whole key names (case and `_`/`-` ignored) that hold secrets in Zalo's stores. Exact
/// names, not substrings: ordinary records carry flags such as `e2ee: 0` (groups).
fn bad_key(k: &str) -> bool {
    let k: String = k.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
    ["keypair", "privkey", "privatekey", "refreshtoken", "identitykey", "signedprekey", "prekey", "sessionrecord"]
        .contains(&k.as_str())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct PutResult {
    pub inserted: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub rejected: u64,
}

/// Fit a list into `budget` bytes of JSON: drop `raw` from the end first, then items.
pub fn fit(mut items: Vec<Value>, budget: usize) -> (Vec<Value>, usize, bool) {
    let size = |v: &Value| serde_json::to_vec(v).map_or(0, |b| b.len()) + 1;
    let mut total: usize = items.iter().map(size).sum();
    let mut raw_dropped = 0;
    for it in items.iter_mut().rev() {
        if total <= budget {
            break;
        }
        let before = size(it);
        if it.as_object_mut().and_then(|o| o.remove("raw")).is_some() {
            raw_dropped += 1;
            total = total - before + size(it);
        }
    }
    let mut truncated = false;
    while total > budget {
        let Some(last) = items.pop() else { break };
        total -= size(&last);
        truncated = true;
    }
    (items, raw_dropped, truncated)
}

/// One account's database.
pub struct Store {
    pub conn: Connection,
    pub dir: PathBuf,
    pub account: String,
}

impl Store {
    /// Open (creating if needed) `<dir>/store.sqlite` of `account`.
    pub fn open(dir: &Path, account: &str) -> R<Self> {
        let file = dir.join(DB_FILE);
        if !file.exists() {
            create_private(&file)?; // SQLite gives -wal / -shm the same mode
        }
        let conn = Connection::open(&file).map_err(s)?;
        conn.busy_timeout(Duration::from_secs(10)).map_err(s)?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(s)?;
        conn.pragma_update(None, "synchronous", "NORMAL").map_err(s)?;
        conn.execute_batch(SCHEMA).map_err(s)?;
        let get = |k: &str| -> R<Option<String>> {
            conn.query_row("SELECT value FROM meta WHERE key=?1", [k], |r| r.get(0)).optional().map_err(s)
        };
        match get("schema_version")?.and_then(|v| v.parse::<i64>().ok()) {
            Some(v) if v > SCHEMA_VERSION => return Err(format!("store schema {v} is newer than this zcall-web")),
            Some(v) if v < SCHEMA_VERSION => {
                if v < 2 {
                    conn.execute(
                        "DELETE FROM media WHERE file IS NULL AND (src IS NULL OR src NOT LIKE 'https://%')",
                        [],
                    )
                    .map_err(s)?;
                }
                if v < 3 {
                    conn.execute("UPDATE media SET fail_count=0 WHERE file IS NULL AND src LIKE 'https://%'", [])
                        .map_err(s)?;
                }
                if v < 4 {
                    conn.execute("UPDATE message SET conv_id = to_uid WHERE conv_id = '0' AND to_uid IS NOT NULL", [])
                        .map_err(s)?;
                }
                conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', ?1)", [SCHEMA_VERSION])
                    .map_err(s)?;
            }
            Some(_) => {}
            None => {
                conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', ?1)", [SCHEMA_VERSION])
                    .map_err(s)?;
            }
        }
        match get("account")? {
            Some(a) if a != account => return Err(format!("{} belongs to account {a}", file.display())),
            Some(_) => {}
            None => {
                conn.execute("INSERT INTO meta(key, value) VALUES('account', ?1)", [account]).map_err(s)?;
            }
        }
        Ok(Self { conn, dir: dir.to_owned(), account: account.to_owned() })
    }

    /// Upsert a batch in one transaction.
    pub fn put(&mut self, kind: Kind, media_kind: Option<&str>, records: &[Value]) -> R<PutResult> {
        let mut res = PutResult::default();
        let now = now_ms();
        let tx = self.conn.transaction().map_err(s)?;
        {
            let mut sel =
                tx.prepare(&format!("SELECT raw FROM {} WHERE {}=?1", kind.table(), kind.columns()[0])).map_err(s)?;
            let mut up = tx.prepare(&kind.upsert_sql()).map_err(s)?;
            for (i, r) in records.iter().enumerate() {
                if i >= MAX_BATCH || !r.is_object() || has_key_material(r) {
                    res.rejected += 1;
                    continue;
                }
                let raw = r.to_string();
                let Some(mut cols) = extract(kind, &self.account, media_kind, r).filter(|_| raw.len() <= MAX_RAW)
                else {
                    res.rejected += 1;
                    continue;
                };
                let old: Option<String> = sel.query_row([&cols[0]], |row| row.get(0)).optional().map_err(s)?;
                match old {
                    Some(o) if o == raw => {
                        res.unchanged += 1;
                        continue;
                    }
                    Some(_) => res.updated += 1,
                    None => res.inserted += 1,
                }
                cols.push(Sql::Text(raw));
                cols.push(Sql::Integer(now));
                up.execute(params_from_iter(cols.iter())).map_err(s)?;
            }
        }
        tx.commit().map_err(s)?;
        Ok(res)
    }

    fn count(&self, sql: &str) -> R<i64> {
        self.conn.query_row(sql, [], |r| r.get(0)).map_err(s)
    }

    /// (max message send_ts, max media send_ts, rows per kind)
    pub fn cursor(&self) -> R<(i64, i64, Value)> {
        let message = self.count("SELECT COALESCE(MAX(send_ts), 0) FROM message")?;
        let media = self.count("SELECT COALESCE(MAX(send_ts), 0) FROM media")?;
        let mut counts = Map::new();
        for k in Kind::ALL {
            counts.insert(k.name().into(), json!(self.count(&format!("SELECT COUNT(*) FROM {}", k.table()))?));
        }
        Ok((message, media, Value::Object(counts)))
    }

    /// (messages, media rows, media rows with a file)
    pub fn stats(&self) -> R<(i64, i64, i64)> {
        Ok((
            self.count("SELECT COUNT(*) FROM message")?,
            self.count("SELECT COUNT(*) FROM media")?,
            self.count("SELECT COUNT(*) FROM media WHERE file IS NOT NULL")?,
        ))
    }

    /// Messages of a conversation, newest first, older than `before` when given.
    pub fn query(&self, conv: &str, before: Option<i64>, limit: usize) -> R<Vec<Value>> {
        let mut st = self
            .conn
            .prepare(
                "SELECT m.msg_id, m.from_uid, m.to_uid, m.msg_type, m.send_ts, m.text, m.raw,
                        md.media_id, md.kind, md.file IS NOT NULL, md.size
                 FROM message m LEFT JOIN media md ON md.media_id =
                     (SELECT media_id FROM media WHERE msg_id = m.msg_id LIMIT 1)
                 WHERE m.conv_id=?1 AND (?2 IS NULL OR m.send_ts < ?2)
                 ORDER BY m.send_ts DESC, m.msg_id DESC LIMIT ?3",
            )
            .map_err(s)?;
        let rows = st
            .query_map(params![conv, before, i64::try_from(limit).unwrap_or(200)], |r| {
                let raw: String = r.get(6)?;
                Ok(json!({
                    "msgId": r.get::<_, String>(0)?, "fromUid": r.get::<_, Option<String>>(1)?,
                    "toUid": r.get::<_, Option<String>>(2)?, "msgType": r.get::<_, Option<i64>>(3)?,
                    "sendTs": r.get::<_, Option<i64>>(4)?, "text": r.get::<_, Option<String>>(5)?,
                    "raw": serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw)),
                    "media": match r.get::<_, Option<String>>(7)? {
                        Some(id) => json!({"mediaId": id, "kind": r.get::<_, Option<String>>(8)?,
                                           "local": r.get::<_, bool>(9)?, "size": r.get::<_, Option<i64>>(10)?}),
                        None => Value::Null,
                    },
                }))
            })
            .map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    /// Messages whose text contains `q` (case-insensitive for ASCII), newest first.
    pub fn search(&self, q: &str, conv: Option<&str>, limit: usize) -> R<Vec<Value>> {
        let pattern = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let mut st = self
            .conn
            .prepare(
                "SELECT msg_id, conv_id, from_uid, msg_type, send_ts, text FROM message
                 WHERE text LIKE ?1 ESCAPE '\\' AND (?2 IS NULL OR conv_id = ?2)
                 ORDER BY send_ts DESC LIMIT ?3",
            )
            .map_err(s)?;
        let rows = st
            .query_map(params![pattern, conv, i64::try_from(limit).unwrap_or(100)], |r| {
                Ok(json!({
                    "msgId": r.get::<_, String>(0)?, "convId": r.get::<_, Option<String>>(1)?,
                    "fromUid": r.get::<_, Option<String>>(2)?, "msgType": r.get::<_, Option<i64>>(3)?,
                    "sendTs": r.get::<_, Option<i64>>(4)?, "text": r.get::<_, Option<String>>(5)?,
                }))
            })
            .map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    /// Names and avatars of every stored user (group members included), for the viewer.
    pub fn users(&self) -> R<Vec<Value>> {
        let mut st = self
            .conn
            .prepare(
                "SELECT uid, COALESCE(NULLIF(display_name, ''), NULLIF(zalo_name, '')), avatar FROM user
                 WHERE COALESCE(NULLIF(display_name, ''), NULLIF(zalo_name, '')) IS NOT NULL",
            )
            .map_err(s)?;
        let rows = st
            .query_map([], |r| {
                Ok(json!({"uid": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "avatar": r.get::<_, Option<String>>(2)?}))
            })
            .map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }

    /// The downloaded file of a media row: its path relative to the account folder.
    pub fn media_file(&self, media_id: &str) -> R<Option<String>> {
        self.conn
            .query_row("SELECT file FROM media WHERE media_id=?1", [media_id], |r| r.get::<_, Option<String>>(0))
            .optional()
            .map(Option::flatten)
            .map_err(s)
    }

    pub fn account_dir(&self) -> &Path {
        &self.dir
    }

    /// Every conversation known from `conversation` or `message`, latest first.
    pub fn conversations(&self) -> R<Vec<Value>> {
        let mut st = self
            .conn
            .prepare(
                "WITH m AS (SELECT conv_id, MAX(send_ts) AS last_ts, COUNT(*) AS cnt FROM message
                            WHERE conv_id IS NOT NULL GROUP BY conv_id),
                      ids AS (SELECT conv_id FROM conversation UNION SELECT conv_id FROM m)
                 SELECT ids.conv_id, COALESCE(c.is_group, ids.conv_id LIKE 'g%'),
                        COALESCE(NULLIF(u.display_name, ''), NULLIF(u.zalo_name, ''), g.name),
                        COALESCE(u.avatar, g.avatar), m.last_ts, COALESCE(m.cnt, 0),
                        (SELECT json_extract(raw, '$.dName') FROM message
                         WHERE conv_id = ids.conv_id AND from_uid = ids.conv_id
                           AND COALESCE(json_extract(raw, '$.dName'), '') <> ''
                         ORDER BY send_ts DESC LIMIT 1)
                 FROM ids
                 LEFT JOIN conversation c ON c.conv_id = ids.conv_id
                 LEFT JOIN m ON m.conv_id = ids.conv_id
                 LEFT JOIN user u ON u.uid = ids.conv_id
                 LEFT JOIN grp g ON g.group_id = ids.conv_id
                 ORDER BY m.last_ts IS NULL, m.last_ts DESC",
            )
            .map_err(s)?;
        let rows = st
            .query_map([], |r| {
                Ok(json!({
                    "convId": r.get::<_, String>(0)?, "isGroup": r.get::<_, i64>(1)? != 0,
                    "name": r.get::<_, Option<String>>(2)?, "avatar": r.get::<_, Option<String>>(3)?,
                    "lastTs": r.get::<_, Option<i64>>(4)?, "count": r.get::<_, i64>(5)?,
                    // the sender's name as their latest message shows it (business accounts
                    // and others whose profile Zalo keeps encrypted)
                    "dName": r.get::<_, Option<String>>(6)?,
                }))
            })
            .map_err(s)?;
        rows.collect::<Result<_, _>>().map_err(s)
    }
}
