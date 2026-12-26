//! Glass for what floats above content: the sidebar, the top bar, menus,
//! dialogs, drawers and the marker of the current tab. Content cards are
//! plain. Never put glass on glass.
//!
//! A pane bends what is behind it through its rounded edge, splits the light a
//! little, frosts the middle and catches light from the top left. The body
//! stays inside a narrow band of brightness, so text on it can always be read.
//! With `Theme::glass` off a surface is a plain panel and no shader runs.
//!
//! Put a transition on the surface itself, not on a container around it: glass
//! in a fading container sees only that container.

mod behind;
mod lens;
#[cfg(test)]
mod tests;

use rune::{Color, El, Shadow};

use crate::app::App;
use crate::theme::Theme;

pub use lens::{Work, take_work};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// The sidebar and the top bar: calm, strong frost.
    Bar,
    /// Menus, dialogs, drawers, toasts: thicker, more light at the rim.
    Floating,
    /// Small moving parts such as the marker of the current tab: clear, no frost.
    Control,
}

/// Lengths in points.
struct Optics {
    /// Width of the rounded edge.
    bevel: f32,
    /// Thickness: how far the edge moves what is behind it.
    depth: f32,
    /// How much further blue bends than red.
    dispersion: f32,
    magnify: f32,
    /// Sigma of the blur in the body; 0 for clear glass.
    frost: f32,
    /// Share of the blur right at the rim.
    rim_frost: f32,
    /// Darkest and brightest body, share of the colour kept, limit of the luminance.
    tone: [f32; 4],
    /// Rim to the light, rim away from it, dark outline, glow inside.
    light: [f32; 4],
}

impl Optics {
    fn of(level: Level, dark: bool) -> Self {
        let (tone, light) = match (level, dark) {
            (Level::Bar, true) => ([0.055, 0.17, 0.34, 0.032], [0.30, 0.12, 0.0, 0.03]),
            (Level::Floating, true) => ([0.085, 0.19, 0.38, 0.036], [0.55, 0.30, 0.0, 0.07]),
            (Level::Control, true) => ([0.13, 0.20, 0.45, 0.038], [0.50, 0.26, 0.0, 0.05]),
            (Level::Bar, false) => ([0.945, 0.978, 0.30, 0.885], [0.9, 0.5, 0.10, 0.0]),
            (Level::Floating, false) => ([0.945, 0.995, 0.34, 0.885], [1.0, 0.7, 0.20, 0.0]),
            (Level::Control, false) => ([0.965, 1.0, 0.40, 0.90], [1.0, 0.7, 0.20, 0.0]),
        };
        let (bevel, depth, dispersion, magnify, frost, rim_frost) = match level {
            Level::Bar => (9.0, 6.0, 0.10, 1.0, 16.0, 0.5),
            Level::Floating => (15.0, 26.0, 0.14, 1.0, 11.0, 0.0),
            Level::Control => (8.0, 9.0, 0.14, 1.04, 0.0, 0.0),
        };
        Self {
            bevel,
            depth,
            dispersion,
            magnify,
            frost,
            rim_frost,
            tone,
            light,
        }
    }
}

/// The second number of `effect_data`: the pane stands at the left of the page.
const DOCKED: f32 = 1.0;

/// A `Bar` at the left edge of the window with the page beside it. It shows
/// nothing of the page, so a page that scrolls costs it nothing.
pub fn docked(t: &Theme, radius: f32) -> El {
    let pane = surface(t, Level::Bar, radius);
    if t.glass {
        pane.effect_data([pack(Level::Bar, t.dark), DOCKED, 0.0, 0.0])
    } else {
        pane
    }
}

fn pack(level: Level, dark: bool) -> f32 {
    (level as u32 | u32::from(dark) << 2) as f32
}

fn unpack(data: f32) -> (Level, bool) {
    let bits = data as u32;
    (
        match bits & 3 {
            0 => Level::Bar,
            1 => Level::Floating,
            _ => Level::Control,
        },
        bits & 4 != 0,
    )
}

/// The panel that stands in for glass: opaque, so it costs nothing extra.
fn plain(t: &Theme, level: Level) -> Color {
    match (level, t.dark) {
        (Level::Control, true) => t.selected,
        (Level::Bar, true) => Color::srgb(0x0f0f10),
        (Level::Floating, true) => Color::srgb(0x1a1a1c),
        (Level::Bar, false) => Color::srgb(0xf6f6f7),
        (_, false) => Color::srgb(0xffffff),
    }
}

/// An empty glass container. Add a size, padding and children.
pub fn surface(t: &Theme, level: Level, radius: f32) -> El {
    let pane = rune::el().radius(radius);
    let pane = if t.glass {
        pane.effect(behind::MARK)
            .effect_backdrop(true)
            .effect_backdrop_bounded(true)
            .effect_backdrop_coalesce(true)
            .effect_applies_opacity(true)
            .effect_bleed(match level {
                Level::Bar => 16.0,
                Level::Floating => 14.0,
                Level::Control => 2.0,
            })
            .effect_data([pack(level, t.dark), 0.0, 0.0, 0.0])
            .effect_fallback(plain(t, level))
            .effect_fallback_border(1.0, t.border_strong)
    } else {
        pane.fill(plain(t, level)).border(
            1.0,
            if level == Level::Bar {
                t.border
            } else {
                t.border_strong
            },
        )
    };
    if level != Level::Floating {
        return pane;
    }
    let shade = |y, blur, alpha| Shadow {
        x: 0.0,
        y,
        blur,
        spread: 0.0,
        color: Color::BLACK.alpha(alpha),
        inset: false,
    };
    if t.dark {
        pane.box_shadow(shade(12.0, 36.0, 0.50))
    } else {
        pane.box_shadow(shade(1.0, 4.0, 0.06))
            .box_shadow(shade(12.0, 34.0, 0.13))
    }
}

/// Soft colour behind the glass, so there is light to bend. Fills the window.
pub fn backdrop(t: &Theme) -> El {
    if !t.glass {
        return rune::el()
            .key("backdrop")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(t.bg);
    }
    let field = |center, radius: [f32; 2], color: Color, alpha: f32| {
        // Eased stops: a straight ramp shows its end as an edge.
        let stops = [0.0, 0.25, 0.5, 0.75, 1.0]
            .map(|at: f32| (at, color.alpha(alpha * (1.0 - at * at * (3.0 - 2.0 * at)))));
        rune::el()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .radial_gradient(center, radius, stops)
    };
    let (blue, violet, strength) = if t.dark {
        (0x1d4ed8, 0x6d28d9, 0.16)
    } else {
        (0x3b82f6, 0x8b5cf6, 0.055)
    };
    rune::el()
        .key("backdrop")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(field(
            [0.0, 0.0],
            [720.0, 560.0],
            Color::srgb(blue),
            strength,
        ))
        .child(field(
            [1.0, 1.0],
            [760.0, 620.0],
            Color::srgb(violet),
            strength * 0.75,
        ))
}

/// Connects the glass renderer to the window.
pub fn install(app: rune::App<App>) -> rune::App<App> {
    app.effect_compositor(lens::Glass::default())
}
