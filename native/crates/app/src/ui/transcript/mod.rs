//! The transcript of one chat: turns built from the chat state, and how each turn is drawn
//! (`Transcript.tsx` and `ToolCard.tsx`).

mod builder;
mod model;
mod tool_card;

use std::time::Instant;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, Size, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{self, Locale};
use crate::ui::{format_duration, format_tokens, motion};

#[allow(unused_imports)]
pub use builder::{build_rows, rebuild_rows, update_stream_tail};
#[allow(unused_imports)]
pub use model::{
    Block, Diff, Exit, Expanded, Footer, Fork, LineKind, Refusal, ResultView, RowSource, SubagentView, SwarmRun, Toggle, ToolRow, ToolState, TurnRow, TurnStyle,
};
use model::{live_click, live_open};
use tool_card::{render_tool, tool_key};

/// Frame-capped synced spinner delegated to [`motion::spinner_with_id`].
pub(super) fn limited_spinner(id: impl Into<ElementId>, color: Hsla, cx: &App) -> AnyElement {
    motion::spinner_with_id(id, Size::XSmall, Some(color), cx)
}

/// The chevron and contents settle together.
pub(super) fn animated_chevron(id: SharedString, open: bool, window: &mut Window, cx: &mut App) -> Icon {
    let target = if open { std::f32::consts::FRAC_PI_2 } else { 0.0 };
    let angle = motion::transition_f32(id, target, motion::FAST, window, cx);
    Icon::new(IconName::ChevronRight).xsmall().rotate(radians(angle))
}

/// Track a collapsible block's open reveal progress on the always-mounted header so
/// repeatedly toggling the same block replays its gentle fade + 4 px slide every time without animating height.
pub(super) fn reveal_progress(id: SharedString, open: bool, window: &mut Window, cx: &mut App) -> f32 {
    motion::transition_f32(id, if open { 1.0 } else { 0.0 }, motion::FAST, window, cx)
}

/// Wrap an expanded body with the sampled reveal progress (no dynamic height animation inside virtualized `ListState`).
pub(super) fn apply_reveal(progress: f32, element: impl IntoElement + 'static, cx: &App) -> AnyElement {
    if cx.reduce_motion() || progress >= 0.999 {
        return element.into_any_element();
    }
    div().relative().top(px(4.0 * (1.0 - progress))).opacity(progress).child(element).into_any_element()
}

/// A status color as text: the theme's green and red are fill colors, too light on a light surface.
pub(super) fn readable(color: Hsla, cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() { color } else { Hsla { l: color.l.min(0.32), ..color } }
}

/// Rainy's mark beside a thinking block; it breathes at a capped synced 24 fps inside an isolated child view
/// so the enclosing `ChatPane` never re-renders on spinner/pulse ticks. Reduced motion holds it still.
fn thinking_mark(key: &SharedString, live: bool, cx: &App) -> AnyElement {
    if !live || cx.reduce_motion() {
        return img("brand/rainy-mark.svg").size(px(14.)).flex_shrink_0().into_any_element();
    }
    motion::pulse_with(ElementId::Name(format!("think-mark-{key}").into()), |_, _| {
        img("brand/rainy-mark.svg").size(px(14.)).flex_shrink_0().into_any_element()
    })
}

struct ThinkingRender<'a> {
    key: &'a SharedString,
    prepared: &'a SharedString,
    redacted: bool,
    live: bool,
    animate_stream: bool,
    duration_ms: Option<f64>,
    started_at: Option<Instant>,
    open: bool,
    /// The key a click toggles: its own while live, so folding live thinking does not open the finished block.
    fold: SharedString,
    row: usize,
    toggle: &'a Toggle,
    locale: Locale,
}

fn render_thinking(input: ThinkingRender<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let ThinkingRender { key, prepared, redacted, live, animate_stream, duration_ms, started_at, open, fold, row, toggle, locale } = input;
    let live_ms = if live {
        started_at.map(|since| since.elapsed().as_millis() as f64).or(duration_ms)
    } else {
        duration_ms
    };
    let label = if live {
        match live_ms {
            Some(ms) => i18n::format(locale, "chat.thinkingRunningFor", &[("duration", &format_duration(ms))]),
            None => i18n::text(locale, "chat.thinkingRunning").to_owned(),
        }
    } else if let Some(ms) = live_ms {
        i18n::format(locale, "chat.thinkingDoneFor", &[("duration", &format_duration(ms))])
    } else {
        i18n::text(locale, "chat.thinkingDone").to_owned()
    };
    let (muted_foreground, foreground, border) = {
        let theme = cx.theme();
        (theme.muted_foreground, theme.foreground, theme.border)
    };
    let chevron = animated_chevron(SharedString::from(format!("think-chev-{key}")), open, window, cx);
    let reveal = reveal_progress(SharedString::from(format!("think-reveal-{key}")), open, window, cx);
    let body = open.then(|| {
        let content = div()
            .pl_5()
            .border_l_1()
            .border_color(border)
            .text_sm()
            .text_color(muted_foreground)
            .child(if redacted {
                div().child(i18n::text(locale, "chat.thinkingRedacted")).into_any_element()
            } else {
                crate::ui::markdown::transcript_text(key, prepared, live && animate_stream, window, cx).into_any_element()
            });
        apply_reveal(reveal, content, cx)
    });
    let toggle = toggle.clone();
    let key_for_click = fold;
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .id(ElementId::Name(format!("think-{key}").into()))
                .gap_1p5()
                .items_center()
                .text_sm()
                .text_color(muted_foreground)
                .cursor_pointer()
                .hover(move |style| style.text_color(foreground))
                .on_click(move |_, window, cx| toggle(key_for_click.clone(), row, window, cx))
                .child(thinking_mark(key, live, cx))
                .child(label)
                .child(chevron),
        )
        .children(body)
        .into_any_element()
}

/// Borrowed callbacks and styling passed into [`render_turn`].
pub struct TurnRender<'a> {
    pub expanded: &'a Expanded,
    pub toggle: &'a Toggle,
    pub fork: &'a Fork,
    pub style: &'a TurnStyle,
    /// True when this row is the currently jumped-to search match or timeline anchor.
    pub highlighted: bool,
}

/// Draw one block of a turn; `live_fade` fades in the newest text of a live turn.
fn render_block(block: &Block, live_fade: bool, index: usize, ctx: &TurnRender<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    let TurnRender { expanded, toggle, style, .. } = *ctx;
    let locale = style.locale;
    let (radius, muted_foreground, danger) = {
        let theme = cx.theme();
        (theme.radius, theme.muted_foreground, theme.danger)
    };
    let detailed = style.step_detail == "detailed";
    match block {
        Block::Thinking { key, prepared, redacted, live, duration_ms, started_at, .. } => {
            // Live thinking opens by itself unless the person turned that off; a click folds it either way.
            let live_key = format!("live:{key}");
            let open = if *live { live_open(expanded, &live_key, style.live_details) } else { expanded.contains(key) };
            let fold = if *live { live_click(&live_key, open) } else { key.clone() };
            render_thinking(
                ThinkingRender {
                    key,
                    prepared,
                    redacted: *redacted,
                    live: *live,
                    animate_stream: style.animate_stream,
                    duration_ms: *duration_ms,
                    started_at: *started_at,
                    open,
                    fold,
                    row: index,
                    toggle,
                    locale,
                },
                window,
                cx,
            )
        }
        Block::Text { key, prepared, .. } => {
            crate::ui::markdown::transcript_text(key, prepared, live_fade && style.animate_stream, window, cx).into_any_element()
        }
        Block::Tool(tool) => {
            let key = tool_key(tool);
            // The detailed style opens cards; a click toggles away from the default either way.
            // Plan cards, working sub-agents, and streaming tool output open by default, yet remain foldable on click.
            let plan = tool.result.as_ref().is_some_and(|result| result.plan.is_some());
            let working_agent = tool.subagent.is_some() && tool.state == ToolState::Running;
            let streams = tool.subagent.is_none() && tool.state == ToolState::Running && tool.output.is_some();
            let open = if tool.state == ToolState::Running {
                live_open(expanded, &key, detailed || plan || (style.live_details && (working_agent || streams)))
            } else {
                expanded.contains(&key) != (detailed || plan)
            };
            render_tool(tool, open, index, toggle, style, window, cx)
        }
        Block::Notice { level, text, .. } => {
            let color = match level.as_ref() {
                "error" => danger,
                "warning" => crate::theme::warning_text(cx),
                _ => muted_foreground,
            };
            div().text_sm().text_color(color).child(text.clone()).into_any_element()
        }
        Block::Muted { text, .. } => div().text_xs().text_color(muted_foreground).child(text.clone()).into_any_element(),
        Block::Compaction { key, label, summary, prepared, is_recall, is_latest } => {
            render_compaction(key, label, summary, prepared, *is_recall, *is_latest, index, ctx, window, cx)
        }
        Block::Cleared { text, .. } => render_cleared(text, cx),
        Block::Error { text, .. } => v_flex()
            .gap_1()
            .p_3()
            .rounded(radius)
            .border_1()
            .border_color(danger)
            .text_sm()
            .child(div().font_semibold().text_color(danger).child(i18n::text(locale, "chat.errorTitle")))
            .child(div().child(text.clone()))
            .into_any_element(),
        Block::SwarmPost { key, text } => {
            // Immutable entry ids let us parse and escape a post once while its details are open.
            let posts = window.use_keyed_state(ElementId::Name(format!("swarm-post-cache-{key}").into()), cx, |_, _| {
                let mut posts: Vec<_> = crate::store::chat::board_posts(text)
                    .into_iter()
                    .map(|(author, body)| (Some(SharedString::from(author.to_owned())), crate::ui::markdown::prepare_typed_html(body)))
                    .collect();
                if posts.is_empty() {
                    posts.push((None, crate::ui::markdown::prepare_typed_html(text)));
                }
                posts
            });
            v_flex()
                .gap_3()
                .children(posts.read(cx).iter().enumerate().map(|(i, (author, body))| {
                    v_flex()
                        .gap_1()
                        .when_some(author.clone(), |this, name| this.child(div().text_xs().font_medium().text_color(muted_foreground).child(name)))
                        .child(crate::ui::markdown::typed_html(ElementId::Name(format!("swarm-post-{key}-{i}").into()), body))
                }))
                .into_any_element()
        }
        Block::Swarm(run) => render_swarm(run, index, ctx, window, cx),
    }
}

/// One expandable row for a run of board updates and swarm calls, with a link to the swarm pane.
fn render_swarm(run: &SwarmRun, index: usize, ctx: &TurnRender<'_>, window: &mut Window, cx: &mut App) -> AnyElement {
    use crate::ui::optics::pet::{self, Look, Mood};
    let TurnRender { expanded, toggle, style, .. } = *ctx;
    let locale = style.locale;
    let (muted_foreground, foreground, link, border) = {
        let theme = cx.theme();
        (theme.muted_foreground, theme.foreground, theme.link, theme.border)
    };
    let open = expanded.contains(&run.key);
    let parts: Vec<String> = [
        ("chat.swarmRunReceived", run.received),
        ("chat.swarmRunAdded", run.added),
        ("chat.swarmRunPosted", run.posted),
        ("chat.swarmRunWaited", run.waited),
        ("chat.swarmRunOther", run.other),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(key, count)| i18n::format(locale, key, &[("count", &count)]))
    .collect();
    let chevron = animated_chevron(SharedString::from(format!("swarm-chev-{}", run.key)), open, window, cx);
    let reveal = reveal_progress(SharedString::from(format!("swarm-reveal-{}", run.key)), open, window, cx);
    let key = run.key.clone();
    let toggle_run = toggle.clone();
    let header = h_flex()
        .id(ElementId::Name(format!("swarm-run-{}", run.key).into()))
        .gap_2()
        .items_center()
        .text_sm()
        .text_color(muted_foreground)
        .cursor_pointer()
        .hover(move |style| style.text_color(foreground))
        .on_click(move |_, window, cx| toggle_run(key.clone(), index, window, cx))
        .child(div().flex_none().child(pet::portrait(Look::Lead, if run.failed { Mood::Error } else { Mood::Idle }, px(18.), false)))
        .child(div().flex_none().font_medium().text_color(foreground).child(i18n::text(locale, "chat.swarmRun").to_owned()))
        .child(div().min_w_0().truncate().text_xs().child(parts.join(" · ")))
        .child(chevron)
        .child(
            div()
                .id(ElementId::Name(format!("swarm-open-{}", run.key).into()))
                .flex_none()
                .text_xs()
                .text_color(link)
                .hover(|style| style.underline())
                .child(i18n::text(locale, "agent.swarmOpen").to_owned())
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.dispatch_action(Box::new(crate::ui::agent::ShowSwarm), cx);
                }),
        );
    if !open {
        return header.into_any_element();
    }
    let inner: Vec<AnyElement> = run.blocks.iter().map(|block| render_block(block, false, index, ctx, window, cx)).collect();
    let body = v_flex().ml(px(8.)).pl_3().gap_3().border_l_1().border_color(border).children(inner);
    v_flex().gap_2().child(header).child(apply_reveal(reveal, body, cx)).into_any_element()
}

/// Interactive compaction checkpoint divider with an "active context starts here" marker on the newest boundary
/// and an expandable summary/recall-index toggle.
#[allow(clippy::too_many_arguments)]
fn render_compaction(
    key: &SharedString,
    label: &SharedString,
    summary: &SharedString,
    prepared: &SharedString,
    is_recall: bool,
    is_latest: bool,
    index: usize,
    ctx: &TurnRender<'_>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let TurnRender { expanded, toggle, style, .. } = *ctx;
    let locale = style.locale;
    let (border, muted, muted_foreground, foreground, primary, secondary, radius, radius_lg) = {
        let theme = cx.theme();
        (theme.border, theme.muted, theme.muted_foreground, theme.foreground, theme.primary, theme.secondary, theme.radius, theme.radius_lg)
    };
    let fold_key: SharedString = format!("compact:{key}").into();
    let has_body = !summary.trim().is_empty();
    let open = has_body && expanded.contains(&fold_key);
    let rule_color = if is_latest { primary.opacity(0.38) } else { border };

    let mut divider = v_flex().w_full().gap_1p5().py_1();
    // Prominent boundary rule marking where the model's active context window begins.
    if is_latest {
        divider = divider.child(
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(div().flex_1().h(px(1.)).bg(rule_color))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .px_2p5()
                        .py_0p5()
                        .rounded_full()
                        .bg(secondary)
                        .border_1()
                        .border_color(rule_color)
                        .text_xs()
                        .font_medium()
                        .text_color(foreground)
                        .child(i18n::text(locale, "chat.activeContextStartsHere")),
                )
                .child(div().flex_1().h(px(1.)).bg(rule_color)),
        );
    } else {
        divider = divider.child(div().w_full().h(px(1.)).bg(border.opacity(0.75)));
    }

    let mut header = h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .justify_between()
        .text_xs()
        .text_color(muted_foreground)
        .child(div().min_w_0().flex_1().child(label.clone()));

    if has_body {
        let toggle_key = if is_recall {
            if open { "chat.compactionHideIndex" } else { "chat.compactionShowIndex" }
        } else if open {
            "chat.compactionHideSummary"
        } else {
            "chat.compactionShowSummary"
        };
        let chevron = animated_chevron(SharedString::from(format!("compact-chev-{key}")), open, window, cx);
        let toggle = toggle.clone();
        let click_key = fold_key.clone();
        header = header.child(
            h_flex()
                .id(ElementId::Name(format!("compact-toggle-{key}").into()))
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .px_2()
                .py_0p5()
                .rounded(radius)
                .cursor_pointer()
                .hover(move |style| style.bg(muted).text_color(foreground))
                .on_click(move |_, window, cx| toggle(click_key.clone(), index, window, cx))
                .child(i18n::text(locale, toggle_key))
                .child(chevron),
        );
    }
    divider = divider.child(header);

    if open {
        let reveal = reveal_progress(SharedString::from(format!("compact-reveal-{key}")), open, window, cx);
        let body = div()
            .w_full()
            .px_3()
            .py_2()
            .rounded(radius_lg)
            .bg(muted.opacity(0.45))
            .border_1()
            .border_color(border)
            .text_xs()
            .text_color(muted_foreground)
            .child(crate::ui::markdown::markdown_prepared(ElementId::Name(format!("compact-md-{key}").into()), prepared, false));
        divider = divider.child(apply_reveal(reveal, body, cx));
    }

    divider.into_any_element()
}

/// Subtle horizontal divider for cleared tool outputs moved out of the model's context window.
fn render_cleared(text: &SharedString, cx: &App) -> AnyElement {
    let (border, muted_foreground) = {
        let theme = cx.theme();
        (theme.border, theme.muted_foreground)
    };
    h_flex()
        .w_full()
        .gap_2()
        .py_0p5()
        .items_center()
        .child(div().flex_1().h(px(1.)).bg(border.opacity(0.6)))
        .child(div().flex_shrink_0().text_xs().text_color(muted_foreground).child(text.clone()))
        .child(div().flex_1().h(px(1.)).bg(border.opacity(0.6)))
        .into_any_element()
}

/// Draw one turn (or one virtualized chunk of a long turn).
pub fn render_turn(
    row: &TurnRow,
    index: usize,
    ctx: &TurnRender<'_>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let TurnRender { expanded, toggle, fork, style, highlighted } = *ctx;
    let (locale, show_usage) = (style.locale, style.show_usage);
    let (radius_lg, muted, muted_foreground, foreground, primary) = {
        let theme = cx.theme();
        (theme.radius_lg, theme.muted, theme.muted_foreground, theme.foreground, theme.primary)
    };
    let is_first = row.chunk_index == 0;
    let is_last = row.chunk_index + 1 >= row.chunk_count;
    // A finished turn's steps fold behind one line in the compact style (spanning all chunks of the turn).
    let foldable = style.step_detail == "compact" && !row.live && row.work_steps > 0;
    let fold_key: SharedString = format!("steps:{}", row.turn_key).into();
    let steps_open = !foldable || expanded.contains(&fold_key);

    let last_text_pos = (row.live && is_last)
        .then(|| row.blocks.iter().rposition(|block| matches!(block, Block::Text { .. })))
        .flatten();
    let mut rendered_blocks = Vec::new();
    for (position, block) in row.blocks.iter().enumerate() {
        if row.block_offset + position < row.answer_from && !steps_open {
            continue;
        }
        let live_fade = last_text_pos == Some(position);
        rendered_blocks.push(render_block(block, live_fade, index, ctx, window, cx));
    }

    let show_fold_header = is_first && foldable;
    let show_waiting = row.waiting_since.is_some() || row.waiting.is_some();
    let show_footer = row.footer.is_some() || row.copy.is_some();
    // Folded continuation chunks with no visible answer/footer collapse cleanly to zero height.
    if !is_first && row.user.is_none() && rendered_blocks.is_empty() && !show_waiting && !row.compacting && !show_footer {
        return div().w_full().into_any_element();
    }

    let mut column = v_flex()
        .w_full()
        .gap_3()
        .px_4()
        .pt(if is_first { px(8.) } else { px(6.) })
        .pb(if is_last { px(8.) } else { px(6.) })
        .when(highlighted, |this| this.rounded(radius_lg).bg(primary.opacity(0.08)).border_l_2().border_color(primary));
    if let Some((text, images)) = &row.user {
        let message_view = match &row.user_html {
            Some(html) => crate::ui::markdown::typed_html(ElementId::Name(format!("user-{}", row.key).into()), html),
            None => crate::ui::markdown::typed_text(ElementId::Name(format!("user-{}", row.key).into()), text),
        };
        column = column.child(
            h_flex().w_full().justify_end().child(
                v_flex()
                    .max_w(relative(0.85))
                    .px_3()
                    .py_2()
                    .rounded(radius_lg)
                    .bg(muted)
                    .child(message_view)
                    .when(*images > 0, |this| {
                        this.child(div().text_xs().text_color(muted_foreground).child(format!("🖼 × {images}")))
                    }),
            ),
        );
    }
    if show_fold_header {
        let label = match row.fold_duration_ms.or_else(|| row.footer.as_ref().map(|f| f.duration_ms)) {
            Some(duration_ms) => i18n::format(locale, "chat.workedFor", &[("duration", &format_duration(duration_ms))]),
            None => i18n::format(locale, "chat.stepsSummary", &[("steps", &row.work_steps)]),
        };
        let toggle = toggle.clone();
        let key = fold_key.clone();
        let chevron = animated_chevron(SharedString::from(format!("fold-chev-{}", row.turn_key)), steps_open, window, cx);
        column = column.child(
            h_flex()
                .id(ElementId::Name(format!("fold-{}", row.turn_key).into()))
                .gap_2()
                .items_center()
                .text_sm()
                .text_color(muted_foreground)
                .cursor_pointer()
                .hover(move |style| style.text_color(foreground))
                .on_click(move |_, window, cx| toggle(key.clone(), index, window, cx))
                .child(label)
                .when(!row.summary.is_empty(), |this| this.child(div().text_xs().child(row.summary.clone())))
                .child(chevron),
        );
    }
    column = column.children(rendered_blocks);
    if let Some(ms) = row.waiting_since.map(|since| since.elapsed().as_secs_f64() * 1000.).or(row.waiting) {
        // Shown from the start, with the time once it is worth counting.
        let name = if style.waiting_for.is_empty() { i18n::text(locale, "chat.waitingAgent").to_owned() } else { style.waiting_for.to_string() };
        let label = if ms >= 2000. {
            i18n::format(locale, "chat.waitingReplyFor", &[("name", &name), ("duration", &format_duration(ms))])
        } else {
            i18n::format(locale, "chat.waitingReply", &[("name", &name)])
        };
        column = column.child(
            h_flex()
                .gap_1p5()
                .items_center()
                .text_sm()
                .text_color(muted_foreground)
                .child(thinking_mark(&format!("wait-{}", row.key).into(), true, cx))
                .child(label),
        );
    }
    if row.compacting {
        column = column.child(
            h_flex()
                .gap_1p5()
                .items_center()
                .text_sm()
                .text_color(muted_foreground)
                .child(thinking_mark(&format!("compact-{}", row.key).into(), true, cx))
                .child(i18n::text(locale, "chat.compactingNow")),
        );
    }
    if show_footer {
        let mut parts = Vec::new();
        if let Some(footer) = &row.footer {
            parts.push(i18n::format(locale, "chat.workedFor", &[("duration", &format_duration(footer.duration_ms))]));
            if show_usage {
                parts.push(i18n::format(locale, "chat.turnUsage", &[
                    ("input", &format_tokens(footer.usage.input)),
                    ("cache", &format_tokens(footer.usage.cache_read)),
                    ("output", &format_tokens(footer.usage.output)),
                ]));
            }
        }
        let copy = row.copy.clone();
        let copy_view = copy.is_some().then(|| window.current_view());
        let fork_from = row.footer.as_ref().map(|footer| footer.id.clone());
        let fork = fork.clone();
        column = column.child(
            h_flex()
                .gap_3()
                .items_center()
                .text_xs()
                .text_color(muted_foreground)
                .when_some(copy.zip(copy_view), |this, (copy, view)| {
                    let key = crate::ui::copy::key_of(&format!("reply:{}:{}", row.source.chat, row.turn_key));
                    this.child(
                        div()
                            .id(ElementId::Name(format!("copy-{}", row.turn_key).into()))
                            .cursor_pointer()
                            .hover(move |style| style.text_color(foreground))
                            .child(crate::ui::copy::indicator(key, cx))
                            .on_click(move |_, window, cx| crate::ui::copy::copy_in(key, &copy, view, window, cx)),
                    )
                })
                .when_some(fork_from, |this, entry| {
                    this.child(
                        div()
                            .id(ElementId::Name(format!("fork-{}", row.turn_key).into()))
                            .cursor_pointer()
                            .hover(move |style| style.text_color(foreground))
                            .child(Icon::new(gpui_kit::assets::IconName::GitBranch).xsmall())
                            .on_click(move |_, window, cx| fork(entry.clone(), window, cx)),
                    )
                })
                .child(parts.join(" · ")),
        );
    }
    column.into_any_element()
}
