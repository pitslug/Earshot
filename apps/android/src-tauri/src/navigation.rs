//! The app's web view never leaves the app (T10.4g): a navigation to anything but the app's own
//! pages is refused, so a link or a script in a page cannot open a site now that the APK holds
//! INTERNET. Tauri asks every plugin's `on_navigation` before a navigation; [`plugin`] answers
//! with [`navigation_allowed`].

use tauri::Url;

/// The host the app's own pages are served from on Android (Tauri's `http://tauri.localhost`).
pub const APP_HOST: &str = "tauri.localhost";

/// The Vite dev server's origin (`build.devUrl` in `tauri.conf.json`), allowed only in a build
/// without `custom-protocol` (a dev build against the Vite server, never a release APK).
pub const DEV_ORIGIN: (&str, u16) = ("localhost", 1421);

/// Whether the web view may go to `url`: the app's own pages (http or https on
/// [`APP_HOST`], default port), `about:blank`, and in a dev build ([`DEV_ORIGIN`]) the Vite
/// server. Everything else, every other site, scheme or port included, is refused.
#[must_use]
pub fn navigation_allowed(url: &Url, dev_build: bool) -> bool {
    match url.scheme() {
        "about" => url.as_str() == "about:blank",
        "http" | "https" => {
            let host = url.host_str().unwrap_or_default();
            let clean = url.username().is_empty() && url.password().is_none();
            if host == APP_HOST && url.port().is_none() && clean {
                return true;
            }
            dev_build
                && clean
                && url.scheme() == "http"
                && host == DEV_ORIGIN.0
                && url.port() == Some(DEV_ORIGIN.1)
        }
        _ => false,
    }
}

/// The plugin that refuses every navigation [`navigation_allowed`] refuses.
pub fn plugin<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("earshot-navigation")
        .on_navigation(|_, url| navigation_allowed(url, !cfg!(feature = "custom-protocol")))
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(url: &str, dev: bool) -> bool {
        navigation_allowed(&Url::parse(url).unwrap(), dev)
    }

    #[test]
    fn navigation_reaches_only_the_apps_own_pages() {
        for url in [
            "http://tauri.localhost/",
            "http://tauri.localhost/index.html#/settings",
            "https://tauri.localhost/assets/x.js",
            "about:blank",
        ] {
            assert!(allowed(url, false), "{url}");
            assert!(allowed(url, true), "{url}");
        }
        for url in [
            "https://huggingface.co/",
            "https://github.com/",
            "http://tauri.localhost.example.org/",
            "http://evil.tauri.localhost/",
            "http://tauri.localhost:8080/",
            "http://user@tauri.localhost/",
            "http://localhost:1421/",
            "http://ipc.localhost/",
            "file:///data/data/x",
            "data:text/html,hi",
            "javascript:alert(1)",
            "about:srcdoc",
            "intent://x#Intent;end",
        ] {
            assert!(!allowed(url, false), "{url}");
        }
        // A dev build may load the Vite server, and only it.
        assert!(allowed("http://localhost:1421/", true));
        assert!(!allowed("https://localhost:1421/", true));
        assert!(!allowed("http://localhost:1422/", true));
        assert!(!allowed("https://huggingface.co/", true));
    }

    #[test]
    fn navigation_dev_origin_is_the_configs_dev_url() {
        let conf: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let dev = Url::parse(conf["build"]["devUrl"].as_str().unwrap()).unwrap();
        assert_eq!(dev.host_str(), Some(DEV_ORIGIN.0));
        assert_eq!(dev.port(), Some(DEV_ORIGIN.1));
    }

    #[test]
    fn navigation_guard_is_registered_by_the_app() {
        let lib = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
        )
        .unwrap();
        let run = &lib[lib.find("pub fn run()").unwrap()..];
        assert!(
            run.contains("builder.plugin(navigation::plugin())"),
            "run() does not register the guard"
        );
        // On every build, not behind a cfg.
        let at = run.find("builder.plugin(navigation::plugin())").unwrap();
        let before = &run[..at];
        let line_start = before.rfind('\n').unwrap();
        assert!(
            !run[..line_start].trim_end().ends_with(")]"),
            "the guard is behind an attribute"
        );
    }
}
