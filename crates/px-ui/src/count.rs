//! A figure that counts from the old value to the new one. It writes its text
//! while it moves, so the page is not built again for each step.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rune::{El, LiveText, text};

use crate::motion::COUNT;

struct Figure {
    words: LiveText,
    /// What the text shows now, as the bits of the number.
    now: AtomicU64,
    /// A new value ends the movement to the one before.
    run: AtomicU64,
}

/// The figures on screen by key, with the unit and the value of each.
#[derive(Default)]
struct Figures(HashMap<&'static str, (u64, f64, Arc<Figure>)>);

/// `value` in words. It counts only from another value of the same `unit`:
/// dollars do not turn into tokens. Give it a font and a fixed size.
pub fn figure(
    key: &'static str,
    unit: u64,
    value: f64,
    still: bool,
    write: impl Fn(f64) -> String + Send + 'static,
) -> El {
    let words = write(value);
    let figures = rune::runtime_slot(Figures::default, None);
    let mut figures = figures.borrow_mut();
    let (old_unit, old, figure) = figures.0.entry(key).or_insert_with(|| {
        let figure = Figure {
            words: LiveText::new(&*words),
            now: AtomicU64::new(value.to_bits()),
            run: AtomicU64::new(0),
        };
        (unit, value, Arc::new(figure))
    });
    if (*old_unit, *old) != (unit, value) {
        let jump = still || *old_unit != unit;
        (*old_unit, *old) = (unit, value);
        let run = figure.run.fetch_add(1, Ordering::Relaxed) + 1;
        if jump || !count(figure.clone(), run, value, write) {
            figure.now.store(value.to_bits(), Ordering::Relaxed);
            figure.words.set(&*words);
        }
    }
    text(words).live_text(&figure.words)
}

/// Runs beside the page. False: there was no thread for it.
fn count(
    figure: Arc<Figure>,
    run: u64,
    to: f64,
    write: impl Fn(f64) -> String + Send + 'static,
) -> bool {
    let from = f64::from_bits(figure.now.load(Ordering::Relaxed));
    rune::task::spawn("count", move || {
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(16));
            if figure.run.load(Ordering::Relaxed) != run {
                return;
            }
            let part = part(start.elapsed().as_secs_f64());
            let value = if part < 1.0 {
                from + (to - from) * part
            } else {
                to
            };
            figure.now.store(value.to_bits(), Ordering::Relaxed);
            figure.words.set(write(value));
            if part >= 1.0 {
                return;
            }
        }
    })
    .is_ok()
}

/// How much of the way is done after `time`, on the spring `COUNT`.
fn part(time: f64) -> f64 {
    let turn = std::f64::consts::TAU / f64::from(COUNT.duration) * time;
    let part = 1.0 - (1.0 + turn) * (-turn).exp();
    if part > 0.995 { 1.0 } else { part }
}

#[cfg(test)]
mod tests {
    use super::part;

    #[test]
    fn a_count_only_goes_forward_and_ends() {
        let steps: Vec<f64> = (0..40).map(|i| part(f64::from(i) * 0.016)).collect();
        assert_eq!(steps[0], 0.0);
        assert!(steps.is_sorted());
        assert_eq!(steps[39], 1.0);
    }
}
