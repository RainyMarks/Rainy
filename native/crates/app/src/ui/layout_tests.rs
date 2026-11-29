//! Layout regression tests: views drawn on GPUI's test platform (no window, no GPU), the places of their rows read back
//! through canvases, which are told where they were laid out. The first guards the Agent sidebar's folding groups: a
//! `MotionReveal` in a column holding more than it has room for (a long list that scrolls) was squeezed by flex
//! shrinking until its rows were cut off and the column never scrolled, from 5.0.0 until 5.0.3 fixed it in
//! vendor/gpui-base.

use ::core::prelude::v1::test;
use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::base::motion::MotionReveal;
use gpui_kit::component::v_flex;
use gpui_kit::*;

/// Where each probe row was laid out, in the order they were drawn.
#[derive(Clone, Default)]
struct Probes(Rc<RefCell<Vec<Bounds<Pixels>>>>);

impl Probes {
    /// A row of `height` pixels that records where it is laid out.
    fn row(&self, height: f32) -> AnyElement {
        let probes = self.0.clone();
        div()
            .w_full()
            .h(px(height))
            .child(canvas(move |bounds, _, _| probes.borrow_mut().push(bounds), |_, _, _, _| {}).size_full())
            .into_any_element()
    }

    fn take(&self) -> Vec<Bounds<Pixels>> {
        std::mem::take(&mut *self.0.borrow_mut())
    }
}

/// The sidebar's shape: groups of two 30-pixel rows, each unfolded by a reveal, in a 100-pixel column that scrolls.
struct Groups {
    probes: Probes,
    groups: usize,
}

impl Render for Groups {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex().id("groups").w(px(200.)).h(px(100.)).overflow_y_scroll().children((0..self.groups).map(|group| {
            let body = v_flex().w_full().child(self.probes.row(30.)).child(self.probes.row(30.)).into_any_element();
            MotionReveal::new(ElementId::Name(format!("group-{group}").into()), 1.0, body)
        }))
    }
}

/// Draw `groups` groups until the reveals have measured their rows, and say where the rows were laid out.
fn draw_groups(groups: usize) -> Vec<Bounds<Pixels>> {
    let mut app = TestApp::new();
    let probes = Probes::default();
    let view = probes.clone();
    let mut window = app.open_window(move |_, _| Groups { probes: view, groups });
    // A reveal learns its rows' height in one frame and lays itself out at that height in the next.
    for _ in 0..3 {
        probes.take();
        window.draw();
    }
    probes.take()
}

#[test]
fn a_revealed_group_keeps_its_height_in_a_column_that_scrolls() {
    // 300 pixels of rows in a 100-pixel column: each row keeps its 30 pixels, one under the other, and the column
    // scrolls over the rest.
    let rows = draw_groups(5);
    assert_eq!(rows.len(), 10);
    let top = rows[0].origin.y;
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row.size.height, px(30.), "height of row {index}");
        assert_eq!(row.origin.y - top, px(30. * index as f32), "place of row {index}");
    }
}

#[test]
fn groups_that_fit_lie_one_under_the_other() {
    let rows = draw_groups(1);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].origin.y - rows[0].origin.y, px(30.));
}
