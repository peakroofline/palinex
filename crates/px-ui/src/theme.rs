//! The colours and text sizes of the dashboard, plus a kit theme made from
//! them, so that controls from `rune-kit` match.

use std::rc::Rc;

use rune::{Color, Cx, TextStyle};
use rune_kit::{Kit, PaletteSeed};

use crate::app::{App, ThemeChoice};

pub struct Theme {
    pub dark: bool,
    /// Glass bends light. Off: plain translucent panels.
    pub glass: bool,
    pub bg: Color,
    pub surface: Color,
    pub raised: Color,
    pub hover: Color,
    pub selected: Color,
    pub border: Color,
    pub border_strong: Color,
    pub text: Color,
    pub text_2: Color,
    pub muted: Color,
    pub accent: Color,
    /// Fill of the main button. White text is readable on it.
    pub accent_solid: Color,
    pub accent_soft: Color,
    pub good: Color,
    pub warn: Color,
    pub bad: Color,
    pub grid: Color,
    pub chart: [Color; 6],
    pub kit: Kit,
}

pub mod size {
    use rune::TextStyle;
    pub const CAPTION: TextStyle = TextStyle::new(11.5, 450.0);
    pub const SMALL: TextStyle = TextStyle::new(12.5, 450.0);
    pub const BODY: TextStyle = TextStyle::new(13.5, 450.0);
    pub const STRONG: TextStyle = TextStyle::new(13.5, 600.0);
    /// A small title in capitals above a group.
    pub const EYEBROW: TextStyle = TextStyle::new(11.0, 560.0).tracking(0.55);
    pub const HEADING: TextStyle = TextStyle::new(15.5, 620.0).tracking(-0.15);
    pub const TITLE: TextStyle = TextStyle::new(21.0, 650.0).tracking(-0.35);
    pub const FIGURE: TextStyle = TextStyle::new(28.0, 640.0).tracking(-0.6);
}

fn white(alpha: f32) -> Color {
    Color::srgb(0xffffff).alpha(alpha)
}

impl Theme {
    pub fn build(dark: bool, glass: bool) -> Self {
        let c = Color::srgb;
        let accent_solid = rune::oklch(0.571, 0.21, 264.0);
        let (bg, text, accent) = if dark {
            (c(0x090a0d), c(0xf3f4f6), c(0x8ab4f8))
        } else {
            (c(0xf4f5f7), c(0x171717), c(0x1f59dc))
        };
        let mut kit = Kit::from_palette(PaletteSeed {
            bg: if dark { c(0x111318) } else { c(0xffffff) },
            fg: text,
            accent: accent_solid,
        });
        kit.c.knob = Color::WHITE;
        kit.c.knob_on = Color::WHITE;
        if dark {
            Self {
                dark,
                glass,
                bg,
                text,
                accent,
                accent_solid,
                kit,
                surface: c(0x111318),
                raised: c(0x191c24),
                hover: c(0x1d2029),
                selected: c(0x252936),
                border: white(0.075),
                border_strong: white(0.14),
                text_2: c(0xcbd0d8),
                muted: c(0x8c93a0),
                accent_soft: c(0x3b82f6).alpha(0.18),
                good: c(0x5cd68d),
                warn: c(0xf0b35e),
                bad: c(0xff787f),
                grid: white(0.07),
                chart: [0x6b8afd, 0x38bdf8, 0xa78bfa, 0x34d399, 0xfbbf24, 0xf472b6].map(c),
            }
        } else {
            Self {
                dark,
                glass,
                bg,
                text,
                accent,
                accent_solid,
                kit,
                surface: c(0xffffff),
                raised: c(0xffffff),
                hover: c(0xecedf0),
                selected: c(0xe3e5ea),
                border: c(0xe2e4e9),
                border_strong: c(0xcfd3dc),
                text_2: c(0x52525b),
                muted: c(0x62646d),
                accent_soft: c(0xe8efff),
                good: c(0x167447),
                warn: c(0x8a570a),
                bad: c(0xbd3030),
                grid: c(0xe6e8ec),
                chart: [0x4874c4, 0x738499, 0x5b8fa8, 0x8a7bb8, 0x9a8f7a, 0x6b8f7a].map(c),
            }
        }
    }

    /// The theme of this build. Each one is made once.
    pub fn of(app: &App, cx: &mut Cx<App>) -> Rc<Theme> {
        let dark = match app.prefs.theme {
            ThemeChoice::System => cx.system_dark(),
            choice => choice == ThemeChoice::Dark,
        };
        Self::shared(dark, app.prefs.glass)
    }

    pub fn shared(dark: bool, glass: bool) -> Rc<Theme> {
        thread_local! { static MADE: [std::cell::OnceCell<Rc<Theme>>; 4] = const { [const { std::cell::OnceCell::new() }; 4] }; }
        MADE.with(|made| {
            made[usize::from(dark) * 2 + usize::from(glass)]
                .get_or_init(|| Rc::new(Theme::build(dark, glass)))
                .clone()
        })
    }

    /// The colour of an agent, the same as in the dashboard.
    pub fn agent(&self, source: &str) -> Color {
        Color::srgb(match source {
            "codex_cli" => return self.text,
            "claude_code" => 0xd97757,
            "antigravity" => 0x8c7bd1,
            "opencode" => 0x5b9bbd,
            "pi" => 0x4d9f8a,
            "cursor" => 0x8b8b8b,
            "gemini_cli" => 0xc9a03a,
            "deepseek_dsh" => 0x4f74d9,
            "copilot_cli" => 0xb3609b,
            "hermes" => 0x7f8f3f,
            "mistral_vibe" => 0xe5484d,
            _ => 0x738499,
        })
    }
}

/// Digits of equal width, for tables and values that change.
pub fn digits(style: TextStyle) -> TextStyle {
    style.features("'tnum' 1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color) -> f32 {
        0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
    }

    #[test]
    fn every_ink_is_readable_on_every_ground() {
        for dark in [true, false] {
            let t = Theme::build(dark, false);
            let grounds = [
                ("page", t.bg),
                ("card", t.surface),
                ("raised", t.raised),
                ("hover", t.hover),
                ("selected", t.selected),
            ];
            let inks = [
                ("text", t.text),
                ("second", t.text_2),
                ("muted", t.muted),
                ("accent", t.accent),
                ("good", t.good),
                ("warn", t.warn),
                ("bad", t.bad),
            ];
            let mut worst = (f32::MAX, "", "");
            for (ground, under) in grounds {
                for (ink, over) in inks {
                    let (a, b) = (luminance(over) + 0.05, luminance(under) + 0.05);
                    let contrast = a.max(b) / a.min(b);
                    if contrast < worst.0 {
                        worst = (contrast, ink, ground);
                    }
                }
            }
            println!("dark {dark}: worst {worst:?}");
            assert!(worst.0 >= 4.5, "dark {dark}: {worst:?}");
        }
    }
}
