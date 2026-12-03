//! Register / unregister the Native Messaging host for the user's browsers.
//!
//! The manifest names this binary by its absolute path, so put the binary where it
//! will stay before running `--install`. Chrome-family browsers get
//! `allowed_origins`, Firefox `allowed_extensions`. Where the manifest goes:
//! - Linux: `~/.config/<browser>/NativeMessagingHosts/`, `~/.mozilla/native-messaging-hosts/` (also for
//!   snap Firefox, whose portal reads it there)
//! - macOS: `~/Library/Application Support/<browser>/NativeMessagingHosts/`
//! - Windows: `%LOCALAPPDATA%\zcall-web\`, named by the registry key
//!   `HKCU\Software\<browser>\NativeMessagingHosts\zalo_web_call`
//!
//! On Linux and macOS only browsers whose profile directory exists are registered;
//! Windows registry keys are cheap, so every known browser gets one.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const HOST_NAME: &str = "zalo_web_call";
/// Chrome IDs allowed to start the host: the Chrome Web Store item, and the repository
/// build loaded unpacked (ID fixed by `key` in its manifest).
pub const CHROME_EXTENSION_IDS: [&str; 2] = ["pipkijbndmlmgifpomegefhflkfbbapb", "belkcmmemknbhomkipfhjgbkcjlncddm"];
pub const FIREFOX_EXTENSION_ID: &str = "zcall-web@collyn";
const DESCRIPTION: &str = "ZCall Web media bridge (zcall-web)";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Chrome,
    Firefox,
}

enum Place {
    /// Manifest file in `dir`, written when `profile` exists.
    #[cfg_attr(windows, allow(dead_code))]
    Dir { profile: PathBuf, dir: PathBuf },
    /// Registry key under HKCU naming a manifest file.
    #[cfg(windows)]
    Registry(&'static str),
}

struct Browser {
    label: &'static str,
    family: Family,
    place: Place,
}

fn env_path(var: &str) -> Result<PathBuf, String> {
    std::env::var_os(var).map(PathBuf::from).ok_or_else(|| format!("{var} is not set"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn browsers() -> Result<Vec<Browser>, String> {
    let home = env_path("HOME")?;
    let cfg = std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    let mut out: Vec<Browser> = [
        ("Google Chrome", "google-chrome"),
        ("Google Chrome Beta", "google-chrome-beta"),
        ("Chromium", "chromium"),
        ("Brave", "BraveSoftware/Brave-Browser"),
        ("Microsoft Edge", "microsoft-edge"),
        ("Vivaldi", "vivaldi"),
        ("Opera", "opera"),
    ]
    .into_iter()
    .map(|(label, d)| Browser {
        label,
        family: Family::Chrome,
        place: Place::Dir { profile: cfg.join(d), dir: cfg.join(d).join("NativeMessagingHosts") },
    })
    .collect();
    out.push(Browser {
        label: "Firefox",
        family: Family::Firefox,
        place: Place::Dir { profile: home.join(".mozilla"), dir: home.join(".mozilla/native-messaging-hosts") },
    });
    // Snap Firefox (Ubuntu's default) keeps its profile in ~/snap but starts native hosts
    // through the WebExtensions portal, which reads the manifest from the usual host place.
    out.push(Browser {
        label: "Firefox (snap)",
        family: Family::Firefox,
        place: Place::Dir {
            profile: home.join("snap/firefox/common/.mozilla"),
            dir: home.join(".mozilla/native-messaging-hosts"),
        },
    });
    Ok(out)
}

#[cfg(target_os = "macos")]
fn browsers() -> Result<Vec<Browser>, String> {
    let support = env_path("HOME")?.join("Library/Application Support");
    let mut out: Vec<Browser> = [
        ("Google Chrome", "Google/Chrome"),
        ("Google Chrome Beta", "Google/Chrome Beta"),
        ("Chromium", "Chromium"),
        ("Brave", "BraveSoftware/Brave-Browser"),
        ("Microsoft Edge", "Microsoft Edge"),
        ("Vivaldi", "Vivaldi"),
    ]
    .into_iter()
    .map(|(label, d)| Browser {
        label,
        family: Family::Chrome,
        place: Place::Dir { profile: support.join(d), dir: support.join(d).join("NativeMessagingHosts") },
    })
    .collect();
    out.push(Browser {
        label: "Firefox",
        family: Family::Firefox,
        place: Place::Dir { profile: support.join("Firefox"), dir: support.join("Mozilla/NativeMessagingHosts") },
    });
    Ok(out)
}

#[cfg(windows)]
fn browsers() -> Result<Vec<Browser>, String> {
    // Opera and Vivaldi read Google Chrome's key.
    Ok([
        ("Google Chrome", Family::Chrome, r"Software\Google\Chrome\NativeMessagingHosts"),
        ("Chromium", Family::Chrome, r"Software\Chromium\NativeMessagingHosts"),
        ("Microsoft Edge", Family::Chrome, r"Software\Microsoft\Edge\NativeMessagingHosts"),
        ("Brave", Family::Chrome, r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts"),
        ("Firefox", Family::Firefox, r"Software\Mozilla\NativeMessagingHosts"),
    ]
    .into_iter()
    .map(|(label, family, key)| Browser { label, family, place: Place::Registry(key) })
    .collect())
}

/// Where Windows keeps the manifests the registry points at.
#[cfg(windows)]
fn windows_manifest(family: Family) -> Result<PathBuf, String> {
    let suffix = if family == Family::Chrome { "chrome" } else { "firefox" };
    Ok(env_path("LOCALAPPDATA")?.join("zcall-web").join(format!("{HOST_NAME}.{suffix}.json")))
}

#[cfg(windows)]
fn reg(args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new("reg").args(args).output().map_err(|e| format!("reg: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("reg {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// This binary's absolute path, without Windows' `\\?\` verbatim prefix (browsers refuse it).
fn exe_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(fs::canonicalize).map_err(|e| e.to_string())?;
    let s = exe.to_string_lossy();
    Ok(s.strip_prefix(r"\\?\").map_or_else(|| exe.clone(), PathBuf::from))
}

fn manifest(family: Family, exe: &Path, extra_chrome_ids: &[String]) -> Value {
    let mut m = json!({ "name": HOST_NAME, "description": DESCRIPTION, "path": exe, "type": "stdio" });
    if family == Family::Chrome {
        let origins: Vec<String> = CHROME_EXTENSION_IDS
            .into_iter()
            .chain(extra_chrome_ids.iter().map(String::as_str))
            .map(|id| format!("chrome-extension://{id}/"))
            .collect();
        m["allowed_origins"] = json!(origins);
    } else {
        m["allowed_extensions"] = json!([FIREFOX_EXTENSION_ID]);
    }
    m
}

fn write_manifest(file: &Path, body: &Value) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(body).map_err(|e| e.to_string())?;
    fs::write(file, text + "\n").map_err(|e| format!("{}: {e}", file.display()))
}

pub fn install(extra_chrome_ids: &[String]) -> Result<(), String> {
    let exe = exe_path()?;
    println!("Registering {} for:", exe.display());
    let mut done = 0;
    for b in browsers()? {
        let body = manifest(b.family, &exe, extra_chrome_ids);
        match b.place {
            Place::Dir { profile, dir } => {
                if !profile.is_dir() {
                    continue;
                }
                let file = dir.join(format!("{HOST_NAME}.json"));
                write_manifest(&file, &body)?;
                println!("  {}: {}", b.label, file.display());
            }
            #[cfg(windows)]
            Place::Registry(key) => {
                let file = windows_manifest(b.family)?;
                write_manifest(&file, &body)?;
                let key = format!(r"HKCU\{key}\{HOST_NAME}");
                reg(&["add", &key, "/ve", "/t", "REG_SZ", "/d", &file.to_string_lossy(), "/f"])?;
                println!("  {}: {key}", b.label);
            }
        }
        done += 1;
    }
    if done == 0 {
        return Err(
            "no supported browser profile found (Chrome, Chromium, Brave, Edge, Vivaldi, Opera, Firefox)".into()
        );
    }
    println!("Done. Reload the extension, then open a call.");
    Ok(())
}

pub fn uninstall() -> Result<(), String> {
    for b in browsers()? {
        match b.place {
            Place::Dir { dir, .. } => {
                let file = dir.join(format!("{HOST_NAME}.json"));
                if file.exists() {
                    fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                    println!("removed {}", file.display());
                }
            }
            #[cfg(windows)]
            Place::Registry(key) => {
                let key = format!(r"HKCU\{key}\{HOST_NAME}");
                if reg(&["delete", &key, "/f"]).is_ok() {
                    println!("removed {key}");
                }
                let file = windows_manifest(b.family)?;
                if file.exists() {
                    fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                }
            }
        }
    }
    Ok(())
}
