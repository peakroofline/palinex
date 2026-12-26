//! Draws panes on the test GPU and reads the pixels back.

use std::cell::Cell;

use rune::compose::{Compositor, Frame, StatelessCompositor};
use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::{Color, Cx, El, Env, Runtime, ScrollSpec, el};

use super::lens::{Glass, TAPS, Work, take_work, taps};
use super::{Level, docked, surface};
use crate::theme::Theme;

const SIZE: (u32, u32) = (320, 240);
const PANE: [f32; 4] = [50.0, 50.0, 220.0, 140.0];
const LEVELS: [Level; 3] = [Level::Bar, Level::Floating, Level::Control];

#[derive(Clone, Copy)]
struct Scene {
    level: Level,
    dark: bool,
    glass: bool,
    behind: [u32; 2],
    far: u32,
    text: u32,
    open: bool,
}

thread_local! { static SCENE: Cell<Option<Scene>> = const { Cell::new(None) }; }

/// Two colours in stripes of 40, a mark that no pane reads, a pane, and something on the pane.
fn view(_: &(), _: &mut Cx<()>) -> El {
    let s = SCENE.get().expect("a scene is set");
    let t = Theme::shared(s.dark, s.glass);
    let mut root = el().w_full().h_full().fill(Color::srgb(s.behind[0]));
    for i in 0..4 {
        root = root.child(
            el().absolute(i as f32 * 80.0 + 60.0, 0.0)
                .size(40.0, 240.0)
                .fill(Color::srgb(s.behind[1])),
        );
    }
    root = root.child(
        el().absolute(0.0, 0.0)
            .size(10.0, 10.0)
            .fill(Color::srgb(s.far)),
    );
    if !s.open {
        return root;
    }
    root.child(
        surface(&t, s.level, 16.0)
            .key("pane")
            .absolute(PANE[0], PANE[1])
            .size(PANE[2], PANE[3])
            .child(
                el().absolute(100.0, 60.0)
                    .size(4.0, 4.0)
                    .fill(Color::srgb(s.text)),
            ),
    )
}

/// The pane over a page that scrolls, or docked with that page beside it.
fn page(is_docked: &bool, _: &mut Cx<bool>) -> El {
    let t = Theme::shared(true, true);
    let mut stripes = el().w_full().h(2000.0);
    for i in 0..50 {
        stripes = stripes.child(
            el().absolute(0.0, i as f32 * 40.0)
                .size(SIZE.0 as f32, 20.0)
                .fill(Color::srgb(0xffffff)),
        );
    }
    let left = if *is_docked { 100.0 } else { 0.0 };
    let pane = if *is_docked {
        docked(&t, 16.0).absolute(0.0, 0.0).size(100.0, 240.0)
    } else {
        surface(&t, Level::Floating, 16.0)
            .absolute(PANE[0], PANE[1])
            .size(PANE[2], PANE[3])
    };
    el().w_full()
        .h_full()
        .fill(Color::srgb(0x202020))
        .child(
            el().key("page")
                .absolute(left, 0.0)
                .size(SIZE.0 as f32 - left, SIZE.1 as f32)
                .scroll(ScrollSpec::default())
                .child(stripes),
        )
        .child(pane.key("pane"))
}

struct Bench<S: 'static = ()> {
    gpu: Gpu,
    rt: Runtime<S>,
    ui: Renderer,
    off: Offscreen,
    glass: StatelessCompositor<Glass>,
}

impl Bench {
    fn new() -> Option<Self> {
        Bench::with((), view)
    }

    fn draw(&mut self, scene: Scene) -> (Vec<u8>, Work) {
        SCENE.set(Some(scene));
        self.rt.invalidate();
        self.paint()
    }
}

impl<S: 'static> Bench<S> {
    fn with(state: S, view: fn(&S, &mut Cx<S>) -> El) -> Option<Self> {
        let gpu = Gpu::try_with_features(Gpu::instance(), None, rune_gpu::Features::empty()).ok();
        assert!(
            gpu.is_some() || std::env::var_os("PX_NO_GPU").is_some(),
            "no GPU, not even a software one; set PX_NO_GPU=1 to skip"
        );
        let gpu = gpu?;
        let mut rt = Runtime::new(
            state,
            view,
            (SIZE.0 as f32, SIZE.1 as f32),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        let ui = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        ui.attach_text(&mut rt.text.atlas);
        let off = Offscreen::new(&gpu.device, SIZE.0, SIZE.1);
        Some(Bench {
            gpu,
            rt,
            ui,
            off,
            glass: StatelessCompositor::new(Glass::default()),
        })
    }

    fn scroll_to(&mut self, y: f32) -> (Vec<u8>, Work) {
        let _ = self.rt.update_if(|_, tx| {
            tx.scroll_to_instant("page", 0.0, y);
            false
        });
        self.paint()
    }

    fn paint(&mut self) -> (Vec<u8>, Work) {
        self.rt.frame(1.0);
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        take_work();
        self.glass.render(&mut Frame {
            device: &self.gpu.device,
            queue: &self.gpu.queue,
            encoder: &mut encoder,
            target: &self.off.view,
            format: OFFSCREEN_FORMAT,
            size: SIZE,
            dt: 1.0,
            update_ms: 0.0,
            rt: &mut self.rt,
            ui: &mut self.ui,
        });
        self.off.copy(&mut encoder);
        self.ui.submit(&self.gpu.queue, encoder);
        (self.off.read(&self.gpu.device), take_work())
    }
}

fn luminance(c: [f32; 3]) -> f32 {
    let l = c.map(|v| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
}

fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn scene(level: Level, dark: bool) -> Scene {
    Scene {
        level,
        dark,
        glass: true,
        behind: [0, 0xffffff],
        far: 0,
        text: 0x808080,
        open: true,
    }
}

#[test]
fn text_on_glass_is_readable_over_anything() {
    let Some(mut bench) = Bench::new() else {
        return;
    };
    for dark in [true, false] {
        let t = Theme::shared(dark, true);
        for level in LEVELS {
            let mut worst = [f32::MAX; 7];
            for behind in [
                [0, 0],
                [0xffffff; 2],
                [0, 0xffffff],
                [0xff0000, 0x00ff00],
                [0x0000ff, 0xffff00],
                [0x00ffff, 0xff00ff],
                [0x38bdf8, 0xfbbf24],
            ] {
                let (pixels, _) = bench.draw(Scene {
                    behind,
                    ..scene(level, dark)
                });
                // Text stands at least 8 points inside the edge, also in the round corners.
                for y in (PANE[1] as u32 + 8)..(PANE[1] + PANE[3]) as u32 - 8 {
                    for x in (PANE[0] as u32 + 8)..(PANE[0] + PANE[2]) as u32 - 8 {
                        let corner = [(x, PANE[0], PANE[2]), (y, PANE[1], PANE[3])].map(
                            |(v, from, long)| {
                                let v = v as f32 + 0.5 - from;
                                (16.0 - v.min(long - v)).max(0.0)
                            },
                        );
                        if corner[0].hypot(corner[1]) > 8.0 {
                            continue;
                        }
                        if (150..=154).contains(&x) && (110..=114).contains(&y) {
                            continue;
                        }
                        let at = ((y * SIZE.0 + x) * 4) as usize;
                        let ground =
                            luminance([0, 1, 2].map(|i| f32::from(pixels[at + i]) / 255.0));
                        for (worst, ink) in worst
                            .iter_mut()
                            .zip([t.text, t.text_2, t.muted, t.accent, t.good, t.warn, t.bad])
                        {
                            *worst = worst.min(contrast(
                                0.2126 * ink.r + 0.7152 * ink.g + 0.0722 * ink.b,
                                ground,
                            ));
                        }
                    }
                }
            }
            println!(
                "{} {level:?}: text {:.1}, second {:.1}, muted {:.2}, accent {:.1}, good {:.1}, warn {:.1}, bad {:.1}",
                if dark { "dark" } else { "light" },
                worst[0],
                worst[1],
                worst[2],
                worst[3],
                worst[4],
                worst[5],
                worst[6]
            );
            assert!(
                worst.iter().all(|c| *c >= 4.5),
                "{level:?} dark {dark}: {worst:?}"
            );
        }
    }
}

#[test]
fn the_lens_runs_only_when_something_behind_it_changed() {
    let Some(mut bench) = Bench::new() else {
        return;
    };
    let first = scene(Level::Floating, true);
    let (before, work) = bench.draw(first);
    assert_eq!(
        work,
        Work {
            frames: 1,
            panes: 1,
            passes: 4
        }
    );
    let (again, work) = bench.draw(first);
    assert_eq!(
        (work.panes, again == before),
        (0, true),
        "the same picture without the lens"
    );
    let (_, work) = bench.draw(Scene {
        text: 0xffffff,
        ..first
    });
    assert_eq!(work.panes, 0, "what is on the pane does not matter");
    let (_, work) = bench.draw(Scene {
        far: 0xffffff,
        ..first
    });
    assert_eq!(
        work.panes, 0,
        "what the pane does not reach does not matter"
    );
    let (after, work) = bench.draw(Scene {
        behind: [0, 0xff0000],
        ..first
    });
    assert_eq!(
        (work.panes, after != before),
        (1, true),
        "a new colour behind it does"
    );
    let (_, work) = bench.draw(Scene {
        level: Level::Control,
        ..first
    });
    assert_eq!(work.passes, 1, "clear glass has no blur");
    let (_, work) = bench.draw(Scene {
        open: false,
        ..first
    });
    assert_eq!(work.frames, 0, "no glass, no work");
}

#[test]
fn glass_bends_what_is_behind_its_edge() {
    let Some(mut bench) = Bench::new() else {
        return;
    };
    let (pixels, _) = bench.draw(scene(Level::Floating, true));
    let green = |x: u32| pixels[((120 * SIZE.0 + x) * 4 + 1) as usize];
    // White starts at 60, but the rim shows it from further in, before the black that lies there.
    assert!(
        green(53) > green(57) + 10,
        "{} against {}",
        green(53),
        green(57)
    );
}

#[test]
fn without_glass_no_shader_runs() {
    let Some(mut bench) = Bench::new() else {
        return;
    };
    for level in LEVELS {
        let (_, work) = bench.draw(Scene {
            glass: false,
            ..scene(level, false)
        });
        assert_eq!(work, Work::default());
    }
}

#[test]
fn the_short_way_through_the_middle_gives_the_same_picture() {
    let (Some(mut short), Some(mut whole)) = (Bench::new(), Bench::new()) else {
        return;
    };
    whole.glass = StatelessCompositor::new({
        let mut glass = Glass::default();
        glass.whole = true;
        glass
    });
    for dark in [true, false] {
        for level in LEVELS {
            for behind in [[0, 0xffffff], [0xff0000, 0x00ff00], [0x38bdf8, 0xfbbf24]] {
                let scene = Scene {
                    behind,
                    ..scene(level, dark)
                };
                let (a, b) = (short.draw(scene).0, whole.draw(scene).0);
                let worst = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b)).max();
                assert!(
                    worst <= Some(1),
                    "{level:?} dark {dark} {behind:x?}: {worst:?}"
                );
            }
        }
    }
}

#[test]
fn a_page_that_scrolls_beside_a_docked_pane_costs_no_lens() {
    let Some(mut bench) = Bench::with(true, page) else {
        return;
    };
    let (before, work) = bench.paint();
    assert_eq!(work.panes, 1);
    for step in 1..5 {
        let (after, work) = bench.scroll_to(step as f32 * 13.0);
        assert_eq!(work.panes, 0, "step {step}");
        assert!(after != before, "the page moved");
    }
}

#[test]
fn a_scrolling_page_draws_the_lens_less_often_and_ends_sharp() {
    let Some(mut bench) = Bench::with(false, page) else {
        return;
    };
    let hold = |millis| {
        StatelessCompositor::new({
            let mut glass = Glass::default();
            glass.hold = std::time::Duration::from_millis(millis);
            glass
        })
    };
    let follows =
        |glass: &rune::StatelessCompositor<Glass>| rune::Compositor::<()>::animating(glass);
    bench.glass = hold(3_600_000);
    bench.paint();
    for step in 1..5 {
        let (_, work) = bench.scroll_to(step as f32 * 13.0);
        assert_eq!(work.panes, 0, "step {step} is inside the time");
    }
    assert!(follows(&bench.glass), "one more frame must follow");
    let (sharp, work) = bench.paint();
    assert_eq!(work.panes, 1, "the page stands still");
    assert!(!follows(&bench.glass));

    bench.glass = hold(0);
    let (again, _) = bench.paint();
    assert!(sharp == again, "the last picture is the exact one");
    let (_, work) = bench.scroll_to(100.0);
    assert_eq!(work.panes, 1, "the time is over");
}

#[test]
fn the_taps_of_the_blur_add_up() {
    for sigma in [0.1, 0.5, 1.3, 2.0, 2.7, 3.9, 4.0] {
        let (middle, taps, count) = taps(sigma);
        assert!(count <= TAPS);
        let all = middle + 2.0 * taps.iter().map(|t| t[1]).sum::<f32>();
        assert!((all - 1.0).abs() < 1e-5, "{sigma}: {all}");
        for (n, tap) in taps[..count].iter().enumerate() {
            let near = (2 * n + 1) as f32;
            assert!((near..=near + 1.0).contains(&tap[0]), "{sigma}: {tap:?}");
        }
    }
}
