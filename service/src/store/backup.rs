//! Zip backup / restore of account folders.
//!
//! Archive layout = data dir layout: `<uid>/store.sqlite`, `<uid>/media/<conv>/<file>`.
//! A restore only accepts that shape (zip-slip, links and odd files refused) and
//! extracts into a temp dir inside the data dir before renaming into place.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write as _};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::db::DB_FILE;
use super::{
    accounts_in, at, create_private, lexically_clean, mkdir_private, s, safe_component, tmp_name, valid_account,
};
use super::{Env, Store, R};

pub const MAX_TOTAL: u64 = 20 * 1024 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 1_000_000;

fn zip_path(p: &Path) -> R<()> {
    if !lexically_clean(p) {
        return Err("path must be absolute, without . or ..".into());
    }
    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
        return Err("path must end in .zip".into());
    }
    Ok(())
}

/// Already-compressed media is stored as is.
fn method_for(name: &str) -> CompressionMethod {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "mp4" | "mov" | "mp3" | "aac" | "m4a" | "zip" | "rar"
        | "7z" | "gz" => CompressionMethod::Stored,
        _ => CompressionMethod::Deflated,
    }
}

fn add_file<W: std::io::Write + std::io::Seek>(z: &mut ZipWriter<W>, name: &str, src: &Path) -> R<()> {
    let len = fs::metadata(src).map_err(|e| at(src, e))?.len();
    let opts = SimpleFileOptions::default()
        .compression_method(method_for(name))
        .unix_permissions(0o600)
        .large_file(len >= u64::from(u32::MAX));
    z.start_file(name, opts).map_err(s)?;
    let mut f = fs::File::open(src).map_err(|e| at(src, e))?;
    std::io::copy(&mut f, z).map_err(|e| at(src, e))?;
    Ok(())
}

fn add_media<W: std::io::Write + std::io::Seek>(z: &mut ZipWriter<W>, dir: &Path, prefix: &str) -> R<()> {
    let Ok(rd) = fs::read_dir(dir) else { return Ok(()) };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for e in entries {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
        // temp files of a running download start with '.'
        if !safe_component(&name) || name.starts_with('.') {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() => add_media(z, &e.path(), &format!("{prefix}{name}/"))?,
            Ok(t) if t.is_file() => add_file(z, &format!("{prefix}{name}"), &e.path())?,
            _ => {}
        }
    }
    Ok(())
}

/// Zip one account (or all) into `path`; returns the archive size.
pub fn backup(env: &Env, path: &Path, account: Option<&str>) -> R<u64> {
    zip_path(path)?;
    let parent = path.parent().filter(|p| p.is_dir()).ok_or("the folder of the backup file does not exist")?;
    if path.is_dir() {
        return Err("path is a folder".into());
    }
    let data = env.data_dir();
    let uids = match account {
        Some(a) if data.join(a).join(DB_FILE).is_file() => vec![a.to_owned()],
        Some(a) => return Err(format!("no store for account {a}")),
        None => accounts_in(&data),
    };
    if uids.is_empty() {
        return Err("nothing to back up".into());
    }
    let real_parent = fs::canonicalize(parent).map_err(|e| at(parent, e))?;
    for uid in &uids {
        let acc = data.join(uid);
        if parent.starts_with(&acc) || fs::canonicalize(&acc).is_ok_and(|a| real_parent.starts_with(a)) {
            return Err("the backup cannot go inside an account folder".into());
        }
    }

    let tmp = tmp_name(path);
    let snapshot = tmp_name(&path.with_file_name("snapshot.sqlite"));
    let r = (|| {
        let mut z = ZipWriter::new(BufWriter::new(create_private(&tmp)?));
        for uid in &uids {
            let acc = data.join(uid);
            {
                let st = Store::open(&acc, uid)?;
                st.conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(())).map_err(s)?;
                // VACUUM INTO gives a consistent copy even while another process writes
                create_private(&snapshot)?;
                st.conn.execute("VACUUM INTO ?1", [snapshot.to_string_lossy()]).map_err(s)?;
            }
            add_file(&mut z, &format!("{uid}/{DB_FILE}"), &snapshot)?;
            fs::remove_file(&snapshot).map_err(|e| at(&snapshot, e))?;
            add_media(&mut z, &acc.join("media"), &format!("{uid}/media/"))?;
        }
        let w = z.finish().map_err(s)?;
        let f = w.into_inner().map_err(|e| at(&tmp, e.error()))?;
        f.sync_all().map_err(|e| at(&tmp, e))?;
        drop(f);
        fs::rename(&tmp, path).map_err(|e| at(path, e))
    })();
    let _ = fs::remove_file(&snapshot);
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::metadata(path).map(|m| m.len()).map_err(|e| at(path, e))
}

/// Check one archive entry name; returns its account and the path parts under the data dir.
pub fn check_entry(name: &str) -> R<(String, Vec<String>, bool)> {
    let bad = || format!("archive entry not allowed: {name:?}");
    if name.is_empty() || name.contains('\\') || name.contains('\0') || name.starts_with('/') || name.contains(':') {
        return Err(bad());
    }
    let (body, is_dir) = match name.strip_suffix('/') {
        Some(b) => (b, true),
        None => (name, false),
    };
    let parts: Vec<&str> = body.split('/').collect();
    if !valid_account(parts[0]) {
        return Err(bad());
    }
    let ok = match &parts[1..] {
        [] => is_dir,
        [f] if !is_dir => matches!(*f, "store.sqlite" | "store.sqlite-wal" | "store.sqlite-shm"),
        ["media"] => is_dir,
        ["media", rest @ ..] => rest.iter().all(|c| safe_component(c)),
        _ => false,
    };
    if !ok {
        return Err(bad());
    }
    Ok((parts[0].to_owned(), parts.iter().map(|p| (*p).to_owned()).collect(), is_dir))
}

/// Restore accounts from a backup; returns their uids.
pub fn restore(env: &Env, path: &Path, overwrite: bool) -> R<Vec<String>> {
    zip_path(path)?;
    if !path.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let f = fs::File::open(path).map_err(|e| at(path, e))?;
    let mut zip = ZipArchive::new(BufReader::new(f)).map_err(s)?;
    if zip.len() > MAX_ENTRIES {
        return Err("too many entries in the archive".into());
    }

    let mut uids = BTreeSet::new();
    let mut with_db = BTreeSet::new();
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let e = zip.by_index_raw(i).map_err(s)?;
        let name = e.name().map_err(s)?.into_owned();
        if e.encrypted() || e.is_symlink() {
            return Err(format!("archive entry not allowed: {name:?}"));
        }
        let (uid, parts, _) = check_entry(&name)?;
        total = total.saturating_add(e.size());
        if total > MAX_TOTAL {
            return Err("archive is larger than 20 GB".into());
        }
        if parts.len() == 2 && parts[1] == DB_FILE {
            with_db.insert(uid.clone());
        }
        uids.insert(uid);
    }
    if uids.is_empty() {
        return Err("no account in the archive".into());
    }
    if let Some(u) = uids.iter().find(|u| !with_db.contains(*u)) {
        return Err(format!("account {u} has no {DB_FILE} in the archive"));
    }

    let data = env.data_dir();
    mkdir_private(&data)?;
    let existing: Vec<&String> = uids.iter().filter(|u| data.join(u).exists()).collect();
    if !existing.is_empty() && !overwrite {
        let list: Vec<&str> = existing.iter().map(|u| u.as_str()).collect();
        return Err(format!("account already stored: {} (restore with overwrite to replace)", list.join(", ")));
    }

    let staging = tmp_name(&data.join("restore"));
    mkdir_private(&staging)?;
    let r = extract(&mut zip, &staging, &uids).and_then(|()| {
        for uid in &uids {
            Store::open(&staging.join(uid), uid)?; // right account, known schema
        }
        for uid in &uids {
            let dst = data.join(uid);
            if dst.exists() {
                let old = tmp_name(&dst);
                fs::rename(&dst, &old).map_err(|e| at(&dst, e))?;
                fs::rename(staging.join(uid), &dst).map_err(|e| at(&dst, e))?;
                if let Err(e) = fs::remove_dir_all(&old) {
                    log::warn!("{}: {e}", old.display());
                }
            } else {
                fs::rename(staging.join(uid), &dst).map_err(|e| at(&dst, e))?;
            }
        }
        Ok(())
    });
    let _ = fs::remove_dir_all(&staging);
    r.map(|()| uids.into_iter().collect())
}

fn extract<Rd: Read + std::io::Seek>(zip: &mut ZipArchive<Rd>, staging: &Path, uids: &BTreeSet<String>) -> R<()> {
    for i in 0..zip.len() {
        let mut e = zip.by_index(i).map_err(s)?;
        let name = e.name().map_err(s)?.into_owned();
        let (uid, parts, is_dir) = check_entry(&name)?;
        if !uids.contains(&uid) {
            return Err(format!("archive entry not allowed: {name:?}"));
        }
        let target: PathBuf = parts.iter().fold(staging.to_path_buf(), |p, c| p.join(c));
        if is_dir {
            mkdir_private(&target)?;
            continue;
        }
        if let Some(dir) = target.parent() {
            mkdir_private(dir)?;
        }
        let declared = e.size();
        let mut out = BufWriter::new(create_private(&target)?);
        // the declared size is what was counted against the limit; do not write more
        let n = std::io::copy(&mut (&mut e).take(declared + 1), &mut out).map_err(|err| at(&target, err))?;
        if n > declared {
            return Err(format!("archive entry larger than declared: {name:?}"));
        }
        out.flush().map_err(|err| at(&target, err))?;
    }
    Ok(())
}
