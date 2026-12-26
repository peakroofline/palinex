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
    pub const HEADING: TextStyle = TextStyle::new(15.0, 620.0);
    pub const TITLE: TextStyle = TextStyle::new(20.0, 650.0);
    pub const FIGURE: TextStyle = TextStyle::new(26.0, 620.0);
}

fn white(alpha: f32) -> Color {
    Color::srgb(0xffffff).alpha(alpha)
}

impl Theme {
    pub fn build(dark: bool, glass: bool) -> Self {
        let c = Color::srgb;
        let accent_solid = rune::oklch(0.571, 0.21, 264.0);
        let (bg, text, accent) = if dark {
            (c(0x000000), c(0xf5f5f5), c(0x8ab4f8))
        } else {
            (c(0xfcfcfc), c(0x171717), c(0x2563eb))
        };
        let mut kit = Kit::from_palette(PaletteSeed {
            bg: if dark { c(0x111111) } else { c(0xffffff) },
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
                surface: c(0x111111),
                raised: c(0x1e1e1e),
                hover: c(0x1a1a1a),
                selected: c(0x242424),
                border: white(0.08),
                border_strong: white(0.14),
                text_2: c(0xd4d4d4),
                muted: c(0xa3a3a3),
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
                hover: c(0xeeeeef),
                selected: c(0xe7e7e9),
                border: c(0xe5e5e7),
                border_strong: c(0xd5d5d8),
                text_2: c(0x52525b),
                muted: c(0x6b6b74),
                accent_soft: c(0xe8efff),
                good: c(0x167447),
                warn: c(0x96600c),
                bad: c(0xbd3030),
                grid: c(0xe9e9eb),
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
