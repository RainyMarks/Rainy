//! General: language, chat preferences, the Markdown editor, system integration, diagnostics export and version
//! (`GeneralSection.tsx`).

use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _, v_flex};
use gpui_kit::*;
use rainy_carrier::shell::Change;
use rainy_protocol::UiPreferences;
use serde_json::json;

use super::{group, heading, row, segmented, set_prefs};
use crate::store::update::UpdatePhase;
use crate::store::{Store, shell};
use crate::ui::{tr, trf};

fn t(cx: &App, key: &str) -> SharedString {
    tr(cx, &format!("settings.{key}"))
}

pub fn render(store: &Entity<Store>, window: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    let prefs = store.read(cx).prefs.clone();
    let locale_items = vec![("zh", t(cx, "languageZh")), ("en", t(cx, "languageEn"))];
    let locale_seg = segmented("locale", locale_items, &prefs.locale, window, cx, |value, window, cx| {
        set_prefs(json!({ "locale": value }), window, cx);
    });
    let busy_enter_items = vec![("queue", t(cx, "busyEnterQueue")), ("steer", t(cx, "busyEnterSteer"))];
    let busy_enter_seg = segmented("busy-enter", busy_enter_items, &prefs.busy_enter, window, cx, |value, window, cx| {
        set_prefs(json!({ "busyEnter": value }), window, cx);
    });
    let step_detail_items = vec![("compact", t(cx, "stepDetailCompact")), ("standard", t(cx, "stepDetailStandard")), ("detailed", t(cx, "stepDetailDetailed"))];
    let step_detail_seg = segmented(
        "step-detail",
        step_detail_items,
        &prefs.step_detail,
        window,
        cx,
        |value, window, cx| set_prefs(json!({ "stepDetail": value }), window, cx),
    );
    let context_strategy_items = vec![("recall", t(cx, "contextStrategyRecall")), ("summary", t(cx, "contextStrategySummary"))];
    let context_strategy_seg = segmented(
        "context-strategy",
        context_strategy_items,
        // 4.6's `auto` reads back like `recall`.
        if prefs.context_strategy == "summary" { "summary" } else { "recall" },
        window,
        cx,
        |value, window, cx| set_prefs(json!({ "contextStrategy": value }), window, cx),
    );
    v_flex()
        .gap_4()
        .child(heading(cx, "settings.navGeneral", "settings.generalLead"))
        .child(group(cx, None, vec![row(cx, t(cx, "languageTitle"), None, locale_seg)]))
        .child(group(cx, Some("settings.groupChat"), vec![
            row(cx, t(cx, "busyEnterTitle"), Some(t(cx, "busyEnterDescription")), busy_enter_seg),
            row(cx, t(cx, "stepDetailTitle"), Some(t(cx, "stepDetailDescription")), step_detail_seg),
            row(cx, t(cx, "contextStrategyTitle"), Some(t(cx, "contextStrategyDescription")), context_strategy_seg),
            row(
                cx,
                t(cx, "usageTitle"),
                Some(t(cx, "usageDescription")),
                Switch::new("show-usage").checked(prefs.show_usage).on_click(|checked: &bool, window, cx| {
                    set_prefs(json!({ "showUsage": *checked }), window, cx);
                }),
            ),
            row(
                cx,
                t(cx, "liveDetailsTitle"),
                Some(t(cx, "liveDetailsDescription")),
                Switch::new("live-details").checked(prefs.live_details).on_click(|checked: &bool, window, cx| {
                    set_prefs(json!({ "liveDetails": *checked }), window, cx);
                }),
            ),
            row(
                cx,
                t(cx, "notifyTitle"),
                Some(t(cx, "notifyDescription")),
                Switch::new("notify").checked(prefs.notify).on_click(|checked: &bool, window, cx| {
                    set_prefs(json!({ "notify": *checked }), window, cx);
                }),
            ),
        ]))
        .child(markdown(&prefs, cx))
        .child(system_integration(store, cx))
        .child(about(store, cx))
}

/// The Markdown editor: where pasted images go (read by the editor page), and Typora's focus and typewriter modes.
fn markdown(prefs: &UiPreferences, cx: &App) -> AnyElement {
    let folders = [("assets", "settings.imageFolderAssets"), ("named", "settings.imageFolderNamed"), ("same", "settings.imageFolderSame")];
    let current = prefs.markdown_images.clone();
    let label = folders.iter().find(|(id, _)| *id == current).map_or("settings.imageFolderAssets", |(_, key)| *key);
    let items: Vec<(&'static str, SharedString)> = folders.iter().map(|(id, key)| (*id, tr(cx, key))).collect();
    let picker = Button::new("markdown-images").outline().small().label(tr(cx, label)).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
        for (id, text) in &items {
            let id = *id;
            menu = menu.item(PopupMenuItem::new(text.clone()).checked(current == id).on_click(move |_, window, cx| {
                set_prefs(json!({ "markdownImages": id }), window, cx);
            }));
        }
        menu
    });
    group(cx, Some("settings.groupMarkdown"), vec![
        row(cx, tr(cx, "settings.imageFolderTitle"), Some(tr(cx, "settings.imageFolderDescription")), picker),
        row(
            cx,
            tr(cx, "settings.focusModeTitle"),
            Some(tr(cx, "settings.focusModeDescription")),
            Switch::new("markdown-focus").checked(prefs.markdown_focus).on_click(|checked: &bool, window, cx| {
                set_prefs(json!({ "markdownFocus": *checked }), window, cx);
            }),
        ),
        row(
            cx,
            tr(cx, "settings.typewriterTitle"),
            Some(tr(cx, "settings.typewriterDescription")),
            Switch::new("markdown-typewriter").checked(prefs.markdown_typewriter).on_click(|checked: &bool, window, cx| {
                set_prefs(json!({ "markdownTypewriter": *checked }), window, cx);
            }),
        ),
    ])
    .into_any_element()
}

/// Exporting diagnostics; the version, and checking for updates next to it (3.x had it in the Help menu): the
/// download's progress, and the update waiting to be installed, which the button offers again.
fn about(store: &Entity<Store>, cx: &App) -> AnyElement {
    let updates = &store.read(cx).updates;
    let status: Option<SharedString> = match &updates.phase {
        UpdatePhase::Downloading { version, percent } => Some(trf(cx, "native.updateDownloading", &[("version", version), ("percent", percent)])),
        UpdatePhase::Ready { version } | UpdatePhase::Installing { version } => Some(format!("{} {version}", tr(cx, "native.updateReady")).into()),
        _ => None,
    };
    let checking = updates.busy();
    let automatic = updates.automatic;
    let exporting = store.read(cx).diagnostics.exporting;
    group(cx, Some("settings.groupAbout"), vec![
        row(
            cx,
            tr(cx, "settings.diagnosticsTitle"),
            Some(tr(cx, "settings.diagnosticsDescription")),
            Button::new("export-diagnostics")
                .outline()
                .small()
                .label(tr(cx, if exporting { "settings.diagnosticsExporting" } else { "settings.diagnosticsExport" }))
                .disabled(exporting)
                .on_click(|_, window, cx| {
                    let handle = window.window_handle();
                    Store::global(cx).update(cx, |store, cx| store.export_diagnostics(handle, cx));
                }),
        ),
        row(
            cx,
            // Rainy's own version, which the updater compares and reports.
            trf(cx, "settings.currentVersion", &[("version", &env!("CARGO_PKG_VERSION"))]),
            status,
            Button::new("check-updates")
                .outline()
                .small()
                .label(tr(cx, "native.checkUpdates"))
                .loading(checking)
                .disabled(checking)
                .on_click(|_, _, cx| Store::global(cx).update(cx, |store, cx| store.check_updates(true, cx))),
        ),
        row(
            cx,
            tr(cx, "native.autoUpdateTitle"),
            Some(tr(cx, "native.autoUpdateDescription")),
            Switch::new("auto-update").checked(automatic).on_click(|checked: &bool, _, cx| {
                let on = *checked;
                Store::global(cx).update(cx, |store, cx| store.set_auto_update(on, cx));
            }),
        ),
        // GPLv3's "Appropriate Legal Notices" (section 0, kept by modified versions under section 5(d)): the copyright,
        // the absence of warranty, the right to convey under the license, and where to read it. The installer also puts
        // LICENSE and NOTICE next to RainyAgent.exe; they have no extension, so the button opens the published copy.
        row(
            cx,
            tr(cx, "settings.licenseTitle"),
            Some(tr(cx, "settings.licenseDescription")),
            Button::new("view-license")
                .outline()
                .small()
                .label(tr(cx, "settings.licenseView"))
                .on_click(|_, _, cx| cx.open_url(LICENSE_URL)),
        ),
    ])
    .into_any_element()
}

/// The license text published with the source.
const LICENSE_URL: &str = "https://github.com/RainyMarks/Rainy/blob/main/LICENSE";

/// Explorer's "Open with Rainy", the file types Rainy is offered for, and the way to Windows' Default apps. Only an
/// installed Rainy can change them.
fn system_integration(store: &Entity<Store>, cx: &App) -> AnyElement {
    let state = &store.read(cx).shell;
    let (available, busy, choice) = (state.available, state.busy, state.choice);
    let unavailable = (!available).then(|| tr(cx, "native.shellUnavailable"));
    let description = |key: &str| Some(unavailable.clone().unwrap_or_else(|| tr(cx, key)));
    let switch = |id: &'static str, checked: bool, change: fn(bool) -> Change| {
        Switch::new(id).checked(checked).disabled(!available || busy).on_click(move |checked: &bool, window, cx| {
            let handle = window.window_handle();
            Store::global(cx).update(cx, |store, cx| store.change_shell(change(*checked), handle, cx));
        })
    };
    group(cx, Some("native.groupSystem"), vec![
        row(
            cx,
            tr(cx, "native.contextMenuTitle"),
            description("native.contextMenuDescription"),
            switch("shell-context-menu", choice.context_menu, |on| Change { context_menu: Some(on), ..Change::default() }),
        ),
        row(
            cx,
            tr(cx, "native.fileTypesTitle"),
            description("native.fileTypesDescription"),
            switch("shell-file-types", choice.file_types, |on| Change { file_types: Some(on), ..Change::default() }),
        ),
        row(
            cx,
            tr(cx, "native.defaultAppsTitle"),
            Some(tr(cx, "native.defaultAppsDescription")),
            Button::new("shell-default-apps")
                .outline()
                .small()
                .label(tr(cx, "native.defaultAppsOpen"))
                .disabled(!available || !choice.file_types || busy)
                .on_click(|_, window, cx| shell::open_default_apps(window.window_handle(), cx)),
        ),
    ])
    .into_any_element()
}
