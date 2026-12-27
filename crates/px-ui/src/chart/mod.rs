//! Charts of usage over time.
//!
//! `usage` draws a whole chart. `Usage` is the same with options: its own
//! axis words, headings for the read-out, or no labels below when several
//! charts share them. The pointer moves only live values, so it never builds a view.

use std::rc::Rc;

use rune::{Align, Color, El, Key, LiveRegion, TextStyle, el, text};

use crate::motion;
use crate::theme::{Theme, size};

mod hover;
mod pose;
mod scale;

pub use scale::ticks;

use hover::{Hover, LABELS};
use pose::{Columns, Part, Pose};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Style {
    /// Stacked: the height is the total.
    #[default]
    Bars,
    /// Each line starts at zero.
    Lines,
}

/// One part of the chart. A single series can have an empty name: then the
/// read-out has only the total.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub name: String,
    pub color: Color,
    pub values: Vec<f32>,
}

#[derive(Clone)]
pub struct Data {
    /// One label per value.
    pub labels: Vec<String>,
    pub series: Vec<Series>,
    pub format: Rc<dyn Fn(f32) -> String>,
}

/// Fills the width. `key` must be unique on the page. `height` includes the
/// labels below.
pub fn usage(t: &Theme, key: &str, data: &Data, style: Style, height: f32) -> El {
    Usage::new(key, data).style(style).height(height).build(t)
}

const TOP: f32 = 8.0;
const BELOW: f32 = 26.0;
/// The space between the axis words and the plot.
const SIDE: f32 = 10.0;

fn label_font() -> TextStyle {
    crate::theme::digits(size::CAPTION)
}

/// Covers its parent.
fn cover(e: El) -> El {
    e.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

/// A usage chart with options.
pub struct Usage<'a> {
    key: &'a str,
    data: &'a Data,
    style: Style,
    height: f32,
    label: Option<&'a str>,
    axis: Option<Rc<dyn Fn(f32) -> String>>,
    heads: Option<&'a [String]>,
    gutter: Option<f32>,
    widest: f32,
    below: bool,
    peak: bool,
}

impl<'a> Usage<'a> {
    pub fn new(key: &'a str, data: &'a Data) -> Self {
        Self {
            key,
            data,
            style: Style::Bars,
            height: 320.0,
            label: None,
            axis: None,
            heads: None,
            gutter: None,
            widest: 36.0,
            below: true,
            peak: false,
        }
    }
    pub fn style(self, style: Style) -> Self {
        Self { style, ..self }
    }
    /// The whole chart, with the labels below.
    pub fn height(self, height: f32) -> Self {
        Self { height, ..self }
    }
    /// What a screen reader says first, such as "Weekly cost".
    pub fn label(self, label: &'a str) -> Self {
        Self {
            label: Some(label),
            ..self
        }
    }
    /// How the axis writes values, when shorter than in the read-out.
    pub fn axis(self, format: impl Fn(f32) -> String + 'static) -> Self {
        Self {
            axis: Some(Rc::new(format)),
            ..self
        }
    }
    /// Headings of the read-out, when longer than the labels.
    pub fn heads(self, heads: &'a [String]) -> Self {
        Self {
            heads: Some(heads),
            ..self
        }
    }
    /// Room for the axis at the left. Give charts below each other the same.
    pub fn gutter(self, gutter: f32) -> Self {
        Self {
            gutter: Some(gutter),
            ..self
        }
    }
    /// The widest a bar gets.
    pub fn widest(self, widest: f32) -> Self {
        Self { widest, ..self }
    }
    /// No labels below: another chart shows them.
    pub fn without_labels(self) -> Self {
        Self {
            below: false,
            ..self
        }
    }
    /// Only the highest value and zero at the axis, for a small chart.
    pub fn peak(self) -> Self {
        Self { peak: true, ..self }
    }

    pub fn build(self, t: &Theme) -> El {
        let Self {
            key, data, style, ..
        } = self;
        let count = data
            .series
            .iter()
            .map(|s| s.values.len())
            .fold(data.labels.len(), usize::max);
        let clean = |s: &Series| -> Rc<[f32]> {
            (0..count)
                .map(|i| {
                    s.values
                        .get(i)
                        .copied()
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.0)
                        .max(0.0)
                })
                .collect()
        };
        let values: Vec<Rc<[f32]>> = data.series.iter().map(clean).collect();
        let names: Vec<Rc<str>> = data.series.iter().map(|s| s.name.as_str().into()).collect();
        let totals: Vec<f32> = (0..count)
            .map(|i| values.iter().map(|v| v[i]).sum())
            .collect();
        let each = || values.iter().flat_map(|v| v.iter().copied());
        let highest = match style {
            Style::Bars => totals.iter().copied().fold(0.0, f32::max),
            Style::Lines => each().fold(0.0, f32::max),
        };
        let ticks = match self.peak {
            true if highest > 0.0 => vec![0.0, highest],
            true => vec![0.0],
            false => ticks(highest, 4, each().all(|v| v.fract() == 0.0)),
        };
        let top = ticks.last().copied().filter(|v| *v > 0.0).unwrap_or(1.0);

        let font = label_font();
        let wide = |s: &str| rune::text::measure(s, &[], font, None).0;
        let tall = rune::text::measure("0", &[], font, None).1;
        let axis = self.axis.as_ref().unwrap_or(&data.format);
        let words: Vec<String> = ticks
            .iter()
            .map(|v| if *v == 0.0 { "0".into() } else { axis(*v) })
            .collect();
        let gutter = self.gutter.unwrap_or_else(|| {
            (words.iter().map(|w| wide(w)).fold(16.0, f32::max) / 4.0).ceil() * 4.0 + SIDE
        });
        let height = (self.height - TOP - if self.below { BELOW } else { 1.0 }).max(8.0);
        let at = move |v: f32| height - v / top * height;

        let summary = self.summary(&totals);
        let hover = Hover::of(key, data.series.len());
        let labels: &[String] = if self.below { &data.labels } else { &[] };
        hover.show(hover::Shown {
            style,
            count,
            height,
            gutter,
            top,
            totals,
            heads: self.heads.unwrap_or(&data.labels).to_vec(),
            series: data
                .series
                .iter()
                .zip(&names)
                .zip(&values)
                .map(|((s, name), values)| (name.clone(), s.color, values.clone()))
                .collect(),
            format: data.format.clone(),
            labels: labels.iter().map(|l| l.as_str().into()).collect(),
            widest: labels
                .iter()
                .max_by_key(|l| l.chars().count())
                .map_or(0.0, |l| wide(l)),
            ink: t.muted,
            ring: t.surface,
        });

        let pose = Pose::new(Columns {
            style,
            count,
            widest: self.widest,
            parts: data
                .series
                .iter()
                .zip(names)
                .zip(&values)
                .map(|((s, name), values)| Part {
                    name,
                    color: s.color,
                    at: values.iter().map(|v| v / top).collect(),
                })
                .collect(),
        });
        let area = format!("{key}/area");
        let marks = cover(el().key("marks")).shape_between_morph(
            [area.clone()],
            pose.clone(),
            motion::REFLOW,
            Pose::mix,
            move |at, now, shape| {
                let Some([[_, _, w, h]]) = at else {
                    return shape;
                };
                now.unwrap_or(&pose).draw(shape, w, h)
            },
        );

        let line = |i: usize, v: f32| {
            el().key(format!("line {i}"))
                .pin(Some(0.0), Some(at(v).round() - 0.5), Some(0.0), None)
                .h(1.0)
                .fill(if i == 0 { t.border_strong } else { t.grid })
        };
        let word = |i: usize, v: f32| {
            text(words[i].clone())
                .key(format!("value {i}"))
                .font(font)
                .color(t.muted)
                .align(Align::End)
                .absolute(0.0, TOP + at(v) - tall / 2.0)
                .w(gutter - SIDE)
                .a11y_hidden()
        };

        let mut plot = el()
            .key("plot")
            .pin(Some(gutter), Some(TOP), Some(0.0), None)
            .h(height)
            .a11y_hidden()
            .children(ticks.iter().enumerate().map(|(i, v)| line(i, *v)));
        plot = match style {
            Style::Bars => plot.child(hover.mark()).child(marks),
            Style::Lines => plot.child(marks).child(hover.mark()),
        };
        // The pointer meets this empty layer, which also tells the shapes their size.
        let (sized, moved, left) = (hover.clone(), hover.clone(), hover.clone());
        plot = plot
            .child(
                cover(el().key(area))
                    .on_layout_any(move |[_, _, w, _], tx| {
                        sized.sized(w);
                        tx.live_only();
                    })
                    .on_pointer_move_any(move |p, tx| {
                        moved.moved([p.x, p.y]);
                        tx.live_only();
                    })
                    .on_hover_change_any(move |inside, tx| {
                        if !inside {
                            left.leave();
                        }
                        tx.live_only();
                    }),
            )
            .child(hover.read_out(t));

        let mut chart = el()
            .key(key)
            .w_full()
            .h(self.height)
            .role("img")
            .label(summary)
            .focusable(count > 0)
            .children(ticks.iter().enumerate().map(|(i, v)| word(i, *v)));
        if self.below {
            chart = chart.children(
                (0..LABELS).map(|i| hover.label(i, font, t.muted, gutter, TOP + height + 8.0)),
            );
        }
        let (keys, blurred) = (hover.clone(), hover);
        chart
            .child(plot)
            .on_key_any(move |event, tx| {
                let step = match event.key {
                    Key::Left => -1,
                    Key::Right => 1,
                    Key::Home => isize::MIN,
                    Key::End => isize::MAX,
                    _ => return false,
                };
                if let Some(words) = keys.step(step) {
                    tx.announce(words, LiveRegion::Polite);
                }
                tx.live_only();
                true
            })
            .on_focus_change_any(move |inside, tx| {
                if !inside {
                    blurred.leave();
                }
                tx.live_only();
            })
    }

    /// The chart in a few short sentences.
    fn summary(&self, totals: &[f32]) -> String {
        let Data {
            labels,
            series,
            format,
        } = self.data;
        let heads = self.heads.unwrap_or(labels);
        let mut out = self.label.map(|l| format!("{l}. ")).unwrap_or_default();
        let best = totals
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .filter(|b| *b.1 > 0.0);
        let Some((at, best)) = best else {
            return out + "Nothing in this period.";
        };
        if let (Some(first), Some(last)) = (heads.first(), heads.last()) {
            out += &format!("{first} to {last}. ");
        }
        out += &format!(
            "Total {}. Highest {}",
            format(totals.iter().sum()),
            format(*best)
        );
        if let Some(head) = heads.get(at) {
            out += &format!(", {head}");
        }
        if series.len() > 1 {
            let mut parts: Vec<(&str, f32)> = series
                .iter()
                .map(|s| (&*s.name, s.values.iter().sum()))
                .filter(|p| p.1 > 0.0)
                .collect();
            parts.sort_by(|a, b| b.1.total_cmp(&a.1));
            out += ". ";
            out += &parts
                .iter()
                .map(|(name, v)| format!("{name} {}", format(*v)))
                .collect::<Vec<_>>()
                .join(", ");
        }
        out + "."
    }
}

/// Small bars without axes, for cards and rows. A place without a value shows
/// as a thin line.
pub fn sparkline(
    t: &Theme,
    key: &str,
    values: &[f32],
    color: Color,
    width: f32,
    height: f32,
) -> El {
    spark(t, key, values, color, height).w(width)
}

/// A `sparkline` as wide as its parent.
pub fn spark(t: &Theme, key: &str, values: &[f32], color: Color, height: f32) -> El {
    let top = values.iter().copied().fold(1e-6, f32::max);
    let rest = t.text.alpha(0.22);
    let goal: Vec<f32> = values
        .iter()
        .map(|v| {
            if v.is_finite() {
                (v / top).max(0.0)
            } else {
                0.0
            }
        })
        .collect();
    let mix = |a: &Vec<f32>, b: &Vec<f32>, t: f32| {
        let part = |(i, b): (usize, &f32)| {
            let a = a.get(i).copied().unwrap_or(0.0);
            a + (b - a) * t
        };
        b.iter().enumerate().map(part).collect()
    };
    let area = format!("{key}/area");
    let bars = cover(el().key("bars")).shape_between_morph(
        [area.clone()],
        goal.clone(),
        motion::REFLOW,
        mix,
        move |at, now, mut shape| {
            let Some([[_, _, w, h]]) = at else {
                return shape;
            };
            let values = now.unwrap_or(&goal);
            let band = w / values.len().max(1) as f32;
            for (i, v) in values.iter().enumerate() {
                let (left, right) = ((i as f32 * band).round(), ((i + 1) as f32 * band).round());
                let wide = (right - left - if band > 3.0 { 2.0 } else { 0.0 }).max(0.5);
                let size = (v * h).max(1.0);
                let round = if size > 3.0 {
                    2f32.min(wide / 2.0)
                } else {
                    0.0
                };
                shape = shape.rounded_rect_corners(
                    [left, h - size, wide, size],
                    [round, round, 0.0, 0.0],
                    if *v > 0.0 { color } else { rest },
                );
            }
            shape
        },
    );
    el().key(key)
        .w_full()
        .h(height)
        .a11y_hidden()
        .child(cover(el().key(area)))
        .child(bars)
}

/// The mark of a series in a legend.
pub fn dot(color: Color) -> El {
    el().size(9.0, 9.0).radius(3.0).fill(color)
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, KeyEvent, Runtime};

    use super::*;

    /// The number of views built so far, and the read-out of the chart.
    #[derive(Default)]
    struct Built(
        std::cell::Cell<usize>,
        std::cell::RefCell<Option<Rc<Hover>>>,
    );

    fn data() -> Data {
        let series = |name: &str, values: [f32; 4]| Series {
            name: name.into(),
            color: Color::WHITE,
            values: values.to_vec(),
        };
        Data {
            labels: ["Mon", "Tue", "Wed", "Thu"].map(String::from).to_vec(),
            series: vec![
                series("Codex", [1.0, 0.0, 2.0, 0.0]),
                series("Pi", [1.0, 3.0, 4.0, 0.0]),
            ],
            format: Rc::new(|v| format!("{v} tokens")),
        }
    }

    fn view(built: &Built, _: &mut Cx<Built>) -> El {
        built.0.set(built.0.get() + 1);
        *built.1.borrow_mut() = Some(Hover::of("chart", 2));
        el().size(500.0, 300.0).child(
            Usage::new("chart", &data())
                .height(300.0)
                .build(&Theme::build(true, false)),
        )
    }

    #[test]
    fn pointer_and_keys_move_the_read_out_without_a_new_view() {
        let mut rt = Runtime::new(Built::default(), view, (500.0, 300.0), Env::new(true, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let built = rt.state.0.get();
        let hover = rt.state.1.borrow().clone().unwrap();
        rt.pointer_move(330.0, 100.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            hover.shown(),
            Some("Wed 6 tokens, Pi 4 tokens, Codex 2 tokens".into())
        );
        rt.pointer_move(120.0, 100.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            hover.shown(),
            Some("Mon 2 tokens, Codex 1 tokens, Pi 1 tokens".into())
        );
        rt.pointer_move(120.0, 299.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover.shown(), None);
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: Default::default(),
        });
        for _ in 0..2 {
            rt.key(KeyEvent {
                key: Key::Left,
                mods: Default::default(),
            });
        }
        rt.frame(1.0 / 60.0);
        assert_eq!(
            hover.shown(),
            Some("Wed 6 tokens, Pi 4 tokens, Codex 2 tokens".into())
        );
        assert_eq!(rt.state.0.get(), built);
    }

    #[test]
    fn a_year_of_days_has_labels_that_do_not_touch_and_a_read_out_for_each_day() {
        fn year(built: &Built, _: &mut Cx<Built>) -> El {
            let month = |d: usize| ["Jan", "September", "May"][d / 31 % 3];
            let days = |head: &'static str| {
                (0..365).map(move |d| format!("{head}{} {}", month(d), d % 31 + 1))
            };
            let data = Data {
                labels: days("").collect(),
                series: vec![Series {
                    name: "Codex".into(),
                    color: Color::WHITE,
                    values: (0..365).map(|d| d as f32).collect(),
                }],
                format: Rc::new(|v| format!("{v} tokens")),
            };
            let heads: Vec<String> = days("Day of ").collect();
            *built.1.borrow_mut() = Some(Hover::of("year", 1));
            el().size(900.0, 300.0).child(
                Usage::new("year", &data)
                    .heads(&heads)
                    .height(300.0)
                    .build(&Theme::build(true, false)),
            )
        }
        let mut rt = Runtime::new(Built::default(), year, (900.0, 300.0), Env::new(true, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let hover = rt.state.1.borrow().clone().unwrap();
        let labels = hover.labels();
        assert!((4..=hover::LABELS).contains(&labels.len()), "{labels:?}");
        for pair in labels.windows(2) {
            let wide = rune::text::measure(&pair[0].0, &[], label_font(), None).0;
            assert!(pair[0].1 + wide < pair[1].1, "{pair:?}");
        }
        rt.pointer_move(898.0, 100.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            hover.shown(),
            Some("Day of May 24 364 tokens, Codex 364 tokens".into())
        );
    }

    #[test]
    fn the_summary_has_the_total_the_highest_column_and_the_parts() {
        let data = data();
        let totals = [2.0, 3.0, 6.0, 0.0];
        let chart = Usage::new("chart", &data).label("Daily tokens");
        assert_eq!(
            chart.summary(&totals),
            "Daily tokens. Mon to Thu. Total 11 tokens. Highest 6 tokens, Wed. Pi 8 tokens, Codex 3 tokens."
        );
        assert_eq!(
            chart.summary(&[0.0; 4]),
            "Daily tokens. Nothing in this period."
        );
    }
}
