//! What lies behind each pane, as one number. A pane whose number did not
//! change keeps its picture, so the lens runs only when something moved.

use rune::render::{Instance, Kind};

pub(super) const MARK: u32 = 0x676c_6173;

#[derive(Clone, Debug)]
pub(super) struct Slot {
    pub index: usize,
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub data: [f32; 4],
    pub opacity: f32,
    pub scale: f32,
    /// What is read of the backdrop, x0 y0 x1 y1, inside the window.
    pub region: [f32; 4],
    /// Sides that continue in the window's edge or in a neighbour: left, top, right, bottom.
    pub open: [bool; 4],
    pub key: u64,
    /// `key` without everything that scrolls.
    pub fixed: u64,
}

/// A scrolled part of the window: where it is and what it is cut to.
#[derive(Clone, Copy)]
pub(super) struct Node {
    pub offset: [f32; 2],
    pub clip: [f32; 4],
    pub hash: u64,
}

pub(super) fn mix(hash: u64, word: u64) -> u64 {
    (hash.rotate_left(23) ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

pub(super) fn floats(mut hash: u64, values: &[f32]) -> u64 {
    for pair in values.chunks(2) {
        hash = mix(
            hash,
            u64::from(pair[0].to_bits()) | u64::from(pair.get(1).map_or(0, |v| v.to_bits())) << 32,
        );
    }
    hash
}

fn content(i: &Instance) -> u64 {
    let mut hash = 0x51_7cc1_b727_220a;
    for part in [
        &i.rect, &i.radii, &i.fill, &i.border, &i.params, &i.uv, &i.clip,
    ] {
        hash = floats(hash, part);
    }
    i.fade
        .iter()
        .fold(hash, |hash, word| mix(hash, u64::from(*word)))
}

fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

pub(super) fn is_glass(i: &Instance) -> bool {
    i.kind() == Some(Kind::Effect) && (i.border[0] as u32 | (i.border[1] as u32) << 16) == MARK
}

fn touches(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.75
}

struct Layer {
    hash: u64,
    seen: u64,
    whole: Option<u64>,
    fixed: Option<u64>,
}

impl Slot {
    /// Adds a part of the picture. `fixed` is `None` for a part that scrolls.
    fn mix(&mut self, word: u64, fixed: Option<u64>) {
        self.key = mix(self.key, word);
        if let Some(fixed) = fixed {
            self.fixed = mix(self.fixed, fixed);
        }
    }
}

/// Finds the panes and gives each its key. `base` holds what every pane
/// depends on, such as the colour of the window.
pub(super) fn find(
    instances: &[Instance],
    nodes: &[Node],
    size: (u32, u32),
    base: u64,
    slots: &mut Vec<Slot>,
) {
    slots.clear();
    let (w, h) = (size.0 as f32, size.1 as f32);
    for (index, i) in instances
        .iter()
        .enumerate()
        .filter(|(_, i)| is_glass(i))
        .take(64)
    {
        let [x, y, rw, rh] = i.rect;
        let bleed = i.params[2].max(0.0);
        let clip = i.clip;
        let mut region = [
            (x - bleed).max(clip[0] - bleed).max(0.0).floor(),
            (y - bleed).max(clip[1] - bleed).max(0.0).floor(),
            (x + rw + bleed).min(clip[2] + bleed).min(w).ceil(),
            (y + rh + bleed).min(clip[3] + bleed).min(h).ceil(),
        ];
        // Beside a docked pane lies the page. It scrolls, and the pane does not read it.
        if i.uv[1] == super::DOCKED {
            region[2] = region[2].min((x + rw).floor()).max(region[0] + 1.0);
        }
        slots.push(Slot {
            index,
            rect: i.rect,
            radii: i.radii,
            data: i.uv,
            opacity: i.fill[3],
            scale: i.params[3].max(0.01),
            region,
            open: [false; 4],
            key: base,
            fixed: 0,
        });
    }
    // Bars continue in the window's edge, and two bars that touch are one piece.
    let bars: Vec<[f32; 4]> = slots
        .iter()
        .filter(|s| s.data[0] as u32 & 3 == 0)
        .map(|s| {
            [
                s.rect[0],
                s.rect[1],
                s.rect[0] + s.rect[2],
                s.rect[1] + s.rect[3],
            ]
        })
        .collect();
    for s in slots.iter_mut().filter(|s| s.data[0] as u32 & 3 == 0) {
        let me = [
            s.rect[0],
            s.rect[1],
            s.rect[0] + s.rect[2],
            s.rect[1] + s.rect[3],
        ];
        s.open = [
            me[0] < 0.75,
            me[1] < 0.75,
            me[2] > w - 0.75,
            me[3] > h - 0.75,
        ];
        for b in &bars {
            // The neighbour has to run along most of the side.
            let along =
                |i: usize| me[i + 2].min(b[i + 2]) - me[i].max(b[i]) > 0.6 * (me[i + 2] - me[i]);
            let (beside, above) = (along(1), along(0));
            s.open[0] |= beside && touches(me[0], b[2]);
            s.open[2] |= beside && touches(me[2], b[0]);
            s.open[1] |= above && touches(me[1], b[3]);
            s.open[3] |= above && touches(me[3], b[1]);
        }
    }
    for s in slots.iter_mut() {
        let sides = s
            .open
            .iter()
            .fold(0, |bits, open| bits << 1 | u64::from(*open));
        s.key = [
            &s.rect[..],
            &s.radii,
            &s.data,
            &[s.opacity, s.scale],
            &s.region,
        ]
        .iter()
        .fold(mix(s.key, sides), |key, part| floats(key, part));
        s.fixed = s.key;
    }

    let Some(last) = slots.last().map(|s| s.index) else {
        return;
    };
    let mut layers: Vec<Layer> = Vec::new();
    let mut next = 0;
    for (index, i) in instances[..=last].iter().enumerate() {
        if slots.get(next).is_some_and(|s| s.index == index) {
            let depth = layers.len() as u64;
            slots[next].mix(depth, Some(depth));
            next += 1;
        }
        let kind = i.kind();
        if kind == Some(Kind::LayerEnd) {
            if let Some(layer) = layers.pop() {
                for (at, s) in slots.iter_mut().enumerate() {
                    if layer.seen >> at & 1 == 1 {
                        s.mix(7, layer.fixed.map(|_| 7));
                    }
                }
            }
            continue;
        }
        let node = nodes
            .get(usize::from(i.spatial_id()))
            .filter(|_| i.spatial_id() != 0);
        // Which later panes read the pixels this one paints.
        let bounds = i.damage_quad_bounds().map(|(x0, y0, x1, y1)| {
            let (d, clip) = node.map_or(([0.0; 2], i.clip), |n| (n.offset, n.clip));
            [
                (x0 + d[0]).max(clip[0]),
                (y0 + d[1]).max(clip[1]),
                (x1 + d[0]).min(clip[2]),
                (y1 + d[1]).min(clip[3]),
            ]
        });
        let mut hit = 0u64;
        for (at, s) in slots.iter().enumerate().skip(next) {
            if bounds.is_none_or(|b| overlap(b, s.region)) {
                hit |= 1 << at;
            }
        }
        // Inside a turned or blurred layer positions say little: all of it counts where the layer is.
        if let Some(whole) = layers.last().and_then(|l| l.whole) {
            hit = whole;
        }
        let turned = kind == Some(Kind::Layer)
            && (i.is_affine_layer()
                || i.is_perspective_layer()
                || i.border[1] != 0.0
                || i.params[2] != 0.0);
        if hit == 0 && kind != Some(Kind::Layer) {
            continue;
        }
        let (hash, fixed) = if is_glass(i) {
            let below = next.checked_sub(1).map(|at| &slots[at]);
            (below.map_or(0, |s| s.key), below.map(|s| s.fixed))
        } else {
            let hash = mix(content(i), node.map_or(0, |n| n.hash));
            (hash, (i.spatial_id() == 0).then_some(hash))
        };
        if kind == Some(Kind::Layer) {
            let whole = layers
                .last()
                .and_then(|l| l.whole)
                .or(turned.then_some(hit));
            layers.push(Layer {
                hash,
                seen: 0,
                whole,
                fixed,
            });
            continue;
        }
        for layer in &mut layers {
            let new = hit & !layer.seen;
            layer.seen |= hit;
            for (at, s) in slots.iter_mut().enumerate() {
                if new >> at & 1 == 1 {
                    s.mix(layer.hash, layer.fixed);
                }
            }
        }
        for (at, s) in slots.iter_mut().enumerate() {
            if hit >> at & 1 == 1 {
                s.mix(hash, fixed);
            }
        }
    }
}
