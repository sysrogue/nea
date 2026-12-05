//! Keeps YouTube playback alive when switching tabs, minimizing, or covering
//! the browser window.
//!
//! Nea normally hides and suspends background or covered WebView2 views to keep
//! memory and CPU low. On youtube.com this interrupts video playback:
//! 1. `sleep_pass` parks and suspends tabs immediately when `suspend_after_secs == 0`.
//! 2. `cover_ui` / `minimized_tick` hide the view when Alt-Tabbing or minimizing,
//!    causing Chromium/WebView2 to drop visibility and YouTube or WebView2 to
//!    stall/pause playback.
//! 3. Even if `SetIsVisible(false)` fires on tab switch, YouTube scripts and
//!    the Page Visibility API observe `document.hidden === true`.
//!
//! This module scopes the exception strictly to `youtube.com` hosts:
//! - Host matching helper (`is_youtube`) used by the sleep, trim, and cover logic
//!   so YouTube tabs are never suspended, parked, discarded, or hidden while covered.
//! - A tiny document-created script that keeps `document.hidden` / `visibilityState`
//!   visible on `youtube.com` so YouTube never auto-pauses when switching tabs
//!   or Alt-Tabbing away.

use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::core::{HSTRING, Result};

use crate::omnibox;

/// True when `url` belongs to youtube.com (e.g. youtube.com, www.youtube.com,
/// m.youtube.com, music.youtube.com).
pub fn is_youtube(url: &str) -> bool {
    let host = omnibox::display_host(url);
    let host = host.split(':').next().unwrap_or(host);
    host.eq_ignore_ascii_case("youtube.com")
        || (host.len() > ".youtube.com".len()
            && host.as_bytes()[host.len() - ".youtube.com".len()..].eq_ignore_ascii_case(b".youtube.com"))
}

const SCRIPT: &str = r#"(() => {
  try {
    const h = (location.hostname || '').toLowerCase();
    if (h !== 'youtube.com' && !h.endsWith('.youtube.com')) return;
    const vis = () => 'visible';
    const hid = () => false;
    for (const target of [Document.prototype, document]) {
      try {
        Object.defineProperty(target, 'visibilityState', { get: vis, configurable: true });
      } catch (_) {}
      try {
        Object.defineProperty(target, 'hidden', { get: hid, configurable: true });
      } catch (_) {}
      try {
        Object.defineProperty(target, 'webkitVisibilityState', { get: vis, configurable: true });
      } catch (_) {}
      try {
        Object.defineProperty(target, 'webkitHidden', { get: hid, configurable: true });
      } catch (_) {}
    }
    const stopVis = (e) => {
      e.stopImmediatePropagation();
    };
    document.addEventListener('visibilitychange', stopVis, true);
    document.addEventListener('webkitvisibilitychange', stopVis, true);
    window.addEventListener('visibilitychange', stopVis, true);
  } catch (_) {}
})();"#;

/// Attaches the YouTube background-playback guard to every document created in
/// `webview`. The script itself is a no-op outside `youtube.com`.
pub fn attach(webview: &ICoreWebView2) -> Result<()> {
    unsafe {
        webview.AddScriptToExecuteOnDocumentCreated(
            &HSTRING::from(SCRIPT),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_youtube;

    #[test]
    fn matches_youtube_hosts_only() {
        assert!(is_youtube("https://youtube.com/watch?v=abc"));
        assert!(is_youtube("https://www.youtube.com/watch?v=abc"));
        assert!(is_youtube("https://m.youtube.com/watch?v=abc"));
        assert!(is_youtube("https://music.youtube.com/watch?v=abc"));
        assert!(is_youtube("https://WWW.YOUTUBE.COM/shorts/123"));
        assert!(is_youtube("https://www.youtube.com:443/watch?v=abc"));

        assert!(!is_youtube("https://notyoutube.com/watch?v=abc"));
        assert!(!is_youtube("https://youtube.com.evil.com/watch?v=abc"));
        assert!(!is_youtube("https://youtu.be/abc"));
        assert!(!is_youtube("https://twitch.tv/channel"));
        assert!(!is_youtube("https://google.com/?q=youtube.com"));
        assert!(!is_youtube(""));
    }
}

