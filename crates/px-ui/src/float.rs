//! Drawer, confirmation and select: floating parts that several pages use.
//! They go in `Screen::layer`, above the page.

use rune::{El, Tx, col, el, row, text};
use rune_kit::{Select, SelectAppearance, SelectOption};

use crate::app::App;
use crate::glass::{self, Level};
use crate::theme::{Theme, size};
use crate::widgets::{self, Look};
use crate::{icons, motion};

const DRAWER: f32 = 560.0;
/// Between a floating panel and the edge of the window.
const EDGE: f32 = 10.0;

fn scrim(t: &Theme, key: &str) -> El {
    el().key(format!("{key} scrim"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(t.kit.c.scrim)
        .a11y_hidden()
        .transition(rune::Transition::opacity().springs(rune_motion::tokens::pair::GLIDE))
}

/// Details in a panel at the right. `scope` is a line below the title, such as
/// the period. Escape, a press outside and the cross all call `close`.
///
/// While something is open, `layer.extend(float::drawer(..))`. Leave it out to
/// close it; the panel slides away on its own.
pub fn drawer(
    t: &Theme,
    key: &str,
    eyebrow: &str,
    title: &str,
    scope: Option<String>,
    body: Vec<El>,
    close: impl Fn(&mut App, &mut Tx) + Clone + 'static,
) -> Vec<El> {
    let mut names = col().grow(1.0).w(0.0).gap(3.0);
    if !eyebrow.is_empty() {
        names = names.child(text(eyebrow).font(size::CAPTION).color(t.muted));
    }
    names = names.child(text(title).font(size::TITLE).color(t.text).wrap());
    if let Some(scope) = scope {
        names = names.child(widgets::muted(t, scope).wrap());
    }
    let head = row()
        .w_full()
        .items_start()
        .gap(12.0)
        .pl(22.0)
        .pr(14.0)
        .pt(18.0)
        .pb(12.0)
        .child(names)
        .child(widgets::icon_button(
            t,
            "close",
            &icons::CLOSE,
            "Close",
            close.clone(),
        ));
    let content = col()
        .w_full()
        .gap(16.0)
        .px(22.0)
        .pt(4.0)
        .pb(24.0)
        .children(body);
    let panel = glass::surface(t, Level::Floating, 18.0)
        .key(key)
        .role("dialog")
        .label(title)
        .pin(None, Some(EDGE), Some(EDGE), Some(EDGE))
        .w_frac(0.94)
        .max_w(DRAWER)
        .transition(motion::drawer(DRAWER + EDGE))
        .modal_tx(true, close)
        .child(
            col().w_full().h_full().child(head).child(
                col()
                    .key("body")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(rune::ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(content),
            ),
        );
    vec![scrim(t, key), over(key).child(panel)]
}

/// A question before something that cannot be undone. `body` says what will
/// happen. `action` is the label and the look of the button that does it; while
/// `busy` it waits. Escape, a press outside and "Cancel" call `close`.
#[allow(clippy::too_many_arguments)]
pub fn confirm(
    t: &Theme,
    key: &str,
    title: &str,
    body: Vec<El>,
    (label, look): (&str, Look),
    busy: bool,
    go: impl Fn(&mut App, &mut Tx) + 'static,
    close: impl Fn(&mut App, &mut Tx) + Clone + 'static,
) -> Vec<El> {
    let act = widgets::button(t, "go", label, look, go)
        .disabled(busy)
        .opacity(if busy { 0.55 } else { 1.0 });
    let cancel = widgets::button(t, "cancel", "Cancel", Look::Quiet, close.clone()).autofocus();
    let panel = glass::surface(t, Level::Floating, 18.0)
        .key(key)
        .role("alertdialog")
        .label(title)
        .w_frac(0.92)
        .max_w(440.0)
        .transition(motion::popover())
        .modal_tx(!busy, close)
        .child(
            col()
                .w_full()
                .gap(12.0)
                .padding(20.0)
                .child(text(title).font(size::HEADING).color(t.text).wrap())
                .children(body)
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .pt(6.0)
                        .child(cancel)
                        .child(act),
                ),
        );
    vec![scrim(t, key), over(key).center().child(panel)]
}

/// A box as large as the window that holds one floating panel.
fn over(key: &str) -> El {
    row()
        .key(format!("{key} layer"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
}

/// A choice from a list. `options` are (id, label) pairs. Keep `open` in the
/// state of the screen; `pick` gets the id, and the list closes by itself.
#[allow(clippy::too_many_arguments)]
pub fn select(
    t: &Theme,
    key: &str,
    label: &str,
    options: &[(String, String)],
    current: &str,
    open: bool,
    set_open: impl Fn(&mut App, bool) + Clone + 'static,
    pick: impl Fn(&mut App, &str, &mut Tx) + Clone + 'static,
    layer: &mut Vec<El>,
) -> El {
    let (toggle, chosen) = (set_open.clone(), set_open.clone());
    let list = Select::options(
        key,
        options
            .iter()
            .map(|(id, label)| SelectOption::new(id.clone(), label.clone())),
    )
    .label(label)
    .current(Some(current))
    .open(open)
    .appearance(SelectAppearance::Field)
    .on_toggle::<App>(move |app| toggle(app, !open))
    .on_close::<App>(move |app| set_open(app, false))
    .on_choose::<App>(move |app, id, tx| {
        chosen(app, false);
        pick(app, id, tx);
    });
    let list = if t.glass {
        list.backdrop_blur(30.0)
            .surface_fill(t.kit.c.layer_01.alpha(if t.dark { 0.72 } else { 0.8 }))
    } else {
        list
    };
    list.build(&t.kit, layer)
}
