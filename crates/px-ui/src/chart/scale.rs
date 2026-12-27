//! Where the lines of the value axis go, and which labels fit under a chart.

/// Round values from zero to at least `max`, about `parts` steps of 1, 2, 3 or
/// 5 times a power of ten. Counted things never get half steps.
pub fn ticks(max: f32, parts: usize, whole: bool) -> Vec<f32> {
    let max = f64::from(max);
    if !max.is_finite() || max <= 0.0 {
        return vec![0.0];
    }
    let raw = max / parts.max(1) as f64;
    let ten = 10f64.powf(raw.log10().floor());
    let step = ten
        * match raw / ten {
            f if f < 1.5 => 1.0,
            f if f < 2.5 => 2.0,
            f if f < 4.0 => 3.0,
            f if f < 7.0 => 5.0,
            _ => 10.0,
        };
    let step = if whole { step.max(1.0) } else { step };
    // A hair of room, so that 0.6 / 0.2 is three steps and not four.
    let count = (max / step - 1e-6).ceil().max(1.0) as usize;
    (0..=count).map(|i| (i as f64 * step) as f32).collect()
}

/// The labels to show: every `n`th one, so that none touches the next.
pub fn label_stride(count: usize, widest: f32, room: f32, most: usize) -> usize {
    if count == 0 || room <= 0.0 {
        return 1;
    }
    let band = room / count as f32;
    let by_width = ((widest + 14.0) / band).ceil() as usize;
    by_width.max(count.div_ceil(most.max(1))).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_steps_are_round_and_cover_the_data() {
        let close = |a: &[f32], b: &[f32]| {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| (a - b).abs() < 1e-3 * b.abs().max(1e-3))
        };
        assert!(
            close(&ticks(0.765, 4, false), &[0.0, 0.2, 0.4, 0.6, 0.8]),
            "as on Home: {:?}",
            ticks(0.765, 4, false)
        );
        assert!(
            close(&ticks(0.6, 3, false), &[0.0, 0.2, 0.4, 0.6]),
            "no empty step on top"
        );
        assert!(close(
            &ticks(986_000.0, 4, false),
            &[0.0, 200e3, 400e3, 600e3, 800e3, 1e6]
        ));
        assert_eq!(ticks(2.0, 4, true), [0.0, 1.0, 2.0], "no half commits");
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(ticks(bad, 4, false), [0.0]);
        }
        for max in [1e-4, 0.03, 1.0, 7.3, 99.0, 1234.5, 3.7e9] {
            let t = ticks(max, 4, false);
            assert!(
                *t.last().unwrap() >= max * 0.999_99 && (3..=7).contains(&t.len()),
                "{max}: {t:?}"
            );
        }
    }

    #[test]
    fn labels_never_touch() {
        for (count, widest, room) in [
            (5, 40.0, 800.0),
            (30, 44.0, 640.0),
            (400, 80.0, 640.0),
            (24, 36.0, 90.0),
        ] {
            let stride = label_stride(count, widest, room, 14);
            let step = room / count as f32 * stride as f32;
            assert!(
                step >= widest || stride >= count,
                "{count} labels, {step} apart"
            );
            assert!(count.div_ceil(stride) <= 14);
        }
    }
}
