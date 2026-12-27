//! Which model runs in which agent: ribbons from the models to the agents.
//! The pointer lights a ribbon through live values, without a new view.

use std::cell::Cell;
use std::rc::Rc;

use px_ui::theme::{digits, size};
use px_ui::{Theme, logos, motion};
use rune::{El, Live, LiveShape, LiveText, Path, Shape, col, el, row, text};

use crate::model::{Flow, Group, Node, OTHER, Page, Ribbon};
use crate::view::{Look, button_like, dot, named};

/// Room for the names at the left and the right.
const LEFT: f32 = 230.0;
const RIGHT: f32 = 190.0;
const BAR: f32 = 8.0;

struct Hover {
    width: Cell<f32>,
    at: Cell<Option<usize>>,
    lit: LiveShape,
    shown: Live<f32>,
    place: Live<[f32; 2]>,
    title: LiveText,
    amount: LiveText,
}

impl Default for Hover {
    fn default() -> Self {
        Self {
            width: Cell::new(0.0),
            at: Cell::new(None),
            lit: LiveShape::default(),
            shown: Live::new(0.0),
            place: Live::new([0.0; 2]),
            title: LiveText::new(""),
            amount: LiveText::new(""),
        }
    }
}

fn outline(r: &Ribbon, width: f32) -> Path {
    let (x1, x2) = (LEFT + BAR, width - RIGHT);
    let mid = (LEFT + x2) / 2.0;
    let ([a, h1], [b, h2]) = (r.left, r.right);
    Path::new()
        .move_to([x1, a])
        .cubic_to([mid, a], [mid, b], [x2, b])
        .line_to([x2, b + h2])
        .cubic_to([mid, b + h2], [mid, a + h1], [x1, a + h1])
        .close()
}

/// The ribbon at a point. The last one lies on top.
fn ribbon_at(ribbons: &[Ribbon], width: f32, [x, y]: [f32; 2]) -> Option<usize> {
    let (x1, x2) = (LEFT + BAR, width - RIGHT);
    if x < x1 || x > x2 {
        return None;
    }
    let mid = (LEFT + x2) / 2.0;
    let (mut low, mut high) = (0f32, 1f32);
    for _ in 0..14 {
        let t = (low + high) / 2.0;
        let u = 1.0 - t;
        if u * u * u * x1 + 3.0 * u * t * mid + t * t * t * x2 < x {
            low = t;
        } else {
            high = t;
        }
    }
    let part = low * low * (3.0 - 2.0 * low);
    ribbons.iter().rposition(|r| {
        let top = r.left[0] + (r.right[0] - r.left[0]) * part;
        let tall = r.left[1] + (r.right[1] - r.left[1]) * part;
        y >= top - 1.0 && y <= top + tall + 1.0
    })
}

pub fn view(t: &Rc<Theme>, look: &Look, page: &Rc<Page>, flow: &Flow) -> El {
    let slot = rune::runtime_slot(Rc::<Hover>::default, None::<fn(&mut Rc<Hover>, u64)>);
    let hover = slot.borrow().clone();
    let (kept, theme, colors) = (page.clone(), t.clone(), look.clone());
    let ribbons = move |[w, _]: [f32; 2], _: f32| {
        let mut shape = Shape::new();
        let Some(f) = &kept.flow else { return shape };
        for r in &f.ribbons {
            shape = shape.fill_path(
                &outline(r, w),
                theme
                    .agent(colors.id(r.agent))
                    .alpha(if r.dim { 0.08 } else { 0.4 }),
            );
        }
        let block = |shape: Shape, x: f32, n: &Node, color| {
            shape.rounded_rect([x, n.y, BAR, n.h], 2.0, color)
        };
        for n in &f.models {
            shape = block(
                shape,
                LEFT,
                n,
                if n.id == OTHER {
                    theme.text.alpha(0.22)
                } else {
                    colors.openness(n.id)
                },
            );
        }
        for n in &f.agents {
            shape = block(shape, w - RIGHT, n, theme.agent(colors.id(n.id)));
        }
        shape
    };
    let node = |group: Group, n: &Node| {
        let share = text(n.share.clone())
            .font(digits(size::CAPTION))
            .color(t.muted);
        let name = if n.id == OTHER {
            text(n.name.clone()).font(size::SMALL).color(t.text)
        } else {
            named(t, &n.name, look.color(t, group, n.id), size::SMALL)
        }
        .truncate();
        let logo = (n.id != OTHER).then(|| look.logo(t, group, n.id, 18.0));
        let place = row().h(26.0).gap(7.0).center_y();
        let place = match group {
            Group::Model => place
                .child(share)
                .child(name)
                .children(logo)
                .justify_end()
                .absolute(0.0, n.y + n.h / 2.0 - 13.0)
                .w(LEFT - 8.0),
            _ => place
                .children(logo)
                .child(name)
                .child(share)
                .pin(None, Some(n.y + n.h / 2.0 - 13.0), Some(0.0), None)
                .w(RIGHT - 16.0),
        };
        match &n.work {
            Some(work) => {
                let work = work.clone();
                button_like(
                    place,
                    format!("flow {group:?} {}", n.id),
                    &format!("{}, {}. Open in Work", n.name, n.share),
                    move |app, _| app.go_work(work.clone()),
                )
            }
            None => place.key(format!("flow rest {group:?}")),
        }
    };
    let (sized, left, moved, kept, theme, colors) = (
        hover.clone(),
        hover.clone(),
        hover.clone(),
        page.clone(),
        t.clone(),
        look.clone(),
    );
    let read_out = col()
        .key("flow read-out")
        .absolute(0.0, 0.0)
        .w(250.0)
        .h(48.0)
        .px(11.0)
        .py(6.0)
        .gap(2.0)
        .radius(10.0)
        .fill(t.raised.alpha(0.97))
        .border(1.0, t.border_strong)
        .raise()
        .inert()
        .live_offset(&hover.place)
        .live_opacity(hover.shown.smooth(motion::SNAP))
        .child(
            text("")
                .w_full()
                .h(17.0)
                .font(size::STRONG)
                .color(t.text)
                .truncate()
                .live_text(&hover.title),
        )
        .child(
            text("")
                .w_full()
                .h(16.0)
                .font(digits(size::SMALL))
                .color(t.text_2)
                .live_text(&hover.amount),
        );
    let whole = |e: El| e.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    let plot = el()
        .key("flow")
        .grow(1.0)
        .min_w(700.0)
        .h(flow.height + 4.0)
        .child(
            whole(el().key("ribbons"))
                .shape_with(ribbons)
                .role("img")
                .label(format!("{} from each model to each agent", page.unit)),
        )
        .child(
            whole(el().key("lit"))
                .live_shape(&hover.lit)
                .live_opacity(hover.shown.smooth(motion::SNAP)),
        )
        .child(
            whole(el().key("pointer"))
                .on_layout_any(move |[_, _, w, _], tx| {
                    sized.width.set(w);
                    tx.live_only();
                })
                .on_hover_change_any(move |inside, tx| {
                    if !inside {
                        left.at.set(None);
                        left.shown.set(0.0);
                    }
                    tx.live_only();
                })
                .on_pointer_move_any(move |p, tx| {
                    tx.live_only();
                    let (Some(f), w) = (&kept.flow, moved.width.get()) else {
                        return;
                    };
                    let at = ribbon_at(&f.ribbons, w, [p.x, p.y]);
                    moved.shown.set(if at.is_some() { 1.0 } else { 0.0 });
                    let Some(i) = at else {
                        return moved.at.set(None);
                    };
                    moved.place.set([
                        (p.x + 14.0).min(w - 254.0),
                        (p.y + 14.0).min((f.height - 44.0).max(0.0)),
                    ]);
                    if moved.at.replace(Some(i)) == Some(i) {
                        return;
                    }
                    let r = &f.ribbons[i];
                    moved.title.set(&*r.title);
                    moved.amount.set(format!("{} · {}", r.amount, r.share));
                    let color = theme.agent(colors.id(r.agent)).alpha(0.4);
                    moved
                        .lit
                        .update(|shape| shape.fill_path(&outline(r, w), color));
                }),
        )
        .children(flow.models.iter().map(|n| node(Group::Model, n)))
        .children(flow.agents.iter().map(|n| node(Group::Agent, n)))
        .child(read_out);
    let key = [
        ("Closed", Some(false)),
        ("Open", Some(true)),
        ("Not known", None),
    ]
    .map(|(name, open)| {
        row()
            .center_y()
            .gap(6.0)
            .child(dot(logos::openness(open)))
            .child(text(name).font(size::SMALL).color(t.text_2))
    });
    col()
        .w_full()
        .gap(8.0)
        .child(row().w_full().scroll_x().child(plot))
        .child(row().w_full().flex_wrap().gaps(4.0, 16.0).children(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ribbon_under_the_pointer_is_found() {
        let ribbon = |left, right| Ribbon {
            agent: 4,
            left,
            right,
            dim: false,
            title: String::new(),
            amount: String::new(),
            share: String::new(),
        };
        let list = [
            ribbon([0.0, 40.0], [100.0, 40.0]),
            ribbon([50.0, 20.0], [0.0, 20.0]),
        ];
        let (width, end) = (900.0, 900.0 - RIGHT);
        assert_eq!(ribbon_at(&list, width, [LEFT + BAR + 1.0, 20.0]), Some(0));
        assert_eq!(ribbon_at(&list, width, [end - 1.0, 10.0]), Some(1));
        assert_eq!(ribbon_at(&list, width, [end - 1.0, 60.0]), None);
        assert_eq!(ribbon_at(&list, width, [10.0, 20.0]), None);
    }
}
