//! What the app needs from the browser: the location and history, `localStorage`, the clock,
//! the document title and file downloads.
//!
//! Native builds exist for tests, so there everything lives in memory: storage is a map and
//! history is a stack.

use chrono::{DateTime, Utc};
use futures_channel::mpsc;

/// The wall clock.
pub fn now() -> DateTime<Utc> {
    let since_epoch = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .unwrap_or_default();
    DateTime::from_timestamp_micros(since_epoch.as_micros() as i64).unwrap_or_default()
}

/// The browser's offset from UTC now.
pub fn local_offset() -> chrono::FixedOffset {
    chrono::FixedOffset::east_opt(imp::offset_seconds())
        .unwrap_or(chrono::FixedOffset::east_opt(0).unwrap())
}

#[cfg(target_family = "wasm")]
mod imp {
    use futures_channel::mpsc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::Closure;

    pub fn offset_seconds() -> i32 {
        // `getTimezoneOffset` is UTC minus local, in minutes.
        -(js_sys::Date::new_0().get_timezone_offset() as i32) * 60
    }

    fn window() -> web_sys::Window {
        web_sys::window().expect("the app runs in a browser window")
    }

    fn storage() -> Option<web_sys::Storage> {
        window().local_storage().ok().flatten()
    }

    pub fn load(key: &str) -> Option<String> {
        storage()?.get_item(key).ok().flatten()
    }

    pub fn save(key: &str, value: &str) {
        if let Some(storage) = storage() {
            let _ = storage.set_item(key, value);
        }
    }

    pub fn remove(key: &str) {
        if let Some(storage) = storage() {
            let _ = storage.remove_item(key);
        }
    }

    pub fn location() -> String {
        let location = window().location();
        let part = |r: Result<String, _>| r.unwrap_or_default();
        format!(
            "{}{}{}",
            part(location.pathname()),
            part(location.search()),
            part(location.hash())
        )
    }

    pub fn origin() -> String {
        window().location().origin().unwrap_or_default()
    }

    fn history() -> Option<web_sys::History> {
        window().history().ok()
    }

    pub fn push(location: &str) {
        if let Some(history) = history() {
            let _ = history.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(location));
        }
    }

    pub fn replace(location: &str) {
        if let Some(history) = history() {
            let _ =
                history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(location));
        }
    }

    pub fn open(url: &str) {
        let _ = window().location().assign(url);
    }

    pub fn on_pop(tx: mpsc::UnboundedSender<String>) {
        let handler = Closure::<dyn FnMut(web_sys::PopStateEvent)>::new(move |_| {
            let _ = tx.unbounded_send(location());
        });
        window().set_onpopstate(Some(handler.as_ref().unchecked_ref()));
        // The listener lives as long as the page.
        handler.forget();
    }

    pub fn set_title(title: &str) {
        if let Some(document) = window().document() {
            document.set_title(title);
        }
    }

    pub fn download(name: &str, text: &str) {
        let parts = js_sys::Array::of1(&wasm_bindgen::JsValue::from_str(text));
        let options = web_sys::BlobPropertyBag::new();
        options.set_type("text/plain;charset=utf-8");
        let Ok(blob) = web_sys::Blob::new_with_str_sequence_and_options(&parts, &options) else {
            return;
        };
        let Ok(url) = web_sys::Url::create_object_url_with_blob(&blob) else {
            return;
        };
        let anchor = window()
            .document()
            .and_then(|d| d.create_element("a").ok())
            .and_then(|e| e.dyn_into::<web_sys::HtmlAnchorElement>().ok());
        if let Some(anchor) = anchor {
            anchor.set_href(&url);
            anchor.set_download(name);
            anchor.click();
        }
        let _ = web_sys::Url::revoke_object_url(&url);
    }
}

#[cfg(not(target_family = "wasm"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use futures_channel::mpsc;

    thread_local! {
        static STORAGE: RefCell<HashMap<String, String>> = RefCell::default();
        static HISTORY: RefCell<Vec<String>> = RefCell::new(vec!["/".to_string()]);
        static OPENED: RefCell<Vec<String>> = RefCell::default();
    }

    pub fn offset_seconds() -> i32 {
        0
    }

    pub fn load(key: &str) -> Option<String> {
        STORAGE.with_borrow(|s| s.get(key).cloned())
    }

    pub fn save(key: &str, value: &str) {
        STORAGE.with_borrow_mut(|s| s.insert(key.to_string(), value.to_string()));
    }

    pub fn remove(key: &str) {
        STORAGE.with_borrow_mut(|s| s.remove(key));
    }

    pub fn location() -> String {
        HISTORY.with_borrow(|h| h.last().cloned().unwrap_or_default())
    }

    pub fn origin() -> String {
        "http://127.0.0.1:8420".to_string()
    }

    pub fn push(location: &str) {
        HISTORY.with_borrow_mut(|h| h.push(location.to_string()));
    }

    pub fn replace(location: &str) {
        HISTORY.with_borrow_mut(|h| {
            h.pop();
            h.push(location.to_string());
        });
    }

    pub fn open(url: &str) {
        OPENED.with_borrow_mut(|o| o.push(url.to_string()));
    }

    pub fn opened() -> Vec<String> {
        OPENED.with_borrow(Clone::clone)
    }

    pub fn on_pop(_tx: mpsc::UnboundedSender<String>) {}

    pub fn set_title(_title: &str) {}

    pub fn download(_name: &str, _text: &str) {}
}

/// The value stored under `key` in `localStorage`.
pub fn load(key: &str) -> Option<String> {
    imp::load(key)
}

/// Stores `value` under `key` in `localStorage`. Failures, such as a full or disabled store,
/// are ignored: preferences are a convenience.
pub fn save(key: &str, value: &str) {
    imp::save(key, value);
}

/// Removes `key` from `localStorage`.
pub fn remove(key: &str) {
    imp::remove(key);
}

/// The current location: path, query and fragment.
pub fn location() -> String {
    imp::location()
}

/// The page's origin, such as `https://ci.example.com`, which is the default API URL.
pub fn origin() -> String {
    imp::origin()
}

/// Adds `location` to the history and shows it in the URL bar.
pub fn push(location: &str) {
    imp::push(location);
}

/// Shows `location` in the URL bar in place of the current entry.
pub fn replace(location: &str) {
    imp::replace(location);
}

/// Leaves the app for `url`, such as an identity provider's sign-in page.
pub fn open(url: &str) {
    imp::open(url);
}

/// The URLs [`open`] was asked for, in tests.
#[cfg(not(target_family = "wasm"))]
pub fn opened() -> Vec<String> {
    imp::opened()
}

/// The locations the user moves to with back and forward.
pub fn pops() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded();
    imp::on_pop(tx);
    rx
}

/// Sets the browser tab's title.
pub fn set_title(title: &str) {
    imp::set_title(title);
}

/// Offers `text` to the user as a file named `name`.
pub fn download(name: &str, text: &str) {
    imp::download(name, text);
}
