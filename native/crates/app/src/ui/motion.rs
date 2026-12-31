//! Lightweight motion primitives shared across Rainy 5.0: a single reduced-motion source of truth, calm timing and
//! spring tokens, capped-FPS repeating indicators, measured sliding indicators, and finite one-shot transitions that
//! stop requesting frames the moment they settle (0 extra frames / 0 extra CPU at rest).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::base::{
    Easing, Interpolate, MotionReveal, Presence, PresencePhase, Spring, Transition,
    TransitionId, apply_system_reduce_motion, spring as base_spring, transition as base_transition,
};
use gpui_kit::component::{Icon, IconName, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Calm, desktop-grade durations (ms).
pub const FAST: Duration = Duration::from_millis(110);
pub const NORMAL: Duration = Duration::from_millis(170);
pub const SETTLE: Duration = Duration::from_millis(220);

/// Frame-rate caps for active continuous indicators (0 fps once settled or idle).
pub const PULSE_FPS: f32 = 24.0;
pub const SPINNER_FPS: f32 = PULSE_FPS;
pub const OPTICS_IDLE_FPS: f32 = 10.0;
pub const OPTICS_BURST_FPS: f32 = 24.0;

/// Critically / near-critically damped springs: crisp settle without bouncy overshoot.
pub const SPRING_INDICATOR: Spring = Spring::new(Duration::from_millis(180)).with_damping(0.92).with_epsilon(0.25);
pub const SPRING_SLIDER: Spring = Spring::new(Duration::from_millis(140)).with_damping(0.90).with_epsilon(0.2);
#[allow(dead_code)]
pub const SPRING_DRAWER: Spring = Spring::new(Duration::from_millis(210)).with_damping(1.0).with_epsilon(0.5);
pub const SPRING_VALUE: Spring = Spring::new(Duration::from_millis(220)).with_damping(1.0).with_epsilon(0.002);

/// Whether `RAINY_REDUCED_MOTION=1` forced reduced motion at startup.
static ENV_REDUCED: AtomicBool = AtomicBool::new(false);
/// Mirrors `!cx.reduce_motion()` after [`init`]/[`sync_system`] so callers without `&App` stay in step.
static SYSTEM_ALLOWED: AtomicBool = AtomicBool::new(true);
/// Whether [`init`] has wired GPUI's `App::reduce_motion`.
static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Parses a `RAINY_REDUCED_MOTION` value (`1`, `true`, `yes`, `on`, ASCII case-insensitive).
pub(crate) fn parse_reduced_motion_env(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// Resolves whether GPUI's `reduce_motion` flag should be active given the env override and OS animation switch.
pub(crate) fn resolve_reduced_motion(env_forced: bool, system_animations_enabled: bool) -> bool {
    env_forced || !system_animations_enabled
}

/// Whether the environment explicitly asks for reduced motion (`RAINY_REDUCED_MOTION=1|true|yes|on`).
pub fn env_reduced() -> bool {
    std::env::var("RAINY_REDUCED_MOTION").ok().is_some_and(|value| parse_reduced_motion_env(&value))
}

/// Reads the operating system's client-area animation switch.
#[cfg(windows)]
pub fn system_animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
    let mut enabled: i32 = 1;
    // SAFETY: `SPI_GETCLIENTAREAANIMATION` writes one BOOL into `enabled`, which outlives the call.
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut enabled as *mut i32).cast(), 0) };
    ok == 0 || enabled != 0
}

#[cfg(not(windows))]
pub fn system_animations_enabled() -> bool {
    true
}

/// Initializes Rainy's single reduced-motion truth right after `gpui_kit::init(cx)`.
///
/// `RAINY_REDUCED_MOTION=1` overrides the OS setting and locks `cx.reduce_motion()` to `true`; otherwise GPUI's flag
/// follows the operating system setting.
pub fn init(cx: &mut App) {
    let forced = env_reduced();
    ENV_REDUCED.store(forced, Ordering::Relaxed);
    INITIALIZED.store(true, Ordering::Relaxed);
    let system_enabled = if forced {
        true
    } else {
        apply_system_reduce_motion(cx);
        !cx.reduce_motion()
    };
    let reduced = resolve_reduced_motion(forced, system_enabled);
    if cx.reduce_motion() != reduced {
        cx.set_reduce_motion(reduced);
    }
    SYSTEM_ALLOWED.store(!reduced, Ordering::Relaxed);
}

/// Re-reads the OS animation switch (for example on window activation) when not locked by `RAINY_REDUCED_MOTION=1`.
/// Returns whether `cx.reduce_motion()` changed.
pub fn sync_system(cx: &mut App) -> bool {
    let before = cx.reduce_motion();
    let forced = ENV_REDUCED.load(Ordering::Relaxed) || env_reduced();
    if forced {
        ENV_REDUCED.store(true, Ordering::Relaxed);
    }
    let system_enabled = if forced {
        true
    } else {
        apply_system_reduce_motion(cx);
        !cx.reduce_motion()
    };
    let after = resolve_reduced_motion(forced, system_enabled);
    if cx.reduce_motion() != after {
        cx.set_reduce_motion(after);
    }
    SYSTEM_ALLOWED.store(!after, Ordering::Relaxed);
    before != after
}

/// Reads the cached env override once [`init`] has run to avoid per-frame `std::env::var` heap allocations.
fn is_env_reduced() -> bool {
    if INITIALIZED.load(Ordering::Relaxed) {
        ENV_REDUCED.load(Ordering::Relaxed)
    } else {
        ENV_REDUCED.load(Ordering::Relaxed) || env_reduced()
    }
}

/// Whether animations may play in this `App` (honors both OS reduced-motion and `RAINY_REDUCED_MOTION=1`).
pub fn allowed(cx: &App) -> bool {
    !cx.reduce_motion() && !is_env_reduced()
}

/// Shared check for call sites without `&App` (such as [`crate::ui::optics::backdrop::motion_allowed`]).
///
/// Once [`init`] has run, this reads the synchronized atomic without issuing OS FFI calls; before [`init`] (e.g. unit
/// tests or callers before wiring), it falls back to a 1-second thread-local cache of the OS switch.
pub fn allowed_without_app() -> bool {
    if is_env_reduced() {
        return false;
    }
    if INITIALIZED.load(Ordering::Relaxed) {
        return SYSTEM_ALLOWED.load(Ordering::Relaxed);
    }
    thread_local! {
        static FALLBACK: Cell<Option<(Instant, bool)>> = const { Cell::new(None) };
    }
    FALLBACK.with(|cache| {
        if let Some((at, ok)) = cache.get()
            && at.elapsed() < Duration::from_secs(1)
        {
            return ok;
        }
        let ok = system_animations_enabled();
        cache.set(Some((Instant::now(), ok)));
        ok
    })
}

/// Cubic ease-out curve (`1 - (1 - t)^3`), clamped to `[0, 1]`.
#[allow(dead_code)]
pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Calm ease-out transition helper for the standard durations.
pub fn transition_policy(duration: Duration) -> Transition {
    Transition::new(duration).easing(Easing::EaseOut)
}

/// Samples a keyed spring value, snapping immediately when reduced motion is active (0 frames at rest).
pub fn spring_value<T>(id: impl Into<TransitionId>, target: T, policy: Spring, window: &mut Window, cx: &mut App) -> T::Output
where
    T: SpringTarget,
{
    let policy = if allowed(cx) && window.is_window_active() { policy } else { policy.with_travel(false) };
    base_spring(id, target, policy, window, cx)
}

/// Samples a keyed value transition, snapping immediately when reduced motion is active (0 frames at rest).
pub fn transition_value<T>(id: impl Into<TransitionId>, target: T, duration: Duration, window: &mut Window, cx: &mut App) -> T
where
    T: Interpolate + PartialEq + 'static,
{
    let effective = if allowed(cx) && window.is_window_active() { duration } else { Duration::ZERO };
    base_transition(id, target, transition_policy(effective), window, cx)
}

/// Convenience `f32` value transition (used for smooth metric count-ups and progress bars).
pub fn transition_f32(id: impl Into<TransitionId>, target: f32, duration: Duration, window: &mut Window, cx: &mut App) -> f32 {
    transition_value(id, target, duration, window, cx)
}

/// Visible repeating indicators subscribe for one tick only. A busy sidebar and a running tool
/// share a timer, and no timer is rearmed once the last indicator leaves the viewport.
#[derive(Default)]
struct IndicatorClocks(HashMap<AnyWindowHandle, Vec<EntityId>>);

impl Global for IndicatorClocks {}

fn subscribe(views: &mut Vec<EntityId>, view: EntityId) -> bool {
    let first = views.is_empty();
    if !views.contains(&view) {
        views.push(view);
    }
    first
}

fn schedule_indicator(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    if !window.content_mask().bounds.intersects(&bounds) {
        return;
    }
    let handle = window.window_handle();
    let views = cx.default_global::<IndicatorClocks>().0.entry(handle).or_default();
    if !subscribe(views, window.current_view()) {
        return;
    }
    cx.spawn(async move |cx: &mut AsyncApp| {
        cx.background_executor().timer(Duration::from_secs_f32(1.0 / SPINNER_FPS)).await;
        cx.update(|cx| {
            let Some(views) = cx.global_mut::<IndicatorClocks>().0.remove(&handle) else { return };
            let _ = handle.update(cx, |_, window, cx| {
                if window.is_window_active() && window.is_visible() && allowed(cx) {
                    for view in views {
                        cx.notify(view);
                    }
                }
            });
        });
    })
    .detach();
}

/// Holds an isolated child view entity in window element state WITHOUT calling `observe_keyed_state` on the
/// enclosing view, so 24 FPS indicator ticks only repaint the tiny indicator entity rather than `ChatPane` or `Sidebar`.
fn isolated_view<V: Render + 'static>(
    id: ElementId,
    window: &mut Window,
    cx: &mut App,
    init: impl FnOnce(&mut Context<V>) -> V,
) -> Entity<V> {
    window.with_global_id(id, |global_id, window| {
        window.with_element_state(global_id, |state: Option<Entity<V>>, _| {
            let entity = state.unwrap_or_else(|| cx.new(init));
            (entity.clone(), entity)
        })
    })
}

struct SpinnerView {
    size: Size,
    color: Option<Hsla>,
}

impl Render for SpinnerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
        let moving = window.is_window_active() && window.is_visible() && allowed(cx);
        let phase = (EPOCH.elapsed().as_millis() % 900) as f32 / 900.;
        let icon = Icon::new(IconName::Loader)
            .with_size(self.size)
            .when_some(self.color, |this, color| this.text_color(color));
        div()
            .relative()
            .flex_shrink_0()
            .when(moving, |this| this.on_bounds(schedule_indicator))
            .child(icon.when(moving, |this| this.transform(Transformation::rotate(percentage(phase)))))
    }
}

type PulseBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

struct PulseView {
    build: PulseBuilder,
}

impl Render for PulseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
        let moving = window.is_window_active() && window.is_visible() && allowed(cx);
        let phase = (EPOCH.elapsed().as_millis() % 1600) as f32 / 1600.;
        div()
            .relative()
            .flex_shrink_0()
            .when(moving, |this| this.on_bounds(schedule_indicator))
            .when(moving, |this| this.opacity(pulsating_between(0.5, 1.0)(phase)))
            .child((self.build)(window, cx))
    }
}

enum Mark {
    Spinner(Size, Option<Hsla>),
    Pulse(AnyElement),
    PulseWith(PulseBuilder),
}

#[derive(IntoElement)]
struct Indicator {
    id: ElementId,
    mark: Mark,
}

impl RenderOnce for Indicator {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        match self.mark {
            Mark::Spinner(size, color) => {
                let key = ElementId::NamedChild(self.id.clone().into(), "spinner-view".into());
                let entity = isolated_view(key, window, cx, |_| SpinnerView { size, color });
                let changed = {
                    let view = entity.read(cx);
                    view.size != size || view.color != color
                };
                if changed {
                    entity.update(cx, |view, _| {
                        view.size = size;
                        view.color = color;
                    });
                }
                div().id(self.id).flex_shrink_0().child(entity).into_any_element()
            }
            Mark::PulseWith(build) => {
                let key = ElementId::NamedChild(self.id.clone().into(), "pulse-view".into());
                let entity = isolated_view(key, window, cx, |_| PulseView { build: build.clone() });
                entity.update(cx, |view, _| {
                    view.build = build;
                });
                div().id(self.id).flex_shrink_0().child(entity).into_any_element()
            }
            Mark::Pulse(child) => {
                static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
                let moving = window.is_window_active() && window.is_visible() && allowed(cx);
                let phase = (EPOCH.elapsed().as_millis() % 1600) as f32 / 1600.;
                div()
                    .id(self.id)
                    .relative()
                    .flex_shrink_0()
                    .when(moving, |this| this.on_bounds(schedule_indicator))
                    .when(moving, |this| this.opacity(pulsating_between(0.5, 1.0)(phase)))
                    .child(child)
                    .into_any_element()
            }
        }
    }
}

pub fn pulse(id: impl Into<ElementId>, child: impl IntoElement) -> AnyElement {
    Indicator { id: id.into(), mark: Mark::Pulse(child.into_any_element()) }.into_any_element()
}

/// Phase-locked pulsing indicator rendered inside its own isolated child view so 24 FPS opacity ticks
/// never force the enclosing pane (such as `ChatPane`) to re-render.
pub fn pulse_with(id: impl Into<ElementId>, build: impl Fn(&mut Window, &mut App) -> AnyElement + 'static) -> AnyElement {
    Indicator { id: id.into(), mark: Mark::PulseWith(Rc::new(build)) }.into_any_element()
}

/// Phase-locked loading spinner that stops cleanly under reduced motion.
pub fn spinner(size: Size, cx: &App) -> impl IntoElement {
    spinner_with_id("rainy-spinner", size, None, cx)
}

/// Phase-locked loading spinner with an explicit color.
pub fn spinner_colored(size: Size, color: Hsla, cx: &App) -> impl IntoElement {
    spinner_with_id("rainy-spinner", size, Some(color), cx)
}

/// Phase-locked loading spinner with a caller-supplied [`ElementId`] for views that may show more than
/// one spinner concurrently (lists, cards, or multi-section pages).
pub fn spinner_with_id(id: impl Into<ElementId>, size: Size, color: Option<Hsla>, _cx: &App) -> AnyElement {
    Indicator { id: id.into(), mark: Mark::Spinner(size, color) }.into_any_element()
}

/// One-shot entrance animation: gentle vertical settle (`dy_px -> 0`) + fade (`0 -> 1`).
///
/// Wraps `element` in a relative container so any positioning on `element` itself is preserved. Runs once per `id`,
/// then stops permanently (0 frames at rest). Honors `cx.reduce_motion()` and `RAINY_REDUCED_MOTION=1`.
#[allow(dead_code)]
pub fn enter<E: IntoElement>(id: impl Into<ElementId>, dy_px: f32, duration: Duration, element: E, cx: &App) -> AnyElement {
    if !allowed(cx) || duration.is_zero() {
        return element.into_any_element();
    }
    div()
        .relative()
        .child(element)
        .with_animation(id, Animation::new(duration).with_easing(ease_out_cubic), move |el, delta| {
            el.top(px(dy_px * (1.0 - delta))).opacity(delta)
        })
        .into_any_element()
}

/// Measured vertical reveal/collapse backed by `Presence` + `MotionReveal`.
///
/// Suitable for fixed-layout collapsible sections (e.g. `ChangesBar`, sidebar groups); avoid inside virtualized
/// `ListState` rows where dynamic height changes would trigger per-frame remeasure jitter.
/// Returns `None` once exited (0 layout/paint), unwraps directly when fully present (0 frames at rest).
#[allow(dead_code)]
pub fn reveal(
    id: impl Into<ElementId>,
    open: bool,
    duration: Duration,
    build: impl FnOnce() -> AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let id: ElementId = id.into();
    let effective = if allowed(cx) { duration } else { Duration::ZERO };
    let sample = Presence::new(id.clone(), open).transition(transition_policy(effective)).sample(window, cx);
    if !sample.should_render() {
        return None;
    }
    if sample.phase == PresencePhase::Present {
        return Some(build());
    }
    let reveal_id = ElementId::NamedChild(id.into(), "reveal".into());
    Some(MotionReveal::new(reveal_id, sample.progress, div().w_full().opacity(sample.progress).child(build()).into_any_element()).into_any_element())
}

/// Orientation of a sliding selection indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// Edge placement of [`sliding_bar`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum BarEdge {
    Top,
    Bottom,
    Left,
    Right,
}

/// Visual options for [`sliding_pill`].
#[derive(Clone, Copy, Debug)]
pub struct PillStyle {
    pub bg: Hsla,
    pub radius: Pixels,
    pub gap: Pixels,
}

/// Visual options for [`sliding_bar`].
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct BarStyle {
    pub axis: Axis,
    pub edge: BarEdge,
    pub color: Hsla,
    pub thickness: Pixels,
    pub inset: Pixels,
    pub gap: Pixels,
}

/// Prepaint observation of an element's padding box: its bounds less any border, measured from its top-left corner.
/// `ElementExt::on_prepaint` adds its probe without insets, so the probe takes its static position at the start of
/// the content and reports bounds moved by the element's padding; a sliding pill then sat beside its item.
pub trait OnBounds: ParentElement + Sized {
    fn on_bounds(self, callback: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static) -> Self {
        self.child(canvas(move |bounds, window, cx| callback(bounds, window, cx), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
    }
}

impl<T: ParentElement> OnBounds for T {}

/// Prepaint-measured layout bounds for a group of selectable items.
#[derive(Default)]
struct IndicatorTrack {
    container: Option<Bounds<Pixels>>,
    items: Vec<Option<Bounds<Pixels>>>,
    placed: Option<(f32, f32)>,
}

impl IndicatorTrack {
    fn resize(&mut self, count: usize) {
        if self.items.len() != count {
            self.items.resize(count, None);
        }
    }

    /// Relative `(offset, extent)` along `axis` for `selected`, if both container and item were measured.
    fn target(&self, selected: usize, axis: Axis) -> Option<(f32, f32)> {
        let container = self.container?;
        let item = (*self.items.get(selected)?)?;
        let (offset, extent) = match axis {
            Axis::Horizontal => (f32::from(item.origin.x - container.origin.x), f32::from(item.size.width)),
            Axis::Vertical => (f32::from(item.origin.y - container.origin.y), f32::from(item.size.height)),
        };
        (extent > 0.0).then_some((offset, extent))
    }
}

/// Horizontal row of items with a single-quad spring-animated pill background behind the `selected` item.
///
/// The indicator snaps immediately on first mount and under reduced motion, and requests 0 frames at rest.
pub fn sliding_pill(
    id: impl Into<ElementId>,
    selected: usize,
    items: Vec<AnyElement>,
    style: PillStyle,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let id: ElementId = id.into();
    let count = items.len();
    let track = track_for(&id, count, window, cx);
    let view = window.current_view();
    let indicator = {
        let mut guard = track.borrow_mut();
        let target = guard.target(selected, Axis::Horizontal);
        guard.placed = target;
        target
    }
    .map(|(target_x, target_w)| {
        let cur_x = spring_value((id.clone(), "pill-x"), px(target_x), SPRING_INDICATOR, window, cx);
        let cur_w = spring_value((id.clone(), "pill-w"), px(target_w), SPRING_INDICATOR, window, cx);
        div().absolute().top_0().bottom_0().left(cur_x).w(cur_w).rounded(style.radius).bg(style.bg)
    });

    let container_track = track.clone();
    div()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap(style.gap)
        .on_bounds(move |bounds, _, _| {
            container_track.borrow_mut().container = Some(bounds);
        })
        .children(indicator)
        .children(wrap_measured_items(items, selected, Axis::Horizontal, track, view))
}

/// Row or column of items with a crisp single-quad spring-animated accent bar along `edge` of the `selected` item.
///
/// `style.thickness` is the bar's minor dimension (e.g. `px(2.)` for tabs, `px(2.5)` for sidebar nav); `style.inset`
/// shortens the bar symmetrically along its major axis so vertical nav bars sit centered beside their row.
#[allow(dead_code)]
pub fn sliding_bar(
    id: impl Into<ElementId>,
    selected: usize,
    items: Vec<AnyElement>,
    style: BarStyle,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let id: ElementId = id.into();
    let count = items.len();
    let track = track_for(&id, count, window, cx);
    let view = window.current_view();
    let inset_f = f32::from(style.inset);
    let indicator = {
        let mut guard = track.borrow_mut();
        let target = guard.target(selected, style.axis);
        guard.placed = target;
        target
    }
    .map(|(target_pos, target_ext)| {
        let cur_pos = spring_value((id.clone(), "bar-p"), px(target_pos), SPRING_INDICATOR, window, cx);
        let cur_ext = spring_value((id.clone(), "bar-e"), px(target_ext), SPRING_INDICATOR, window, cx);
        let bar_pos = cur_pos + px(inset_f);
        let bar_ext = (cur_ext - px(inset_f * 2.0)).max(px(2.0));
        let base = div().absolute().rounded_full().bg(style.color);
        match (style.axis, style.edge) {
            (Axis::Horizontal, BarEdge::Top) => base.top_0().left(bar_pos).w(bar_ext).h(style.thickness),
            (Axis::Horizontal, _) => base.bottom_0().left(bar_pos).w(bar_ext).h(style.thickness),
            (Axis::Vertical, BarEdge::Right) => base.right_0().top(bar_pos).h(bar_ext).w(style.thickness),
            (Axis::Vertical, _) => base.left_0().top(bar_pos).h(bar_ext).w(style.thickness),
        }
    });

    let container_track = track.clone();
    let container = match style.axis {
        Axis::Horizontal => div().relative().flex().flex_row().items_center().gap(style.gap),
        Axis::Vertical => div().relative().flex().flex_col().gap(style.gap),
    };
    container
        .on_bounds(move |bounds, _, _| {
            container_track.borrow_mut().container = Some(bounds);
        })
        .children(wrap_measured_items(items, selected, style.axis, track, view))
        .children(indicator)
}

fn track_for(id: &ElementId, count: usize, window: &mut Window, cx: &mut App) -> Rc<RefCell<IndicatorTrack>> {
    let key = ElementId::NamedChild(id.clone().into(), "indicator-track".into());
    let track = window.use_keyed_state(key, cx, |_, _| Rc::new(RefCell::new(IndicatorTrack::default()))).read(cx).clone();
    track.borrow_mut().resize(count);
    track
}

fn wrap_measured_items(
    items: Vec<AnyElement>,
    selected: usize,
    axis: Axis,
    track: Rc<RefCell<IndicatorTrack>>,
    view: EntityId,
) -> impl Iterator<Item = Div> {
    items.into_iter().enumerate().map(move |(index, item)| {
        let track = track.clone();
        let is_selected = index == selected;
        div()
            .relative()
            .on_bounds(move |bounds, window, _| {
                let mut guard = track.borrow_mut();
                if let Some(slot) = guard.items.get_mut(index) {
                    *slot = Some(bounds);
                }
                if is_selected
                    && let Some(measured) = guard.target(index, axis)
                {
                    let moved = guard.placed.is_none_or(|(p, e)| (p - measured.0).abs() > 0.5 || (e - measured.1).abs() > 0.5);
                    if moved {
                        window.on_next_frame(move |_, cx| cx.notify(view));
                    }
                }
            })
            .child(item)
    })
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn multiple_marks_wake_each_view_once_per_tick() {
        let mut views = Vec::new();
        let (sidebar, tool) = (EntityId::from(1), EntityId::from(2));
        assert!(subscribe(&mut views, sidebar));
        assert!(!subscribe(&mut views, sidebar));
        assert!(!subscribe(&mut views, tool));
        assert_eq!(views, [sidebar, tool]);
        views.clear();
        assert!(subscribe(&mut views, tool));
        assert_eq!(views, [tool]);
    }

    #[test]
    fn ease_out_cubic_bounds_and_monotonic() {
        assert_eq!(ease_out_cubic(-0.5), 0.0);
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        assert!(ease_out_cubic(0.25) > 0.5);
        assert!(ease_out_cubic(0.5) > ease_out_cubic(0.25));
        assert!(ease_out_cubic(0.9) < 1.0);
    }

    #[test]
    fn tokens_stay_calm_and_bounded() {
        const {
            assert!(PULSE_FPS <= 30.0 && SPINNER_FPS <= 30.0);
            assert!(OPTICS_IDLE_FPS <= OPTICS_BURST_FPS && OPTICS_BURST_FPS <= 24.0);
        }
        assert!(FAST < NORMAL && NORMAL < SETTLE);
        assert!(SPRING_INDICATOR.epsilon() >= 0.1);
        assert!(SPRING_SLIDER.epsilon() >= 0.1);
        assert!(SPRING_VALUE.epsilon() <= 0.01);
    }

    #[test]
    fn indicator_track_computes_relative_bounds_along_both_axes() {
        let mut track = IndicatorTrack::default();
        track.resize(3);
        track.container = Some(Bounds::new(point(px(100.), px(40.)), size(px(300.), px(120.))));
        track.items[1] = Some(Bounds::new(point(px(180.), px(72.)), size(px(90.), px(32.))));
        assert_eq!(track.target(1, Axis::Horizontal), Some((80.0, 90.0)));
        assert_eq!(track.target(1, Axis::Vertical), Some((32.0, 32.0)));
        assert_eq!(track.target(0, Axis::Horizontal), None);
        assert_eq!(track.target(9, Axis::Horizontal), None);
    }

    #[test]
    fn reduced_motion_env_and_resolution_stay_consistent() {
        for truthy in ["1", " 1 ", "true", "TRUE", "Yes", "on", " On "] {
            assert!(parse_reduced_motion_env(truthy), "{truthy}");
        }
        for falsy in ["", "0", "false", "no", "off", "2"] {
            assert!(!parse_reduced_motion_env(falsy), "{falsy}");
        }
        // Env override always forces reduced motion even when OS animations are enabled.
        assert!(resolve_reduced_motion(true, true));
        assert!(resolve_reduced_motion(true, false));
        // Without env override, reduced motion mirrors the inverse of OS animations.
        assert!(!resolve_reduced_motion(false, true));
        assert!(resolve_reduced_motion(false, false));
    }
}
