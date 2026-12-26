//! The read-out under the pointer and the labels below a chart. Both follow
//! the pointer and the width through live values, without a new view, so they
//! also work inside `rune::memo`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{
    Align, Color, El, LineCap, Live, LiveShape, LiveText, Shadow, TextStyle, col, el, row, text,
};

use super::{Style, cover, label_font, pose, scale};
use crate::motion;
use crate::theme::{Theme, digits, size};

/// More labels than this are never shown.
pub const LABELS: usize = 14;
/// More series than this end in one row for the rest.
const ROWS: usize = 12;
const ROW: f32 = 18.0;
/// The space inside the read-out, at the sides and at the top.
const SIDE: f32 = 12.0;
const TOP: f32 = 8.0;

type Formatted = Rc<dyn Fn(f32) -> String>;

/// What the chart shows now.
pub struct Shown {
    pub style: Style,
    pub count: usize,
    pub height: f32,
    pub gutter: f32,
    pub top: f32,
    pub totals: Vec<f32>,
    pub heads: Vec<String>,
    pub series: Vec<(Rc<str>, Color, Rc<[f32]>)>,
    pub format: Formatted,
    /// Empty: no labels.
    pub labels: Vec<Rc<str>>,
    /// The width of the longest label.
    pub widest: f32,
    pub ink: Color,
    pub ring: Color,
}

struct Row {
    shown: Live<f32>,
    color: Live<Color>,
    name: LiveText,
    value: LiveText,
    share: LiveText,
}

pub struct Hover {
    data: RefCell<Option<Shown>>,
    width: Cell<f32>,
    column: Cell<Option<usize>>,
    pointer: Cell<[f32; 2]>,
    /// The column's mark: a shade behind bars, a rule with dots over lines.
    mark: LiveShape,
    opacity: Live<f32>,
    at: Live<[f32; 2]>,
    /// Width of the names and of the values, then of the whole read-out.
    size: Cell<[f32; 3]>,
    tall: Live<f32>,
    head: LiveText,
    total: LiveText,
    rows: RefCell<Vec<Rc<Row>>>,
    labels: [(LiveText, Live<[f32; 2]>); LABELS],
}

/// The live values of each chart on screen, by key.
#[derive(Default)]
struct Charts(HashMap<String, Rc<Hover>>);

impl Hover {
    pub fn of(key: &str, series: usize) -> Rc<Hover> {
        let charts = rune::runtime_slot(
            Charts::default,
            Some(|c: &mut Charts, _| c.0.retain(|_, h| Rc::strong_count(h) > 1)),
        );
        let hover = charts
            .borrow_mut()
            .0
            .entry(key.to_string())
            .or_insert_with(|| {
                Rc::new(Hover {
                    data: RefCell::new(None),
                    width: Cell::new(0.0),
                    column: Cell::new(None),
                    pointer: Cell::new([0.0; 2]),
                    mark: LiveShape::default(),
                    opacity: Live::new(0.0),
                    at: Live::new([0.0; 2]),
                    size: Cell::new([80.0, 50.0, 200.0]),
                    tall: Live::new(ROW),
                    head: LiveText::new(""),
                    total: LiveText::new(""),
                    rows: RefCell::default(),
                    labels: std::array::from_fn(|_| (LiveText::new(""), Live::new([0.0; 2]))),
                })
            })
            .clone();
        let mut rows = hover.rows.borrow_mut();
        while rows.len() < series.min(ROWS) {
            rows.push(Rc::new(Row {
                shown: Live::new(0.0),
                color: Live::new(Color::TRANSPARENT),
                name: LiveText::new(""),
                value: LiveText::new(""),
                share: LiveText::new(""),
            }));
        }
        drop(rows);
        hover
    }

    pub fn show(&self, data: Shown) {
        let wide = |s: &str, font| rune::text::measure(s, &[], font, None).0;
        let names = data
            .series
            .iter()
            .map(|s| wide(&s.0, size::SMALL))
            .fold(70.0, f32::max)
            .min(230.0)
            .ceil();
        let highest = data.totals.iter().copied().fold(0.0, f32::max);
        // Smaller values can need more digits than the highest one.
        let values = [highest, highest * 0.7, highest * 0.11]
            .map(|v| wide(&(data.format)(v), digits(size::STRONG)));
        let values = (values.into_iter().fold(34.0, f32::max) + 6.0).ceil();
        // A year has 365 heads, almost all as long as these.
        let longest = data.heads.iter().max_by_key(|h| h.chars().count());
        let heads = longest
            .into_iter()
            .chain(data.heads.first())
            .chain(data.heads.last())
            .map(|h| wide(h, size::STRONG))
            .fold(0.0, f32::max);
        let inner = (15.0 + names + 12.0 + values + 42.0).max(heads + 14.0 + values);
        self.size.set([names, values, (inner + 2.0 * SIDE).ceil()]);
        *self.data.borrow_mut() = Some(data);
        self.place_labels();
        if self.column.get().is_some() {
            self.fill();
        }
    }

    pub fn sized(&self, width: f32) {
        if self.width.replace(width) != width {
            self.place_labels();
            if self.column.get().is_some() {
                self.fill();
            }
        }
    }

    pub fn moved(&self, at: [f32; 2]) {
        self.pointer.set(at);
        let width = self.width.get();
        let column = match &*self.data.borrow() {
            Some(d) if d.count > 0 && width > 0.0 => {
                pose::column_at(d.style, at[0], d.count, width)
            }
            _ => return,
        };
        let before = self.column.replace(Some(column));
        if before != Some(column) {
            self.fill();
        } else {
            self.place();
        }
        self.appear(before);
    }

    pub fn leave(&self) {
        self.column.set(None);
        self.opacity.set(0.0);
    }

    /// The next column for the arrow keys, and its values for a screen reader.
    pub fn step(&self, by: isize) -> Option<String> {
        let (column, words) = {
            let data = self.data.borrow();
            let d = data.as_ref().filter(|d| d.count > 0)?;
            let last = d.count as isize - 1;
            let column = match self.column.get() {
                Some(at) => (at as isize).saturating_add(by).clamp(0, last),
                None if by == isize::MIN => 0,
                None => last,
            } as usize;
            let mut words = vec![format!(
                "{} {}",
                d.heads.get(column).map_or("", |h| h),
                (d.format)(d.totals[column])
            )];
            words.extend(
                d.series
                    .iter()
                    .filter(|s| s.2[column] > 0.0)
                    .map(|s| format!("{} {}", s.0, (d.format)(s.2[column]))),
            );
            self.pointer.set([
                pose::middle(d.style, column, d.count, self.width.get()),
                d.height * 0.3,
            ]);
            (column, words.join(", "))
        };
        let before = self.column.replace(Some(column));
        self.fill();
        self.appear(before);
        Some(words)
    }

    /// The read-out glides between columns. The first time it stands in its
    /// place at once, or it would fly in from where it was last.
    fn appear(&self, before: Option<usize>) {
        if before.is_none() {
            self.at.snap(self.at.get());
        }
        self.opacity.set(1.0);
    }

    /// Write the values of the column and mark it.
    fn fill(&self) {
        let data = self.data.borrow();
        let (Some(d), Some(i)) = (&*data, self.column.get()) else {
            return;
        };
        let Some(&total) = d.totals.get(i) else {
            return self.leave();
        };
        self.head.set(d.heads.get(i).map_or("", |h| h));
        self.total.set((d.format)(total));

        // A chart of one thing without a name needs only the total.
        let mut parts: Vec<_> = d
            .series
            .iter()
            .map(|s| (&s.0, s.1, s.2[i]))
            .filter(|p| p.2 > 0.0 && !p.0.is_empty())
            .collect();
        parts.sort_by(|a, b| b.2.total_cmp(&a.2));
        let rows = self.rows.borrow();
        let rest = (parts.len() > rows.len())
            .then(|| parts[rows.len() - 1..].iter().map(|p| p.2).sum::<f32>());
        let hidden = parts.len().saturating_sub(rows.len()) + 1;
        for (r, row) in rows.iter().enumerate() {
            let part = parts.get(r).copied();
            row.shown.set(if part.is_some() { 1.0 } else { 0.0 });
            let Some((name, color, value)) = part else {
                continue;
            };
            let (name, color, value) = match rest.filter(|_| r + 1 == rows.len()) {
                Some(rest) => (Rc::from(format!("{hidden} more")), d.ink, rest),
                None => (name.clone(), color, value),
            };
            row.color.set(color);
            row.name.set(&*name);
            row.value.set((d.format)(value));
            row.share.set(match value / total * 100.0 {
                few if few < 1.0 => "<1%".into(),
                share => format!("{share:.0}%"),
            });
        }
        self.tall
            .set(2.0 * TOP + ROW + 2.0 + parts.len().min(rows.len()) as f32 * ROW);

        let (width, height) = (self.width.get(), d.height);
        let x = pose::middle(d.style, i, d.count, width);
        self.mark.update(|shape| match d.style {
            Style::Bars => {
                let band = width / d.count as f32;
                let wide = band.max(2.0);
                shape.rounded_rect(
                    [x - wide / 2.0, 0.0, wide, height],
                    4f32.min(wide / 3.0),
                    d.ink.alpha(0.14),
                )
            }
            Style::Lines => {
                let mut shape = shape.rect([x.round() - 0.5, 0.0, 1.0, height], d.ink.alpha(0.6));
                for (_, color, values) in &d.series {
                    let at = [x, height - values[i] / d.top * height];
                    for (wide, color) in [(10.0, d.ring), (6.5, *color)] {
                        shape = shape.line(at, [at[0] + 1e-3, at[1]], wide, LineCap::Round, color);
                    }
                }
                shape
            }
        });
        drop((data, rows));
        self.place();
    }

    /// Next to the pointer, inside the chart.
    fn place(&self) {
        let data = self.data.borrow();
        let Some(d) = &*data else { return };
        let ([x, y], [_, _, wide], tall) = (self.pointer.get(), self.size.get(), self.tall.get());
        let (left, right) = (-d.gutter, self.width.get());
        let at = if x + 14.0 + wide <= right {
            x + 14.0
        } else {
            x - 14.0 - wide
        };
        let room = d.height + 18.0 - tall;
        // A read-out taller than the chart lies over what follows.
        let down = if room > -8.0 {
            (y + 14.0).min(room)
        } else {
            y + 14.0
        };
        self.at.set([
            at.clamp(left, (right - wide).max(left)).round(),
            down.round(),
        ]);
    }

    /// Which labels fit, and where.
    fn place_labels(&self) {
        let data = self.data.borrow();
        let Some(d) = &*data else { return };
        let width = self.width.get();
        let count = d.labels.len();
        let stride = scale::label_stride(count, d.widest, width, LABELS);
        let mut shown = d.labels.iter().enumerate().step_by(stride);
        let mut before = f32::MIN;
        for (words, at) in &self.labels {
            let next = shown.next().filter(|_| width > 0.0).and_then(|(i, label)| {
                let wide = rune::text::measure(label, &[], label_font(), None).0;
                let x = pose::middle(d.style, i, d.count, width) - wide / 2.0;
                let x = x.clamp(6.0 - d.gutter, (width - wide).max(6.0 - d.gutter));
                (x >= before + 8.0 || before == f32::MIN).then(|| {
                    before = x + wide;
                    (label, x)
                })
            });
            words.set(next.map_or("", |(label, _)| &**label));
            if let Some((_, x)) = next {
                at.snap([x.round(), 0.0]);
            }
        }
    }

    /// One place for a label below the chart.
    pub fn label(&self, i: usize, font: TextStyle, ink: Color, gutter: f32, top: f32) -> El {
        let (words, at) = &self.labels[i];
        text("")
            .key(format!("label {i}"))
            .font(font)
            .color(ink)
            .absolute(gutter, top)
            .size(180.0, 16.0)
            .live_text(words)
            .live_offset(at)
            .a11y_hidden()
    }

    pub fn mark(&self) -> El {
        cover(el().key("mark"))
            .live_shape(&self.mark)
            .live_opacity(self.opacity.smooth(motion::SNAP))
    }

    pub fn read_out(&self, t: &Theme) -> El {
        let [names, values, wide] = self.size.get();
        let strong = digits(size::STRONG);
        let line = |r: &Rc<Row>| {
            row()
                .h(ROW)
                .center_y()
                .live_opacity(&r.shown)
                .child(el().size(9.0, 9.0).radius(3.0).live_fill(&r.color))
                .child(
                    text("")
                        .w(names)
                        .h(16.0)
                        .ml(6.0)
                        .font(size::SMALL)
                        .color(t.text_2)
                        .truncate()
                        .live_text(&r.name),
                )
                .child(el().grow(1.0))
                .child(
                    text("")
                        .w(values)
                        .h(16.0)
                        .font(digits(size::SMALL))
                        .color(t.text)
                        .align(Align::End)
                        .live_text(&r.value),
                )
                .child(
                    text("")
                        .w(42.0)
                        .h(16.0)
                        .font(digits(size::CAPTION))
                        .color(t.muted)
                        .align(Align::End)
                        .live_text(&r.share),
                )
        };
        col()
            .key("read-out")
            .absolute(0.0, 0.0)
            .w(wide)
            .live_height(&self.tall)
            .px(SIDE)
            .pt(TOP)
            .radius(10.0)
            .fill(t.raised.alpha(0.97))
            .border(1.0, t.border_strong)
            .shadow(
                8.0,
                24.0,
                Color::BLACK.alpha(if t.dark { 0.5 } else { 0.14 }),
            )
            .box_shadow(Shadow {
                x: 0.0,
                y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: Color::WHITE.alpha(if t.dark { 0.06 } else { 0.8 }),
                inset: true,
            })
            .clip_y()
            .raise()
            .inert()
            .live_offset(self.at.smooth(motion::SNAP))
            .live_opacity(self.opacity.smooth(motion::SNAP))
            .child(
                row()
                    .h(ROW)
                    .mb(2.0)
                    .center_y()
                    .child(
                        text("")
                            .grow(1.0)
                            .w(0.0)
                            .h(17.0)
                            .font(size::STRONG)
                            .color(t.text)
                            .live_text(&self.head),
                    )
                    .child(
                        text("")
                            .w(values + 8.0)
                            .h(17.0)
                            .font(strong)
                            .color(t.text)
                            .align(Align::End)
                            .live_text(&self.total),
                    ),
            )
            .children(self.rows.borrow().iter().map(line))
    }
}

#[cfg(test)]
impl Hover {
    /// The labels below the chart, and where each one starts.
    pub fn labels(&self) -> Vec<(String, f32)> {
        self.labels
            .iter()
            .map(|(words, at)| (words.get().to_string(), at.get()[0]))
            .filter(|l| !l.0.is_empty())
            .collect()
    }

    /// What the read-out says, or nothing while it is hidden.
    pub fn shown(&self) -> Option<String> {
        self.column.get()?;
        let mut out = format!("{} {}", self.head.get(), self.total.get());
        for r in self.rows.borrow().iter().filter(|r| r.shown.get() > 0.0) {
            out += &format!(", {} {}", r.name.get(), r.value.get());
        }
        Some(out)
    }
}
