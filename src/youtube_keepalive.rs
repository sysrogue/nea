//! Keeps playback alive when switching tabs, minimizing, or covering the
//! browser window for a configurable list of sites (default: `youtube.com`).
//!
//! Nea normally hides and suspends background or covered WebView2 views to keep
//! memory and CPU low. For sites in the background-play list:
//! 1. `keeps_awake` returns true so `sleep_pass` never suspends, parks at 1 px,
//!    lowers, or discards them.
//! 2. `views_ui::show_active` keeps their WebView2 visible (full-size off-screen
//!    when another tab is active, or on-screen when Alt-Tabbed/minimized).
//! 3. `cover_ui` and `memory_ui` skip cover capture, hover pre-resume, and
//!    at-rest engine trimming while any listed site is open.
//! 4. The visibility guard script keeps `document.hidden` / `visibilityState`
//!    visible so sites like YouTube or video players do not auto-pause on blur.

use std::{
    collections::BTreeSet,
    sync::{OnceLock, RwLock},
};

use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{HSTRING, Result};

use crate::{inject, omnibox};

/// Default list for existing profiles that haven't saved `background_play` yet.
pub fn default_hosts() -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    set.insert("youtube.com".to_string());
    set
}

fn store() -> &'static RwLock<BTreeSet<String>> {
    static HOSTS: OnceLock<RwLock<BTreeSet<String>>> = OnceLock::new();
    HOSTS.get_or_init(|| RwLock::new(default_hosts()))
}

/// Normalizes a URL or host string into a canonical lowercase hostname without
/// port or leading `www.` (so `www.youtube.com` and `youtube.com` share one entry).
pub fn normalize_host(url_or_host: &str) -> String {
    let host = omnibox::display_host(url_or_host);
    let host = host.split(':').next().unwrap_or(host).trim().trim_end_matches('.');
    let lower = host.to_ascii_lowercase();
    lower.strip_prefix("www.").unwrap_or(&lower).to_string()
}

/// Syncs the in-memory host set from `Settings::background_play`.
pub fn sync_hosts(hosts: &BTreeSet<String>) {
    if let Ok(mut guard) = store().write() {
        *guard = hosts.iter().map(|h| normalize_host(h)).filter(|h| !h.is_empty()).collect();
    }
}

/// Returns a snapshot of the current background-play host list.
pub fn current_hosts() -> Vec<String> {
    store().read().map(|g| g.iter().cloned().collect()).unwrap_or_default()
}

fn host_matches(host: &str, entry: &str) -> bool {
    if host.is_empty() || entry.is_empty() {
        return false;
    }
    if host == entry {
        return true;
    }
    host.len() > entry.len() + 1
        && host.as_bytes()[host.len() - entry.len() - 1] == b'.'
        && host[host.len() - entry.len()..] == *entry
}

/// True when `url` matches any site in the background-play list (exact host or
/// subdomain, e.g. `youtube.com` matches `www.youtube.com`, `m.youtube.com`).
pub fn is_listed(url: &str) -> bool {
    let host = normalize_host(url);
    if host.is_empty() {
        return false;
    }
    let Ok(guard) = store().read() else { return false };
    guard.iter().any(|entry| host_matches(&host, entry))
}

/// Backward-compatible alias kept for callers checking if a tab should stay alive.
pub fn is_youtube(url: &str) -> bool {
    is_listed(url)
}

/// Returns the matching entry in `hosts` for `url` if any (either exact or parent domain).
pub fn matching_entry<'a>(hosts: &'a BTreeSet<String>, url: &str) -> Option<&'a str> {
    let host = normalize_host(url);
    if host.is_empty() {
        return None;
    }
    hosts.iter().find(|entry| host_matches(&host, &normalize_host(entry))).map(String::as_str)
}

/// Builds the document-created guard script that checks the host against the
/// current background-play list (also live-updatable via `window.__neaBgPlayApply`).
fn guard_script() -> String {
    let hosts_json = serde_json::to_string(&current_hosts()).unwrap_or_else(|_| "[\"youtube.com\"]".to_string());
    format!(
        r#"(() => {{
  try {{
    const apply = (hosts) => {{
      if (window.__neaBgPlayApplied) return;
      const h = (location.hostname || '').toLowerCase().replace(/^www\./, '');
      if (!h) return;
      const hit = hosts.some((e) => h === e || (h.length > e.length + 1 && h.endsWith('.' + e)));
      if (!hit) return;
      window.__neaBgPlayApplied = true;
      const vis = () => 'visible';
      const hid = () => false;
      for (const target of [Document.prototype, document]) {{
        try {{ Object.defineProperty(target, 'visibilityState', {{ get: vis, configurable: true }}); }} catch (_) {{}}
        try {{ Object.defineProperty(target, 'hidden', {{ get: hid, configurable: true }}); }} catch (_) {{}}
        try {{ Object.defineProperty(target, 'webkitVisibilityState', {{ get: vis, configurable: true }}); }} catch (_) {{}}
        try {{ Object.defineProperty(target, 'webkitHidden', {{ get: hid, configurable: true }}); }} catch (_) {{}}
      }}
      const stopVis = (e) => {{ e.stopImmediatePropagation(); }};
      document.addEventListener('visibilitychange', stopVis, true);
      document.addEventListener('webkitvisibilitychange', stopVis, true);
      window.addEventListener('visibilitychange', stopVis, true);
    }};
    window.__neaBgPlayApply = apply;
    apply({hosts_json});
  }} catch (_) {{}}
}})();"#
    )
}

/// Attaches the background-playback visibility guard to future documents in `webview`.
pub fn attach(webview: &ICoreWebView2) -> Result<()> {
    let script = guard_script();
    unsafe {
        webview.AddScriptToExecuteOnDocumentCreated(
            &HSTRING::from(script),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )?;
    }
    Ok(())
}

/// Immediately applies the visibility guard to an already-loaded page when the
/// user adds its site to the background-play list.
pub fn apply_now(webview: &ICoreWebView2) {
    let hosts_json = serde_json::to_string(&current_hosts()).unwrap_or_else(|_| "[]".to_string());
    let script = format!(
        "if (window.__neaBgPlayApply) {{ window.__neaBgPlayApply({hosts_json}); }} else {{ {} }}",
        guard_script()
    );
    inject::execute(webview, &script);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{default_hosts, is_listed, matching_entry, normalize_host, sync_hosts};

    #[test]
    fn normalizes_and_matches_hosts_and_subdomains() {
        assert_eq!(normalize_host("https://WWW.YouTube.COM:443/watch?v=1"), "youtube.com");
        assert_eq!(normalize_host("https://m.youtube.com/watch?v=1"), "m.youtube.com");
        assert_eq!(normalize_host("https://hdfilmcehennemi.nl/dizi/x"), "hdfilmcehennemi.nl");

        let mut set = default_hosts();
        set.insert("hdfilmcehennemi.nl".to_string());
        sync_hosts(&set);

        assert!(is_listed("https://youtube.com/watch?v=abc"));
        assert!(is_listed("https://www.youtube.com/watch?v=abc"));
        assert!(is_listed("https://m.youtube.com/watch?v=abc"));
        assert!(is_listed("https://music.youtube.com/watch?v=abc"));
        assert!(is_listed("https://hdfilmcehennemi.nl/dizi/black-bird"));
        assert!(is_listed("https://www.hdfilmcehennemi.nl/dizi/black-bird"));

        assert!(!is_listed("https://notyoutube.com/watch?v=abc"));
        assert!(!is_listed("https://youtube.com.evil.com/watch?v=abc"));
        assert!(!is_listed("https://twitch.tv/channel"));
        assert!(!is_listed(""));

        assert_eq!(matching_entry(&set, "https://m.youtube.com/watch?v=1"), Some("youtube.com"));
        assert_eq!(matching_entry(&set, "https://hdfilmcehennemi.nl/test"), Some("hdfilmcehennemi.nl"));
        assert_eq!(matching_entry(&set, "https://example.com/"), None);

        // Restore default list for other tests
        sync_hosts(&BTreeSet::from(["youtube.com".to_string()]));
    }
}
