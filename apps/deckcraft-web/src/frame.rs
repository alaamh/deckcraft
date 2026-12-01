//! `?host=frame&origin=<the parent's origin>`: a page on another origin frames the app and keeps
//! its files. `?host=parent` needs a parent on the app's own origin, so a page that shows an
//! untrusted file had to serve the app beside its own pages, where the app (and whatever the file
//! makes it do) could reach that site's cookies and storage. Here the app is served from an origin
//! of its own, or in an opaque-origin sandbox, and talks to exactly one parent:
//!
//! - only the parent window, and only when the message comes from the origin the URL names, is
//!   heard; anything else (another frame, the parent after it navigated to another site, a page
//!   that framed the app under a wrong `origin`) is ignored;
//! - every message the app sends goes to that origin only (`postMessage`'s target), so if the
//!   parent is not that origin the browser delivers nothing;
//! - where the browser says who frames the page (`location.ancestorOrigins`), a parent of any
//!   other origin gets no bridge at all.
//!
//! The messages are `craft::web_host`'s, as for `?host=parent`, plus `<app>:opened`: underneath it
//! is the page host mode (`data-host="page"`), with this module carrying its `CustomEvent`s to and
//! from the parent. The checks that need no browser are here and tested natively; the relay itself
//! is wasm only.

/// The kinds a host sends to the app (`craft::web_host`'s `Incoming`).
pub const INCOMING: &[&str] = &["host", "open", "saved", "handoff-done"];

/// The kinds the app sends to its host (`craft::web_host`'s `Outgoing`, and `opened`).
pub const OUTGOING: &[&str] = &["ready", "save", "dirty", "failed", "handoff", "opened"];

/// The longest origin taken from the URL.
const MAX_ORIGIN_CHARS: usize = 300;

/// The parent's origin as the browser writes it (`event.origin`), from the URL's `origin`
/// parameter: `http` or `https`, a host, a port only when it is not the scheme's default, and
/// nothing after. `None` for anything else: `null`, `*`, a path, a user name, a wildcard.
pub fn parent_origin(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_ORIGIN_CHARS {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let (scheme, rest) = lower.split_once("://")?;
    let default_port = match scheme {
        "https" => "443",
        "http" => "80",
        _ => return None,
    };
    let (host, port) = if let Some(v6) = rest.strip_prefix('[') {
        let (inner, after) = v6.split_once(']')?;
        if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return None;
        }
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (format!("[{inner}]"), port)
    } else {
        let (host, port) = match rest.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        };
        let label_ok = |l: &str| !l.is_empty() && l.len() <= 63 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if host.is_empty() || !host.split('.').all(label_ok) {
            return None;
        }
        (host.to_string(), port)
    };
    let port = match port {
        None => None,
        Some(p) if p.is_empty() || p.len() > 5 || !p.chars().all(|c| c.is_ascii_digit()) => return None,
        Some(p) if p.parse::<u32>().ok().is_none_or(|n| n == 0 || n > 65535) => return None,
        Some(p) if p.trim_start_matches('0') == default_port => None,
        Some(p) => Some(p.trim_start_matches('0').to_string()),
    };
    Some(match port {
        Some(p) => format!("{scheme}://{host}:{p}"),
        None => format!("{scheme}://{host}"),
    })
}

/// Whether a message `type` from the parent is one the app takes: `<app>:<incoming kind>`.
pub fn heard(app: &str, message_type: &str) -> bool {
    message_type.strip_prefix(app).and_then(|k| k.strip_prefix(':')).is_some_and(|k| INCOMING.contains(&k))
}

/// Whether a page reporting `ancestor` as the origin that frames it may be bridged to `expected`.
/// `None` is a browser that doesn't say (`postMessage`'s target still holds there).
pub fn framed_by(expected: &str, ancestor: Option<&str>) -> bool {
    ancestor.is_none_or(|a| a == expected)
}

/// Whether the page's URL query (`location.search`) asks for the view-only lock: a parameter
/// whose key, percent-decoded, is `viewOnly` in any letter case, whatever its value. A parent on
/// another origin cannot reach `window.deckcraft` to run `file.viewOnly`, so it names the lock in
/// the URL it frames; the app turns it on before the first file opens. Nothing in the URL turns
/// it off (`viewOnly=0` still locks). `Err` when a key cannot be decoded (a broken escape, or
/// bytes that are not UTF-8): it could be the flag, so the app does not start.
pub fn view_only_requested(query: &str) -> Result<bool, String> {
    let mut asked = false;
    for pair in query.strip_prefix('?').unwrap_or(query).split('&') {
        let raw = pair.split('=').next().unwrap_or_default();
        let key = percent_decoded(raw).ok_or_else(|| format!("the URL parameter {raw:?} cannot be read"))?;
        asked |= key.eq_ignore_ascii_case("viewOnly");
    }
    Ok(asked)
}

/// `text` with its `%XX` escapes decoded, or `None` for a broken escape or bytes that are not UTF-8.
fn percent_decoded(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(target_arch = "wasm32")]
pub use web::connect;

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast as _, JsValue};
    use web_sys::js_sys;

    use super::{OUTGOING, framed_by, heard, parent_origin};

    /// For `?host=frame&origin=…`: check the parent, put the canvas in page host mode and carry
    /// its messages to and from the parent, for the page's life; the parent's origin when it did.
    /// `None` (not framed this way, or framed wrongly) leaves the page as it was, so
    /// `craft::web_host` finds no host and the app is the normal one.
    pub fn connect(app: &'static str, canvas: &web_sys::HtmlCanvasElement) -> Option<String> {
        let window = web_sys::window()?;
        let params = web_sys::UrlSearchParams::new_with_str(&window.location().search().ok()?).ok()?;
        if params.get("host").as_deref() != Some("frame") {
            return None;
        }
        let Some(origin) = params.get("origin").as_deref().and_then(parent_origin) else {
            log::warn!("?host=frame needs origin=<the parent's origin>; not hosted");
            return None;
        };
        let parent = window.parent().ok().flatten()?;
        if js_sys::Object::is(&parent, &window) {
            log::warn!("?host=frame outside a frame; not hosted");
            return None;
        }
        if !framed_by(&origin, ancestor(&window).as_deref()) {
            log::warn!("?host=frame: the framing page is not {origin}; not hosted");
            return None;
        }
        canvas.set_attribute("data-host", "page").ok()?;
        // From the parent: only that window, only that origin, only this app's host messages.
        let (to_canvas, from, expected) = (canvas.clone(), parent.clone(), origin.clone());
        let on_message = Closure::<dyn Fn(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            if event.origin() != expected || !event.source().is_some_and(|s| js_sys::Object::is(&s, &from)) {
                return;
            }
            let data = event.data();
            let Some(kind) = js_sys::Reflect::get(&data, &"type".into()).ok().and_then(|t| t.as_string()) else { return };
            if !heard(app, &kind) {
                return;
            }
            let init = web_sys::CustomEventInit::new();
            init.set_detail(&data);
            if let Ok(event) = web_sys::CustomEvent::new_with_event_init_dict(&kind, &init) {
                let _ = to_canvas.dispatch_event(&event);
            }
        });
        window.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref()).ok()?;
        on_message.forget();
        // To the parent: what the app says on its canvas, to that origin only.
        for kind in OUTGOING {
            let name = format!("{app}:{kind}");
            let (to, target, message_type) = (parent.clone(), origin.clone(), name.clone());
            let on_event = Closure::<dyn Fn(web_sys::CustomEvent)>::new(move |event: web_sys::CustomEvent| {
                let message = js_sys::Object::new();
                let detail = event.detail();
                if detail.is_object() {
                    let _ = js_sys::Object::assign(&message, detail.unchecked_ref());
                }
                if js_sys::Reflect::set(&message, &"type".into(), &JsValue::from_str(&message_type)).is_err() {
                    return;
                }
                let bytes = js_sys::Reflect::get(&message, &"bytes".into()).unwrap_or(JsValue::UNDEFINED);
                let sent = if bytes.is_instance_of::<js_sys::ArrayBuffer>() {
                    to.post_message_with_transfer(&message, &target, &js_sys::Array::of1(&bytes))
                } else {
                    to.post_message(&message, &target)
                };
                if sent.is_err() {
                    log::warn!("couldn't post {message_type} to the framing page");
                }
            });
            if canvas.add_event_listener_with_callback(&name, on_event.as_ref().unchecked_ref()).is_ok() {
                on_event.forget();
            }
        }
        Some(origin)
    }

    /// The origin that frames this page, where the browser says (`location.ancestorOrigins`).
    fn ancestor(window: &web_sys::Window) -> Option<String> {
        let list = js_sys::Reflect::get(&window.location(), &"ancestorOrigins".into()).ok()?;
        if list.is_undefined() || list.is_null() {
            return None;
        }
        let first = js_sys::Reflect::get(&list, &JsValue::from_f64(0.0)).ok()?;
        // An opaque-origin parent (a sandboxed page) is "null", which never names a parent.
        Some(first.as_string().unwrap_or_else(|| "null".into()))
    }
}

/// `<app>:opened` and the other messages the app sends beside `craft::web_host`'s own, in either
/// host mode: a `CustomEvent` on the canvas in page mode (which [`connect`] carries to a parent on
/// another origin), a message to the same-origin parent with `?host=parent`.
#[cfg(target_arch = "wasm32")]
pub fn post(app: &str, mode: craft::web_host::Mode, canvas: &web_sys::HtmlCanvasElement, kind: &str, fields: &[(&str, wasm_bindgen::JsValue)]) {
    use wasm_bindgen::JsValue;
    use web_sys::js_sys;
    let name = format!("{app}:{kind}");
    let detail = js_sys::Object::new();
    for (key, value) in fields {
        let _ = js_sys::Reflect::set(&detail, &JsValue::from_str(key), value);
    }
    let sent = match mode {
        craft::web_host::Mode::Page => {
            let init = web_sys::CustomEventInit::new();
            init.set_detail(&detail);
            web_sys::CustomEvent::new_with_event_init_dict(&name, &init).and_then(|e| canvas.dispatch_event(&e).map(|_| ()))
        }
        craft::web_host::Mode::Parent => {
            let _ = js_sys::Reflect::set(&detail, &"type".into(), &JsValue::from_str(&name));
            match web_sys::window().and_then(|w| Some((w.parent().ok().flatten()?, w.location().origin().ok()?))) {
                Some((parent, origin)) => parent.post_message(&detail, &origin),
                None => Ok(()),
            }
        }
    };
    if sent.is_err() {
        log::warn!("couldn't tell the host {name}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_origin_is_taken_as_the_browser_writes_it() {
        assert_eq!(parent_origin("https://ask.example.org").as_deref(), Some("https://ask.example.org"));
        assert_eq!(parent_origin("HTTPS://Ask.Example.ORG").as_deref(), Some("https://ask.example.org"));
        assert_eq!(parent_origin("http://localhost:5173").as_deref(), Some("http://localhost:5173"));
        assert_eq!(parent_origin("https://ask.example.org:443").as_deref(), Some("https://ask.example.org"), "the default port is not written");
        assert_eq!(parent_origin("http://host:80").as_deref(), Some("http://host"));
        assert_eq!(parent_origin("https://host:8443").as_deref(), Some("https://host:8443"));
        assert_eq!(parent_origin("http://[::1]:3000").as_deref(), Some("http://[::1]:3000"));
        assert_eq!(parent_origin("http://127.0.0.1:8080").as_deref(), Some("http://127.0.0.1:8080"));
    }

    #[test]
    fn anything_that_is_not_one_origin_is_refused() {
        for raw in [
            "",
            "null",
            "*",
            "https://",
            "https://host/",
            "https://host/path",
            "https://host?x=1",
            "https://host#x",
            "https://user@host",
            "https://user:pw@host",
            "https://*.example.org",
            "https://host:",
            "https://host:0",
            "https://host:65536",
            "https://host:12a",
            "ftp://host",
            "javascript://host",
            "file:///etc",
            "https://ho st",
            "https://host..org",
            "https://[]",
            "https://[::1]x",
            "//host",
            "host",
        ] {
            assert_eq!(parent_origin(raw), None, "{raw:?}");
        }
        assert_eq!(parent_origin(&format!("https://{}.org", "a".repeat(400))), None, "too long");
    }

    #[test]
    fn only_this_apps_host_messages_are_heard() {
        assert!(heard("deckcraft", "deckcraft:open"));
        assert!(heard("deckcraft", "deckcraft:saved"));
        assert!(heard("deckcraft", "deckcraft:handoff-done"));
        assert!(!heard("deckcraft", "deckcraft:save"), "the app's own kinds are not taken from the parent");
        assert!(!heard("deckcraft", "deckcraft:ready"));
        assert!(!heard("deckcraft", "wordcraft:open"), "another app's");
        assert!(!heard("deckcraft", "deckcraftopen"));
        assert!(!heard("deckcraft", "open"));
    }

    #[test]
    fn nothing_the_app_sends_is_taken_back_from_the_parent() {
        assert!(OUTGOING.contains(&"opened"), "the document-shown message");
        for kind in OUTGOING {
            assert!(!heard("deckcraft", &format!("deckcraft:{kind}")), "{kind} would echo");
        }
    }

    #[test]
    fn the_view_only_flag_locks_and_nothing_in_the_url_unlocks() {
        for query in [
            "?host=frame&origin=https%3A%2F%2Fask.example.org&viewOnly",
            "?viewOnly=1",
            "?viewOnly=0",
            "?viewOnly=false&x",
            "?a=1&viewOnly=",
            // Spelled with escapes or in another case, the key still locks.
            "?view%4Fnly",
            "?%76%69%65%77%4F%6E%6C%79=0",
            "?viewonly",
            "?VIEWONLY=1",
        ] {
            assert_eq!(view_only_requested(query), Ok(true), "{query}: any viewOnly asks for the lock");
        }
        for query in ["", "?", "?host=frame&origin=https%3A%2F%2Fa.example", "?author=viewOnly", "?xviewOnly=1", "#viewOnly", "?a=%ZZ"] {
            assert_eq!(view_only_requested(query), Ok(false), "{query}");
        }
        // A key that cannot be read could be the flag: the app does not start.
        for query in ["?view%4Fnly%", "?view%ZZnly", "?%FF%FEviewOnly", "?viewOnly%"] {
            assert!(view_only_requested(query).is_err(), "{query}");
        }
    }

    #[test]
    fn a_page_framed_by_another_origin_than_the_one_named_gets_no_bridge() {
        assert!(framed_by("https://ask.example.org", Some("https://ask.example.org")));
        assert!(!framed_by("https://ask.example.org", Some("https://evil.example")));
        assert!(!framed_by("https://ask.example.org", Some("null")), "an opaque-origin parent");
        assert!(framed_by("https://ask.example.org", None), "a browser that doesn't say: the message target still holds");
    }
}
