//! Files shown in a page instead of, or next to, the text editor (`viewer-choice.ts`, `FileViewer.tsx`): PDF, Office
//! documents, media, shortcuts and Markdown, in WebView2 panes over the Host's own viewer page (`/?view=…`).

use gpui_kit::*;
use serde_json::{Value, json};

use crate::store::Store;
use crate::store::ide::split_key;
use crate::web::{Options, Shortcut, WebPane};

/// The viewer family of a file name (`idePreviewKind`).
pub fn preview_kind(path: &str) -> Option<&'static str> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let extension = name.rfind('.').filter(|dot| *dot > 0).map(|dot| name[dot + 1..].to_ascii_lowercase()).unwrap_or_default();
    let ext = extension.as_str();
    const WORD: [&str; 2] = ["docx", "dotx"];
    const SHEET: [&str; 8] = ["xlsx", "xlsm", "xltx", "xltm", "xlsb", "xls", "xlt", "ods"];
    // Macro-enabled Word/PowerPoint containers (`docm`, `dotm`, `pptm`, `ppsm`) are excluded from auto-preview.
    const OFFICE: [&str; 12] = ["pptx", "ppsx", "potx", "ppt", "pps", "pot", "odp", "dps", "doc", "dot", "wps", "odt"];
    const MACRO_OFFICE: [&str; 4] = ["docm", "dotm", "pptm", "ppsm"];
    if name.starts_with("~$") && (WORD.contains(&ext) || SHEET.contains(&ext) || OFFICE.contains(&ext) || MACRO_OFFICE.contains(&ext) || ext == "rtf") {
        return Some("office-lock");
    }
    Some(match ext {
        "svg" => "svg",
        "md" | "markdown" | "mdown" | "mkd" | "mdx" => "markdown",
        "png" | "apng" | "jpg" | "jpeg" | "jfif" | "gif" | "webp" | "bmp" | "ico" | "cur" | "avif" => "image",
        "mp3" | "wav" | "ogg" | "oga" | "opus" | "flac" | "m4a" | "aac" | "weba" => "audio",
        "mp4" | "m4v" | "webm" | "ogv" | "mov" | "mkv" => "video",
        "pdf" => "pdf",
        "lnk" => "shortcut",
        _ if WORD.contains(&ext) => "word",
        _ if SHEET.contains(&ext) => "sheet",
        _ if OFFICE.contains(&ext) => "office",
        _ => return None,
    })
}

/// The page a tab shows, and whether the text editor stays beside it (`chooseViewer`); `None` is the native editor or
/// read-only notice. `reason` is why the Host returned no editable text; `view` the tab's chosen view. Every file can be
/// shown as hex; binary files without a viewer are.
pub fn page_view(path: &str, reason: Option<&str>, view: Option<&str>) -> Option<(&'static str, bool)> {
    let kind = preview_kind(path);
    if view == Some("hex") {
        return Some(("hex", false));
    }
    match reason {
        Some("media") => match kind {
            Some("svg" | "markdown") | None => Some(("hex", false)),
            Some(kind) => Some((kind, false)),
        },
        Some("binary") => Some(("hex", false)),
        None if kind == Some("markdown") => match view {
            Some("source") => None,
            Some("preview") => Some(("markdown", false)),
            Some("split") => Some(("markdown", true)),
            _ => Some(("markdown-rich", false)),
        },
        None if kind == Some("svg") => match view {
            Some("source") => None,
            Some("split") => Some(("svg", true)),
            _ => Some(("svg", false)),
        },
        _ => None,
    }
}

/// Pages that show the editor's current text, which the workbench hands them, rather than the file's bytes.
pub fn shows_text(kind: &str) -> bool {
    kind.starts_with("markdown") || kind == "svg"
}

/// The tab views Markdown offers, with their labels and what the tab stores for them.
pub const MARKDOWN_VIEWS: [(&str, Option<&str>); 4] =
    [("viewers.viewRich", None), ("viewers.viewSource", Some("source")), ("viewers.viewPreview", Some("preview")), ("viewers.viewSplit", Some("split"))];

/// The tab views of an SVG file: the picture by default, its source, or both.
pub const SVG_VIEWS: [(&str, Option<&str>); 3] = [("viewers.viewPreview", None), ("viewers.viewSource", Some("source")), ("viewers.viewSplit", Some("split"))];

use rainy_carrier::text::percent_encode as encode;

/// The file handle in a standalone tab key takes the place of a workspace, never of a mounted root.
/// A handle that expired on reconnect cannot fall back to the project open behind the viewer.
pub(super) fn location<'a>(
    key: &'a str,
    workspace: Option<&'a str>,
    single: Option<&'a rainy_protocol::SingleFileHandle>,
) -> Option<(&'a str, &'a str)> {
    match single {
        Some(file) => Some((&file.workspace_id, &file.path)),
        None if split_key(key).0.is_some_and(|id| id.starts_with("file:")) => None,
        None => Some((workspace?, key)),
    }
}

/// The address a pane opens: the Host's launch address, which sets the session cookie and lands on the viewer page.
/// `back` tells a hex page that the tab has another view to return to.
#[allow(clippy::too_many_arguments)]
pub fn viewer_url(launch: &str, viewer: &str, key: &str, workspace_id: &str, bytes: u64, version: &str, host_path: Option<&str>, back: bool) -> String {
    let (root, path) = split_key(key);
    let mut page = format!("/?view={viewer}&workspace={}&path={}&bytes={bytes}&version={}", encode(workspace_id), encode(path), encode(version));
    if let Some(root) = root {
        page.push_str(&format!("&root={}", encode(root)));
    }
    if let Some(host_path) = host_path {
        page.push_str(&format!("&hostPath={}", encode(host_path)));
    }
    if back {
        page.push_str("&back=1");
    }
    format!("{launch}&next={}", encode(&page))
}

/// Combinations the workbench keeps while a page of `kind` has the keyboard, and the action each one runs.
pub fn shortcut_action(shortcut: Shortcut, kind: &str) -> Option<Box<dyn Action>> {
    use crate::ui::ide::*;
    const VK_OEM_COMMA: u32 = 0xBC;
    const VK_OEM_3: u32 = 0xC0;
    const VK_OEM_2: u32 = 0xBF;
    const VK_F1: u32 = 0x70;
    const VK_F8: u32 = 0x77;
    const VK_F9: u32 = 0x78;
    const VK_V: u32 = 0x56;
    // Typora's keys for the rich editor: F8 focus mode, F9 typewriter mode, Ctrl+/ source.
    match (shortcut.ctrl, shortcut.shift, shortcut.alt, shortcut.key) {
        (false, false, false, VK_F1) => return Some(Box::new(CommandPalette)),
        (false, false, false, VK_F8) => return Some(Box::new(MarkdownFocus)),
        (false, false, false, VK_F9) => return Some(Box::new(MarkdownTypewriter)),
        (true, false, false, VK_OEM_2) => return Some(Box::new(MarkdownSource)),
        // The preview, as in the source editor; other pages keep Ctrl+Shift+V for pasting plain text.
        (true, true, false, VK_V) if kind.starts_with("markdown") => return Some(Box::new(MarkdownPreview)),
        _ => {}
    }
    if !shortcut.ctrl {
        return None;
    }
    let letter = char::from_u32(shortcut.key).filter(char::is_ascii_uppercase);
    Some(match (shortcut.shift, shortcut.alt, letter, shortcut.key) {
        (false, false, Some('W'), _) => Box::new(CloseFile),
        (false, false, Some('P'), _) | (false, true, Some('P'), _) => Box::new(QuickOpen),
        (true, false, Some('P'), _) => Box::new(CommandPalette),
        (true, false, Some('F'), _) => Box::new(FindInFiles),
        // The rich editor keeps Typora's Ctrl+Shift+H, highlight.
        (true, false, Some('H'), _) if kind != "markdown-rich" => Box::new(ReplaceInFiles),
        (true, false, Some('E'), _) => Box::new(ShowExplorer),
        (true, false, Some('G'), _) => Box::new(ShowSourceControl),
        (false, false, Some('O'), _) | (false, true, Some('O'), _) => Box::new(OpenFolder),
        (true, false, Some('O'), _) => Box::new(OpenFile),
        (false, true, Some('N'), _) => Box::new(NewChat),
        (true, false, Some('A'), _) => Box::new(crate::ui::agent::ToggleMode),
        (false, false, None, VK_OEM_3) => Box::new(ToggleTerminal),
        (false, false, None, VK_OEM_COMMA) => Box::new(OpenSettings),
        _ => return None,
    })
}

/// Key sequences a page reports instead of a single key, because the second key reaches only the page: the preview's
/// Ctrl+K V (VS Code's preview to the side). The rich editor keeps Ctrl+K for a link, as Typora does.
pub fn chord_action(keys: &str, kind: &str) -> Option<Box<dyn Action>> {
    match keys {
        "ctrl-k v" if kind == "markdown" => Some(Box::new(crate::ui::ide::MarkdownSplit)),
        _ => None,
    }
}

/// Open a link a page asked for: web links in the browser, `mailto:` in the mail program, and project paths in the
/// editor (`ui::open_link`).
pub fn open_page_link(url: &str, window: &mut Window, cx: &mut App) {
    if is_mail_link(url) {
        cx.open_url(url);
    } else {
        crate::ui::open_link(url, window, cx);
    }
}

pub(super) fn is_external_link(url: &str) -> bool {
    is_mail_link(url) || url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
}

/// A `mailto:` link with an address and nothing that could run a command line.
fn is_mail_link(url: &str) -> bool {
    url.get(..7).is_some_and(|scheme| scheme.eq_ignore_ascii_case("mailto:")) && url.len() > 7 && !url.chars().any(|c| c.is_control() || c == '"')
}

/// What the viewer page asks the workbench to do.
pub enum PageRequest {
    Ready,
    Change(String),
    Save,
    OpenUrl(String),
    OpenFile { path: String, root: Option<String>, line: Option<u64> },
    Call { id: u64, name: String, params: Value },
    /// The heading at the top of the rich editor, in outline order; -1 above the first.
    Outline(i64),
    /// Something to tell the user, such as where an export went.
    Notice { error: bool, text: String },
    /// An image for the AI composer, as the page encoded it; the composer reads its type from the bytes.
    Attach { name: String, bytes: Vec<u8> },
    /// Show the tab in another view (`hex`, or `source` for a document too large for the rich view), or in its default
    /// one.
    View(Option<String>),
    /// The file changed on disk while the page read it; read it again.
    Reload,
    /// A key sequence pressed in the page ([`chord_action`]), such as `ctrl-k v`.
    Chord(String),
}

/// Whether the composer accepts an image of this type from a page.
fn attach_mime(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/webp" | "image/gif")
}

pub fn parse_message(text: &str) -> Option<PageRequest> {
    let value: Value = serde_json::from_str(text).ok()?;
    Some(match value["type"].as_str()? {
        "ready" => PageRequest::Ready,
        "change" => PageRequest::Change(value["text"].as_str()?.to_owned()),
        "save" => PageRequest::Save,
        "open-url" => PageRequest::OpenUrl(value["url"].as_str()?.to_owned()),
        "open-file" => PageRequest::OpenFile {
            path: value["path"].as_str()?.to_owned(),
            root: value["rootId"].as_str().map(str::to_owned),
            line: value["line"].as_u64(),
        },
        "request" => PageRequest::Call { id: value["id"].as_u64()?, name: value["name"].as_str()?.to_owned(), params: value["params"].clone() },
        "outline" => PageRequest::Outline(value["index"].as_i64()?),
        "notice" => PageRequest::Notice { error: value["tone"] == "error", text: value["text"].as_str()?.to_owned() },
        "attach" => {
            use base64::Engine as _;
            if !attach_mime(value["mime"].as_str()?) {
                return None;
            }
            let bytes = base64::engine::general_purpose::STANDARD.decode(value["base64"].as_str()?).ok()?;
            PageRequest::Attach { name: value["name"].as_str()?.to_owned(), bytes }
        }
        "view" => match &value["view"] {
            Value::Null => PageRequest::View(None),
            Value::String(view) if view == "hex" || view == "source" => PageRequest::View(Some(view.clone())),
            _ => return None,
        },
        "reload" => PageRequest::Reload,
        "chord" => PageRequest::Chord(value["keys"].as_str()?.to_owned()),
        _ => return None,
    })
}

/// The script that hands the page the file's current text.
pub fn set_text_script(text: &str, version: &str) -> String {
    format!("window.__rainyViewer && window.__rainyViewer.setText({}, {})", json!(text), json!(version))
}

/// The script that scrolls the rich editor to a heading.
pub fn reveal_heading_script(index: usize) -> String {
    format!("window.__rainyViewer && window.__rainyViewer.revealHeading({index})")
}

/// The script that exports the document as `pdf` or `html`.
pub fn export_script(format: &str) -> String {
    format!("window.__rainyViewer && window.__rainyViewer.exportDocument({})", json!(format))
}

/// The script that answers one of the page's requests.
pub fn resolve_script(id: u64, result: &Value) -> String {
    format!("window.__rainyViewer && window.__rainyViewer.resolve({id}, {result})")
}

/// Extract the exact loopback Host origin (`http://127.0.0.1:<port>`) from a Host URL.
pub fn exact_host_origin(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let port_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let port_str = &rest[..port_end];
    let port: u16 = port_str.parse().ok().filter(|p| *p > 0)?;
    Some(format!("http://127.0.0.1:{port}"))
}

/// Whether a viewer WebPane is permitted to navigate to `url`: only the exact active Host origin or `about:blank`.
pub fn is_allowed_viewer_url(url: &str, host_origin: Option<&str>) -> bool {
    if url == "about:blank" {
        return true;
    }
    let Some(origin) = host_origin else {
        return false;
    };
    crate::web::webview::matches_origin(url, origin)
}

/// A pane for one file view.
pub fn create_pane(url: String, kind: &'static str, window: &mut Window, cx: &mut App) -> Entity<WebPane> {
    let store = Store::global(cx);
    let folder = store.read(cx).paths.user_data.join("WebView2");
    let host_origin = store.read(cx).launch_url().and_then(|launch| exact_host_origin(&launch)).or_else(|| exact_host_origin(&url));
    let background = crate::web::background(gpui_kit::component::ActiveTheme::theme(cx).background);
    cx.new(|cx| {
        let allowed_origin = host_origin.clone();
        let options = Options {
            folder,
            private: false,
            background,
            scripts_enabled: true,
            ipc_origin: host_origin,
            script: None,
            on_message: None,
            // Restrict navigation strictly to the active Host's exact origin and `about:blank` (no `data:`, `blob:`, or other localhost ports).
            allow: Some(Box::new(move |address| is_allowed_viewer_url(address, allowed_origin.as_deref()))),
            allow_resource: None,
            on_new_window: None,
            on_shortcut: Some(Box::new(move |shortcut| shortcut_action(shortcut, kind).is_some())),
        };
        WebPane::new(url, options, window, cx)
    })
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn viewer_file_and_folder_shortcuts_are_distinct() {
        let open = Shortcut { key: u32::from('O'), ctrl: true, shift: false, alt: false };
        assert_eq!(shortcut_action(open, "pdf").map(|a| a.name()), Some("rainy::OpenFolder"));
        assert_eq!(shortcut_action(Shortcut { shift: true, ..open }, "markdown-rich").map(|a| a.name()), Some("rainy::OpenFile"));
    }

    #[test]
    fn single_file_location_does_not_expose_its_parent_or_the_open_project() {
        let handle = rainy_protocol::SingleFileHandle {
            workspace_id: "file:123".into(),
            path: "notes #1.md".into(),
            absolute_path: "/private/notes #1.md".into(),
        };
        let key = crate::store::ide::root_key(Some(&handle.workspace_id), &handle.path);
        for workspace in [None, Some("other")] {
            let (id, path) = location(&key, workspace, Some(&handle)).unwrap();
            assert_eq!((id, path), ("file:123", "notes #1.md"));
            let url = viewer_url("http://127.0.0.1:1/launch?t=x", "markdown", path, id, 42, "v1", None, false);
            assert!(!url.contains("root") && !url.contains("other") && !url.contains("private"));
            assert!(location(&key, workspace, None).is_none());
        }
        let attached = crate::store::ide::root_key(Some("r"), "notes.md");
        assert_eq!(location(&attached, Some("other"), None), Some(("other", attached.as_str())));
        assert!(!is_external_link("README.md"));
        assert!(!is_external_link("file:///notes.md"));
        assert!(is_external_link("HTTPS://example.org"));
    }

    #[test]
    fn markdown_pages_keep_the_preview_key() {
        let paste_plain = Shortcut { key: 0x56, ctrl: true, shift: true, alt: false };
        let name = |kind: &str| shortcut_action(paste_plain, kind).map(|action| action.name());
        assert_eq!(name("markdown-rich"), Some("rainy::MarkdownPreview"));
        assert_eq!(name("markdown"), Some("rainy::MarkdownPreview"));
        assert_eq!(name("pdf"), None);
        assert_eq!(name("map"), None);
        let highlight = Shortcut { key: u32::from(b'H'), ..paste_plain };
        assert!(shortcut_action(highlight, "markdown-rich").is_none());
        assert_eq!(shortcut_action(highlight, "pdf").map(|action| action.name()), Some("rainy::ReplaceInFiles"));
        // Ctrl+V itself stays with every page.
        assert!(shortcut_action(Shortcut { shift: false, ..paste_plain }, "markdown-rich").is_none());
    }

    #[test]
    fn views_of_files() {
        assert_eq!(page_view("a.png", Some("media"), None), Some(("image", false)));
        assert_eq!(page_view("a.avif", Some("media"), None), Some(("image", false)));
        assert_eq!(page_view("a.svg", None, None), Some(("svg", false)));
        assert_eq!(page_view("a.svg", None, Some("source")), None);
        assert_eq!(page_view("a.svg", None, Some("split")), Some(("svg", true)));
        assert_eq!(page_view("a.bin", Some("binary"), None), Some(("hex", false)));
        assert_eq!(page_view("a.mp4", Some("media"), Some("hex")), Some(("hex", false)));
        assert_eq!(page_view("a.log", Some("too-large"), None), None);
        assert_eq!(page_view("a.md", None, Some("rich")), Some(("markdown-rich", false)));
        assert_eq!(page_view("a.md", None, Some("hex")), Some(("hex", false)));
        assert!(shows_text("svg") && shows_text("markdown-rich") && !shows_text("hex"));
    }

    #[test]
    fn the_preview_reports_ctrl_k_v() {
        assert!(matches!(parse_message(r#"{"type":"chord","keys":"ctrl-k v"}"#), Some(PageRequest::Chord(keys)) if keys == "ctrl-k v"));
        assert!(parse_message(r#"{"type":"chord"}"#).is_none());
        assert_eq!(chord_action("ctrl-k v", "markdown").map(|action| action.name()), Some("rainy::MarkdownSplit"));
        // The rich editor keeps Ctrl+K for links; other pages have no such keys.
        assert!(chord_action("ctrl-k v", "markdown-rich").is_none());
        assert!(chord_action("ctrl-k v", "pdf").is_none());
        assert!(chord_action("ctrl-k x", "markdown").is_none());
    }

    #[test]
    fn mail_links_open_in_the_mail_program() {
        assert!(is_mail_link("mailto:someone@example.com"));
        assert!(is_mail_link("MAILTO:someone@example.com?subject=Hi"));
        assert!(!is_mail_link("mailto:"));
        assert!(!is_mail_link("mailto:a@b.c\" /c calc"));
        assert!(!is_mail_link("https://example.com"));
        assert!(!is_mail_link("邮件:x"));
    }

    #[test]
    fn page_messages() {
        assert!(matches!(parse_message(r#"{"type":"view","view":"hex"}"#), Some(PageRequest::View(Some(view))) if view == "hex"));
        assert!(matches!(parse_message(r#"{"type":"view","view":null}"#), Some(PageRequest::View(None))));
        // A document too large for the rich view asks for its source.
        assert!(matches!(parse_message(r#"{"type":"view","view":"source"}"#), Some(PageRequest::View(Some(view))) if view == "source"));
        assert!(parse_message(r#"{"type":"view","view":"split"}"#).is_none());
        assert!(matches!(parse_message(r#"{"type":"reload"}"#), Some(PageRequest::Reload)));
        let attach = parse_message(r#"{"type":"attach","name":"a.png","mime":"image/png","base64":"AAEC"}"#);
        assert!(matches!(attach, Some(PageRequest::Attach { bytes, .. }) if bytes == [0, 1, 2]));
        assert!(parse_message(r#"{"type":"attach","name":"a.svg","mime":"image/svg+xml","base64":"AAEC"}"#).is_none());
        assert!(viewer_url("http://127.0.0.1:1/launch?t=x", "hex", "a.bin", "w", 3, "v1", None, true).contains(&encode("&back=1")));
    }

    #[test]
    fn viewer_navigation_allowlist_is_exact_origin_only() {
        let origin = exact_host_origin("http://127.0.0.1:47400/?token=abc&next=%2F").expect("valid host origin");
        assert_eq!(origin, "http://127.0.0.1:47400");
        assert!(exact_host_origin("http://127.0.0.1:0/").is_none());
        assert!(exact_host_origin("http://127.0.0.1:99999/").is_none());
        assert!(exact_host_origin("http://localhost:47400/").is_none());
        assert!(exact_host_origin("https://127.0.0.1:47400/").is_none());

        assert!(is_allowed_viewer_url("about:blank", Some(&origin)));
        assert!(is_allowed_viewer_url("http://127.0.0.1:47400/?view=pdf", Some(&origin)));
        assert!(is_allowed_viewer_url("http://127.0.0.1:47400/rainy/ide/raw?w=1", Some(&origin)));
        assert!(!is_allowed_viewer_url("about:srcdoc", Some(&origin)));
        assert!(!is_allowed_viewer_url("data:text/html,<script>alert(1)</script>", Some(&origin)));
        assert!(!is_allowed_viewer_url("blob:http://127.0.0.1:47400/1234", Some(&origin)));
        assert!(!is_allowed_viewer_url("http://127.0.0.1:47401/", Some(&origin)));
        assert!(!is_allowed_viewer_url("http://127.0.0.1:474000/", Some(&origin)));
        assert!(!is_allowed_viewer_url("http://127.0.0.1:47400@evil.example/", Some(&origin)));
        assert!(!is_allowed_viewer_url("file:///C:/Windows/win.ini", Some(&origin)));
        assert!(!is_allowed_viewer_url("http://127.0.0.1:47400/", None));
    }
}
