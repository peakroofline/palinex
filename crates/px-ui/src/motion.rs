//! One small set of movements. Everything settles in about a third of a
//! second, without bounce. All of it runs on springs, which keep place and
//! speed when the target changes, so everything can turn around halfway. When
//! the system asks for less motion, Rune drops the travel and keeps the fade.

pub use rune::Transition;
use rune::{El, Spring};
use rune_motion::{SpringPair, tokens};

/// Hover, press, a toggle.
pub const SNAP: Spring = tokens::SNAP;
/// The default change of state.
pub const SETTLE: Spring = tokens::SETTLE;
/// Neighbours that make room.
pub const REFLOW: Spring = tokens::REFLOW;
/// Pages, drawers, the sidebar.
pub const GLIDE: Spring = tokens::GLIDE;
/// Only for glass that changes shape, such as the marker of the current tab.
pub const MORPH: Spring = Spring::new(0.3, 0.0);
/// A number that counts to a new value: long enough to see, over before it is read.
pub const COUNT: Spring = Spring::new(0.45, 0.0);
/// A bar that grows to a new value.
pub const GROW: Spring = Spring::new(0.42, 0.0);
/// A row that opens and closes.
pub const OPEN: Spring = Spring::new(0.32, 0.0);

/// Glass arrives a little slower than it leaves.
const FLOAT: SpringPair = SpringPair::new(MORPH, Spring::new(0.22, 0.0));

/// A page that replaces another: a short rise and a fade. The old page only fades.
pub fn page() -> Transition {
    Transition::asymmetric(
        Transition::opacity().combined(Transition::offset(0.0, 8.0)),
        Transition::opacity(),
    )
    .springs(tokens::pair::GLIDE)
}

/// A menu, palette or dialog that opens near its cause. On `glass::surface` the pane bends light in as it comes.
pub fn popover() -> Transition {
    Transition::opacity()
        .combined(Transition::scale(0.97))
        .springs(FLOAT)
}

/// A panel from the right edge.
pub fn drawer(width: f32) -> Transition {
    Transition::offset(width, 0.0).springs(tokens::pair::GLIDE)
}

/// Rows and cards that appear or leave.
pub fn row() -> Transition {
    Transition::opacity()
        .combined(Transition::offset(0.0, 4.0))
        .springs(tokens::pair::SETTLE)
}

/// A bar whose width follows its value. For many bars at once, scale them instead: width is layout.
pub fn bar(bar: El, width: f32) -> El {
    bar.animated_width(width, GROW)
}

/// The part of a row that opens below it. Always build it; give it a key and its natural height.
pub fn details(part: El, open: bool) -> El {
    part.animated_height_auto(open, OPEN)
}

#[cfg(test)]
mod tests {
    #[test]
    fn nothing_bounces_and_everything_is_short() {
        for spring in [
            super::SNAP,
            super::SETTLE,
            super::REFLOW,
            super::GLIDE,
            super::MORPH,
            super::COUNT,
            super::GROW,
            super::OPEN,
        ] {
            assert_eq!(spring.bounce, 0.0);
            assert!(spring.duration <= 0.45, "{spring:?}");
        }
    }
}
