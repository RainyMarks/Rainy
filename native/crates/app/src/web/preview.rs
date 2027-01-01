//! The agent's preview window (`src/main/preview-browser.ts`): a WebView2 control the user does not see, in which the
//! agent opens the project's own server on this machine to read, use and photograph what it built.
//!
//! Only loopback addresses are opened, so the page never reaches a site the user is signed in to; the control keeps
//! nothing on disk and shares no cookies with the viewers.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::i18n::{self, Locale};
use super::{Options, WebView};

/// The page renders at this size; a page that reacts to width sees a desktop.
const WIDTH: i32 = 1280;
const HEIGHT: i32 = 800;
/// Longest a navigation may take before the command answers with what it has.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// Upper bound on `settleMs` requested by the model, preventing unbounded stalls.
const MAX_SETTLE_MS: u64 = 10_000;
/// Console messages and failed requests kept per page.
const EVENTS_KEPT: usize = 40;
/// Characters of page text one read returns.
const TEXT_LIMIT: usize = 8000;

fn valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn valid_localhost_subdomain(host: &str) -> bool {
    let Some(prefix) = host.strip_suffix(".localhost") else { return false };
    !prefix.is_empty()
        && prefix.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Whether `url` is an http(s) address strictly on this machine's loopback interface.
/// Rejects backslashes, whitespace/control chars, userinfo (`@`), malformed ports, and non-canonical IPs so
/// Chromium's WHATWG URL parser cannot disagree with this check (preventing backslash SSRF).
pub fn is_loopback_url(url: &str) -> bool {
    if url.is_empty() || url.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\') {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((inner, trailing)) = after_bracket.split_once(']') else { return false };
        if inner.contains('%') {
            return false;
        }
        if !trailing.is_empty() {
            let Some(port) = trailing.strip_prefix(':') else { return false };
            if !valid_port(port) {
                return false;
            }
        }
        return inner.parse::<std::net::Ipv6Addr>().ok() == Some(std::net::Ipv6Addr::LOCALHOST);
    }
    if authority.contains('[') || authority.contains(']') {
        return false;
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => {
            if port.contains(':') || !valid_port(port) {
                return false;
            }
            (host, Some(port))
        }
        None => (authority, None),
    };
    let _ = port;
    if host.is_empty() {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    lower == "localhost" || lower == "127.0.0.1" || valid_localhost_subdomain(&lower)
}

/// Whether a subresource/XHR/fetch request inside the preview is allowed to leave WebView2.
pub fn is_allowed_preview_resource(url: &str) -> bool {
    if is_loopback_url(url) || url == "about:blank" {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    lower.starts_with("data:") || lower.starts_with("blob:")
}

fn clamp_settle_ms(settle: Option<u64>, default: u64) -> u64 {
    settle.unwrap_or(default).min(MAX_SETTLE_MS)
}

/// Reads the page the way a text-only model can act on: its text and the elements it can click or type into.
fn read_script() -> String {
    format!(
        r#"(() => {{
  const visible = (element) => {{
    const rect = element.getBoundingClientRect()
    if (rect.width < 1 || rect.height < 1) return false
    const style = getComputedStyle(element)
    return style.visibility !== 'hidden' && style.display !== 'none' && Number(style.opacity) !== 0
  }}
  const label = (element) => (
    element.getAttribute('aria-label') || element.title || element.placeholder || element.value
    || (element.innerText || element.textContent || '').trim()
  ).replace(/\s+/g, ' ').slice(0, 80)
  const role = (element) => {{
    const explicit = element.getAttribute('role')
    if (explicit) return explicit
    const tag = element.tagName.toLowerCase()
    if (tag === 'a') return 'link'
    if (tag === 'button') return 'button'
    if (tag === 'select') return 'select'
    if (tag === 'textarea') return 'textbox'
    if (tag === 'input') return (element.type === 'checkbox' || element.type === 'radio' || element.type === 'submit' || element.type === 'button') ? element.type : 'textbox'
    return 'control'
  }}
  const nodes = [...document.querySelectorAll('a[href], button, input, select, textarea, [role="button"], [role="link"], [role="tab"], [role="checkbox"], [onclick]')]
  const elements = []
  for (const node of nodes) {{
    if (!visible(node)) continue
    const name = label(node)
    const line = role(node) + (name ? ' "' + name + '"' : '') + (node.disabled ? ' [disabled]' : '')
    if (!elements.includes(line)) elements.push(line)
    if (elements.length >= 60) break
  }}
  return {{ url: location.href, title: document.title, text: (document.body ? document.body.innerText : '').replace(/\n{{3,}}/g, '\n\n').trim().slice(0, {TEXT_LIMIT}), elements }}
}})()"#
    )
}

/// Finds an element by visible text, falling back to a CSS selector, and acts on it in the page.
fn act_script(action: &str, target: &str, value: &str) -> String {
    let (wanted, text, action) = (json!(target), json!(value), json!(action));
    format!(
        r#"(() => {{
    const wanted = {wanted}
    const lower = wanted.toLowerCase()
    const named = (element) => ((element.getAttribute('aria-label') || element.title || element.placeholder || element.name || element.innerText || element.textContent || '').trim().toLowerCase())
    const all = [...document.querySelectorAll('a[href], button, input, select, textarea, [role="button"], [role="link"], [role="tab"], [role="checkbox"], [onclick], label')]
    let found = all.find(element => named(element) === lower) ?? all.find(element => named(element).includes(lower))
    if (!found) {{ try {{ found = document.querySelector(wanted) ?? undefined }} catch (_invalidSelector) {{ found = undefined }} }}
    if (!found) return {{ error: 'no element matches ' + wanted }}
    if (found.tagName === 'LABEL' && found.control) found = found.control
    found.scrollIntoView({{ block: 'center' }})
    if ({action} === 'click') {{ found.focus?.(); found.click() }}
    else if ({action} === 'type') {{
      found.focus?.()
      const setter = Object.getOwnPropertyDescriptor(found.constructor.prototype, 'value')?.set
      if (setter) setter.call(found, {text}); else found.value = {text}
      found.dispatchEvent(new Event('input', {{ bubbles: true }}))
      found.dispatchEvent(new Event('change', {{ bubbles: true }}))
    }} else {{
      found.focus?.()
      for (const type of ['keydown', 'keypress', 'keyup']) {{
        found.dispatchEvent(new KeyboardEvent(type, {{ key: {text}, bubbles: true, cancelable: true }}))
      }}
      if ({text} === 'Enter' && found.form) found.form.requestSubmit?.()
    }}
    return {{ ok: true }}
  }})()"#
    )
}

/// The control and what its page reported.
#[derive(Default)]
struct Preview {
    /// A process-unique ID, even when the same Host closes and reopens a preview.
    generation: u64,
    view: Option<WebView>,
    folder: Option<PathBuf>,
    console: Rc<RefCell<VecDeque<String>>>,
    failed: Rc<RefCell<VecDeque<String>>>,
    /// Signals the end of the current navigation.
    loaded: Rc<RefCell<Option<async_channel::Sender<()>>>>,
}

static PREVIEW_SEQ: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static PREVIEWS: RefCell<HashMap<u64, Preview>> = RefCell::default();
}

/// A command must keep using the page it started on across every WebView2 callback.
/// Switching the foreground Host does not invalidate that Host's running preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Page {
    wire: u64,
    generation: u64,
}

impl Page {
    fn begin(wire: u64) -> Self {
        let generation = PREVIEW_SEQ.fetch_add(1, Ordering::Relaxed);
        PREVIEWS.with(|pages| {
            let mut pages = pages.borrow_mut();
            let slot = pages.entry(wire).or_default();
            // A creation still in progress owns its own callback queues. A replacement
            // must not receive console messages or a load signal from that creation.
            if slot.view.is_none() { *slot = Preview::default(); }
            slot.generation = generation;
        });
        Self { wire, generation }
    }

    fn current(wire: u64) -> Option<Self> {
        PREVIEWS.with(|pages| pages.borrow().get(&wire).map(|preview| Self { wire, generation: preview.generation }))
    }

    fn with<T>(self, read: impl FnOnce(&Preview) -> T) -> Option<T> {
        PREVIEWS.with(|pages| pages.borrow().get(&self.wire).filter(|p| p.generation == self.generation).map(read))
    }

    fn active(self) -> bool {
        Self::current(self.wire) == Some(self)
    }

    fn view(self) -> Option<WebView> {
        self.with(|p| p.view.clone()).flatten()
    }
}

/// Remove a preview profile directory; retries briefly off the UI thread while WebView2 releases file locks.
fn remove_profile_dir(folder: PathBuf) {
    if !folder.exists() {
        return;
    }
    if std::fs::remove_dir_all(&folder).is_ok() {
        return;
    }
    let _ = std::thread::Builder::new().name("preview-cleanup".into()).spawn(move || {
        for _ in 0..15 {
            std::thread::sleep(Duration::from_millis(200));
            if std::fs::remove_dir_all(&folder).is_ok() || !folder.exists() {
                break;
            }
        }
    });
}

/// Never sweep the temp directory. Another live Host or another Rainy window may own
/// a matching name, including while its WebView2 environment is still being created.
fn create_profile_dir() -> Result<PathBuf, String> {
    loop {
        let seq = PREVIEW_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rainy-preview-{}-{seq}", std::process::id()));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn push(list: &RefCell<VecDeque<String>>, line: String) {
    let mut list = list.borrow_mut();
    list.push_back(line);
    while list.len() > EVENTS_KEPT {
        list.pop_front();
    }
}

/// WebView2 asks every site for its icon by itself; a missing one is not the page's fault and is not reported.
fn site_icon(url: &str) -> bool {
    url.split(['?', '#']).next().is_some_and(|address| address.ends_with("/favicon.ico"))
}

fn error(text: String) -> Value {
    json!({ "error": text })
}

fn dispose(preview: Preview) {
    preview.loaded.borrow_mut().take();
    if let Some(view) = preview.view {
        view.close();
    }
    if let Some(folder) = preview.folder {
        super::webview::release_environment(&folder);
        remove_profile_dir(folder);
    }
}

/// Detach before calling COM: a callback re-entering the message loop must see a
/// closed page, and may itself ask to open a new one.
pub fn close_wire(wire: u64) {
    if let Some(preview) = PREVIEWS.with(|pages| pages.borrow_mut().remove(&wire)) {
        dispose(preview);
    }
}

pub fn close() {
    let pages = PREVIEWS.with(|pages| std::mem::take(&mut *pages.borrow_mut()));
    for preview in pages.into_values() { dispose(preview); }
}

/// Await one callback-style call.
async fn call<T: 'static>(start: impl FnOnce(Box<dyn FnOnce(T)>)) -> Option<T> {
    let (tx, rx) = async_channel::bounded(1);
    start(Box::new(move |value| drop(tx.try_send(value))));
    rx.recv().await.ok()
}

/// Carry out one command from the Host; the answer is what the page reports, or an error for the model.
pub async fn handle(wire: u64, command: Value, window: AnyWindowHandle, cx: &mut AsyncApp) -> Value {
    let action = command.get("action").and_then(Value::as_str).unwrap_or_default().to_owned();
    let text = |name: &str| command.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
    let settle = command.get("settleMs").and_then(Value::as_u64);
    if action == "close" {
        close_wire(wire);
        return json!({});
    }
    if action == "open" {
        let url = text("url");
        if !is_loopback_url(&url) {
            return error(i18n::text(Locale::current(), "native.previewLoopbackOnly").to_owned());
        }
        let page = Page::begin(wire);
        if let Err(message) = open(page, &url, window, cx).await {
            if page.active() { close_wire(wire); }
            return error(message);
        }
        return report(page, clamp_settle_ms(settle, 400), cx).await;
    }
    let Some((page, view)) = Page::current(wire).and_then(|page| Some((page, page.view()?))) else {
        return error(i18n::text(Locale::current(), "native.previewNoPage").to_owned());
    };
    match action.as_str() {
        "read" => report(page, 0, cx).await,
        "screenshot" => {
            let shot = call(|done| view.devtools("Page.captureScreenshot", r#"{"format":"png"}"#, done)).await;
            let mut answer = report(page, 0, cx).await;
            if !page.active() { return error(i18n::text(Locale::current(), "native.previewNoPage").to_owned()); }
            match shot {
                Some(Ok(json)) => {
                    let data = serde_json::from_str::<Value>(&json).ok().and_then(|value| value.get("data").and_then(Value::as_str).map(str::to_owned));
                    answer["image"] = json!(data);
                }
                Some(Err(message)) => answer["error"] = json!(message),
                None => answer["error"] = json!("the preview closed"),
            }
            answer
        }
        "click" | "type" | "press" => {
            let value = if action == "press" { command.get("key").and_then(Value::as_str).unwrap_or("Enter").to_owned() } else { text("text") };
            let script = act_script(&action, &text("target"), &value);
            let result = call(|done| view.execute(&script, done)).await;
            let failure = match result {
                Some(Ok(json)) => serde_json::from_str::<Value>(&json).ok().and_then(|value| value.get("error").and_then(Value::as_str).map(str::to_owned)),
                Some(Err(message)) => Some(message),
                None => Some("the preview closed".to_owned()),
            };
            match failure {
                Some(message) => {
                    let mut answer = report(page, 0, cx).await;
                    answer["error"] = json!(message);
                    answer
                }
                None => report(page, clamp_settle_ms(settle, 500), cx).await,
            }
        }
        other => error(format!("Unknown preview action: {other}")),
    }
}

/// Create the control on first use and load `url`, waiting for the page or the deadline.
async fn open(page: Page, url: &str, window: AnyWindowHandle, cx: &mut AsyncApp) -> Result<(), String> {
    if page.view().is_none() {
        let (console, failed, loaded) = page.with(|preview| {
            (preview.console.clone(), preview.failed.clone(), preview.loaded.clone())
        }).ok_or("The preview closed.")?;
        let blocked_nav = failed.clone();
        let blocked_res = failed.clone();
        let parent = window.update(cx, |_, window, _| super::hwnd(window)).ok().flatten().ok_or("No window for the preview.")?;
        let folder = create_profile_dir()?;
        let options = Options {
            folder: folder.clone(),
            private: true,
            background: (255, 255, 255),
            scripts_enabled: true,
            ipc_origin: None,
            script: None,
            on_message: None,
            // Only the first address is checked above; the page itself may then try to leave (a script, a redirect or
            // a link the model clicked). Any navigation off this machine is stopped here.
            allow: Some(Box::new(move |url| {
                let allowed = is_loopback_url(url) || url == "about:blank";
                if !allowed {
                    push(&blocked_nav, format!("{url}: {}", i18n::text(Locale::current(), "native.previewBlockedOffMachine")));
                }
                allowed
            })),
            // Subresources (fetch/XHR/img/script/iframe) are also restricted to loopback, data:, blob:, and about:blank.
            allow_resource: Some(Box::new(move |url| {
                let allowed = is_allowed_preview_resource(url);
                if !allowed {
                    push(&blocked_res, format!("{url}: {}", i18n::text(Locale::current(), "native.previewBlockedOffMachine")));
                }
                allowed
            })),
            on_new_window: None,
            on_shortcut: None,
        };
        let created = match call(|done| WebView::create(parent, options, done)).await {
            Some(Ok(view)) => view,
            Some(Err(err)) => {
                super::webview::release_environment(&folder);
                remove_profile_dir(folder);
                return Err(err);
            }
            None => {
                super::webview::release_environment(&folder);
                remove_profile_dir(folder);
                return Err("The preview could not start.".to_owned());
            }
        };
        if !page.active() {
            created.close();
            super::webview::release_environment(&folder);
            remove_profile_dir(folder);
            return Err("The preview closed.".to_owned());
        }
        // Laid out at desktop size outside the window's visible area: the page renders, nobody sees it.
        created.set_bounds(-WIDTH - 200, -HEIGHT - 200, WIDTH, HEIGHT);
        created.set_visible(true);
        listen(&created, console, failed, loaded);
        for domain in ["Page.enable", "Runtime.enable", "Log.enable", "Network.enable"] {
            let _ = call(|done| created.devtools(domain, "{}", done)).await;
            if !page.active() {
                created.close();
                super::webview::release_environment(&folder);
                remove_profile_dir(folder);
                return Err("The preview closed.".to_owned());
            }
        }
        // The control's pixels are physical, so on a scaled display the page would lay out narrower than a desktop;
        // fixing the CSS size and the pixel ratio also makes every screenshot WIDTH by HEIGHT.
        let metrics = json!({ "width": WIDTH, "height": HEIGHT, "deviceScaleFactor": 1, "mobile": false }).to_string();
        let _ = call(|done| created.devtools("Emulation.setDeviceMetricsOverride", &metrics, done)).await;
        let installed = PREVIEWS.with(|pages| {
            let mut pages = pages.borrow_mut();
            let Some(preview) = pages.get_mut(&page.wire).filter(|p| p.generation == page.generation) else { return false };
            preview.view = Some(created.clone());
            preview.folder = Some(folder.clone());
            true
        });
        if !installed {
            created.close();
            super::webview::release_environment(&folder);
            remove_profile_dir(folder);
            return Err("The preview closed.".to_owned());
        }
    }
    let view = page.view().ok_or("The preview closed.")?;
    let (loaded_tx, loaded_rx) = async_channel::bounded::<()>(1);
    page.with(|preview| {
        preview.console.borrow_mut().clear();
        preview.failed.borrow_mut().clear();
        *preview.loaded.borrow_mut() = Some(loaded_tx);
    }).ok_or("The preview closed.")?;
    view.navigate(url);
    let timer = cx.background_executor().timer(LOAD_TIMEOUT);
    futures_lite_race(loaded_rx, timer).await;
    if page.active() { Ok(()) } else { Err("The preview closed.".to_owned()) }
}

/// Wait for the page's load signal or the timer, whichever comes first.
async fn futures_lite_race(loaded: async_channel::Receiver<()>, timer: Task<()>) {
    let loaded = async move {
        let _ = loaded.recv().await;
    };
    smol_race(loaded, timer).await;
}

async fn smol_race(first: impl std::future::Future<Output = ()>, second: impl std::future::Future<Output = ()>) {
    use std::pin::pin;
    use std::task::Poll;
    let mut first = pin!(first);
    let mut second = pin!(second);
    std::future::poll_fn(|context| {
        if first.as_mut().poll(context).is_ready() || second.as_mut().poll(context).is_ready() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await
}

/// Console errors and warnings, failed and refused requests, and the end of each load, from the DevTools protocol.
fn listen(view: &WebView, console: Rc<RefCell<VecDeque<String>>>, failed: Rc<RefCell<VecDeque<String>>>, loaded: Rc<RefCell<Option<async_channel::Sender<()>>>>) {
    let requests: Rc<RefCell<HashMap<String, String>>> = Rc::default();
    view.on_devtools_event("Page.loadEventFired", move |_| {
        if let Some(loaded) = loaded.borrow_mut().take() {
            let _ = loaded.try_send(());
        }
    });
    let messages = console.clone();
    view.on_devtools_event("Runtime.consoleAPICalled", move |json| {
        let Ok(event) = serde_json::from_str::<Value>(&json) else { return };
        let level = match event["type"].as_str() {
            Some("error" | "assert") => "error",
            Some("warning") => "warn",
            _ => return,
        };
        let text: Vec<String> = event["args"].as_array().into_iter().flatten().map(|arg| arg["value"].as_str().map_or_else(|| arg["description"].as_str().unwrap_or_default().to_owned(), str::to_owned)).collect();
        let frame = &event["stackTrace"]["callFrames"][0];
        let source = frame["url"].as_str().filter(|url| !url.is_empty()).map(|url| format!(" ({url}:{})", frame["lineNumber"].as_u64().unwrap_or(0) + 1)).unwrap_or_default();
        push(&messages, format!("{level}: {}{source}", text.join(" ")));
    });
    let exceptions = console.clone();
    view.on_devtools_event("Runtime.exceptionThrown", move |json| {
        let Ok(event) = serde_json::from_str::<Value>(&json) else { return };
        let details = &event["exceptionDetails"];
        let text = details["exception"]["description"].as_str().or(details["text"].as_str()).unwrap_or("exception");
        let source = details["url"].as_str().filter(|url| !url.is_empty()).map(|url| format!(" ({url}:{})", details["lineNumber"].as_u64().unwrap_or(0) + 1)).unwrap_or_default();
        push(&exceptions, format!("error: {text}{source}"));
    });
    let logs = console;
    view.on_devtools_event("Log.entryAdded", move |json| {
        let Ok(event) = serde_json::from_str::<Value>(&json) else { return };
        let entry = &event["entry"];
        let level = match entry["level"].as_str() {
            Some("error") => "error",
            Some("warning") => "warn",
            _ => return,
        };
        let url = entry["url"].as_str().unwrap_or_default();
        if site_icon(url) {
            return;
        }
        let source = if url.is_empty() { String::new() } else { format!(" ({url})") };
        push(&logs, format!("{level}: {}{source}", entry["text"].as_str().unwrap_or_default()));
    });
    let sent = requests.clone();
    view.on_devtools_event("Network.requestWillBeSent", move |json| {
        let Ok(event) = serde_json::from_str::<Value>(&json) else { return };
        if let (Some(id), Some(url)) = (event["requestId"].as_str(), event["request"]["url"].as_str()) {
            let mut sent = sent.borrow_mut();
            if sent.len() > 2000 {
                sent.clear();
            }
            sent.insert(id.to_owned(), url.to_owned());
        }
    });
    let broken = failed.clone();
    view.on_devtools_event("Network.responseReceived", move |json| {
        let Ok(event) = serde_json::from_str::<Value>(&json) else { return };
        let status = event["response"]["status"].as_u64().unwrap_or(0);
        let url = event["response"]["url"].as_str().unwrap_or_default();
        // A request that answered 4xx or 5xx did not fail at the network level, but it is still a broken page.
        if status >= 400 && !site_icon(url) {
            push(&broken, format!("{url}: HTTP {status}"));
        }
    });
    view.on_devtools_event("Network.loadingFailed", move |json| {
        let Ok(event) = serde_json::from_str::<Value>(&json) else { return };
        if event["canceled"].as_bool() == Some(true) && event["blockedReason"].is_null() {
            return;
        }
        let url = event["requestId"].as_str().and_then(|id| requests.borrow().get(id).cloned()).unwrap_or_default();
        push(&failed, format!("{url}: {}", event["errorText"].as_str().unwrap_or("failed")));
    });
}

/// What the page shows now, after letting it settle.
async fn report(owner: Page, settle_ms: u64, cx: &mut AsyncApp) -> Value {
    if settle_ms > 0 {
        cx.background_executor().timer(Duration::from_millis(settle_ms)).await;
    }
    let Some(view) = owner.view() else { return error("the preview window closed".to_owned()) };
    let script = read_script();
    let page = match call(|done| view.execute(&script, done)).await {
        Some(Ok(json)) => serde_json::from_str::<Value>(&json).unwrap_or(Value::Null),
        Some(Err(message)) => return error(message),
        None => return error("the preview window closed".to_owned()),
    };
    let Some((console, failed)) = owner.with(|preview| {
        (Vec::from(preview.console.borrow().clone()), Vec::from(preview.failed.borrow().clone()))
    }) else { return error("the preview window closed".to_owned()); };
    json!({
        "url": page["url"], "title": page["title"], "text": page["text"], "elements": page["elements"],
        "console": console, "failed": failed,
    })
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn closing_one_host_invalidates_only_its_preview_and_its_pending_creation() {
        let first = Page::begin(11);
        let second = Page::begin(22);
        let stale_events = first.with(|p| p.console.clone()).unwrap();
        let (loaded, wait) = async_channel::bounded(1);
        first.with(|p| *p.loaded.borrow_mut() = Some(loaded)).unwrap();
        second.with(|p| push(&p.console, "other".to_owned())).unwrap();
        close_wire(11);
        assert!(wait.is_closed());
        let reopened = Page::begin(11);
        assert!(!first.active());
        assert!(second.active() && reopened.active());
        push(&stale_events, "late message".to_owned());
        assert!(reopened.with(|p| p.console.borrow().is_empty()).unwrap());
        assert_eq!(second.with(|p| p.console.borrow().len()), Some(1));
        let replacement = Page::begin(11);
        assert!(!reopened.active());
        assert!(replacement.active());
        close();
        assert!(!replacement.active() && !second.active());
    }

    #[test]
    fn loopback_only() {
        assert!(is_loopback_url("http://localhost:5173/"));
        assert!(is_loopback_url("http://127.0.0.1:8000/path?q=1"));
        assert!(is_loopback_url("https://[::1]:3000"));
        assert!(is_loopback_url("http://app.localhost"));
        assert!(!is_loopback_url("http://localhost.evil.com/"));
        assert!(!is_loopback_url("http://user@example.com"));
        assert!(!is_loopback_url("http://user@127.0.0.1/"));
        assert!(!is_loopback_url("http://user:pass@localhost:3000/"));
        // Backslash SSRF payloads where WHATWG parsers turn `\` into `/`.
        assert!(!is_loopback_url("http://attacker.example\\@127.0.0.1/secret"));
        assert!(!is_loopback_url("http://169.254.169.254\\@127.0.0.1/latest/meta-data"));
        assert!(!is_loopback_url("http://localhost\\evil"));
        // Non-canonical IP, zone-id, bad port, whitespace/control chars.
        assert!(!is_loopback_url("http://127.1/"));
        assert!(!is_loopback_url("http://0177.0.0.1/"));
        assert!(!is_loopback_url("http://2130706433/"));
        assert!(!is_loopback_url("http://[::1%25eth0]:3000/"));
        assert!(!is_loopback_url("http://localhost:0/"));
        assert!(!is_loopback_url("http://localhost:99999/"));
        assert!(!is_loopback_url("http://localhost:/"));
        assert!(!is_loopback_url("http://-bad.localhost/"));
        assert!(!is_loopback_url("http://localhost/ a"));
        assert!(!is_loopback_url("file:///C:/x"));
        assert!(!is_loopback_url("javascript:alert(1)"));
        assert!(is_allowed_preview_resource("http://127.0.0.1:5173/main.js"));
        assert!(is_allowed_preview_resource("data:image/png;base64,AA=="));
        assert!(is_allowed_preview_resource("blob:http://127.0.0.1:5173/id"));
        assert!(!is_allowed_preview_resource("https://attacker.example/exfil"));
        assert!(!is_allowed_preview_resource("http://attacker.example\\@127.0.0.1/exfil"));
        assert_eq!(clamp_settle_ms(Some(999_999), 400), MAX_SETTLE_MS);
        assert_eq!(clamp_settle_ms(None, 400), 400);
        assert!(site_icon("http://127.0.0.1:47400/favicon.ico"));
        assert!(site_icon("http://localhost:5173/favicon.ico?v=2"));
        assert!(!site_icon("http://localhost:5173/missing.json"));
    }
}
