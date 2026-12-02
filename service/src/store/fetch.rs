//! Download media files named by stored rows, from Zalo's CDN hosts only.
//!
//! The URLs come from the browser, so they are untrusted: https only, host under
//! one of Zalo's domains, no IP literals, no other ports, redirects re-checked,
//! and names resolving to private / loopback addresses are refused (no reaching
//! into the LAN through a DNS name).

use std::io::{Read, Write as _};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rusqlite::params;
use url::{Host, Url};

use super::{create_private, mkdir_private, s, safe_component, sanitize_media_id, valid_conv, Store, R};

/// Zalo's CDNs (`dlmd.me` serves videos, `dlfl.vn` files).
pub const ALLOWED_SUFFIXES: [&str; 6] = [".zadn.vn", ".zdn.vn", ".zalo.me", ".zaloapp.com", ".dlmd.me", ".dlfl.vn"];
pub const MAX_FILE: u64 = 100 * 1024 * 1024;
pub const MAX_FAILS: i64 = 3;
// Per step, not for the whole file: a large video may take minutes while data keeps coming.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
// Upper bound for one file (100 MB at ~60 KB/s), so nothing hangs forever.
const MAX_DOWNLOAD: Duration = Duration::from_secs(30 * 60);
const MAX_REDIRECTS: usize = 3;

fn url_host(s: &str) -> String {
    Url::parse(s).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default()
}

/// The URL if it may be downloaded.
pub fn allowed_url(s: &str) -> Option<Url> {
    if s.len() > 8192 {
        return None;
    }
    let u = Url::parse(s).ok()?;
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() || u.port().is_some() {
        return None; // the url crate leaves port None for the default 443
    }
    let Some(Host::Domain(d)) = u.host() else { return None };
    let d = d.to_ascii_lowercase();
    ALLOWED_SUFFIXES.iter().any(|suf| d.len() > suf.len() && d.ends_with(suf)).then_some(u)
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_broadcast()
                || v.is_documentation()
                || v.is_unspecified()
                || v.is_multicast()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (o[1] & 0xc0) == 64))
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            let seg = v.segments();
            !(v.is_loopback()
                || v.is_unspecified()
                || v.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xffc0) == 0xfe80)
        }
    }
}

fn resolve_public(addr: &str) -> std::io::Result<Vec<SocketAddr>> {
    let v: Vec<SocketAddr> = addr.to_socket_addrs()?.filter(|a| public_ip(a.ip())).collect();
    if v.is_empty() {
        return Err(std::io::Error::other("host has no public address"));
    }
    Ok(v)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .https_only(true)
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(IDLE_TIMEOUT)
        .timeout_write(IDLE_TIMEOUT)
        .user_agent(concat!("zcall-web/", env!("CARGO_PKG_VERSION")))
        .resolver(resolve_public)
        .build()
}

/// File types kept under their own extension. Anything else (`.exe`, `.js`, `.lnk`, …, which a
/// stranger could send) is saved as `.bin` so it is never one double-click from running.
const SAFE_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "jxl", "bmp", "mp4", "mov", "webm", "mkv", "mp3", "m4a",
    "aac", "ogg", "opus", "wav", "pdf", "txt", "csv", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "zip",
    "rar", "7z",
];

fn safe_ext(ext: &str) -> String {
    let ext = ext.to_ascii_lowercase();
    if SAFE_EXTS.contains(&ext.as_str()) {
        ext
    } else {
        "bin".into()
    }
}

fn ext_from_url(u: &Url) -> Option<String> {
    let last = u.path_segments()?.next_back()?;
    let (_, ext) = last.rsplit_once('.')?;
    ((1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| safe_ext(ext))
}

fn ext_from_type(ct: &str) -> Option<&'static str> {
    Some(match ct.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "video/mp4" => "mp4",
        "audio/mpeg" => "mp3",
        "audio/aac" => "aac",
        "audio/mp4" => "m4a",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "text/plain" => "txt",
        _ => return None,
    })
}

/// Download `url` into `dir/<stem>.<ext>`; returns the file name and size.
pub fn download(agent: &ureq::Agent, mut url: Url, dir: &Path, stem: &str, cancel: &AtomicBool) -> R<(String, u64)> {
    let deadline = Instant::now() + MAX_DOWNLOAD;
    for hop in 0..=MAX_REDIRECTS {
        let resp = match agent.get(url.as_str()).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => return Err(format!("HTTP {code}")),
            Err(e) => return Err(e.to_string()),
        };
        let status = resp.status();
        if (300..400).contains(&status) {
            if hop == MAX_REDIRECTS {
                return Err("too many redirects".into());
            }
            let loc = resp.header("location").ok_or("redirect without Location")?;
            let next = url.join(loc).map_err(s)?;
            url = allowed_url(next.as_str()).ok_or("redirect to a host that is not allowed")?;
            continue;
        }
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        if resp.header("content-length").and_then(|l| l.trim().parse::<u64>().ok()).is_some_and(|l| l > MAX_FILE) {
            return Err("file over 100 MB".into());
        }
        let ext = ext_from_url(&url).or_else(|| ext_from_type(resp.content_type()).map(str::to_owned));
        let name = format!("{stem}.{}", ext.as_deref().unwrap_or("bin"));
        let path = dir.join(&name);
        let tmp = super::tmp_name(&path);
        let r = (|| {
            let mut f = create_private(&tmp)?;
            let mut body = resp.into_reader().take(MAX_FILE + 1);
            let mut buf = vec![0u8; 64 * 1024];
            let mut n: u64 = 0;
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err("cancelled".to_string());
                }
                if Instant::now() > deadline {
                    return Err("timed out".into());
                }
                let k = body.read(&mut buf).map_err(s)?;
                if k == 0 {
                    break;
                }
                n += k as u64;
                if n > MAX_FILE {
                    return Err("file over 100 MB".into());
                }
                f.write_all(&buf[..k]).map_err(s)?;
            }
            f.sync_all().map_err(s)?;
            drop(f);
            std::fs::rename(&tmp, &path).map_err(s)?;
            Ok((name, n))
        })();
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return r;
    }
    Err("too many redirects".into())
}

#[derive(Debug, Default)]
pub struct FetchResult {
    pub downloaded: u64,
    pub failed: u64,
    pub remaining: i64,
}

const PENDING: &str = "file IS NULL AND src IS NOT NULL AND fail_count < 3"; // 3 = MAX_FAILS

/// Download up to `limit` pending media files of an account. Rows that can never
/// be fetched (bad URL / id) are marked failed for good without a request.
pub fn fetch_media(st: &Store, limit: usize, cancel: &AtomicBool) -> R<FetchResult> {
    let rows: Vec<(String, Option<String>, String)> = {
        let mut q = st
            .conn
            .prepare(&format!(
                "SELECT media_id, conv_id, src FROM media WHERE {PENDING} ORDER BY send_ts DESC LIMIT 2000"
            ))
            .map_err(s)?;
        let it = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(s)?;
        it.collect::<Result<_, _>>().map_err(s)?
    };
    let mark = |id: &str, fails: &str| {
        st.conn.execute(&format!("UPDATE media SET fail_count={fails} WHERE media_id=?1"), [id]).map_err(s)
    };
    let mut res = FetchResult::default();
    let mut tried = 0;
    let agent = agent();
    for (id, conv, src) in rows {
        if tried >= limit || cancel.load(Ordering::Acquire) {
            break;
        }
        let target = (allowed_url(&src), conv.filter(|c| valid_conv(c)), sanitize_media_id(&id));
        let (Some(url), Some(conv), Some(stem)) = target else {
            mark(&id, &MAX_FAILS.to_string())?;
            res.failed += 1;
            continue;
        };
        tried += 1;
        let dir = st.dir.join("media").join(&conv);
        let got = mkdir_private(&dir).and_then(|()| download(&agent, url, &dir, &stem, cancel));
        match got {
            Ok((name, size)) if safe_component(&name) => {
                st.conn
                    .execute(
                        "UPDATE media SET file=?1, size=?2, fail_count=0 WHERE media_id=?3",
                        params![format!("media/{conv}/{name}"), i64::try_from(size).unwrap_or(i64::MAX), id],
                    )
                    .map_err(s)?;
                res.downloaded += 1;
            }
            Ok(_) => {
                mark(&id, &MAX_FAILS.to_string())?;
                res.failed += 1;
            }
            Err(e) if e == "cancelled" => break,
            Err(e) => {
                // the host only: Zalo's URLs carry access keys
                log::warn!("media {id} from {}: {e}", url_host(&src));
                mark(&id, "fail_count+1")?;
                res.failed += 1;
            }
        }
    }
    res.remaining =
        st.conn.query_row(&format!("SELECT COUNT(*) FROM media WHERE {PENDING}"), [], |r| r.get(0)).map_err(s)?;
    Ok(res)
}

#[cfg(test)]
mod ext_tests {
    use super::*;

    #[test]
    fn runnable_types_are_saved_as_bin() {
        let ext = |u: &str| ext_from_url(&Url::parse(u).unwrap());
        assert_eq!(ext("https://f.dlfl.vn/a/report.PDF").as_deref(), Some("pdf"));
        assert_eq!(ext("https://f.dlfl.vn/a/photo.jpg").as_deref(), Some("jpg"));
        for bad in ["setup.exe", "run.bat", "x.js", "link.lnk", "a.scr", "a.ps1", "a.desktop", "a.sh"] {
            assert_eq!(ext(&format!("https://f.dlfl.vn/a/{bad}")).as_deref(), Some("bin"), "{bad}");
        }
    }
}
