//! The graph page of the swarm pane: the parts of the work as a hive of cells around the coordinator, each cell
//! with its kittens and how many of them are done. Cells are flat-topped hexagons on axial coordinates, the
//! coordinator in the middle, the parts filling the first ring and then the second.

use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::SwarmView;
use super::crew::{Crew, State};
use crate::ui::motion::OnBounds as _;
use crate::ui::optics::pet::{self, Look};
use crate::ui::{tr, trf};

/// The cells around the middle, in the order parts take them: the first ring, then the second.
const CELLS: [(i32, i32); 18] = [
    (0, -1),
    (1, 0),
    (-1, 1),
    (1, -1),
    (-1, 0),
    (0, 1),
    (0, -2),
    (1, -2),
    (2, -2),
    (2, -1),
    (2, 0),
    (1, 1),
    (0, 2),
    (-1, 2),
    (-2, 2),
    (-2, 1),
    (-2, 0),
    (-1, -1),
];
/// The largest and the smallest cell radius.
const MOST: f32 = 112.;
const LEAST: f32 = 50.;
/// Below this radius a cell leaves out its title.
const ROOMY: f32 = 66.;
/// Kittens drawn in one cell.
const KITTENS: usize = 3;
const MARGIN: f32 = 12.;

/// The centre of the cell at axial `(q, r)` for a radius of 1.
fn centre((q, r): (i32, i32)) -> (f32, f32) {
    (1.5 * q as f32, 3f32.sqrt() * (r as f32 + q as f32 / 2.))
}

/// The cells of the middle and of `parts` parts, the cell radius that fits a pane of `(width, height)`, the offset
/// of the middle and the size of the whole hive, at least the pane's height when `fill`, centred in it.
fn layout(parts: usize, (width, height): (f32, f32), fill: bool) -> (Vec<(i32, i32)>, f32, (f32, f32), (f32, f32)) {
    // Two parts sit above and below her rather than askew.
    let around: &[(i32, i32)] = if parts == 2 { &[(0, -1), (0, 1)] } else { &CELLS[..parts.min(CELLS.len())] };
    let cells: Vec<(i32, i32)> = std::iter::once((0, 0)).chain(around.iter().copied()).collect();
    let (mut left, mut right, mut top, mut bottom) = (0f32, 0f32, 0f32, 0f32);
    for &cell in &cells {
        let (x, y) = centre(cell);
        left = left.min(x);
        right = right.max(x);
        top = top.min(y);
        bottom = bottom.max(y);
    }
    let (across, down) = (right - left + 2., bottom - top + 3f32.sqrt());
    let tall = if height > 0. { (height - 2. * MARGIN) / down } else { f32::MAX };
    let radius = if width > 0. { ((width - 2. * MARGIN) / across).min(tall).clamp(LEAST, MOST) } else { LEAST };
    let mut size = (across * radius + 2. * MARGIN, down * radius + 2. * MARGIN);
    let room = width.max(size.0);
    let below = if fill { ((height - size.1) / 2.).max(0.) } else { 0. };
    let middle = ((room - (right - left + 2.) * radius) / 2. + (1. - left) * radius, below + MARGIN + (3f32.sqrt() / 2. - top) * radius);
    if fill {
        size.1 = size.1.max(height);
    }
    (cells, radius, middle, size)
}

impl SwarmView {
    pub(super) fn render_hive(&self, crew: &Crew, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let parts = crew.groups.len().min(CELLS.len());
        let hidden: usize = crew.groups[parts..].iter().map(|group| group.mates.len()).sum();
        let (cells, radius, middle, size) = layout(parts, self.hive_size.get(), hidden == 0 && parts > 0);
        let place = |cell: (i32, i32)| {
            let (x, y) = centre(cell);
            (middle.0 + x * radius, middle.1 + y * radius)
        };
        // The colour of each cell: hers in the middle, a part's that of its first kitten, green once all are done.
        let mut tints = vec![(theme.muted_foreground, false)];
        for group in &crew.groups[..parts] {
            let (done, all) = crew.done_of(group);
            let look = group.mates.first().map(|&index| crew.mates[index].look).unwrap_or(Look::Member(0));
            tints.push((pet::look_tint(look), all > 0 && done == all));
        }
        let shapes: Vec<((f32, f32), Hsla, Hsla)> = cells
            .iter()
            .zip(&tints)
            .enumerate()
            .map(|(index, (&cell, &(tint, done)))| {
                let edge = if done { theme.success } else if index == 0 { theme.border } else { tint };
                let fill = if index == 0 { theme.secondary } else { tint.opacity(if theme.mode.is_dark() { 0.12 } else { 0.16 }) };
                (place(cell), fill, edge)
            })
            .collect();
        let dark = theme.mode.is_dark();
        let paint = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let corner = |(x, y): (f32, f32), turn: usize, scale: f32| {
                    let angle = std::f32::consts::PI / 3. * turn as f32;
                    point(bounds.origin.x + px(x + radius * scale * angle.cos()), bounds.origin.y + px(y + radius * scale * angle.sin()))
                };
                for &(at, fill, edge) in &shapes {
                    let mut body = PathBuilder::fill();
                    body.move_to(corner(at, 0, 0.94));
                    for turn in 1..6 {
                        body.line_to(corner(at, turn, 0.94));
                    }
                    body.close();
                    if let Ok(path) = body.build() {
                        window.paint_path(path, fill);
                    }
                    let mut line = PathBuilder::stroke(px(1.5));
                    line.move_to(corner(at, 0, 0.94));
                    for turn in 1..=6 {
                        line.line_to(corner(at, turn % 6, 0.94));
                    }
                    if let Ok(path) = line.build() {
                        window.paint_path(path, edge.opacity(if dark { 0.55 } else { 0.7 }));
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let (box_w, box_h) = (radius * 1.5, radius * 3f32.sqrt() * 0.86);
        let roomy = radius >= ROOMY;
        let frame = |index: usize, at: (f32, f32)| {
            v_flex()
                .id(("swarm-hive-cell", index))
                .absolute()
                .left(px(at.0 - box_w / 2.))
                .top(px(at.1 - box_h / 2.))
                .w(px(box_w))
                .h(px(box_h))
                .gap_0p5()
                .items_center()
                .justify_center()
                .overflow_hidden()
        };
        let members = crew.members().count();
        let done = crew.members().filter(|mate| mate.state == State::Done).count();
        let lead_state = crew.mates.iter().find(|mate| mate.lead).map(|mate| mate.state).unwrap_or(State::Idle);
        let mut contents: Vec<AnyElement> = vec![
            frame(0, place(cells[0]))
                .child(pet::portrait(Look::Lead, lead_state.mood(), px(radius * if roomy { 0.98 } else { 0.9 }), true))
                .when(members > 0, |this| this.child(div().text_xs().text_color(theme.muted_foreground).child(trf(cx, "agent.swarmDoneOf", &[("done", &done), ("total", &members)]))))
                .into_any_element(),
        ];
        for (index, group) in crew.groups[..parts].iter().enumerate() {
            let (done, all) = crew.done_of(group);
            let only = (group.mates.len() == 1).then(|| crew.mates[group.mates[0]].clone());
            let kittens = h_flex().gap_0p5().items_end().children(group.mates.iter().take(KITTENS).map(|&mate| {
                let mate = &crew.mates[mate];
                pet::portrait(mate.look, mate.state.mood(), px(radius * if group.mates.len() == 1 { 0.5 } else { 0.38 }), false)
            }));
            let more = group.mates.len().saturating_sub(KITTENS);
            let mut cell = frame(index + 1, place(cells[index + 1]))
                .when(roomy && only.as_ref().is_none_or(|mate| mate.name != group.title), |this| this.child(div().max_w(px(box_w)).px_1().text_xs().font_medium().text_center().whitespace_normal().line_clamp(2).text_ellipsis().child(group.title.clone())))
                .child(h_flex().gap_1().items_end().child(kittens).when(more > 0, |this| this.child(div().text_xs().text_color(theme.muted_foreground).child(format!("+{more}")))))
                .when_some(only.as_ref(), |this, mate| this.child(div().max_w(px(box_w)).truncate().text_xs().text_color(mate.state.color(&theme)).child(mate.name.clone())))
                .when(only.is_none(), |this| {
                    this.child(div().text_xs().text_color(if all > 0 && done == all { theme.success } else { theme.muted_foreground }).child(trf(cx, "agent.swarmDoneOf", &[("done", &done), ("total", &all)])))
                });
            if let Some(mate) = only {
                let external = crew.external;
                cell = cell.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.open_mate(mate.key.clone(), external, cx)));
            }
            contents.push(cell.into_any_element());
        }
        let pane = self.hive_size.clone();
        let hive = div().relative().flex_none().w_full().min_w(px(size.0)).h(px(size.1)).child(paint).children(contents);
        v_flex()
            .id("swarm-hive")
            .size_full()
            .overflow_scroll()
            .on_bounds(move |bounds, window, _| {
                let measured = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let known = pane.get();
                if (measured.0 - known.0).abs() > 0.5 || (measured.1 - known.1).abs() > 0.5 {
                    pane.set(measured);
                    window.request_animation_frame();
                }
            })
            .child(hive)
            .when(hidden > 0, |this| this.child(div().px_3().pb_3().text_xs().text_color(theme.muted_foreground).child(trf(cx, "agent.swarmMore", &[("count", &hidden)]))))
            .when(crew.groups.is_empty(), |this| this.child(div().px_3().text_sm().text_center().text_color(theme.muted_foreground).child(tr(cx, "agent.swarmWaitingFirst"))))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{CELLS, LEAST, MOST, layout};

    #[test]
    fn cells_never_overlap_and_the_hive_fits_its_pane() {
        let mut seen: Vec<(i32, i32)> = vec![(0, 0)];
        for cell in CELLS {
            assert!(!seen.contains(&cell));
            // Each cell touches one placed before it, so the hive has no holes.
            assert!(seen.iter().any(|&(q, r)| (q - cell.0).abs().max((r - cell.1).abs()).max((q + r - cell.0 - cell.1).abs()) == 1), "{cell:?}");
            seen.push(cell);
        }
        for parts in [0, 1, 6, 7, 18] {
            let (cells, radius, _, size) = layout(parts, (480., 600.), parts > 0);
            assert_eq!(cells.len(), parts + 1);
            assert!((LEAST..=MOST).contains(&radius));
            assert!(radius == LEAST || (size.0 <= 480. + 0.5 && size.1 <= 600. + 0.5), "{parts}: {size:?}");
        }
    }
}
