//! Composer drafts, image attachments, message dispatch and failure recovery.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use rainy_protocol::{ExternalBackendRef, ImageContent, ModelSelection, RpcError};
use crate::store::navigation::{DraftEntry, DraftKey};
use serde_json::{Value, json};

use super::ChatPane;
use crate::ui::composer::{ImageError, MAX_IMAGES};
use crate::ui::{tr, trf};

/// Maximum number of background chat drafts (and their image attachments) kept in memory.
pub(super) const MAX_DRAFTS: usize = 24;

/// An image the next message carries: what is sent, and its thumbnail, decoded once when it was attached.
#[derive(Clone)]
pub(super) struct Attachment {
    pub(super) content: ImageContent,
    pub(super) preview: Arc<Image>,
}

/// What the composer held for a chat while another one was shown.
#[derive(Default)]
pub(super) struct Draft {
    pub(super) text: String,
    pub(super) attachments: Vec<Attachment>,
    options: DraftOptions,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
struct DraftOptions {
    model: Option<ModelSelection>,
    external: Option<ExternalBackendRef>,
    external_model: Option<ModelSelection>,
    orchestrate: Option<ModelSelection>,
    permission: Option<String>,
    worktree: bool,
}

impl DraftOptions {
    fn capture(store: &crate::store::Store) -> Self {
        Self {
            model: store.draft_model.clone().or_else(|| store.models.as_ref()?.selected.clone()),
            external: store.pending_external.clone(),
            external_model: store.pending_external_model.clone(),
            orchestrate: store.pending_orchestrate.clone(),
            permission: store.pending_permission.clone(),
            worktree: store.pending_worktree,
        }
    }
}

pub(super) struct ComposerHandle(pub WeakEntity<ChatPane>);
impl Global for ComposerHandle {}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedDraft {
    pub key: DraftKey,
    text: String,
    images: Vec<ImageContent>,
    options: DraftOptions,
}

pub(super) fn changed(cx: &mut App) {
    if let Some(ide) = crate::store::ide::Ide::try_global(cx) {
        ide.update(cx, |ide, cx| ide.schedule_resume(cx));
    }
}

pub(crate) fn capture(target: &str, cx: &App) -> Vec<SavedDraft> {
    let Some(pane) = cx.try_global::<ComposerHandle>().and_then(|handle| handle.0.upgrade()) else { return Vec::new() };
    let pane = pane.read(cx);
    let images = |items: &[Attachment]| items.iter().map(|image| image.content.clone()).collect();
    let mut saved = Vec::new();
    for slot in &pane.draft_order {
        if let Some(key) = slot && key.target == target && let Some(draft) = pane.drafts.get(slot) {
            saved.push(SavedDraft { key: key.clone(), text: draft.text.clone(), images: images(&draft.attachments), options: draft.options.clone() });
        }
    }
    if let Some(key) = &pane.draft_key && key.target == target {
        let text = pane.composer.read(cx).value().to_string();
        if !text.trim().is_empty() || !pane.attachments.is_empty() {
            saved.push(SavedDraft { key: key.clone(), text, images: images(&pane.attachments), options: DraftOptions::capture(pane.store.read(cx)) });
        }
    }
    saved
}

/// Only revive drafts belonging to this Host. Never send a restored message or implicitly
/// grant full auto to a task after a restart.
pub(crate) fn has_input(cx: &App) -> bool {
    cx.try_global::<ComposerHandle>().and_then(|h| h.0.upgrade()).is_some_and(|pane| {
        let pane = pane.read(cx);
        !pane.composer.read(cx).value().is_empty() || !pane.attachments.is_empty()
    })
}

fn changing_target(previous: Option<&DraftKey>, next: Option<&DraftKey>) -> bool {
    previous.zip(next).is_some_and(|(previous, next)| !previous.target.is_empty() && previous.target != next.target)
}

pub(crate) fn revive(saved: Vec<SavedDraft>, target: &str, automatic: bool, cx: &mut App) {
    use base64::Engine as _;
    let Some(pane) = cx.try_global::<ComposerHandle>().and_then(|handle| handle.0.upgrade()) else { return };
    pane.update(cx, |pane, cx| {
        let mut serial = saved.iter().map(|d| d.key.route.serial).filter(|v| *v <= i64::MAX as u64)
            .max().unwrap_or(0).max(pane.store.read(cx).selections);
        for mut item in saved.into_iter().take(MAX_DRAFTS + 1) {
            if item.key.target != target || item.key.route.serial > i64::MAX as u64 { continue; }
            if !automatic && pane.draft_key.as_ref() == Some(&item.key) && item.key.session.is_none() {
                serial = serial.saturating_add(1);
                item.key.route.serial = serial;
            }
            let key = Some(item.key);
            if pane.drafts.contains_key(&key) { continue; }
            if pane.draft_key == key {
                if !automatic || !pane.composer.read(cx).value().is_empty() || !pane.attachments.is_empty() { continue; }
                pane.draft_key = None;
            }
            let attachments = item.images.into_iter().take(MAX_IMAGES).filter_map(|content| {
                let bytes = base64::engine::general_purpose::STANDARD.decode(&content.data).ok()?;
                if bytes.len() > crate::ui::composer::MAX_IMAGE_BYTES { return None; }
                let preview = Arc::new(Image::from_bytes(image_format(&content.mime_type), bytes));
                Some(Attachment { content, preview })
            }).collect();
            let mut options = item.options;
            if options.permission.as_deref() == Some("auto") { options.permission = Some("ask".into()); }
            pane.drafts.insert(key.clone(), Draft { text: item.text, attachments, options });
            touch_and_evict_draft(&mut pane.drafts, &mut pane.draft_order, key, MAX_DRAFTS + 1);
        }
        pane.publish_drafts(cx);
    });
}

/// An image being attached: pasted bytes, or a file read off the interface thread.
pub(super) enum NewImage {
    Bytes(Vec<u8>),
    File(PathBuf),
}

/// Record recency for `key` and evict the oldest non-empty-session drafts beyond `cap`.
pub(super) fn touch_and_evict_draft<K: Eq + std::hash::Hash, T>(drafts: &mut HashMap<Option<K>, T>, order: &mut VecDeque<Option<K>>, key: Option<K>, cap: usize) {
    order.retain(|k| k != &key);
    order.push_back(key);
    while drafts.len() > cap {
        if let Some(pos) = order.iter().position(|k| k.is_some()) {
            if let Some(oldest) = order.remove(pos) {
                drafts.remove(&oldest);
            }
        } else {
            break;
        }
    }
}

impl ChatPane {
    pub(super) fn store_draft_is_new(&self) -> bool {
        self.draft_key.as_ref().is_none_or(|key| key.session.is_none())
    }

    fn publish_drafts(&self, cx: &mut Context<Self>) {
        let saved = self.draft_order.iter().rev().filter_map(|key| {
            let draft = self.drafts.get(key)?;
            let preview = draft.text.trim().lines().next().unwrap_or_default().chars().take(58).collect();
            Some(DraftEntry { key: key.clone()?, preview })
        }).collect();
        self.store.update(cx, |store, cx| store.set_saved_drafts(saved, cx));
    }

    /// Keep the composer's text and images with the chat they were typed for, and bring back those of `next`.
    pub(super) fn swap_draft(&mut self, next: Option<DraftKey>, window: &mut Window, cx: &mut Context<Self>) {
        let carry = self.store.update(cx, |s, _| std::mem::take(&mut s.carry_draft));
        if next == self.draft_key {
            return;
        }
        let crossing = changing_target(self.draft_key.as_ref(), next.as_ref());
        if !crossing && carry && self.store_draft_is_new() {
            self.draft_key = next;
            self.store.update(cx, |store, _| {
                store.pending_worktree = false;
                if store.pending_permission.as_deref() == Some("auto") {
                    store.pending_permission = Some("ask".to_owned());
                }
            });
            self.cancel_suggestions();
            cx.notify();
            return;
        }
        let text = self.composer.read(cx).value().to_string();
        let attachments = std::mem::take(&mut self.attachments);
        let previous = std::mem::replace(&mut self.draft_key, next.clone());
        // Take the destination before enforcing the cap, even when it was least recently used.
        self.draft_order.retain(|k| k != &next);
        let saved = self.drafts.remove(&next);
        // On an environment change, prepare_switch already saved the outgoing draft.
        // The Store now holds the incoming Host's model, effort and permission choices.
        // Re-capturing them as the old draft's options would shadow its correct record.
        if crossing || (text.trim().is_empty() && attachments.is_empty()) {
            self.draft_order.retain(|k| k != &previous);
            self.drafts.remove(&previous);
        } else {
            let store = self.store.read(cx);
            let options = DraftOptions::capture(store);
            self.drafts.insert(previous.clone(), Draft { text, attachments, options });
            touch_and_evict_draft(&mut self.drafts, &mut self.draft_order, previous.clone(), MAX_DRAFTS);
        }
        let restore = saved.is_some();
        let draft = saved.unwrap_or_default();
        if self.store_draft_is_new() {
            self.store.update(cx, |s, _| {
                let opts = draft.options;
                s.draft_model = opts.model;
                if restore || previous.as_ref().is_some_and(|k| k.session.is_none()) {
                    s.pending_external = opts.external;
                    s.pending_external_model = opts.external_model;
                }
                s.pending_orchestrate = opts.orchestrate;
                s.pending_permission = opts.permission;
                s.pending_worktree = opts.worktree;
            });
        } else {
            self.store.update(cx, |s, _| {
                s.draft_model = None;
                s.pending_external = None;
                s.pending_external_model = None;
                s.pending_permission = None;
                s.pending_worktree = false;
                s.pending_orchestrate = None;
            });
        }
        self.attachments = draft.attachments;
        self.composer_has_text = !draft.text.trim().is_empty();
        self.suppress_typing_notify = true;
        self.composer.update(cx, |state, cx| state.set_value(draft.text, window, cx));
        self.suppress_typing_notify = false;
        self.cancel_suggestions();
        self.publish_drafts(cx);
    }

    /// Send the composer's text; while the chat works it is queued or steered (`busyEnter`, Ctrl+Enter for the other).
    /// The composer empties at once; a message that does not go out comes back to the draft it was typed in.
    pub(super) fn send(&mut self, alternate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.composer.read(cx).value().to_string();
        let text = typed.trim().to_owned();
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        if self.collab_visible {
            self.send_collaboration(text, window, cx);
            return;
        }
        // In an external agent's chat /new and /collab are Rainy's; any other command goes to the agent as typed.
        let external = self.is_external_chat(cx);
        if self.attachments.is_empty()
            && let Some(name) = text.strip_prefix('/').filter(|name| crate::ui::composer::COMMANDS.iter().any(|(command, _)| command == name) && (!external || matches!(*name, "new" | "collab")))
        {
            let name = name.to_owned();
            self.run_command(&name, window, cx);
            return;
        }
        // One new chat at a time: what is typed meanwhile waits until the first message's chat exists.
        if self.creating_here() {
            return;
        }
        // The draft belongs to the chat shown (`swap_draft`), which is where it goes.
        let Some(key) = self.draft_key.clone() else { return };
        if self.store.read(cx).draft_key(false) != key { return; }
        let session = key.session.clone();
        let images = std::mem::take(&mut self.attachments);
        self.cancel_suggestions();
        let mode = self.busy(cx).then(|| {
            let steer_first = self.store.read(cx).prefs.busy_enter == "steer";
            if steer_first != alternate { "steer" } else { "queue" }
        });
        self.suppress_typing_notify = true;
        self.composer.update(cx, |state, cx| state.set_value("", window, cx));
        self.suppress_typing_notify = false;
        self.composer_has_text = false;
        if self.is_detached_tail(cx)
            && let Some(id) = session.as_deref()
        {
            self.highlighted_entry = None;
            self.pending_jump = None;
            self.store.update(cx, |store, cx| store.reload_latest(id, cx));
        }
        self.list.set_follow_mode(FollowMode::Tail);
        self.list.scroll_to_end();
        self.scrolled_up = false;
        let store = self.store.clone();
        let workspace = key.route.workspace.clone();
        let rpc = store.read(cx).rpc.clone();
        if session.is_none() {
            self.creating = true;
        }
        let since = self.store.read(cx).selections;
        cx.notify();
        let create = session.is_none().then(|| store.update(cx, |store, cx| store.create_chat(workspace, cx)));
        cx.spawn_in(window, async move |this, cx| {
            let session = match session {
                Some(id) => id,
                None => {
                    let Some(create) = create else { return };
                    let created = create.await;
                    let _ = this.update(cx, |this, cx| {
                        this.creating = false;
                        cx.notify();
                        // The chat made for the message is shown only while the user still waits for it on the new
                        // chat; one who went to another chat meanwhile stays there and finds it in the list.
                        if let Ok(id) = &created
                            && this.store.read(cx).selections == since
                        {
                            // The composer, still on the new chat, now belongs to the chat made for its message.
                            this.store.update(cx, |store, cx| store.select(Some(id.clone()), cx));
                            this.draft_key = Some(this.store.read(cx).draft_key(false));
                        }
                    });
                    match created {
                        Ok(id) => id,
                        Err(error) => {
                            let _ = this.update_in(cx, |this, window, cx| this.send_failed(Some(key), typed, images, &error, window, cx));
                            return;
                        }
                    }
                }
            };
            let mut params = json!({ "sessionId": session, "text": text });
            if !images.is_empty() {
                params["images"] = json!(images.iter().map(|image| &image.content).collect::<Vec<_>>());
            }
            if let Some(mode) = mode {
                params["mode"] = json!(mode);
            }
            let call = rpc.map(|rpc| rpc.call("chat.send", params));
            let result = match call {
                Some(call) => call.await,
                None => Err(RpcError { code: "disconnected".into(), message: String::new(), data: None }),
            };
            if let Err(error) = result {
                let sent = DraftKey { session: Some(session), route: Default::default(), ..key };
                let _ = this.update_in(cx, |this, window, cx| this.send_failed(Some(sent), typed, images, &error, window, cx));
            }
        })
        .detach();
    }

    /// Say why a message did not go out, and put it back in front of what its draft holds now.
    fn send_failed(&mut self, key: Option<DraftKey>, text: String, images: Vec<Attachment>, error: &RpcError, window: &mut Window, cx: &mut Context<Self>) {
        let message = trf(cx, "chat.sendFailed", &[("message", &crate::ui::error_text(cx, error))]);
        window.push_notification(Notification::error(message), cx);
        if key == self.draft_key {
            let typed = self.composer.read(cx).value().to_string();
            let (text, attachments) = (merge_text(text, typed), merge_images(images, std::mem::take(&mut self.attachments)));
            self.attachments = attachments;
            self.composer_has_text = !text.trim().is_empty();
            self.composer.update(cx, |state, cx| state.set_value(text, window, cx));
        } else {
            let draft = self.drafts.entry(key.clone()).or_default();
            draft.text = merge_text(text, std::mem::take(&mut draft.text));
            draft.attachments = merge_images(images, std::mem::take(&mut draft.attachments));
            touch_and_evict_draft(&mut self.drafts, &mut self.draft_order, key, MAX_DRAFTS);
            self.publish_drafts(cx);
        }
        cx.notify();
    }

    /// Encode an image a viewer page sent, then attach it; `added` is said once it is attached.
    pub fn attach_bytes(&mut self, name: String, bytes: Vec<u8>, added: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.attach_image(name, NewImage::Bytes(bytes), added, window, cx);
    }

    /// Read and encode an image off the interface thread, then attach it to the draft it was added to; `added` is said
    /// once it is attached.
    pub(super) fn attach_image(&mut self, name: String, image: NewImage, added: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.draft_key.clone();
        let prepared = cx.background_spawn(async move {
            let bytes = match image {
                NewImage::Bytes(bytes) => bytes,
                NewImage::File(path) => crate::ui::composer::read_image(&path)?,
            };
            let (content, shown) = crate::ui::composer::prepare_image(&bytes)?;
            let preview = Arc::new(Image::from_bytes(image_format(&content.mime_type), shown));
            Ok::<_, ImageError>(Attachment { content, preview })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = prepared.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(attachment) => {
                        let is_current = key == this.draft_key;
                        let attachments = if is_current {
                            &mut this.attachments
                        } else {
                            &mut this.drafts.entry(key.clone()).or_default().attachments
                        };
                        if attachments.len() < MAX_IMAGES {
                            attachments.push(attachment);
                            if !is_current {
                                touch_and_evict_draft(&mut this.drafts, &mut this.draft_order, key, MAX_DRAFTS);
                                this.publish_drafts(cx);
                            }
                            if let Some(added) = added {
                                window.push_notification(Notification::success(added), cx);
                            }
                        } else {
                            window.push_notification(Notification::error(trf(cx, "chat.imageLimit", &[("count", &MAX_IMAGES)])), cx);
                        }
                    }
                    Err(error) => {
                        let text = match &error {
                            ImageError::TooLarge => trf(cx, "chat.imageTooLarge", &[("name", &name)]),
                            ImageError::Unreadable => trf(cx, "chat.imageUnsupported", &[("name", &name)]),
                            ImageError::Read(error) => trf(cx, "chat.imageReadFailed", &[("name", &name), ("message", error)]),
                        };
                        window.push_notification(Notification::error(text), cx);
                    }
                }
                changed(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Files from Windows: images are attached, other files are referenced with `@` and their path as the Host sees it.
    pub(super) fn attach_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.store.read(cx).target.clone();
        let mut references = Vec::new();
        for path in paths {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            if crate::ui::composer::is_image_file(&path) {
                self.attach_image(name, NewImage::File(path), None, window, cx);
                continue;
            }
            match crate::ui::composer::host_path(&path, target.as_ref()) {
                Some(host) => references.push(format!("@{}", crate::ui::composer::quote_path(&host))),
                None => window.push_notification(Notification::error(trf(cx, "chat.attachPathFailed", &[("name", &name)]).to_string()), cx),
            }
        }
        if !references.is_empty() {
            let text = format!("{} ", references.join(" "));
            self.composer.update(cx, |state, cx| {
                state.focus(window, cx);
                state.insert(text, window, cx);
            });
        }
    }

    /// Choose image files to attach.
    pub(super) fn choose_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(tr(cx, "chat.attachImage")) });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let _ = this.update_in(cx, |this, window, cx| this.attach_paths(paths, window, cx));
        })
        .detach();
    }
}

#[::core::prelude::v1::test]
fn a_target_change_cannot_reuse_the_new_hosts_composer_settings() {
    let key = DraftKey { target: "wsl:1".into(), session: Some("same".into()), route: Default::default(), team: false };
    let other = DraftKey { target: "ssh:host".into(), ..key.clone() };
    assert!(changing_target(Some(&key), Some(&other)));
    assert!(!changing_target(Some(&key), Some(&key)));
    assert!(!changing_target(None, Some(&other)));
}

/// The text of a message that did not go out, in front of what was typed since.
pub(super) fn merge_text(sent: String, typed: String) -> String {
    if typed.trim().is_empty() { sent } else { format!("{sent}\n{typed}") }
}

/// The images of a message that did not go out, in front of those added since, up to the most a message carries.
pub(super) fn merge_images(mut sent: Vec<Attachment>, added: Vec<Attachment>) -> Vec<Attachment> {
    sent.extend(added);
    sent.truncate(MAX_IMAGES);
    sent
}

fn image_format(mime: &str) -> ImageFormat {
    match mime {
        "image/png" => ImageFormat::Png,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        _ => ImageFormat::Jpeg,
    }
}

/// Wait for a Host call and show its failure, in the interface language.
pub(super) fn report_failure(request: impl Future<Output = Result<Value, RpcError>> + 'static, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = request.await {
                let _ = cx.update(|window, cx| window.push_notification(crate::ui::error_notification(cx, &error), cx));
            }
        })
        .detach();
}

/// Like [`report_failure`], and also say what a request that went through answers (`message`), such as what a
/// compaction did or that there was nothing to compact.
pub(super) fn report_outcome(request: impl Future<Output = Result<Value, RpcError>> + 'static, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let result = request.await;
            let _ = cx.update(|window, cx| match result {
                Ok(value) => {
                    if let Some(message) = value["message"].as_str().filter(|message| !message.is_empty()) {
                        window.push_notification(message.to_owned(), cx);
                    }
                }
                Err(error) => window.push_notification(crate::ui::error_notification(cx, &error), cx),
            });
        })
        .detach();
}
