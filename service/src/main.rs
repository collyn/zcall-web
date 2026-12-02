use zcall_web::{host, install};

fn usage() -> ! {
    eprintln!(
        "zcall-web {} — media bridge for the ZCall Web extension\n\n\
         Usage:\n  \
         zcall-web --install [--chrome-id ID]...   register the Native Messaging host for your browsers\n  \
         zcall-web --uninstall                     remove that registration\n\n\
         The browser starts zcall-web by itself when a call window opens; it is not\n\
         meant to be run by hand. Logs go to stderr (RUST_LOG=debug for more).",
        env!("CARGO_PKG_VERSION")
    );
    std::process::exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--install") => {
            let mut ids = Vec::new();
            let mut it = args.iter().skip(1);
            while let Some(a) = it.next() {
                match (a.as_str(), it.next()) {
                    ("--chrome-id", Some(id)) if id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b)) => {
                        ids.push(id.clone())
                    }
                    _ => usage(),
                }
            }
            if let Err(e) = install::install(&ids) {
                eprintln!("install failed: {e}");
                std::process::exit(1);
            }
        }
        Some("--uninstall") => {
            if let Err(e) = install::uninstall() {
                eprintln!("uninstall failed: {e}");
                std::process::exit(1);
            }
        }
        // Chrome passes the caller's origin ("chrome-extension://<id>/"), Firefox the
        // path of the host manifest and the extension id.
        Some(a) if a.starts_with("chrome-extension://") || a.ends_with(".json") => {
            env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
            if let Err(e) = rt.block_on(host::run()) {
                log::error!("{e}");
                std::process::exit(1);
            }
        }
        _ => usage(),
    }
}
