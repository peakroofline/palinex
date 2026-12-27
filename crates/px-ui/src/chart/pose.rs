//! What a usage chart draws: the heights of its columns, how one state turns
//! into the next, and the shapes. All heights are shares of the plot.

use std::rc::Rc;

use rune::{Color, LineCap, Shape};

use super::Style;

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: Rc<str>,
    pub color: Color,
    pub at: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Columns {
    pub style: Style,
    pub count: usize,
    pub widest: f32,
    pub parts: Vec<Part>,
}

/// One set of columns at rest, or old ones that shrink while new ones grow.
#[derive(Clone, Debug, PartialEq)]
pub struct Pose(Vec<(Rc<Columns>, f32)>);

/// Below this a value is not visible, in points.
const SEEN: f32 = 0.2;

/// The space between stacked parts, in points.
const GAP: f32 = 1.0;

/// How strong the area under a line is, from the line down to zero.
const FADE: [f32; 3] = [0.14, 0.06, 0.02];

/// The middle of column `i` from the left edge.
pub fn middle(style: Style, i: usize, count: usize, width: f32) -> f32 {
    match style {
        Style::Lines if count > 1 => i as f32 * width / (count - 1) as f32,
        _ => (i as f32 + 0.5) * width / count.max(1) as f32,
    }
}

/// The column under `x`.
pub fn column_at(style: Style, x: f32, count: usize, width: f32) -> usize {
    let at = match style {
        Style::Lines if count > 1 => (x / width * (count - 1) as f32).round(),
        _ => (x / width * count as f32).floor(),
    };
    (at.max(0.0) as usize).min(count.saturating_sub(1))
}

/// Left edge and width of a bar, on whole points where bars are thin, so that
/// all gaps look the same.
fn bar(i: usize, count: usize, width: f32, widest: f32) -> (f32, f32) {
    let band = width / count as f32;
    let left = i as f32 * band;
    if band < 4.0 {
        return (left, band);
    }
    if band < 14.0 {
        let (a, b) = (left.round(), (left + band).round());
        return (a, (b - a - 1.0).max(1.0));
    }
    let bar = (band * 0.78).min(widest);
    (left + (band - bar) / 2.0, bar)
}

/// Bottom and top of each part of column `i`, stacked from zero. Parts that
/// nobody could see are left out.
pub fn stack(
    parts: &[Part],
    i: usize,
    height: f32,
) -> impl Iterator<Item = (usize, f32, f32)> + '_ {
    let mut base = 0.0;
    parts.iter().enumerate().filter_map(move |(p, part)| {
        let size = part.at.get(i).copied().unwrap_or(0.0) * height;
        let from = base;
        base += size.max(0.0);
        (size > SEEN).then_some((p, from, base))
    })
}

impl Pose {
    pub fn new(columns: Columns) -> Self {
        Self(vec![(Rc::new(columns), 1.0)])
    }

    /// From `a` (0) to `b` (1). Never jumps, wherever a movement starts.
    pub fn mix(a: &Self, b: &Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if let ([(x, 1.0)], [(y, 1.0)]) = (&a.0[..], &b.0[..])
            && let Some(columns) = between(x, y, t)
        {
            return Self::new(columns);
        }
        let mut out: Vec<(Rc<Columns>, f32)> =
            a.0.iter()
                .map(|(c, grown)| (c.clone(), grown * (1.0 - t)))
                .collect();
        for (columns, grown) in &b.0 {
            match out
                .iter_mut()
                .find(|(c, _)| Rc::ptr_eq(c, columns) || c == columns)
            {
                Some(old) => old.1 += grown * t,
                None => out.push((columns.clone(), grown * t)),
            }
        }
        out.retain(|(_, grown)| *grown > 0.002);
        Self(out)
    }

    pub fn draw(&self, mut shape: Shape, width: f32, height: f32) -> Shape {
        for (columns, grown) in &self.0 {
            if columns.count == 0 || width <= 0.0 {
                continue;
            }
            shape = match columns.style {
                Style::Bars => bars(columns, shape, width, height, *grown),
                Style::Lines => lines(columns, shape, width, height, *grown),
            };
        }
        shape
    }
}

/// The same columns with values on the way from `a` to `b`, when they are
/// comparable. A series that only one side has grows from or shrinks to zero.
fn between(a: &Columns, b: &Columns, t: f32) -> Option<Columns> {
    if (a.style, a.count, a.widest) != (b.style, b.count, b.widest) {
        return None;
    }
    let mut places = b
        .parts
        .iter()
        .filter_map(|p| a.parts.iter().position(|q| q.name == p.name));
    let mut last = None;
    if places.any(|at| last.replace(at) > Some(at)) {
        return None;
    }

    let blend = |x: Option<&Part>, y: Option<&Part>| {
        let part = y.or(x).expect("one side has the series");
        let value = |p: Option<&Part>, i: usize| p.map_or(0.0, |p| p.at[i]);
        let color = match (x, y) {
            (Some(x), Some(y)) => Color {
                r: x.color.r + (y.color.r - x.color.r) * t,
                g: x.color.g + (y.color.g - x.color.g) * t,
                b: x.color.b + (y.color.b - x.color.b) * t,
                a: x.color.a + (y.color.a - x.color.a) * t,
            },
            _ => part.color,
        };
        Part {
            name: part.name.clone(),
            color,
            at: (0..a.count)
                .map(|i| value(x, i) + (value(y, i) - value(x, i)) * t)
                .collect(),
        }
    };
    let mut parts = Vec::with_capacity(b.parts.len());
    let mut left = a.parts.iter().peekable();
    for y in &b.parts {
        let x = a.parts.iter().find(|x| x.name == y.name);
        if x.is_some() {
            while let Some(old) = left.next_if(|old| old.name != y.name) {
                parts.push(blend(Some(old), None));
            }
            left.next();
        }
        parts.push(blend(x, Some(y)));
    }
    parts.extend(left.map(|old| blend(Some(old), None)));
    Some(Columns {
        style: b.style,
        count: b.count,
        widest: b.widest,
        parts,
    })
}

fn bars(c: &Columns, mut shape: Shape, width: f32, height: f32, grown: f32) -> Shape {
    for i in 0..c.count {
        let (x, w) = bar(i, c.count, width, c.widest);
        let mut parts = stack(&c.parts, i, height * grown).peekable();
        while let Some((p, from, to)) = parts.next() {
            let gap = if from > 0.0 && to - from > 3.0 && w > 3.0 {
                GAP
            } else {
                0.0
            };
            let size = (to - from - gap).max(0.6);
            let round = if parts.peek().is_none() && w > 3.0 {
                4f32.min(w / 2.0).min(size)
            } else {
                0.0
            };
            shape = shape.rounded_rect_corners(
                [x, height - to, w, size],
                [round, round, 0.0, 0.0],
                c.parts[p].color,
            );
        }
    }
    shape
}

fn lines(c: &Columns, mut shape: Shape, width: f32, height: f32, grown: f32) -> Shape {
    for part in &c.parts {
        let points: Vec<[f32; 2]> = part
            .at
            .iter()
            .enumerate()
            .map(|(i, v)| {
                [
                    middle(c.style, i, c.count, width),
                    height - v * height * grown,
                ]
            })
            .collect();
        if let [point] = points[..] {
            shape = shape.line(
                point,
                [point[0] + 1e-3, point[1]],
                7.0,
                LineCap::Round,
                part.color,
            );
            continue;
        }
        let curve = smooth(&points);
        let mut area = Vec::with_capacity(curve.len() * 6 * FADE.len());
        let mut colors = Vec::with_capacity(curve.len() * 2 * FADE.len());
        for pair in curve.windows(2) {
            let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
            if height - y0 <= SEEN && height - y1 <= SEEN {
                continue;
            }
            for (band, alpha) in FADE.into_iter().enumerate() {
                let down =
                    |y: f32, bands: usize| y + (height - y) * bands as f32 / FADE.len() as f32;
                let (a0, a1) = (down(y0, band), down(y1, band));
                let (b0, b1) = (down(y0, band + 1), down(y1, band + 1));
                area.extend([[x0, a0], [x1, a1], [x1, b1], [x0, a0], [x1, b1], [x0, b0]]);
                colors.extend([part.color.alpha(alpha); 2]);
            }
        }
        shape = shape.triangles(area, colors);
        shape = shape.stroke(curve, 2.2, part.color);
    }
    shape
}

/// A curve through all points that never goes above or below its neighbours.
fn smooth(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let step = points[1][0] - points[0][0];
    let pieces = (step / 5.0).ceil().clamp(1.0, 16.0) as usize;
    if pieces == 1 {
        return points.to_vec();
    }
    let slope = |i: usize| (points[i + 1][1] - points[i][1]) / step;
    let last = points.len() - 1;
    let tangent = |i: usize| {
        if i == 0 {
            return slope(0);
        }
        if i == last {
            return slope(last - 1);
        }
        let (a, b) = (slope(i - 1), slope(i));
        if a * b <= 0.0 {
            0.0
        } else {
            2.0 * a * b / (a + b)
        }
    };
    let mut out = Vec::with_capacity(last * pieces + 1);
    for i in 0..last {
        let ([x, y0], y1) = (points[i], points[i + 1][1]);
        let (m0, m1) = (tangent(i) * step, tangent(i + 1) * step);
        for k in 0..pieces {
            let t = k as f32 / pieces as f32;
            let (t2, t3) = (t * t, t * t * t);
            let y = (2.0 * t3 - 3.0 * t2 + 1.0) * y0
                + (t3 - 2.0 * t2 + t) * m0
                + (3.0 * t2 - 2.0 * t3) * y1
                + (t3 - t2) * m1;
            out.push([x + t * step, y]);
        }
    }
    out.push(points[last]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, at: &[f32]) -> Part {
        Part {
            name: name.into(),
            color: Color::WHITE,
            at: at.to_vec(),
        }
    }
    fn columns(parts: Vec<Part>) -> Columns {
        Columns {
            style: Style::Bars,
            count: parts[0].at.len(),
            widest: 36.0,
            parts,
        }
    }
    fn tops(pose: &Pose, i: usize) -> f32 {
        pose.0
            .iter()
            .map(|(c, grown)| {
                grown
                    * c.parts
                        .iter()
                        .map(|p| p.at.get(i).copied().unwrap_or(0.0))
                        .sum::<f32>()
            })
            .sum()
    }

    #[test]
    fn parts_stack_from_zero_and_leave_out_what_nobody_sees() {
        let parts = [
            part("a", &[0.5, 0.0]),
            part("b", &[0.0, 0.25]),
            part("c", &[0.25, 0.0005]),
        ];
        assert_eq!(
            stack(&parts, 0, 100.0).collect::<Vec<_>>(),
            [(0, 0.0, 50.0), (2, 50.0, 75.0)]
        );
        assert_eq!(
            stack(&parts, 1, 100.0).collect::<Vec<_>>(),
            [(1, 0.0, 25.0)]
        );
        assert_eq!(
            stack(&parts, 7, 100.0).count(),
            0,
            "a short series is zero, not a panic"
        );
    }

    #[test]
    fn a_series_that_leaves_shrinks_in_its_place() {
        let a = Pose::new(columns(vec![
            part("x", &[0.2]),
            part("gone", &[0.4]),
            part("y", &[0.1]),
        ]));
        let b = Pose::new(columns(vec![
            part("x", &[0.4]),
            part("y", &[0.1]),
            part("new", &[0.2]),
        ]));
        let half = Pose::mix(&a, &b, 0.5);
        let (c, _) = &half.0[0];
        assert_eq!(half.0.len(), 1);
        assert_eq!(
            c.parts.iter().map(|p| &*p.name).collect::<Vec<_>>(),
            ["x", "gone", "y", "new"]
        );
        for (p, v) in c.parts.iter().zip([0.3, 0.2, 0.1, 0.1]) {
            assert!((p.at[0] - v).abs() < 1e-6, "{p:?}");
        }
    }

    #[test]
    fn a_movement_can_turn_around_and_change_its_goal_without_a_jump() {
        let a = Pose::new(columns(vec![part("x", &[0.2, 0.4])]));
        let b = Pose::new(columns(vec![part("x", &[0.8, 0.1, 0.5])]));
        let c = Pose::new(columns(vec![part("x", &[0.3, 0.3])]));
        let there = Pose::mix(&a, &b, 0.3);
        let back = Pose::mix(&b, &a, 0.7);
        for i in 0..3 {
            assert!(
                (tops(&there, i) - tops(&back, i)).abs() < 1e-6,
                "column {i}"
            );
        }
        let next = Pose::mix(&there, &c, 0.0);
        for i in 0..3 {
            assert!(
                (tops(&next, i) - tops(&there, i)).abs() < 1e-6,
                "column {i}"
            );
        }
        assert_eq!(Pose::mix(&there, &b, 1.0), b);
    }

    #[test]
    fn columns_are_found_under_the_pointer() {
        for style in [Style::Bars, Style::Lines] {
            for i in 0..12 {
                assert_eq!(column_at(style, middle(style, i, 12, 600.0), 12, 600.0), i);
            }
            assert_eq!(
                (
                    column_at(style, -5.0, 12, 600.0),
                    column_at(style, 900.0, 12, 600.0)
                ),
                (0, 11)
            );
        }
    }

    #[test]
    fn curves_stay_between_their_points() {
        let points = [
            [0.0, 100.0],
            [50.0, 100.0],
            [100.0, 0.0],
            [150.0, 100.0],
            [200.0, 100.0],
        ];
        assert!(
            smooth(&points)
                .iter()
                .all(|p| (-0.01..=100.01).contains(&p[1]))
        );
    }
}
