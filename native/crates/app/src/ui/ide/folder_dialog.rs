//! The in-app folder browser (`DirectoryBrowser.tsx`): folders of the Host's machine, for a Linux host whose
//! directories the Windows picker cannot show.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, Size, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::{DirectoryListing, RpcError};
use serde_json::json;

use crate::store::Store;
use crate::ui::{motion, tr};

pub struct FolderBrowser {
    store: Entity<Store>,
    listing: Option<DirectoryListing>,
    loading: bool,
    error: Option<SharedString>,
    show_hidden: bool,
    path: Entity<InputState>,
    /// Bumped on every directory request so out-of-order SSH responses are ignored.
    generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl FolderBrowser {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![cx.subscribe_in(&path, window, |this, input, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                let typed = input.read(cx).value().trim().to_owned();
                if !typed.is_empty() {
                    this.load(Some(typed), window, cx);
                }
            }
        })];
        let store = Store::global(cx);
        let initial_path = store
            .read(cx)
            .current_ssh_profile()
            .and_then(|profile| profile.default_workspace)
            .filter(|path| !path.trim().is_empty());
        let mut browser = Self {
            store,
            listing: None,
            loading: false,
            error: None,
            show_hidden: false,
            path,
            generation: 0,
            _subscriptions: subscriptions,
        };
        browser.load(initial_path, window, cx);
        browser
    }

    /// Show one directory; none starts at the home directory.
    fn load(&mut self, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let mut params = json!({ "op": "directories.list", "showHidden": self.show_hidden });
        if let Some(path) = path {
            params["path"] = json!(path);
        }
        let call = self.store.read(cx).call("ide", params);
        self.loading = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = call.await.and_then(|value| {
                serde_json::from_value::<DirectoryListing>(value).map_err(|error| RpcError { code: "invalid".into(), message: error.to_string(), data: None })
            });
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(listing) => {
                        let shown = listing.path.clone();
                        this.path.update(cx, |state, cx| state.set_value(shown, window, cx));
                        this.listing = Some(listing);
                        this.error = None;
                    }
                    Err(error) => this.error = Some(crate::ui::error_text(cx, &error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn current(&self) -> Option<String> {
        self.listing.as_ref().map(|listing| listing.path.clone())
    }
}

impl Render for FolderBrowser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body_height = (f32::from(window.viewport_size().height) - 210.).clamp(240., 440.);
        let parent = self.listing.as_ref().and_then(|listing| listing.parent.clone());
        let roots = self.listing.as_ref().map(|listing| listing.roots.clone()).unwrap_or_default();
        let entries = self.listing.as_ref().map(|listing| listing.entries.clone()).unwrap_or_default();
        let current = self.current();
        let mut bookmark_items: Vec<(String, String)> = Vec::new();
        if let Some(profile) = self.store.read(cx).current_ssh_profile() {
            if let Some(ws) = profile.default_workspace.filter(|s| !s.trim().is_empty()) {
                bookmark_items.push((tr(cx, "ssh.bookmarkDefaultWorkspace").to_string(), ws));
            }
            for bm in profile.bookmarks {
                let trimmed = bm.trim();
                if !trimmed.is_empty() && !bookmark_items.iter().any(|(_, path)| path == trimmed) {
                    let label = trimmed
                        .rsplit('/')
                        .find(|seg| !seg.is_empty())
                        .unwrap_or(trimmed)
                        .to_owned();
                    bookmark_items.push((label, trimmed.to_owned()));
                }
            }
        }
        let bookmarks_bar = (!bookmark_items.is_empty()).then(|| {
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .items_center()
                .child(div().text_xs().text_color(theme.muted_foreground).child(tr(cx, "ssh.bookmarksHeader")))
                .children(bookmark_items.into_iter().enumerate().map(|(index, (label, target))| {
                    let selected = current.as_deref() == Some(target.as_str());
                    let tip: SharedString = target.clone().into();
                    let btn = Button::new(("ssh-bookmark", index))
                        .xsmall()
                        .icon(IconName::Folder)
                        .label(label)
                        .tooltip(tip)
                        .on_click(cx.listener(move |this, _, window, cx| this.load(Some(target.clone()), window, cx)));
                    if selected { btn.primary() } else { btn.outline() }
                }))
        });
        let locations = v_flex()
            .w(px(160.))
            .flex_shrink_0()
            .gap_0p5()
            .child(div().px_2().pb_1().text_xs().text_color(theme.muted_foreground).child(tr(cx, "app.browserLocations")))
            .children(roots.into_iter().enumerate().map(|(index, root)| {
                let selected = current.as_deref().is_some_and(|path| path.starts_with(root.as_str()));
                let target = root.clone();
                h_flex()
                    .id(("location", index))
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .rounded(theme.radius)
                    .text_sm()
                    .cursor_pointer()
                    .when(selected, |this| this.bg(theme.list_active))
                    .hover(|style| style.bg(theme.list_hover))
                    .child(Icon::new(IconName::HardDrive).small().text_color(theme.muted_foreground))
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(root))
                    .on_click(cx.listener(move |this, _, window, cx| this.load(Some(target.clone()), window, cx)))
            }));
        let list = v_flex()
            .id("folders")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scrollbar()
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .p_1()
            .when(self.loading && entries.is_empty(), |this| {
                this.child(h_flex().p_3().gap_2().text_sm().text_color(theme.muted_foreground).child(motion::spinner(Size::Small, cx)).child(tr(cx, "app.browserLoading")))
            })
            .when_some(self.error.clone(), |this, error| this.child(div().p_3().text_sm().text_color(theme.danger).child(error)))
            .children(entries.into_iter().enumerate().map(|(index, entry)| {
                let target = entry.path.clone();
                h_flex()
                    .id(("folder", index))
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .flex_shrink_0()
                    .rounded(theme.radius)
                    .text_sm()
                    .cursor_pointer()
                    .when(entry.hidden, |this| this.text_color(theme.muted_foreground))
                    .hover(|style| style.bg(theme.list_hover))
                    .child(Icon::new(IconName::Folder).small().text_color(theme.muted_foreground))
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(entry.name))
                    .on_click(cx.listener(move |this, _, window, cx| this.load(Some(target.clone()), window, cx)))
            }));
        v_flex()
            .gap_3()
            .h(px(body_height))
            .children(bookmarks_bar)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("folder-up")
                            .outline()
                            .small()
                            .icon(IconName::ArrowUp)
                            .disabled(parent.is_none())
                            .on_click(cx.listener(move |this, _, window, cx| this.load(parent.clone(), window, cx))),
                    )
                    .child(div().flex_1().child(Input::new(&self.path).small())),
            )
            .child(h_flex().flex_1().min_h_0().gap_3().items_start().child(locations).child(list))
            .child(
                Switch::new("folder-hidden")
                    .checked(self.show_hidden)
                    .label(tr(cx, "app.browserShowHidden"))
                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                        this.show_hidden = *checked;
                        let current = this.current();
                        this.load(current, window, cx);
                    })),
            )
    }
}

/// Browse the Host's folders and open the chosen one as a project, or add it to the shown one.
pub fn open(attach: bool, carry: bool, window: &mut Window, cx: &mut App) {
    let since = Store::global(cx).read(cx).selections;
    let generation = Store::global(cx).read(cx).host_generation;
    let browser = cx.new(|cx| FolderBrowser::new(window, cx));
    window.open_dialog(cx, move |dialog, window, cx| {
        let chosen = browser.clone();
        let width = (f32::from(window.viewport_size().width) - 80.).clamp(520., 760.);
        dialog
            .title(tr(cx, "app.browserTitle"))
            .w(px(width))
            .child(browser.clone())
            .on_ok(|_, _, _| false)
            .footer(
                DialogFooter::new()
                    .child(Button::new("folder-cancel").outline().label(tr(cx, "app.browserCancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("folder-open").primary().label(tr(cx, "app.browserOpen")).on_click(move |_, window, cx| {
                        let Some(path) = chosen.read(cx).current() else { return };
                        window.close_dialog(cx);
                        let s = Store::global(cx).read(cx);
                        if s.selections == since && s.host_generation == generation {
                            super::adopt(path, attach, carry, window, cx);
                        }
                    })),
            )
    });
}
