//! Per-OS locations and private files / dirs. No dependencies beyond std, so it can
//! be checked for every target without a C cross compiler.

use std::fs;
use std::path::{Path, PathBuf};

pub(crate) type R<T> = Result<T, String>;

const APP_DIR: &str = "zalo-web-call";

fn env_path(var: &str) -> R<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).ok_or_else(|| format!("{var} is not set"))
}

/// (config file, default data dir, home dir)
#[cfg(all(unix, not(target_os = "macos")))]
pub fn os_paths() -> R<(PathBuf, PathBuf, Option<PathBuf>)> {
    let home = env_path("HOME")?;
    let xdg = |var: &str, fallback: &str| env_path(var).unwrap_or_else(|_| home.join(fallback));
    let config = xdg("XDG_CONFIG_HOME", ".config").join(APP_DIR).join("config.json");
    Ok((config, xdg("XDG_DATA_HOME", ".local/share").join(APP_DIR), Some(home)))
}

#[cfg(target_os = "macos")]
pub fn os_paths() -> R<(PathBuf, PathBuf, Option<PathBuf>)> {
    let home = env_path("HOME")?;
    let support = home.join("Library/Application Support").join(APP_DIR);
    Ok((support.join("config.json"), support.join("data"), Some(home)))
}

#[cfg(windows)]
pub fn os_paths() -> R<(PathBuf, PathBuf, Option<PathBuf>)> {
    Ok((
        env_path("APPDATA")?.join(APP_DIR).join("config.json"),
        env_path("LOCALAPPDATA")?.join(APP_DIR),
        env_path("USERPROFILE").ok(),
    ))
}

pub(crate) fn mkdir_private(p: &Path) -> R<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// New file, readable by the user only (truncates an existing one).
pub(crate) fn create_private(p: &Path) -> R<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// `<dir>/.<name>.tmp-<pid>-<n>`: hidden, unique within the process.
pub(crate) fn tmp_name(p: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let name = p.file_name().map_or_else(|| "tmp".into(), |n| n.to_string_lossy().into_owned());
    let n = N.fetch_add(1, Ordering::Relaxed);
    p.with_file_name(format!(".{name}.tmp-{}-{n}", std::process::id()))
}
