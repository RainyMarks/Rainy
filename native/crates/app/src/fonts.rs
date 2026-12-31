//! Fonts for the interface and for code beyond Windows' own (Settings → Appearance). Popular open-source fonts are
//! downloaded when chosen, from Rainy's `fonts-v1` release with their size and SHA-256 checked, kept in
//! `<user data>\fonts` and loaded only while a preference names them, so the installer carries none of them.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui_kit::*;
use rainy_carrier::ExecutionTarget;
use rainy_carrier::download::{self, Digest, DownloadError, Expected, Options, Proxy};
use rainy_protocol::prefs::UiPreferences;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::i18n::Locale;
use crate::store::Store;

const RELEASE: &str = "https://github.com/RainyMarks/Rainy/releases/download/fonts-v1/";
const MASKED_PROXY_PASSWORD: &str = "***";
pub const DEFAULT_CODE_FONT: &str = "Cascadia Mono";
const FALLBACK_CODE_FONTS: [&str; 2] = ["Consolas", "Courier New"];

/// Which preference a font is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Use {
    Ui,
    Code,
}

impl Use {
    pub fn pref(self) -> &'static str {
        match self {
            Use::Ui => "uiFont",
            Use::Code => "codeFont",
        }
    }
}

/// A font file Rainy downloads.
pub struct FontFile {
    pub name: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// A font the settings offer: its family (empty for Rainy's default), any localized Windows family aliases DirectWrite
/// may enumerate instead of the English name, its display names, and the file to download unless Windows has it.
pub struct Choice {
    pub family: &'static str,
    pub aliases: &'static [&'static str],
    pub zh: &'static str,
    pub en: &'static str,
    pub used: Use,
    pub file: Option<FontFile>,
}

const fn system(family: &'static str, aliases: &'static [&'static str], zh: &'static str, en: &'static str, used: Use) -> Choice {
    Choice { family, aliases, zh, en, used, file: None }
}

const fn download(family: &'static str, zh: &'static str, en: &'static str, used: Use, name: &'static str, bytes: u64, sha256: &'static str) -> Choice {
    Choice { family, aliases: &[], zh, en, used, file: Some(FontFile { name, bytes, sha256 }) }
}

/// The fonts offered, in menu order: Windows' own first. All downloaded ones are under the SIL Open Font License.
pub const CHOICES: [Choice; 14] = [
    system("", &[], "默认（Segoe UI，中文用微软雅黑）", "Default (Segoe UI)", Use::Ui),
    system("Microsoft YaHei UI", &["微软雅黑 UI"], "微软雅黑", "Microsoft YaHei", Use::Ui),
    system("DengXian", &["等线"], "等线", "DengXian", Use::Ui),
    download("Inter", "Inter", "Inter", Use::Ui, "Inter.ttf", 876_576, "29160a80ff49ddcab2c97711247e08b1fab27a484a329ce8b813d820dc559031"),
    download("Geist", "Geist", "Geist", Use::Ui, "Geist.ttf", 169_056, "73894e0448cae90a92b6c2f8732b7bb9acb7b94c418bff559dad4a18e1de9659"),
    download("Noto Sans SC", "思源黑体", "Noto Sans SC", Use::Ui, "NotoSansSC.ttf", 17_772_300, "a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da"),
    download("LXGW WenKai", "霞鹜文楷", "LXGW WenKai", Use::Ui, "LXGWWenKai.ttf", 25_928_940, "2d73eea94ad808999d90c0000c239a84a33b09d4bc6ab6c5b8bbf1eda8a7fc8b"),
    system("", &[], "默认（Cascadia Mono）", "Default (Cascadia Mono)", Use::Code),
    system("Consolas", &[], "Consolas", "Consolas", Use::Code),
    system("Cascadia Code", &[], "Cascadia Code（连字）", "Cascadia Code (ligatures)", Use::Code),
    download("JetBrains Mono", "JetBrains Mono", "JetBrains Mono", Use::Code, "JetBrainsMono.ttf", 187_208, "48715a42ec242c21e9f02692891e147d022299a52e48d5e413e1a942193ffeda"),
    download("Fira Code", "Fira Code", "Fira Code", Use::Code, "FiraCode.ttf", 260_364, "9335b082b3c7850d98a64b584f3417f65355f3471278bb5eeb8c6c0e8657aeeb"),
    download("Geist Mono", "Geist Mono", "Geist Mono", Use::Code, "GeistMono.ttf", 171_948, "d00e590b8eb3a59acc329b2d044fd143ae935090b7da33199ebee27cc7de8196"),
    download("LXGW WenKai Mono", "霞鹜文楷等宽", "LXGW WenKai Mono", Use::Code, "LXGWWenKaiMono.ttf", 25_957_300, "895ce1d2fa00d5ca3bec0329d38e3190454f4b5fa7b4733f491c419faf9753a1"),
];

impl Choice {
    /// Whether `family` names this choice by its canonical family or a localized Windows alias.
    pub fn matches_family(&self, family: &str) -> bool {
        self.family == family || self.aliases.contains(&family)
    }
}

/// The offered font of a family used one way.
pub fn choice(family: &str, used: Use) -> Option<&'static Choice> {
    CHOICES.iter().find(|choice| choice.used == used && choice.matches_family(family))
}

/// Display name for a choice in `locale`, reflecting the resolved fallback default code font on machines without Cascadia Mono.
pub fn choice_label(choice: &Choice, locale: Locale, default_code: &str) -> &'static str {
    if choice.used == Use::Code && choice.family.is_empty() {
        match default_code {
            "Consolas" => return if locale == Locale::Zh { "默认（Consolas）" } else { "Default (Consolas)" },
            "Courier New" => return if locale == Locale::Zh { "默认（Courier New）" } else { "Default (Courier New)" },
            _ => {}
        }
    }
    if locale == Locale::Zh { choice.zh } else { choice.en }
}

/// Whether `system` contains `family` or any of its localized Windows aliases.
pub(crate) fn has_system_font(system: &HashSet<String>, family: &str, aliases: &[&str]) -> bool {
    std::iter::once(family).chain(aliases.iter().copied()).any(|name| system.contains(name))
}

/// Preferred default monospace font on this machine: `Cascadia Mono` when installed, else `Consolas` (e.g. Windows 10),
/// else `Courier New`, falling back to `Cascadia Mono` if the set is empty.
pub(crate) fn resolve_default_code_font(system: &HashSet<String>) -> &'static str {
    std::iter::once(DEFAULT_CODE_FONT)
        .chain(FALLBACK_CODE_FONTS)
        .find(|candidate| system.contains(*candidate))
        .unwrap_or(DEFAULT_CODE_FONT)
}

/// The first family of a comma-separated font preference.
pub fn first_family(preference: &str) -> &str {
    preference.split(',').map(|name| name.trim().trim_matches(['"', '\''])).find(|name| !name.is_empty()).unwrap_or("")
}

/// A size as the menu shows it: "0.9 MB".
pub fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", (bytes as f64 / 1_000_000.0).max(0.1))
}

/// A font being downloaded.
pub struct Download {
    pub family: &'static str,
    pub used: Use,
    pub done: Arc<AtomicU64>,
    pub total: u64,
}

impl Download {
    pub fn percent(&self) -> u64 {
        (self.done.load(Ordering::Relaxed) * 100).checked_div(self.total).unwrap_or(0).min(100)
    }
}

/// Downloaded fonts and the one downloading.
pub struct FontLibrary {
    user_data: PathBuf,
    dir: PathBuf,
    text_system: Arc<TextSystem>,
    /// Families Windows has, enumerated lazily on first lookup.
    system: OnceLock<HashSet<String>>,
    loaded: HashSet<&'static str>,
    pub downloading: Option<Download>,
    /// The last download that failed: what it was for and why (localized when rendered).
    pub failed: Option<(Use, DownloadError)>,
}

impl Global for FontLibrary {}

/// Prepare the font library; downloaded fonts live under `user_data`.
pub fn init(user_data: &Path, cx: &mut App) {
    let text_system = cx.text_system().clone();
    cx.set_global(FontLibrary {
        user_data: user_data.to_path_buf(),
        dir: user_data.join("fonts"),
        text_system,
        system: OnceLock::new(),
        loaded: HashSet::new(),
        downloading: None,
        failed: None,
    });
}

impl FontLibrary {
    fn path(&self, file: &FontFile) -> PathBuf {
        self.dir.join(file.name)
    }

    fn system_fonts(&self) -> &HashSet<String> {
        self.system.get_or_init(|| self.text_system.all_font_names().into_iter().collect())
    }

    /// Default monospace font installed on this machine (`Cascadia Mono`, falling back to `Consolas` on Windows 10).
    pub fn default_code_font(&self) -> &'static str {
        resolve_default_code_font(self.system_fonts())
    }

    /// Whether a font can be used now: it is the default, Windows has it (including localized names), or its file was downloaded.
    pub fn available(&self, choice: &Choice) -> bool {
        match &choice.file {
            None => choice.family.is_empty() || has_system_font(self.system_fonts(), choice.family, choice.aliases),
            Some(file) => std::fs::metadata(self.path(file)).is_ok_and(|metadata| metadata.len() == file.bytes),
        }
    }
}

/// Default monospace font for `theme::apply`, preferring `Cascadia Mono` when installed and `Consolas` otherwise.
pub fn default_code_font(cx: &App) -> &'static str {
    cx.try_global::<FontLibrary>().map_or(DEFAULT_CODE_FONT, FontLibrary::default_code_font)
}

/// Clear a prior download error for `used` once the user selects a ready font.
pub fn clear_failed(used: Use, cx: &mut App) {
    if cx.try_global::<FontLibrary>().is_some_and(|library| library.failed.as_ref().is_some_and(|(failed, _)| *failed == used)) {
        cx.global_mut::<FontLibrary>().failed = None;
    }
}

/// Clear any font download error (for example when resetting appearance preferences).
pub fn clear_all_failed(cx: &mut App) {
    if cx.try_global::<FontLibrary>().is_some_and(|library| library.failed.is_some()) {
        cx.global_mut::<FontLibrary>().failed = None;
    }
}

/// Load one downloaded choice into GPUI's text system once; returns `true` if newly added.
fn load_choice(choice: &'static Choice, cx: &mut App) -> bool {
    let Some(file) = choice.file.as_ref() else { return false };
    let Some(path) = cx
        .try_global::<FontLibrary>()
        .filter(|library| !library.loaded.contains(choice.family))
        .map(|library| library.path(file))
    else {
        return false;
    };
    match std::fs::read(&path) {
        Ok(bytes) => match cx.text_system().add_fonts(vec![Cow::Owned(bytes)]) {
            Ok(()) => {
                cx.global_mut::<FontLibrary>().loaded.insert(choice.family);
                true
            }
            Err(error) => {
                log::warn!("The font {} was not loaded: {error:#}", choice.family);
                false
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            log::warn!("The font {} was not read: {error}", path.display());
            false
        }
    }
}

/// Load the downloaded fonts the preferences name, once each, before the theme uses them. Returns `true` if at least
/// one font was newly loaded so the caller refreshes windows even when preference strings did not change.
pub fn load_chosen(prefs: &UiPreferences, cx: &mut App) -> bool {
    if cx.try_global::<FontLibrary>().is_none() {
        return false;
    }
    let wanted: Vec<&'static Choice> = [(prefs.ui_font.as_str(), Use::Ui), (prefs.code_font.as_str(), Use::Code)]
        .into_iter()
        .filter_map(|(preference, used)| choice(first_family(preference), used))
        .filter(|choice| choice.file.is_some())
        .collect();
    let mut loaded = false;
    for choice in wanted {
        if load_choice(choice, cx) {
            loaded = true;
        }
    }
    loaded
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
struct StoredProxy {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    url: Option<String>,
}

fn read_local_proxy(user_data: &Path) -> Option<StoredProxy> {
    let bytes = std::fs::read(user_data.join("native-home").join("settings.json")).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    serde_json::from_value(value.get("proxy")?.clone()).ok()
}

/// Resolve a `download::Proxy` from Host `network.status` settings, unmasking `***` passwords from local
/// `native-home/settings.json` when the proxy server and username match.
fn proxy_from_settings(status: Option<StoredProxy>, local: Option<StoredProxy>) -> Proxy {
    let Some(setting) = status.or_else(|| local.clone()) else {
        return Proxy::System;
    };
    match setting.mode.as_str() {
        "off" => Proxy::Direct,
        "manual" => {
            let Some(url) = setting.url.filter(|url| !url.trim().is_empty()) else {
                return Proxy::System;
            };
            if let Some(parsed) = rainy_carrier::proxy::parse_proxy(&url)
                && parsed.password.as_deref() == Some(MASKED_PROXY_PASSWORD)
                && let Some(local_url) = local.and_then(|local| (local.mode == "manual").then_some(local.url).flatten())
                && let Some(local_parsed) = rainy_carrier::proxy::parse_proxy(&local_url)
                && local_parsed.server == parsed.server
                && local_parsed.username == parsed.username
            {
                return Proxy::Manual(local_url);
            }
            Proxy::Manual(url)
        }
        _ => Proxy::System,
    }
}

/// Download a font's file, then make it the preference it is for. One download runs at a time.
pub fn download_font(choice: &'static Choice, window: &mut Window, cx: &mut App) {
    let Some(file) = &choice.file else { return };
    let Some(digest) = Digest::sha256_hex(file.sha256) else { return };
    let (target, user_data, done) = {
        let library = cx.global_mut::<FontLibrary>();
        if library.downloading.is_some() {
            return;
        }
        let done = Arc::new(AtomicU64::new(0));
        library.downloading = Some(Download { family: choice.family, used: choice.used, done: done.clone(), total: file.bytes });
        library.failed = None;
        (library.path(file), library.user_data.clone(), done)
    };
    // Query active Host proxy settings for Windows/WSL targets; SSH targets fall back to local Windows settings/system proxy.
    let rpc_proxy = {
        let store = Store::global(cx);
        let store = store.read(cx);
        (!matches!(store.target, Some(ExecutionTarget::Ssh { .. })))
            .then(|| store.call("network.status", Value::Null))
    };
    let url = format!("{RELEASE}{}", file.name);
    let expected = Expected { bytes: file.bytes, digest };
    let handle = window.window_handle();
    // Redraw while it runs, so the settings show its progress.
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let running = cx.update(|cx| {
                cx.refresh_windows();
                cx.global::<FontLibrary>().downloading.is_some()
            });
            if !running {
                break;
            }
        }
    })
    .detach();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let status_proxy = match rpc_proxy {
            Some(call) => {
                let mut call = std::pin::pin!(call);
                let mut timer = std::pin::pin!(cx.background_executor().timer(Duration::from_secs(2)));
                let answer = std::future::poll_fn(|cx| match call.as_mut().poll(cx) {
                    std::task::Poll::Ready(result) => std::task::Poll::Ready(result.ok()),
                    std::task::Poll::Pending => match timer.as_mut().poll(cx) {
                        std::task::Poll::Ready(()) => std::task::Poll::Ready(None),
                        std::task::Poll::Pending => std::task::Poll::Pending,
                    },
                })
                .await;
                answer
                    .and_then(|value| value.get("settings").cloned())
                    .and_then(|settings| serde_json::from_value::<StoredProxy>(settings).ok())
            }
            None => None,
        };
        let result = cx
            .background_spawn(async move {
                if let Some(folder) = target.parent() {
                    std::fs::create_dir_all(folder).map_err(|error| DownloadError::Io(format!("{}: {error}", folder.display())))?;
                }
                let proxy = proxy_from_settings(status_proxy, read_local_proxy(&user_data));
                let options = Options {
                    proxy,
                    trusted_root: Some(user_data),
                    ..Options::new(Arc::new(AtomicBool::new(false)))
                };
                let progress = |present, _| done.store(present, Ordering::Relaxed);
                // A connection that drops once is tried again, from where it stopped.
                download::download(&url, &target, &expected, &options, &progress).or_else(|_| {
                    std::thread::sleep(Duration::from_secs(1));
                    download::download(&url, &target, &expected, &options, &progress)
                })
            })
            .await;
        cx.update(|cx| {
            cx.global_mut::<FontLibrary>().downloading = None;
            match result {
                Ok(()) => {
                    // Load immediately so the font activates even if preferences already named it (e.g. synced settings.json).
                    load_choice(choice, cx);
                    let _ = handle.update(cx, |_, window, cx| crate::ui::settings::set_prefs(json!({ choice.used.pref(): choice.family }), window, cx));
                }
                Err(error) => {
                    log::warn!("The font {} was not downloaded: {error}", choice.family);
                    cx.global_mut::<FontLibrary>().failed = Some((choice.used, error));
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings GPUI's own `test` macro; use Rust's.
    use ::core::prelude::v1::test;

    #[test]
    fn offers_each_font_once_with_a_valid_digest() {
        let mut seen = HashSet::new();
        for choice in &CHOICES {
            assert!(seen.insert((choice.family, choice.used)), "{}", choice.family);
            if let Some(file) = &choice.file {
                assert!(Digest::sha256_hex(file.sha256).is_some(), "{}", file.name);
                assert!(file.bytes > 0 && file.name.ends_with(".ttf"));
            }
        }
        assert!(choice("", Use::Ui).is_some() && choice("", Use::Code).is_some());
    }

    #[test]
    fn reads_the_first_family() {
        assert_eq!(first_family(""), "");
        assert_eq!(first_family("'LXGW WenKai', serif"), "LXGW WenKai");
        assert_eq!(megabytes(876_576), "0.9 MB");
        assert_eq!(megabytes(25_928_940), "25.9 MB");
    }

    #[test]
    fn matches_localized_windows_font_aliases_and_resolves_default_code_font() {
        // Chinese Windows DirectWrite enumerates DengXian as "等线".
        let zh_system = HashSet::from(["Segoe UI".to_owned(), "等线".to_owned(), "Consolas".to_owned()]);
        let dengxian = choice("DengXian", Use::Ui).expect("DengXian choice");
        assert!(has_system_font(&zh_system, dengxian.family, dengxian.aliases));
        assert_eq!(choice("等线", Use::Ui).map(|c| c.family), Some("DengXian"));

        // Windows 10 without Cascadia Mono falls back to Consolas; Windows 11 keeps Cascadia Mono.
        assert_eq!(resolve_default_code_font(&zh_system), "Consolas");
        let win11 = HashSet::from(["Cascadia Mono".to_owned(), "Consolas".to_owned()]);
        assert_eq!(resolve_default_code_font(&win11), "Cascadia Mono");
        let minimal = HashSet::from(["Courier New".to_owned()]);
        assert_eq!(resolve_default_code_font(&minimal), "Courier New");

        let default_code = choice("", Use::Code).unwrap();
        assert_eq!(choice_label(default_code, Locale::Zh, "Consolas"), "默认（Consolas）");
        assert_eq!(choice_label(default_code, Locale::En, "Consolas"), "Default (Consolas)");
        assert_eq!(choice_label(default_code, Locale::Zh, "Courier New"), "默认（Courier New）");
        assert_eq!(choice_label(default_code, Locale::En, "Courier New"), "Default (Courier New)");
        assert_eq!(choice_label(default_code, Locale::En, "Cascadia Mono"), "Default (Cascadia Mono)");
    }

    #[test]
    fn resolves_download_proxy_from_host_and_local_settings() {
        let off = Some(StoredProxy { mode: "off".into(), url: None });
        assert_eq!(proxy_from_settings(off, None), Proxy::Direct);

        let system = Some(StoredProxy { mode: "system".into(), url: None });
        let local_manual = Some(StoredProxy { mode: "manual".into(), url: Some("http://127.0.0.1:7890".into()) });
        assert_eq!(proxy_from_settings(system, local_manual.clone()), Proxy::System);
        assert_eq!(proxy_from_settings(None, local_manual), Proxy::Manual("http://127.0.0.1:7890".into()));

        // Masked password from `network.status` is restored when local settings match server + username.
        let masked = Some(StoredProxy { mode: "manual".into(), url: Some("http://alice:***@proxy.local:8080".into()) });
        let unmasked = Some(StoredProxy { mode: "manual".into(), url: Some("http://alice:secret@proxy.local:8080".into()) });
        let different_host = Some(StoredProxy { mode: "manual".into(), url: Some("http://alice:secret@other.local:8080".into()) });
        assert_eq!(proxy_from_settings(masked.clone(), unmasked), Proxy::Manual("http://alice:secret@proxy.local:8080".into()));
        assert_eq!(proxy_from_settings(masked, different_host), Proxy::Manual("http://alice:***@proxy.local:8080".into()));
    }
}
