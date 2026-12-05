//! Right-click page & selection translation (like Chrome's "Translate to Türkçe").
//!
//! Adds a custom item to WebView2's native context menu (`ContextMenuRequested`):
//! - On a page (no selection): "Türkçe diline çevir" (toggles full-page translation
//!   with a floating bar to switch target language or revert to the original page).
//! - With selected text: both "Seçili metni Türkçe'ye çevir" (shows an inline popup
//!   card) and "Sayfayı Türkçe'ye çevir".
//!
//! Translation HTTP requests run on background threads via WinHTTP (`crate::http::post_bytes`)
//! so page CSP/CORS never block them and the UI thread never stalls.

use std::sync::{Mutex, OnceLock};

use serde_json::Value;
use webview2_com::{
    ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
        ICoreWebView2, ICoreWebView2_11, ICoreWebView2Environment, ICoreWebView2Environment9,
    },
    take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{BOOL, HSTRING, Interface, PWSTR, Result},
};

use crate::{http, inject, web};

/// Posted by background translation workers to wake the UI thread (`drain_results`).
pub const WM_APP_TRANSLATE: u32 = WM_APP + 0x74;

static RESULTS: Mutex<Vec<(u64, WorkerResult)>> = Mutex::new(Vec::new());

const SCRIPT: &str = include_str!("../assets/translate.js");
const DEFAULT_TARGET_LANG: &str = "tr";
const MAX_RESPONSE_BYTES: u64 = 512 * 1024;
const MAX_BATCH_ITEMS: usize = 64;

/// What a context menu item asks the app to run on a tab.
#[derive(Debug)]
pub enum ContextAction {
    TranslatePage,
    TranslateSelection(String),
    ToggleBackgroundPlay(String),
}

/// What the injected page script sends back via `chrome.webview.postMessage`.
#[derive(Debug)]
pub enum PageRequest {
    Batch { id: u64, tl: String, texts: Vec<String> },
    Selection { id: u64, tl: String, text: String },
}

/// Completed translation result sent from a worker thread back to the UI thread.
#[derive(Debug)]
pub enum WorkerResult {
    Batch { id: u64, translated: std::result::Result<Vec<String>, String> },
    Selection { id: u64, translated: std::result::Result<String, String> },
}

/// Per-run secret token so arbitrary webpage JS cannot spoof translate messages.
fn token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        let mut h1 = std::collections::hash_map::RandomState::new().build_hasher();
        h1.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        let mut h2 = std::collections::hash_map::RandomState::new().build_hasher();
        h2.write_u32(std::process::id());
        format!("tr-{:016x}{:016x}", h1.finish(), h2.finish())
    })
}

/// Wires WebView2's `ContextMenuRequested` event to add Translate items.
pub fn attach(webview: &ICoreWebView2, env: &ICoreWebView2Environment, tab_id: u64) -> Result<()> {
    let w11 = webview.cast::<ICoreWebView2_11>()?;
    let env9 = env.cast::<ICoreWebView2Environment9>()?;
    let mut reg_token = 0i64;
    unsafe {
        w11.add_ContextMenuRequested(
            &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let Ok(items) = args.MenuItems() else { return Ok(()) };
                let Ok(target) = args.ContextMenuTarget() else { return Ok(()) };

                // Only add on regular web pages (http/https).
                let mut page_uri = PWSTR::null();
                let _ = target.PageUri(&mut page_uri);
                let uri = take_pwstr(page_uri);
                if !(uri.starts_with("http://") || uri.starts_with("https://")) {
                    return Ok(());
                }

                let mut has_sel = BOOL(0);
                let _ = target.HasSelection(&mut has_sel);
                let selection = if has_sel.as_bool() {
                    let mut sel = PWSTR::null();
                    let _ = target.SelectionText(&mut sel);
                    take_pwstr(sel).trim().to_string()
                } else {
                    String::new()
                };

                let mut count = 0u32;
                if items.Count(&mut count).is_err() {
                    return Ok(());
                }

                // Append a separator before our custom items.
                if let Ok(sep) = env9.CreateContextMenuItem(
                    &HSTRING::from(""),
                    None,
                    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
                ) {
                    let _ = items.InsertValueAtIndex(count, &sep);
                    count += 1;
                }

                // If user selected text, offer translating the selection first.
                if !selection.is_empty() {
                    let label = "Seçili metni Türkçe'ye çevir";
                    if let Ok(sel_item) = env9.CreateContextMenuItem(
                        &HSTRING::from(label),
                        None,
                        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                    ) {
                        let sel_copy = selection.clone();
                        let mut item_tok = 0i64;
                        let _ = sel_item.add_CustomItemSelected(
                            &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                                web::push(web::Event::TranslateAction(
                                    tab_id,
                                    ContextAction::TranslateSelection(sel_copy.clone()),
                                ));
                                Ok(())
                            })),
                            &mut item_tok,
                        );
                        let _ = items.InsertValueAtIndex(count, &sel_item);
                        count += 1;
                    }
                }

                // Always offer full-page translation (Chrome's "Türkçe diline çevir").
                let page_label = if selection.is_empty() {
                    "Türkçe diline çevir"
                } else {
                    "Sayfayı Türkçe'ye çevir"
                };
                if let Ok(page_item) = env9.CreateContextMenuItem(
                    &HSTRING::from(page_label),
                    None,
                    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                ) {
                    let mut item_tok = 0i64;
                    let _ = page_item.add_CustomItemSelected(
                        &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                            web::push(web::Event::TranslateAction(tab_id, ContextAction::TranslatePage));
                            Ok(())
                        })),
                        &mut item_tok,
                    );
                    let _ = items.InsertValueAtIndex(count, &page_item);
                    count += 1;
                }

                // Background playback toggle for the current site (persisted list).
                let host = crate::youtube_keepalive::normalize_host(&uri);
                if !host.is_empty() {
                    let listed = crate::youtube_keepalive::is_listed(&uri);
                    let bg_label = if listed {
                        format!("Arka planda oynatmadan çıkar ({host})")
                    } else {
                        format!("Arka planda oynatmaya ekle ({host})")
                    };
                    if let Ok(bg_item) = env9.CreateContextMenuItem(
                        &HSTRING::from(bg_label),
                        None,
                        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                    ) {
                        let uri_copy = uri.clone();
                        let mut item_tok = 0i64;
                        let _ = bg_item.add_CustomItemSelected(
                            &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                                web::push(web::Event::TranslateAction(
                                    tab_id,
                                    ContextAction::ToggleBackgroundPlay(uri_copy.clone()),
                                ));
                                Ok(())
                            })),
                            &mut item_tok,
                        );
                        let _ = items.InsertValueAtIndex(count, &bg_item);
                    }
                }

                Ok(())
            })),
            &mut reg_token,
        )?;
    }
    Ok(())
}

/// Injects the translator runtime (if not yet present) and triggers the requested action.
pub fn run_action(webview: &ICoreWebView2, action: ContextAction) {
    let call = match action {
        ContextAction::TranslatePage => {
            format!("window.__neaTranslatePage({});", inject::js_string(DEFAULT_TARGET_LANG))
        }
        ContextAction::TranslateSelection(text) => {
            format!(
                "window.__neaTranslateSelection({}, {});",
                inject::js_string(&text),
                inject::js_string(DEFAULT_TARGET_LANG)
            )
        }
        ContextAction::ToggleBackgroundPlay(_) => return,
    };
    let script = inject::fill(
        SCRIPT,
        &[
            ("TOKEN", &inject::js_string(token())),
            ("LANG", &inject::js_string(DEFAULT_TARGET_LANG)),
            ("ACTION", &call),
        ],
    );
    inject::execute(webview, &script);
}

/// Parses a `WebMessage` if it belongs to our translator runtime.
pub fn parse_message(json: &str) -> Option<PageRequest> {
    let val: Value = serde_json::from_str(json).ok()?;
    let obj = val.as_object()?;
    if obj.get("__nea_tr")?.as_str()? != token() {
        return None;
    }
    let kind = obj.get("kind")?.as_str()?;
    let id = obj.get("id")?.as_u64()?;
    let tl = sanitize_lang(obj.get("tl").and_then(Value::as_str).unwrap_or(DEFAULT_TARGET_LANG));
    match kind {
        "batch" => {
            let arr = obj.get("texts")?.as_array()?;
            if arr.is_empty() || arr.len() > MAX_BATCH_ITEMS {
                return None;
            }
            let texts: Vec<String> = arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
            if texts.is_empty() {
                return None;
            }
            Some(PageRequest::Batch { id, tl, texts })
        }
        "selection" => {
            let text = obj.get("text")?.as_str()?.to_string();
            if text.is_empty() {
                return None;
            }
            Some(PageRequest::Selection { id, tl, text })
        }
        _ => None,
    }
}

/// Spawns a background worker to fulfill `req` and posts `WM_APP_TRANSLATE` to `hwnd`.
pub fn spawn_request(hwnd: HWND, tab_id: u64, req: PageRequest) {
    let window = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("translate".into()).spawn(move || {
        let result = match req {
            PageRequest::Batch { id, tl, texts } => {
                WorkerResult::Batch { id, translated: translate_batch(&texts, &tl) }
            }
            PageRequest::Selection { id, tl, text } => {
                let res = translate_batch(&[text], &tl).and_then(|mut v| {
                    v.pop().ok_or_else(|| "Boş çeviri yanıtı".to_string())
                });
                WorkerResult::Selection { id, translated: res }
            }
        };
        if let Ok(mut queue) = RESULTS.lock() {
            queue.push((tab_id, result));
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(window as *mut _)), WM_APP_TRANSLATE, WPARAM(0), LPARAM(0));
        }
    });
}

/// Drains all completed worker results ready for the UI thread.
pub fn drain_results() -> Vec<(u64, WorkerResult)> {
    RESULTS.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
}

/// Applies a completed worker result back into the page.
pub fn apply_result(webview: &ICoreWebView2, result: WorkerResult) {
    let script = match result {
        WorkerResult::Batch { id, translated: Ok(list) } => {
            let json = serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string());
            format!("window.__neaTranslateApplyBatch && window.__neaTranslateApplyBatch({id}, {json}, null);")
        }
        WorkerResult::Batch { id, translated: Err(err) } => {
            format!(
                "window.__neaTranslateApplyBatch && window.__neaTranslateApplyBatch({id}, [], {});",
                inject::js_string(&err)
            )
        }
        WorkerResult::Selection { id, translated: Ok(text) } => {
            format!(
                "window.__neaTranslateShowSelection && window.__neaTranslateShowSelection({id}, {}, null);",
                inject::js_string(&text)
            )
        }
        WorkerResult::Selection { id, translated: Err(err) } => {
            format!(
                "window.__neaTranslateShowSelection && window.__neaTranslateShowSelection({id}, \"\", {});",
                inject::js_string(&err)
            )
        }
    };
    inject::execute(webview, &script);
}

fn sanitize_lang(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(10)
        .collect();
    if clean.is_empty() { DEFAULT_TARGET_LANG.to_string() } else { clean }
}

fn url_encode_form(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

/// Translates one or more text segments via Google Translate's batch endpoint.
fn translate_batch(texts: &[String], tl: &str) -> std::result::Result<Vec<String>, String> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("https://translate.googleapis.com/translate_a/t?client=gtx&sl=auto&tl={tl}");
    let mut body = String::new();
    for (i, t) in texts.iter().enumerate() {
        if i > 0 {
            body.push('&');
        }
        body.push_str("q=");
        body.push_str(&url_encode_form(t));
    }
    let bytes = http::post_bytes(
        &url,
        "application/x-www-form-urlencoded; charset=UTF-8",
        body.as_bytes(),
        MAX_RESPONSE_BYTES,
    )?;
    parse_google_t_response(&bytes, texts.len())
}

/// Parses `translate_a/t?client=gtx&sl=auto&tl=<lang>` JSON responses.
/// Shapes observed from Google:
/// - Multiple `q`: `[["translated1","src"], ["translated2","src"], ...]` or `["t1","t2"]`
/// - Single `q`: `[["translated","src"]]` or `["translated","src"]` or `["translated"]`
fn parse_google_t_response(bytes: &[u8], expected: usize) -> std::result::Result<Vec<String>, String> {
    let val: Value = serde_json::from_slice(bytes).map_err(|e| format!("JSON hatası: {e}"))?;
    let arr = val.as_array().ok_or_else(|| "Beklenmeyen çeviri biçimi".to_string())?;
    if expected == 1 {
        if let Some(first) = arr.first() {
            if let Some(s) = first.as_str() {
                return Ok(vec![s.to_string()]);
            }
            if let Some(inner) = first.as_array().and_then(|a| a.first()).and_then(Value::as_str) {
                return Ok(vec![inner.to_string()]);
            }
        }
        return Err("Tekli çeviri ayrıştırılamadı".to_string());
    }
    let mut out = Vec::with_capacity(expected);
    for item in arr {
        if let Some(s) = item.as_str() {
            out.push(s.to_string());
        } else if let Some(s) = item.as_array().and_then(|a| a.first()).and_then(Value::as_str) {
            out.push(s.to_string());
        } else {
            out.push(String::new());
        }
    }
    if out.len() != expected {
        return Err(format!("Çeviri sayısı uyuşmadı ({} != {})", out.len(), expected));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{parse_google_t_response, sanitize_lang, url_encode_form};

    #[test]
    fn parses_multi_and_single_responses() {
        let multi = r#"[["Selam Dünya","en"],["Nasılsın?","en"]]"#.as_bytes();
        assert_eq!(
            parse_google_t_response(multi, 2).unwrap(),
            vec!["Selam Dünya".to_string(), "Nasılsın?".to_string()]
        );

        let single_pair = r#"["Selam Dünya","en"]"#.as_bytes();
        assert_eq!(parse_google_t_response(single_pair, 1).unwrap(), vec!["Selam Dünya".to_string()]);

        let single_nested = r#"[["Selam Dünya","en"]]"#.as_bytes();
        assert_eq!(parse_google_t_response(single_nested, 1).unwrap(), vec!["Selam Dünya".to_string()]);
    }

    #[test]
    fn live_batch_translation_works() {
        let inputs = vec!["Hello world".to_string(), "Settings".to_string()];
        let out = super::translate_batch(&inputs, "tr").expect("live google translate request");
        assert_eq!(out.len(), 2);
        assert!(!out[0].trim().is_empty());
        assert!(!out[1].trim().is_empty());
    }

    #[test]
    fn encodes_form_and_sanitizes_lang() {
        assert_eq!(url_encode_form("Hello world!"), "Hello+world%21");
        assert_eq!(url_encode_form("Türkçe"), "T%C3%BCrk%C3%A7e");
        assert_eq!(sanitize_lang("tr"), "tr");
        assert_eq!(sanitize_lang("zh-CN"), "zh-CN");
        assert_eq!(sanitize_lang("en&foo=bar"), "enfoobar");
        assert_eq!(sanitize_lang("!!!"), "tr");
    }
}
