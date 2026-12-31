//! Empty-chat views (IDE hero, Agent greeting, Optical look greeting) and unit tests for the chat pane.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, Size, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rainy_protocol::{IdeWorkspace, SessionSummary};

use super::ChatPane;
use crate::i18n::{self, Locale};
use crate::ui::{history, navigation, tr};

/// A window shorter than this leaves the optical look's usage overview out, so the composer stays in view (the page
/// without the map is about 420 pixels tall).
const OPTICS_CARD_HEIGHT: f32 = 500.;

/// Store::history already merges collaboration members and orders conversations by latest update.
/// Preserve that ordering within each group without sorting or allocating a second history.
fn project_preview<'a>(history: &'a [SessionSummary], project: &str) -> Vec<&'a SessionSummary> {
    let visible = history.iter().filter(|s| {
        !s.archived && s.workspace_id.as_deref() == Some(project)
            && s.swarm.as_ref().is_none_or(|link| link.coordinator == s.id || s.awaiting_approval == Some(true))
    });
    visible.clone().filter(|s| s.pinned).chain(visible.filter(|s| !s.pinned)).take(5).collect()
}

fn project_heading(project: &IdeWorkspace, cx: &App) -> AnyElement {
    let details = format!("{} · {}", navigation::location(cx), project.path);
    v_flex()
        .px_3()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::FolderOpen).flex_shrink_0().text_color(cx.theme().muted_foreground))
                .child(div().min_w_0().text_2xl().font_semibold().overflow_hidden().text_ellipsis().whitespace_nowrap().child(project.title.clone())),
        )
        .child(div().text_sm().text_color(cx.theme().muted_foreground).overflow_hidden().text_ellipsis().whitespace_nowrap().child(details))
        .into_any_element()
}

fn preview_row(summary: &SessionSummary, now: f64, locale: Locale, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let id = summary.id.clone();
    let pending = summary.awaiting_approval == Some(true);
    let running = matches!(summary.status.as_str(), "running" | "compacting");
    let time = history::ago_from(now, summary.updated_at, locale == Locale::Zh);
    h_flex()
        .id(ElementId::Name(format!("project-chat-{id}").into()))
        .w_full()
        .h(px(36.))
        .gap_2()
        .px_2()
        .items_center()
        .rounded(theme.radius)
        .cursor_pointer()
        .hover(|style| style.bg(theme.list_hover))
        .when(summary.pinned, |row| row.child(Icon::new(gpui_kit::assets::IconName::Pin).xsmall().flex_none().text_color(muted)))
        .when(summary.collaboration.is_some(), |row| row.child(Icon::new(gpui_kit::assets::IconName::Users).small().flex_none().text_color(muted)))
        .when(summary.worktree.is_some(), |row| row.child(Icon::new(gpui_kit::assets::IconName::GitBranch).xsmall().flex_none().text_color(muted)))
        .child(div().flex_1().min_w_0().text_sm().overflow_hidden().text_ellipsis().whitespace_nowrap().child(history::title_of(summary, cx)))
        .when(summary.unread(), |row| row.child(div().size(px(6.)).flex_none().rounded_full().bg(theme.primary)))
        .when(pending, |row| row.child(div().text_xs().flex_none().text_color(crate::theme::warning_text(cx)).child(tr(cx, "chat.approvalWaiting"))))
        .when(running && !pending, |row| {
            row.child(crate::ui::motion::spinner_with_id(ElementId::Name(format!("project-chat-spin-{id}").into()), Size::XSmall, Some(muted), cx))
        })
        .when(!pending && !running, |row| row.child(div().text_xs().flex_none().text_color(muted).child(time)))
        .on_click(move |_, window, cx| history::show_chat(id.clone(), window, cx))
        .into_any_element()
}

impl ChatPane {
    pub(super) fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .child(img("brand/rainy-mark.svg").size(px(48.)))
            .child(div().text_xl().font_semibold().child(tr(cx, "chat.heroTitle")))
            .child(div().text_sm().text_color(muted).child(tr(cx, "chat.heroCredit")))
    }

    fn project_sessions(&self, project: &IdeWorkspace, locale: Locale, cx: &App) -> AnyElement {
        let sessions = self.store.read(cx).history();
        let rows = project_preview(&sessions, &project.workspace_id);
        let id = project.workspace_id.clone();
        let now = history::now_millis();
        let muted = cx.theme().muted_foreground;
        v_flex()
            .mx_3()
            .mt_4()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .pl_2()
                    .child(div().text_sm().font_semibold().child(tr(cx, "agent.projectSessions")))
                    .when(!rows.is_empty(), |bar| {
                        bar.child(Button::new("project-chats-all").ghost().small().label(tr(cx, "agent.allChats"))
                            .on_click(move |_, window, cx| history::project_sessions(&id, window, cx)))
                    }),
            )
            .when(rows.is_empty(), |list| list.child(div().p_2().text_sm().text_color(muted).child(tr(cx, "agent.noProjectChats"))))
            .children(rows.into_iter().map(|row| preview_row(row, now, locale, cx)))
            .into_any_element()
    }

    /// A project landing page previews history. Explicit new chats start with just a scoped composer.
    pub(super) fn render_greeting(&mut self, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let project = navigation::project_home(cx).then(|| navigation::draft_workspace(cx)).flatten();
        if crate::ui::optics::enabled(cx) {
            return self.render_optics_greeting(project.as_ref(), locale, window, cx);
        }
        // The look was turned off: its page clock and overview go (the clock would still wake with the window).
        (self.optics_shown, self.backdrop, self.usage) = (false, None, None);
        let heading = match &project {
            Some(project) => project_heading(project, cx),
            None => v_flex()
                .items_center()
                .gap_2()
                .child(img("brand/rainy-mark.svg").size(px(36.)))
                .child(div().text_2xl().font_semibold().text_center().child(tr(cx, "agent.greeting")))
                .into_any_element(),
        };
        let suggestions = (!self.suggestions.is_empty() && self.trigger.is_some()).then(|| self.render_suggestions(cx));
        let composer = self.render_composer_wide(locale, window, cx);
        let footer = self.render_composer_footer(locale, false, cx);
        v_flex()
            .id("greeting")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .items_center()
            .px_4()
            .py_6()
            .child(
                v_flex()
                    .my_auto()
                    .flex_shrink_0()
                    .w_full()
                    .max_w(px(crate::ui::agent::COLUMN))
                    .px_1()
                    .child(div().pb_4().child(heading))
                    .children(suggestions)
                    .child(composer)
                    .child(footer)
                    .children(project.as_ref().map(|workspace| self.project_sessions(workspace, locale, cx))),
            )
            .into_any_element()
    }

    /// The optical look's new chat: the field of characters behind the page, the greeting with the user's name and
    /// the project, the usage overview, the pet on the composer and the glow behind it. The overview gives way
    /// in a short window, so the composer stays in view.
    fn render_optics_greeting(&mut self, project: Option<&IdeWorkspace>, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::ui::optics::{self, backdrop::Backdrop, look::Look, pet, usage::UsageCard};
        let backdrop = self.backdrop.get_or_insert_with(|| cx.new(|cx| Backdrop::new(window, cx))).clone();
        // The page came (back): a new chat after a conversation, Agent mode after the IDE, the look just turned on.
        if !std::mem::replace(&mut self.optics_shown, true) {
            backdrop.update(cx, |backdrop, cx| backdrop.wake(window, cx));
        }
        let title: SharedString = match optics::user_name() {
            Some(name) => i18n::format(locale, "optics.greeting", &[("name", &name)]).into(),
            None => i18n::text(locale, "optics.greetingPlain").into(),
        };
        let suggestions = (!self.suggestions.is_empty() && self.trigger.is_some()).then(|| self.render_suggestions(cx));
        let composer = self.render_composer_wide(locale, window, cx);
        let look = Look::of(cx.theme());
        let card = (project.is_none() && window.viewport_size().height >= px(OPTICS_CARD_HEIGHT)).then(|| {
            let store = self.store.clone();
            let usage = self.usage.get_or_insert_with(|| cx.new(|_| UsageCard::new(store))).clone();
            div().px_3().pb_2().child(usage)
        });
        let heading = match project {
            Some(workspace) => project_heading(workspace, cx),
            None => h_flex()
                .px_3()
                .gap_2()
                .items_center()
                .child(img("brand/rainy-mark.svg").flex_shrink_0().size(px(26.)))
                .child(div().min_w_0().text_xl().font_semibold().overflow_hidden().text_ellipsis().whitespace_nowrap().child(title))
                .into_any_element(),
        };
        // The pet stands on the composer's top edge, unless the suggestion list is there; either keeps the greeting
        // clear of the glow (`optics::greeting_clearance`).
        let companions = suggestions.is_none().then(|| h_flex().h(px(pet::row_height())).px_3().pr_8().justify_end().items_end().child(pet::render(&backdrop, window, cx)));
        let glow = optics::glow_for(&look, backdrop.read(cx), window);
        // Auto margins centre the column while it fits and let it scroll from its top when it does not. The column is
        // laid out from the bottom up, so the glow behind the composer is painted first and the pet, a suggestion
        // list, the overview and the greeting are painted over its light, not under it.
        let page = v_flex()
            .id("greeting")
            .size_full()
            .overflow_y_scroll()
            .items_center()
            .px_4()
            .py_6()
            .child(
                v_flex()
                    .flex_col_reverse()
                    .my_auto()
                    .flex_shrink_0()
                    .w_full()
                    .max_w(px(crate::ui::agent::COLUMN))
                    .px_1()
                    .children(project.map(|workspace| self.project_sessions(workspace, locale, cx)))
                    .child(div().relative().child(glow).child(composer))
                    .children(suggestions.map(|list| div().min_h(px(pet::row_height())).flex().flex_col().justify_end().child(list)))
                    .children(companions)
                    .children(card)
                    .child(div().pb(px(optics::GREETING_GAP)).child(heading)),
            );
        div()
            .id("optics-page")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if let Some(backdrop) = this.backdrop.clone() {
                    backdrop.update(cx, |backdrop, cx| backdrop.pointer_moved(event.position, window, cx));
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && let Some(backdrop) = this.backdrop.clone() {
                    backdrop.update(cx, |backdrop, cx| backdrop.pointer_left_notify(cx));
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| {
                if let Some(backdrop) = this.backdrop.clone() {
                    backdrop.update(cx, |backdrop, cx| backdrop.ripple(event.position, window, cx));
                }
            }))
            .child(div().absolute().inset_0().child(backdrop))
            .child(page)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use std::collections::{HashMap, VecDeque};

    use rainy_protocol::ExternalAgentStatus;
    use rainy_protocol::reasoning::Level;

    use crate::i18n::Locale;
    use crate::ui::chat::drafts::{merge_images, merge_text, touch_and_evict_draft};
    use crate::ui::chat::model_card::{
        CardState, THINKING, external_default_selection, external_model_display, external_ref_from_status, short_model_name, thinking_info, thinking_label,
    };
    use crate::ui::chat::suggestions::{antigravity_fallback, apply_reference_completion};

    #[test]
    fn project_preview_preserves_pins_teams_and_pending_approvals_within_five_rows() {
        use rainy_protocol::{SessionSummary, SwarmLink};
        let entry = |id: &str| SessionSummary { id: id.into(), workspace_id: Some("p".into()), ..Default::default() };
        let worker = || Some(SwarmLink { coordinator: "lead".into(), name: "member".into() });
        let sessions = [
            SessionSummary { workspace_id: Some("q".into()), pinned: true, ..entry("other") },
            SessionSummary { pinned: true, archived: true, ..entry("hidden") },
            SessionSummary { swarm: worker(), ..entry("worker") },
            SessionSummary { collaboration: Some(Vec::new()), ..entry("team") },
            SessionSummary { swarm: worker(), awaiting_approval: Some(true), ..entry("pending") },
            entry("lead"),
            SessionSummary { pinned: true, ..entry("first") },
            entry("older"),
            SessionSummary { pinned: true, ..entry("second") },
        ];
        let rows = super::project_preview(&sessions, "p");
        assert_eq!(rows.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["first", "second", "team", "pending", "lead"]);
        assert!(super::project_preview(&sessions, "empty").is_empty());
    }

    #[test]
    fn names_models_the_way_their_vendors_do() {
        assert_eq!(short_model_name("claude-opus-5-5", Some("Claude Opus 5.5")), "Opus 5.5");
        assert_eq!(short_model_name("deepseek-flash", Some("DeepSeek V4.1 Flash")), "DeepSeek V4.1 Flash");
        assert_eq!(short_model_name("claude-haiku-4-5-20251001", None), "Haiku 4.5");
        assert_eq!(short_model_name("gpt-6.1-sol", None), "GPT-6.1 Sol");
        assert_eq!(short_model_name("openai/gpt-5.4-mini", None), "GPT-5.4 Mini");
        assert_eq!(short_model_name("gpt-oss-120b", None), "GPT-OSS 120b");
        assert_eq!(short_model_name("glm-5.3", None), "GLM-5.3");
        assert_eq!(short_model_name("deepseek-v4-pro", None), "DeepSeek V4 Pro");
        assert_eq!(short_model_name("Qwen3.8-27B", None), "Qwen3.8 27b");
        assert_eq!(short_model_name("gemini-3.1-pro-preview", None), "Gemini 3.1 Pro Preview");
        assert_eq!(short_model_name("house-model", None), "house-model");
    }

    #[test]
    fn labels_every_level() {
        for (level, key, info) in THINKING {
            assert_ne!(thinking_label(Locale::Zh, level, false), key, "{level:?}");
            assert_ne!(thinking_label(Locale::En, level, false), key, "{level:?}");
            assert_ne!(thinking_info(Locale::Zh, level, false), info, "{level:?}");
            assert_ne!(thinking_info(Locale::En, level, false), info, "{level:?}");
        }
        assert_eq!(thinking_label(Locale::Zh, Level::XHigh, false), "超高");
        // A model that only switches reasoning names its level On.
        assert_eq!(thinking_label(Locale::Zh, Level::High, true), "开启");
        assert_eq!(thinking_label(Locale::Zh, Level::Off, true), "关闭");
    }

    #[test]
    fn an_unsent_message_goes_in_front_of_what_was_typed_since() {
        assert_eq!(merge_text("你好".into(), "".into()), "你好");
        assert_eq!(merge_text("你好".into(), "  \n".into()), "你好");
        assert_eq!(merge_text("你好".into(), "再见".into()), "你好\n再见");
        assert!(merge_images(Vec::new(), Vec::new()).is_empty());
    }

    #[test]
    fn antigravity_offers_swarm_and_teamwork_until_it_lists_its_own() {
        let fallback = antigravity_fallback(Locale::En);
        assert_eq!(fallback.iter().map(|command| command.name.as_str()).collect::<Vec<_>>(), vec!["swarm", "teamwork"]);
        assert!(fallback.iter().all(|command| command.hint.is_some() && command.description.is_some()));
    }

    #[test]
    fn unprobed_external_agent_defaults_to_default_sentinel() {
        let status = ExternalAgentStatus {
            kind: "codex".into(),
            label: "Codex".into(),
            enabled: true,
            installed: true,
            binary: None,
            args: Vec::new(),
            binary_path: Some("/usr/bin/codex".into()),
            version: None,
            models: Vec::new(),
            default_model: None,
            default_thinking: None,
            install_hint: None,
            login_hint: None,
            error: None,
            commands: Vec::new(),
            quota: None,
            auth_required: false,
            authorized: true,
            authorizing: false,
        };
        let sel = external_default_selection(&status, None);
        assert_eq!(sel.provider, "external:codex");
        assert_eq!(sel.model, "default");
        let backend = external_ref_from_status(&status);
        assert_eq!(external_model_display(&sel.model, Some(&status), &backend, Locale::En), "Codex");
        let mut refreshed = status;
        refreshed.default_model = Some("retired".to_owned());
        refreshed.models.push(rainy_protocol::ExternalModelInfo { id: "new".into(), is_default: Some(true), ..Default::default() });
        assert_eq!(external_default_selection(&refreshed, None).model, "new");
        assert_eq!(external_default_selection(&refreshed, Some("explicit")).model, "explicit");
    }

    #[test]
    fn reference_completion_guards_utf8_and_bounds() {
        let text = "请检查 @src/测试";
        let start = text.find('@').unwrap();
        let (next, line, ch) = apply_reference_completion(text, start, text.len(), "src/main.rs", false).unwrap();
        assert_eq!(next, "请检查 @src/main.rs ");
        assert_eq!(line, 0);
        assert_eq!(ch, "请检查 @src/main.rs ".chars().count() as u32);
        // Inverted or out-of-bounds or mid-UTF-8 boundaries return None without panicking.
        assert!(apply_reference_completion(text, text.len(), start, "a", false).is_none());
        assert!(apply_reference_completion(text, start, text.len() + 5, "a", false).is_none());
        assert!(apply_reference_completion(text, 1, text.len(), "a", false).is_none());
        assert!(apply_reference_completion(text, start, text.len() - 1, "a", false).is_none());
    }

    #[test]
    fn draft_lru_evicts_oldest_session_and_keeps_new_chat() {
        let mut drafts: HashMap<Option<String>, &str> = HashMap::new();
        let mut order: VecDeque<Option<String>> = VecDeque::new();
        drafts.insert(None, "new");
        touch_and_evict_draft(&mut drafts, &mut order, None, 2);
        drafts.insert(Some("a".into()), "A");
        touch_and_evict_draft(&mut drafts, &mut order, Some("a".into()), 2);
        drafts.insert(Some("b".into()), "B");
        touch_and_evict_draft(&mut drafts, &mut order, Some("b".into()), 2);
        assert_eq!(drafts.len(), 2);
        assert!(drafts.contains_key(&None));
        assert!(!drafts.contains_key(&Some("a".into())));
        assert!(drafts.contains_key(&Some("b".into())));
    }

    #[test]
    fn model_card_state_resets_when_session_changes() {
        let mut state = CardState {
            session: Some("s1".into()),
            list: true,
            orchestrate: true,
            drag: Some(2),
            quota_asked: Some("codex".into()),
            pending: None,
        };
        assert!(!state.sync_session(&Some("s1".into())));
        assert!(state.list && state.orchestrate && state.drag == Some(2));
        assert!(state.sync_session(&Some("s2".into())));
        assert_eq!(state.session.as_deref(), Some("s2"));
        assert!(!state.list && !state.orchestrate && state.drag.is_none() && state.quota_asked.is_none());
    }

    #[test]
    fn chat_state_maps_to_pet_activity_and_celebrates_only_clean_same_session_finishes() {
        use crate::store::chat::ChatView;
        use crate::ui::chat::{PetTurnSignal, pet_turn_signal, should_celebrate_pet};
        use crate::ui::optics::backdrop::PetActivity;
        use serde_json::json;

        let make_view = |status: &str, entries: serde_json::Value, streaming: serde_json::Value, running_tools: serde_json::Value, approvals: serde_json::Value, error: Option<&str>| {
            ChatView::new(
                serde_json::from_value(json!({
                    "summary": {
                        "id": "s1", "workspaceId": null, "cwd": "/p", "title": "t",
                        "createdAt": 1, "updatedAt": 2, "archived": false, "pinned": false,
                        "status": status
                    },
                    "entries": entries,
                    "model": null, "queue": [], "context": null,
                    "streaming": streaming,
                    "runningTools": running_tools,
                    "permission": "ask",
                    "approvals": approvals,
                    "background": [],
                    "error": error
                }))
                .unwrap(),
                true,
            )
        };
        let assistant_entry = |stop: &str| {
            json!({
                "id": "a1", "kind": "assistant", "ts": 2,
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "done"}],
                    "api": "x", "provider": "p", "model": "m",
                    "stopReason": stop, "timestamp": 2,
                    "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                              "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
                }
            })
        };
        let stream_msg = |block: serde_json::Value| {
            json!({
                "role": "assistant",
                "content": [block],
                "api": "x", "provider": "p", "model": "m",
                "stopReason": "pending", "timestamp": 2,
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                          "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
            })
        };

        // Pending new chat creation maps to Thinking; blank idle stays Idle without celebrating.
        assert_eq!(pet_turn_signal(None, true), PetTurnSignal { activity: PetActivity::Thinking, clean_idle: false });
        assert_eq!(pet_turn_signal(None, false), PetTurnSignal { activity: PetActivity::Idle, clean_idle: false });

        // Waiting approval takes priority over running status.
        let approval_view = make_view(
            "running",
            json!([]),
            serde_json::Value::Null,
            json!(["c1"]),
            json!([{"toolCallId": "c1", "toolName": "bash", "reason": "command"}]),
            None,
        );
        assert_eq!(pet_turn_signal(Some(&approval_view), false).activity, PetActivity::WaitingApproval);

        // Running with thinking block vs text stream vs running tool vs compacting.
        let thinking = make_view("running", json!([]), stream_msg(json!({"type": "thinking", "thinking": "..."})), json!([]), json!([]), None);
        assert_eq!(pet_turn_signal(Some(&thinking), false).activity, PetActivity::Thinking);
        let responding = make_view("running", json!([]), stream_msg(json!({"type": "text", "text": "hi"})), json!([]), json!([]), None);
        assert_eq!(pet_turn_signal(Some(&responding), false).activity, PetActivity::Responding);
        let tool_running = make_view("running", json!([]), serde_json::Value::Null, json!(["c1"]), json!([]), None);
        assert_eq!(pet_turn_signal(Some(&tool_running), false).activity, PetActivity::Responding);
        let compacting = make_view("compacting", json!([]), serde_json::Value::Null, json!([]), json!([]), None);
        assert_eq!(pet_turn_signal(Some(&compacting), false).activity, PetActivity::Thinking);

        // Clean finish vs aborted vs error.
        let clean = pet_turn_signal(Some(&make_view("idle", json!([assistant_entry("stop")]), serde_json::Value::Null, json!([]), json!([]), None)), false);
        assert_eq!(clean, PetTurnSignal { activity: PetActivity::Idle, clean_idle: true });
        let aborted = pet_turn_signal(Some(&make_view("idle", json!([assistant_entry("aborted")]), serde_json::Value::Null, json!([]), json!([]), None)), false);
        assert_eq!(aborted, PetTurnSignal { activity: PetActivity::Idle, clean_idle: false });
        let errored = pet_turn_signal(Some(&make_view("error", json!([assistant_entry("error")]), serde_json::Value::Null, json!([]), json!([]), Some("boom"))), false);
        assert_eq!(errored, PetTurnSignal { activity: PetActivity::Idle, clean_idle: false });

        // Celebration fires only when the same session finishes cleanly.
        assert!(should_celebrate_pet(Some("s1"), PetActivity::Responding, Some("s1"), clean));
        assert!(should_celebrate_pet(Some("s1"), PetActivity::Thinking, Some("s1"), clean));
        assert!(!should_celebrate_pet(Some("s1"), PetActivity::Responding, Some("s1"), aborted));
        assert!(!should_celebrate_pet(Some("s1"), PetActivity::Responding, Some("s1"), errored));
        assert!(!should_celebrate_pet(Some("s1"), PetActivity::Responding, Some("s2"), clean));
        assert!(!should_celebrate_pet(Some("s1"), PetActivity::Idle, Some("s1"), clean));
    }
}
