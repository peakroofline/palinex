//! Draws the panes. Each pane has a small texture of its own that holds the
//! finished glass; a frame in which nothing behind it changed only copies that
//! texture. A changed pane costs one copy of what is behind it and four small
//! passes: shrink, blur across, blur down, bend.

use std::time::{Duration, Instant};

use rune::compose::{CacheTrim, DeviceKey, EffectCompositor, PaintFrame};
use rune::render::{CLIP_WGSL, EffectPhase, EffectSite};
use rune_gpu as gpu;

use super::behind::{self, Node, Slot};
use super::{Level, Optics};

const SOFT: gpu::TextureFormat = gpu::TextureFormat::Rgba8Unorm;
const PANE: gpu::TextureFormat = gpu::TextureFormat::Rgba8Unorm;
const LOOK_BYTES: usize = 18 * 16;
const PLACE_BYTES: usize = 8 * 16;
/// Taps of the blur to each side, as many as `Look::taps` holds.
pub(super) const TAPS: usize = 8;
/// While the page only scrolls, bars and floating panes draw again this often.
/// The eye does not see it in the frost, and it is most of the work.
const HOLD: Duration = Duration::from_millis(50);

/// The numbers of a uniform, without an allocation.
fn bytes<const N: usize>(values: &[[f32; 4]]) -> [u8; N] {
    let mut out = [0; N];
    assert_eq!(values.len() * 16, N);
    for (to, v) in out
        .as_chunks_mut()
        .0
        .iter_mut()
        .zip(values.iter().flatten())
    {
        *to = v.to_ne_bytes();
    }
    out
}

fn texture(
    device: &gpu::Device,
    label: &str,
    [width, height]: [u32; 2],
    format: gpu::TextureFormat,
) -> gpu::TextureView {
    device
        .create_texture(&gpu::TextureDescriptor {
            label: Some(label),
            size: gpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: gpu::TextureDimension::D2,
            format,
            view_formats: &[],
            usage: gpu::TextureUsages::RENDER_ATTACHMENT | gpu::TextureUsages::TEXTURE_BINDING,
        })
        .create_view(&Default::default())
}

fn uniform(device: &gpu::Device, size: usize) -> gpu::Buffer {
    device.create_buffer(&gpu::BufferDescriptor {
        label: Some("glass"),
        size: size as u64,
        usage: gpu::BufferUsages::UNIFORM | gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

struct Engine {
    key: DeviceKey,
    look: gpu::BindGroupLayout,
    place: gpu::BindGroupLayout,
    sampler: gpu::Sampler,
    shrink: gpu::RenderPipeline,
    across: gpu::RenderPipeline,
    down: gpu::RenderPipeline,
    lens: gpu::RenderPipeline,
    place_module: gpu::ShaderModule,
    /// By format: the window's, and that of a layer.
    places: Vec<(gpu::TextureFormat, gpu::RenderPipeline)>,
    soft: [gpu::TextureView; 2],
    soft_size: [u32; 2],
    /// Counts the pairs of `soft`.
    soft_number: u64,
}

#[allow(clippy::too_many_arguments)]
fn pipeline(
    device: &gpu::Device,
    layout: &gpu::BindGroupLayout,
    module: &gpu::ShaderModule,
    entry: &str,
    format: gpu::TextureFormat,
    over: bool,
    cache: Option<&gpu::PipelineCache>,
) -> gpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&gpu::PipelineLayoutDescriptor {
        label: Some("glass"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    let target = gpu::ColorTargetState {
        format,
        blend: over.then_some(gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        write_mask: gpu::ColorWrites::ALL,
    };
    device.create_render_pipeline(&gpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: Some(&layout),
        vertex: gpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(gpu::FragmentState {
            module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(target)],
        }),
        primitive: gpu::PrimitiveState {
            topology: if over {
                gpu::PrimitiveTopology::TriangleStrip
            } else {
                gpu::PrimitiveTopology::TriangleList
            },
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache,
    })
}

impl Engine {
    fn new(device: &gpu::Device, key: DeviceKey, cache: Option<&gpu::PipelineCache>) -> Self {
        rune::gpu::register_wgsl_compiler();
        let module = |label, source: &str| {
            device.create_shader_module(gpu::ShaderModuleDescriptor {
                label: Some(label),
                source: gpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}\n{source}").into()),
            })
        };
        let buffer = gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: gpu::ShaderStages::VERTEX_FRAGMENT,
            count: None,
            ty: gpu::BindingType::Buffer {
                ty: gpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
        };
        let picture = |binding| gpu::BindGroupLayoutEntry {
            binding,
            visibility: gpu::ShaderStages::FRAGMENT,
            count: None,
            ty: gpu::BindingType::Texture {
                sample_type: gpu::TextureSampleType::Float { filterable: true },
                view_dimension: gpu::TextureViewDimension::D2,
                multisampled: false,
            },
        };
        let sampler = gpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: gpu::ShaderStages::FRAGMENT,
            count: None,
            ty: gpu::BindingType::Sampler(gpu::SamplerBindingType::Filtering),
        };
        let look = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("glass look"),
            entries: &[buffer, sampler, picture(2), picture(3)],
        });
        let place = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("glass place"),
            entries: &[buffer, picture(1)],
        });
        let lens = module("glass lens", include_str!("lens.wgsl"));
        let pass = |entry, format| pipeline(device, &look, &lens, entry, format, false, cache);
        Engine {
            key,
            shrink: pass("fs_shrink", SOFT),
            across: pass("fs_across", SOFT),
            down: pass("fs_down", SOFT),
            lens: pass("fs_lens", PANE),
            sampler: device.create_sampler(&gpu::SamplerDescriptor {
                mag_filter: gpu::FilterMode::Linear,
                min_filter: gpu::FilterMode::Linear,
                ..Default::default()
            }),
            place_module: module("glass place", include_str!("place.wgsl")),
            places: Vec::new(),
            soft: [
                texture(device, "glass blur", [1, 1], SOFT),
                texture(device, "glass blur", [1, 1], SOFT),
            ],
            soft_size: [1, 1],
            soft_number: 0,
            look,
            place,
        }
    }

    fn place_for(
        &mut self,
        device: &gpu::Device,
        format: gpu::TextureFormat,
        cache: Option<&gpu::PipelineCache>,
    ) -> &gpu::RenderPipeline {
        let at = self
            .places
            .iter()
            .position(|(f, _)| *f == format)
            .unwrap_or_else(|| {
                self.places.push((
                    format,
                    pipeline(
                        device,
                        &self.place,
                        &self.place_module,
                        "fs",
                        format,
                        true,
                        cache,
                    ),
                ));
                self.places.len() - 1
            });
        &self.places[at].1
    }

    fn grow_soft(&mut self, device: &gpu::Device, need: [u32; 2]) {
        if need[0] <= self.soft_size[0] && need[1] <= self.soft_size[1] {
            return;
        }
        self.soft_size = [0, 1].map(|i| need[i].max(self.soft_size[i]).next_multiple_of(32));
        self.soft = [0, 1].map(|_| texture(device, "glass blur", self.soft_size, SOFT));
        self.soft_number += 1;
    }
}

/// The bindings of the lens for one pair of blurred copies and one backdrop.
struct Reads {
    soft_number: u64,
    backdrop: gpu::TextureView,
    from: [gpu::BindGroup; 2],
}

/// The finished picture of one pane.
struct Pane {
    /// What it shows; `None` until it was drawn.
    key: Option<u64>,
    /// `Slot::fixed` of what it shows.
    fixed: u64,
    size: [u32; 2],
    view: gpu::TextureView,
    look: gpu::Buffer,
    place: gpu::Buffer,
    bind: gpu::BindGroup,
    reads: Option<Reads>,
    placed: [u8; PLACE_BYTES],
    used: bool,
}

impl Pane {
    fn new(device: &gpu::Device, engine: &Engine, size: [u32; 2]) -> Self {
        let (view, place) = (
            texture(device, "glass pane", size, PANE),
            uniform(device, PLACE_BYTES),
        );
        let bind = device.create_bind_group(&gpu::BindGroupDescriptor {
            label: Some("glass place"),
            layout: &engine.place,
            entries: &[
                gpu::BindGroupEntry {
                    binding: 0,
                    resource: place.as_entire_binding(),
                },
                gpu::BindGroupEntry {
                    binding: 1,
                    resource: gpu::BindingResource::TextureView(&view),
                },
            ],
        });
        Pane {
            key: None,
            fixed: 0,
            size,
            view,
            look: uniform(device, LOOK_BYTES),
            place,
            bind,
            reads: None,
            placed: [0; PLACE_BYTES],
            used: false,
        }
    }
}

/// How often the lens ran, for tests and the report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub frames: u32,
    pub panes: u32,
    pub passes: u32,
}

thread_local! { static WORK: std::cell::Cell<Work> = const { std::cell::Cell::new(Work { frames: 0, panes: 0, passes: 0 }) }; }

/// The work of all windows on this thread since it was last asked.
pub fn take_work() -> Work {
    WORK.take()
}

pub(super) struct Glass {
    /// How long a pane can stay as it is while the page scrolls.
    pub hold: Duration,
    /// Always draw all of the lens, to compare with.
    pub whole: bool,
    /// Where every scrolled part was in the last frame.
    offsets: u64,
    drawn_at: Option<Instant>,
    /// A pane shows an older picture, so another frame must follow.
    late: bool,
    engine: Option<Engine>,
    panes: Vec<Pane>,
    slots: Vec<Slot>,
    nodes: Vec<Node>,
    pane_of: Vec<usize>,
}

impl Default for Glass {
    fn default() -> Self {
        Glass {
            hold: HOLD,
            whole: false,
            offsets: 0,
            drawn_at: None,
            late: false,
            engine: None,
            panes: Vec::new(),
            slots: Vec::new(),
            nodes: Vec::new(),
            pane_of: Vec::new(),
        }
    }
}

/// Pixels of the pane's texture: its rectangle, cut to the window.
fn covered(s: &Slot, size: (u32, u32)) -> [f32; 4] {
    let [x, y, w, h] = s.rect;
    [
        x.max(0.0).floor(),
        y.max(0.0).floor(),
        (x + w).min(size.0 as f32).ceil(),
        (y + h).min(size.1 as f32).ceil(),
    ]
}

impl Glass {
    /// Gives every slot a pane: the one that already shows it, or one to draw
    /// into. With `hold`, a pane also stays when only the page scrolled.
    fn assign(&mut self, device: &gpu::Device, size: (u32, u32), hold: bool) {
        let engine = self.engine.as_ref().expect("the engine was made");
        self.panes.iter_mut().for_each(|p| p.used = false);
        self.pane_of.clear();
        self.pane_of.resize(self.slots.len(), usize::MAX);
        for (at, s) in self.slots.iter().enumerate() {
            if let Some(found) = self
                .panes
                .iter()
                .position(|p| !p.used && p.key == Some(s.key))
            {
                self.panes[found].used = true;
                self.pane_of[at] = found;
            }
        }
        self.late = false;
        for (at, s) in self.slots.iter_mut().enumerate() {
            if !hold
                || self.pane_of[at] != usize::MAX
                || super::unpack(s.data[0]).0 == Level::Control
            {
                continue;
            }
            let same = |p: &Pane| !p.used && p.key.is_some() && p.fixed == s.fixed;
            if let Some(found) = self.panes.iter().position(same) {
                self.panes[found].used = true;
                self.pane_of[at] = found;
                s.key = self.panes[found].key.expect("the pane was drawn");
                self.late = true;
            }
        }
        for (at, s) in self.slots.iter().enumerate() {
            if self.pane_of[at] != usize::MAX {
                continue;
            }
            let c = covered(s, size);
            let need = [c[2] - c[0], c[3] - c[1]].map(|v| (v.max(1.0) as u32).next_multiple_of(64));
            let found = self
                .panes
                .iter()
                .position(|p| !p.used && p.size == need)
                .unwrap_or_else(|| {
                    self.panes.push(Pane::new(device, engine, need));
                    self.panes.len() - 1
                });
            self.panes[found].used = true;
            self.panes[found].key = None;
            self.pane_of[at] = found;
        }
        // Drop what no slot uses and keep the numbers right.
        let mut kept = 0;
        let moved: Vec<usize> = self
            .panes
            .iter()
            .map(|p| {
                kept += usize::from(p.used);
                kept.wrapping_sub(1)
            })
            .collect();
        self.panes.retain(|p| p.used);
        for p in &mut self.pane_of {
            *p = moved[*p];
        }
    }
}

struct Grid {
    origin: [f32; 2],
    cell: f32,
    columns: u32,
    rows: u32,
    sigma: f32,
}

fn grid(s: &Slot, optics: &Optics) -> Grid {
    let sigma = optics.frost * s.scale;
    let mut cell = 1.0f32;
    while cell < 16.0 && sigma / (cell * 2.0) >= 2.0 {
        cell *= 2.0;
    }
    let origin = [0, 1].map(|i| (s.region[i] / cell).floor() * cell);
    let count = [0, 1].map(|i| ((s.region[i + 2] - origin[i]) / cell).ceil().max(1.0) as u32);
    // Shrinking already blurs a little.
    Grid {
        origin,
        cell,
        columns: count[0],
        rows: count[1],
        sigma: (sigma * sigma / (cell * cell) - 1.0 / 12.0)
            .max(0.01)
            .sqrt(),
    }
}

/// The weights of a normal blur, for a sampler that reads two cells at once:
/// the middle, then the offset and the weight of each tap to one side.
pub(super) fn taps(sigma: f32) -> (f32, [[f32; 2]; TAPS], usize) {
    let weight = |i: usize| (-0.5 * (i * i) as f32 / (sigma * sigma)).exp();
    let reach = ((sigma * 3.0).ceil() as usize).min(TAPS * 2);
    let all = 1.0 + 2.0 * (1..=reach).map(weight).sum::<f32>();
    let mut out = [[0.0; 2]; TAPS];
    let count = reach.div_ceil(2);
    for (n, tap) in out.iter_mut().take(count).enumerate() {
        let i = 2 * n + 1;
        let (near, far) = (weight(i), if i < reach { weight(i + 1) } else { 0.0 });
        // Far from the middle both weights can be too small for a number.
        let both = (near + far).max(f32::MIN_POSITIVE);
        *tap = [i as f32 + far / both, (near + far) / all];
    }
    (1.0 / all, out, count)
}

#[allow(clippy::too_many_arguments)]
fn look(
    s: &Slot,
    g: &Grid,
    optics: &Optics,
    dark: bool,
    still: bool,
    whole: bool,
    size: (u32, u32),
    soft: [u32; 2],
) -> [u8; LOOK_BYTES] {
    let k = s.scale;
    let far = (optics.bevel + 40.0) * k;
    let grow = s.open.map(|open| if open { far } else { 0.0 });
    let [x, y, w, h] = s.rect;
    let lens = [
        x - grow[0],
        y - grow[1],
        w + grow[0] + grow[2],
        h + grow[1] + grow[3],
    ];
    // The light sees corners at least as round as the bevel, or its picture creases there.
    let round = s.radii.map(|r| {
        if r.abs() < optics.bevel * k {
            optics.bevel * k
        } else {
            r
        }
    });
    let c = covered(s, size);
    // The pane arrives as a lens first and gets its colour with it.
    // With less motion it only fades.
    let opacity = s.opacity.clamp(0.0, 1.0);
    let (there, fade) = if still {
        (1.0, opacity)
    } else {
        (opacity, 1.0)
    };
    let (middle, taps, count) = taps(g.sigma);
    let pair = |i: usize| [taps[i][0], taps[i][1], taps[i + 1][0], taps[i + 1][1]];
    bytes(&[
        s.rect,
        lens,
        s.radii,
        round,
        s.region,
        [g.origin[0], g.origin[1], g.cell, 1.0 / g.cell],
        [g.columns as f32, g.rows as f32, g.sigma, 0.0],
        [
            1.0 / size.0 as f32,
            1.0 / size.1 as f32,
            1.0 / soft[0] as f32,
            1.0 / soft[1] as f32,
        ],
        [c[0], c[1], k, there],
        [
            optics.bevel * k,
            optics.depth * k,
            optics.dispersion,
            optics.magnify,
        ],
        optics.tone,
        optics.light,
        [
            f32::from(u8::from(dark)),
            if optics.frost > 0.0 { 1.0 } else { 0.0 },
            optics.rim_frost,
            fade,
        ],
        pair(0),
        pair(2),
        pair(4),
        pair(6),
        [middle, count as f32, f32::from(u8::from(whole)), 0.0],
    ])
}

/// Shrinks, blurs and bends what is behind one slot into its pane.
#[allow(clippy::too_many_arguments)]
fn draw_pane(
    device: &gpu::Device,
    queue: &gpu::Queue,
    encoder: &mut gpu::CommandEncoder,
    engine: &mut Engine,
    pane: &mut Pane,
    s: &Slot,
    still: bool,
    whole: bool,
    size: (u32, u32),
    backdrop: &gpu::TextureView,
) {
    let (level, dark) = super::unpack(s.data[0]);
    let optics = Optics::of(level, dark);
    let g = grid(s, &optics);
    let frosted = optics.frost > 0.0;
    if frosted {
        engine.grow_soft(device, [g.columns, g.rows]);
    }
    queue.write_buffer(
        &pane.look,
        0,
        &look(s, &g, &optics, dark, still, whole, size, engine.soft_size),
    );
    let bind = |soft: &gpu::TextureView| {
        device.create_bind_group(&gpu::BindGroupDescriptor {
            label: Some("glass look"),
            layout: &engine.look,
            entries: &[
                gpu::BindGroupEntry {
                    binding: 0,
                    resource: pane.look.as_entire_binding(),
                },
                gpu::BindGroupEntry {
                    binding: 1,
                    resource: gpu::BindingResource::Sampler(&engine.sampler),
                },
                gpu::BindGroupEntry {
                    binding: 2,
                    resource: gpu::BindingResource::TextureView(backdrop),
                },
                gpu::BindGroupEntry {
                    binding: 3,
                    resource: gpu::BindingResource::TextureView(soft),
                },
            ],
        })
    };
    let mut pass = |label,
                    view: &gpu::TextureView,
                    pipeline: &gpu::RenderPipeline,
                    bind: &gpu::BindGroup,
                    (w, h): (u32, u32)| {
        let mut pass = encoder.begin_render_pass(&gpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(gpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                depth_slice: None,
                ops: gpu::Operations {
                    load: gpu::LoadOp::Clear(gpu::Color::TRANSPARENT),
                    store: gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, w, h);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
    };
    let known = pane
        .reads
        .take()
        .filter(|r| r.soft_number == engine.soft_number && r.backdrop == *backdrop);
    let reads = known.unwrap_or_else(|| Reads {
        soft_number: engine.soft_number,
        backdrop: backdrop.clone(),
        from: [bind(&engine.soft[0]), bind(&engine.soft[1])],
    });
    let from = &reads.from;
    if frosted {
        let cells = (g.columns, g.rows);
        pass(
            "glass shrink",
            &engine.soft[0],
            &engine.shrink,
            &from[1],
            cells,
        );
        pass(
            "glass across",
            &engine.soft[1],
            &engine.across,
            &from[0],
            cells,
        );
        pass("glass down", &engine.soft[0], &engine.down, &from[1], cells);
    }
    let c = covered(s, size);
    pass(
        "glass lens",
        &pane.view,
        &engine.lens,
        &from[0],
        ((c[2] - c[0]).max(1.0) as u32, (c[3] - c[1]).max(1.0) as u32),
    );
    pane.reads = Some(reads);
    pane.key = Some(s.key);
    pane.fixed = s.fixed;
    WORK.set({
        let w = WORK.get();
        Work {
            panes: w.panes + 1,
            passes: w.passes + if frosted { 4 } else { 1 },
            ..w
        }
    });
}

/// Copies a pane into the open pass. A pane that could not be drawn is a plain panel.
#[allow(clippy::too_many_arguments)]
fn put(
    pass: &mut gpu::RenderPass<'_>,
    pipeline: &gpu::RenderPipeline,
    queue: &gpu::Queue,
    pane: &mut Pane,
    s: &Slot,
    size: (u32, u32),
    site: &EffectSite<'_>,
) {
    let i = site.instance;
    let c = covered(s, size);
    let plain = if pane.key == Some(s.key) {
        [0.0; 4]
    } else {
        let (level, dark) = super::unpack(s.data[0]);
        let shade = Optics::of(level, dark).tone[0];
        [shade, shade, shade, s.opacity]
    };
    let place: [u8; PLACE_BYTES] = bytes(&[
        c,
        [
            site.origin[0],
            site.origin[1],
            site.size[0] as f32,
            site.size[1] as f32,
        ],
        i.clip,
        // Whole numbers, bit for bit.
        i.fade.map(f32::from_bits),
        [c[0], c[1], site.fade_stops[0], site.fade_stops[1]],
        plain,
        s.rect,
        s.radii,
    ]);
    if pane.placed != place {
        queue.write_buffer(&pane.place, 0, &place);
        pane.placed = place;
    }
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &pane.bind, &[]);
    pass.draw(0..4, 0..1);
}

impl EffectCompositor for Glass {
    fn render(&mut self, f: &mut PaintFrame<'_>) {
        self.nodes.clear();
        self.nodes
            .extend(f.core.spatial_nodes().iter().map(|n| Node {
                offset: n.offset,
                clip: n.clip,
                hash: n.fade.iter().fold(
                    behind::floats(
                        behind::floats(3, &n.offset),
                        &[n.clip[0], n.clip[1], n.clip[2], n.clip[3], n.opacity],
                    ),
                    |h, v| behind::mix(h, u64::from(*v)),
                ),
            }));
        let clear = f.clear_color();
        let still = f.core.reduced_motion;
        let base = behind::floats(
            u64::from(still) ^ (u64::from(f.size.0) << 32 | u64::from(f.size.1)),
            &clear,
        );
        behind::find(
            f.core.instances(),
            &self.nodes,
            f.size,
            base,
            &mut self.slots,
        );
        if self.slots.is_empty() {
            self.panes.clear();
            self.late = false;
            return f.draw_ui();
        }
        if self.engine.as_ref().is_none_or(|e| e.key != f.device_key()) {
            self.panes.clear();
            self.engine = Some(Engine::new(
                f.device,
                f.device_key(),
                f.pipeline_cache().as_ref(),
            ));
            f.note_pipeline_compiled();
        }
        let offsets = self
            .nodes
            .iter()
            .fold(1, |h, n| behind::floats(h, &n.offset));
        let scrolls = std::mem::replace(&mut self.offsets, offsets) != offsets;
        let fresh = self.drawn_at.is_some_and(|at| at.elapsed() < self.hold);
        self.assign(f.device, f.size, scrolls && fresh);
        // Bindings must not keep a blurred copy that nothing draws into.
        let number = self.engine.as_ref().map(|e| e.soft_number);
        for pane in &mut self.panes {
            pane.reads.take_if(|r| Some(r.soft_number) != number);
        }
        WORK.set({
            let w = WORK.get();
            Work {
                frames: w.frames + 1,
                ..w
            }
        });

        // Only a pane that must be drawn asks Rune for a copy of what is behind it.
        let mut changed = false;
        for (at, s) in self.slots.iter().enumerate() {
            let stale = self.panes[self.pane_of[at]].key.is_none();
            f.core.instances[s.index].params[0] = if stale { 1.0 } else { 0.0 };
            changed |= stale;
        }
        f.prepare_ui();
        if changed && !self.late {
            self.drawn_at = Some(Instant::now());
        }
        if !changed {
            f.effects_unchanged();
        }
        let whole = self.whole;
        let Glass {
            engine: Some(engine),
            panes,
            slots,
            pane_of,
            ..
        } = self
        else {
            return;
        };
        let (device, queue, size, cache) = (f.device, f.queue, f.size, f.pipeline_cache());
        f.ui.draw_with_backdrop(f.encoder, f.target, clear, &mut |phase, site| {
            let Some(at) = slots.iter().position(|s| s.index == site.index as usize) else {
                return;
            };
            let (s, pane) = (&slots[at], &mut panes[pane_of[at]]);
            match phase {
                EffectPhase::Backdrop(encoder) => {
                    if pane.key.is_none()
                        && site.srgb_blend
                        && let Some(backdrop) = site.backdrop
                    {
                        draw_pane(
                            device, queue, encoder, engine, pane, s, still, whole, size, backdrop,
                        );
                    }
                }
                EffectPhase::Draw(pass) => put(
                    pass,
                    engine.place_for(device, site.format, cache.as_ref()),
                    queue,
                    pane,
                    s,
                    size,
                    site,
                ),
            }
        });
    }

    // Without a GPU the slots show their plain panel.
    fn supports_cpu(&self) -> bool {
        true
    }

    fn release_gpu(&mut self) {
        self.engine = None;
        self.panes.clear();
    }

    fn trim_caches(&mut self, trim: CacheTrim) -> bool {
        if !matches!(
            trim,
            CacheTrim::Rest { all: true } | CacheTrim::MemoryWarning { .. }
        ) {
            return false;
        }
        self.panes.clear();
        self.engine.take().is_some()
    }

    fn animating(&self) -> bool {
        self.late
    }
    fn draws_own(&self) -> bool {
        false
    }
    fn partial_frames(&self) -> bool {
        true
    }
}
