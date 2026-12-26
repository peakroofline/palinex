//! Draws panes on the test GPU and reads the pixels back.

use std::cell::Cell;

use rune::compose::{Compositor, Frame, StatelessCompositor};
use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::{Color, Cx, El, Env, Runtime, el};

use super::lens::{Glass, Work, take_work};
use super::{Level, surface};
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

struct Bench {
    gpu: Gpu,
    rt: Runtime<()>,
    ui: Renderer,
    off: Offscreen,
    glass: StatelessCompositor<Glass>,
}

impl Bench {
    fn new() -> Option<Self> {
        let gpu = Gpu::try_with_features(Gpu::instance(), None, rune_gpu::Features::empty()).ok();
        assert!(
            gpu.is_some() || std::env::var_os("PX_NO_GPU").is_some(),
            "no GPU, not even a software one; set PX_NO_GPU=1 to skip"
        );
        let gpu = gpu?;
        let mut rt = Runtime::new(
            (),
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

    fn draw(&mut self, scene: Scene) -> (Vec<u8>, Work) {
        SCENE.set(Some(scene));
        self.rt.invalidate();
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
