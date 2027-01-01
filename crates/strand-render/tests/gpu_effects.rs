//! (M4) design.md's bundled GPU effects driven through the renderer on
//! the environment's Vulkan device (lavapipe in CI; skipped without one
//! unless `STRAND_REQUIRE_GPU=1`): each drawn by the GPU once its pixels
//! are back (against a reference rendered on lavapipe, tolerance 2 per
//! channel), each starting the device only while it is visible (when
//! the warm start has not) and keeping it after, the CPU's fallback
//! until its pixels come; and a
//! `shader` node's `strand.pointer` following the pointer.
//!
//! The CPU fallbacks themselves are `tests/effects.rs`'s.

#![cfg(feature = "gpu")]

mod common;
mod gpu_host;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use gpu_host::*;
use strand_gpu::{AdapterInfo, GpuError, GpuErrorKind, GpuOptions, GpuReply, GpuRequest, Readback};
use strand_render::Renderer;
use strand_scene::shader::{ShaderCode, UniformType};
use strand_scene::*;

const S: SurfaceId = SurfaceId(1);

/// Per-channel difference allowed against a lavapipe reference.
const REF_TOLERANCE: u8 = 2;

type Fx = Vec<(Prop, PropValue)>;
/// Nodes as `run` takes them: a kind, its props, its children's props.
type Nodes = Vec<(NodeKind, Fx, Vec<Fx>)>;

fn call(name: &str, args: Vec<PropValue>) -> PropValue {
    PropValue::Call {
        name: name.into(),
        args,
    }
}

fn kw(k: &str) -> PropValue {
    PropValue::Keyword(k.into())
}

fn at_xy(x: f32, y: f32, w: f32, h: f32) -> Fx {
    vec![
        (Prop::X, num(x)),
        (Prop::Y, num(y)),
        (Prop::Width, num(w)),
        (Prop::Height, num(h)),
        (Prop::Place, kw("absolute")),
    ]
}

/// A renderer, a buffer and a host for a `w × h` bar (clipped) holding
/// `nodes` (each a kind, its props and its children's props).
struct Run {
    r: Renderer,
    buf: Buffer,
    host: Host,
    ids: Vec<NodeId>,
    /// Passes asked for whose pixels are not back yet.
    inflight: usize,
    /// Requests go to the host's GPU (false: the test answers them).
    live: bool,
}

fn run(nodes: Vec<(NodeKind, Fx, Vec<Fx>)>, size: (u32, u32)) -> Option<Run> {
    let opts = device()?;
    Some(run_tree(opts, size, |b, root| add(b, root, nodes)))
}

/// `nodes` added under `parent`; their ids.
fn add(b: &mut Builder, parent: NodeId, nodes: Vec<(NodeKind, Fx, Vec<Fx>)>) -> Vec<NodeId> {
    let mut ids = Vec::new();
    for (kind, props, children) in nodes {
        let id = b.node(kind, Some(parent), props);
        for c in children {
            b.node(NodeKind::Box, Some(id), c);
        }
        ids.push(id);
    }
    ids
}

/// A run whose bar's subtree `build` adds (returning the ids to keep).
fn run_tree(
    opts: GpuOptions,
    (w, h): (u32, u32),
    build: impl FnOnce(&mut Builder, NodeId) -> Vec<NodeId>,
) -> Run {
    let mut b = Builder::default();
    let root = b.node(
        NodeKind::Bar,
        None,
        vec![
            (Prop::Bg, color("#1e1e2e")),
            (Prop::Clip, PropValue::Bool(true)),
        ],
    );
    let ids = build(&mut b, root);
    let mut tokens = TokenTable::default();
    tokens.insert("accent", PropValue::Color(hex("#89b4fa")));
    b.diff.set_tokens(tokens, Transition::Instant);
    let mut r = renderer();
    // These surfaces stay on the CPU (passes read back), however long
    // their frames take on the wall clock.
    r.set_promotion(false);
    assert!(r.apply(b.diff).is_empty());
    r.attach_surface(S, r.tree().roots()[0]);
    Run {
        r,
        buf: Buffer::new(w, h, Scale::ONE),
        host: Host::new(opts),
        ids,
        inflight: 0,
        live: true,
    }
}

/// A run with no GPU behind it: its passes are asked for, and the test
/// answers them.
fn offline(nodes: Vec<(NodeKind, Fx, Vec<Fx>)>, size: (u32, u32)) -> Run {
    let mut run = run_tree(GpuOptions::default(), size, |b, root| add(b, root, nodes));
    run.live = false;
    run
}

impl Run {
    /// Paints the frame at `ms`; returns the passes it asked for (sent).
    fn frame(&mut self, ms: u64) -> Vec<strand_gpu::PassFrame> {
        self.buf
            .paint_at(&mut self.r, S, 0, Duration::from_millis(ms));
        let reqs = self.r.take_gpu_requests();
        let passes: Vec<_> = reqs
            .iter()
            .filter_map(|q| match q {
                GpuRequest::Pass(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        if !self.live {
            return passes;
        }
        if !reqs.is_empty() {
            self.host.start();
        }
        self.inflight += passes.len();
        for q in reqs {
            self.host.request(q);
        }
        let changes = self.r.take_backend_changes();
        assert!(changes.is_empty(), "nothing is promoted here: {changes:?}");
        passes
    }

    /// Waits for the pixels of every pass asked for so far.
    fn wait(&mut self) {
        while self.inflight > 0 {
            let reply = self.host.until(&mut self.r, |m| {
                matches!(
                    m,
                    GpuReply::PassPixels { .. }
                        | GpuReply::Failed { .. }
                        | GpuReply::Unavailable(_)
                )
            });
            assert!(
                matches!(reply, GpuReply::PassPixels { .. }),
                "the pass drew: {reply:?}"
            );
            self.inflight -= 1;
        }
    }

    /// Paints at `ms` until a frame asks for no pass, delivering each
    /// pass's pixels before the next frame: the frame the GPU's pixels
    /// are all in.
    fn settle(&mut self, ms: u64) {
        for _ in 0..8 {
            self.wait();
            if self.frame(ms).is_empty() {
                return;
            }
        }
        panic!("passes kept being asked for at {ms} ms");
    }

    /// Straight RGB of pixel `(x, y)`.
    fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let [b, g, r, _] = self.buf.px(x, y);
        [r, g, b]
    }
}

/// A 40 px light group with a dark square in it, carrying `fx`.
fn tile(x: f32, fx: Fx) -> (NodeKind, Fx, Vec<Fx>) {
    let mut p = at_xy(x, 10.0, 40.0, 40.0);
    p.push((Prop::Bg, color("#f5e0dc")));
    p.extend(fx);
    let mut inner = at_xy(10.0, 10.0, 20.0, 20.0);
    inner.push((Prop::Bg, color("#1e66f5")));
    (NodeKind::Box, p, vec![inner])
}

/// design.md "Bundled GPU effects": `bloom(r)`, `crt()`, `chromatic(px)`
/// and `wobble(amp)` drawn by the GPU over each node's subtree, in place
/// of the CPU's fallback (a glow, the subtree unfiltered) once their
/// pixels are back (ref `gpu_filters.png`).
#[test]
fn bundled_filters_are_drawn_by_the_gpu() {
    let f = |name: &str, args| vec![(Prop::Filter, call(name, args))];
    let Some(mut run) = run(
        vec![
            tile(10.0, f("bloom", vec![num(6.0)])),
            tile(70.0, f("crt", vec![])),
            tile(130.0, f("chromatic", vec![num(3.0)])),
            tile(190.0, f("wobble", vec![num(4.0)])),
        ],
        (240, 60),
    ) else {
        return;
    };
    // The first frame is the CPU's, and asks for the four passes.
    assert_eq!(run.frame(1000).len(), 4);
    let cpu = run.buf.pixels.clone();
    run.settle(1000);
    assert_ne!(run.buf.pixels, cpu, "the GPU's frame");
    let bar = [0x1e, 0x1e, 0x2e];
    // Bloom: the light group bleeds past its box, the dark square stays.
    assert!(run.rgb(7, 30)[0] > bar[0] + 15, "{:?}", run.rgb(7, 30));
    // CRT: the screen's corners are cut round, scanlines down its middle.
    assert_eq!(run.rgb(70, 10), bar, "a cut corner");
    let col: Vec<u8> = (14..20).map(|y| run.rgb(80, y)[1]).collect();
    assert!(col.iter().max() > col.iter().min(), "scanlines: {col:?}");
    // Chromatic: blue moved left of the box (red stays inside).
    let left = run.rgb(128, 30);
    assert!(left[2] > bar[2] + 60 && left[0] < bar[0] + 30, "{left:?}");
    // Wobble: the dark square's edge is moved on some row.
    let unmoved = (12..48).all(|y| {
        let i = ((y * 240 + 200) * 4) as usize;
        run.buf.pixels[i..i + 4] == cpu[i..i + 4]
    });
    assert!(!unmoved, "wobble moves rows");
    assert_matches_ref("gpu_filters", &run.buf, REF_TOLERANCE);
}

/// The GPU's 3-D `tilt:` (design.md "true 3D perspective tilt"): a first
/// turn is the CPU's 2-D one while the device comes up; then the node
/// turns about its vertical axis, the side the pointer is on pressed
/// away (shorter), and fits its box (ref `gpu_tilt.png`).
#[test]
fn tilt_turns_in_3d_on_the_gpu() {
    let mut p = at_xy(90.0, 10.0, 60.0, 40.0);
    p.extend([
        (Prop::Bg, color("#89b4fa")),
        (Prop::Tilt, PropValue::Angle(20.0)),
    ]);
    let Some(mut run) = run(vec![(NodeKind::Box, p, vec![])], (240, 60)) else {
        return;
    };
    run.frame(1000);
    // The pointer at the box's right edge, half way down.
    run.r
        .set_pointer(S, Some(LogicalPoint { x: 150.0, y: 30.0 }));
    let mut t = 1000;
    while run.r.wants_frame(S) {
        t += 16;
        run.settle(t);
        assert!(t < 5000, "settles");
    }
    // Covered rows in a column near each side.
    let tall = |x: u32| (0..60).filter(|&y| run.rgb(x, y)[2] > 0xc0).count();
    let (near, far) = (tall(93), tall(146));
    assert!(near >= 36, "the near side spans the box: {near}");
    assert!(far + 4 <= near, "the far side is shorter: {near} {far}");
    assert_eq!(run.rgb(89, 30), [0x1e, 0x1e, 0x2e], "inside its box");
    assert_matches_ref("gpu_tilt", &run.buf, REF_TOLERANCE);
}

/// Stripes behind, 10 px each, across a `w`-wide bar.
fn stripes(w: u32, h: f32) -> Vec<(NodeKind, Fx, Vec<Fx>)> {
    let colors = ["#f38ba8", "#a6e3a1", "#89b4fa", "#f9e2af"];
    (0..w / 10)
        .map(|i| {
            let mut p = at_xy(i as f32 * 10.0, 0.0, 10.0, h);
            p.push((Prop::Bg, color(colors[i as usize % 4])));
            (NodeKind::Box, p, vec![])
        })
        .collect()
}

/// `backdrop: glass()` (design.md: liquid glass with refraction,
/// dispersion, a fresnel rim and a pointer highlight) drawn by the GPU
/// at full resolution in place of the CPU's blur and tint: the stripes
/// behind stay sharp enough to see, its rim is lit, and the pointer over
/// it repaints it with a highlight (ref `gpu_glass.png`).
#[test]
fn glass_is_drawn_by_the_gpu_and_follows_the_pointer() {
    let mut nodes = stripes(240, 60.0);
    let mut p = at_xy(40.0, 10.0, 120.0, 40.0);
    p.extend([
        (Prop::Radius, num(12.0)),
        (Prop::Backdrop, call("glass", vec![])),
    ]);
    nodes.push((NodeKind::Box, p, vec![]));
    let Some(mut run) = run(nodes, (240, 60)) else {
        return;
    };
    assert_eq!(run.frame(1000).len(), 1, "one backdrop pass");
    let spread = |run: &Run| {
        let row: Vec<u8> = (80..120).map(|x| run.rgb(x, 30)[1]).collect();
        row.iter().max().copied().unwrap_or(0) - row.iter().min().copied().unwrap_or(0)
    };
    let cpu = spread(&run);
    run.settle(1000);
    let gpu = spread(&run);
    assert!(
        gpu > cpu + 40,
        "lightly frosted, not blurred: {gpu} vs {cpu}"
    );
    assert_matches_ref("gpu_glass", &run.buf, REF_TOLERANCE);
    // The pointer over it: a new frame, and a highlight under it.
    let before = run.rgb(100, 30);
    run.r
        .set_pointer(S, Some(LogicalPoint { x: 100.0, y: 30.0 }));
    assert!(run.r.wants_frame(S), "the pointer repaints glass");
    run.settle(1100);
    let lit = run.rgb(100, 30);
    assert!(
        (0..3).all(|c| lit[c] >= before[c]) && lit != before,
        "{before:?} → {lit:?}"
    );
}

/// (lock-blur) A `backdrop: blur(r)` is the CPU's on a surface the CPU
/// draws, however large (it was the GPU's at full resolution over about
/// 0.2 Mpx, read back, which did not match the CPU's): it asks for no
/// pass, starts nothing, and is smooth across the stripes.
#[test]
fn a_large_backdrop_blur_is_the_cpus_on_a_cpu_surface() {
    let mut nodes = stripes(640, 400.0);
    let mut p = at_xy(20.0, 20.0, 560.0, 360.0);
    p.push((Prop::Backdrop, call("blur", vec![num(8.0)])));
    nodes.push((NodeKind::Box, p, vec![]));
    let Some(mut run) = run(nodes, (640, 400)) else {
        return;
    };
    assert!(run.frame(1000).is_empty(), "no pass");
    assert_eq!(run.r.gpu_status(), GpuStatus::Unused);
    // Smooth across the stripes: neighbours differ little.
    let row: Vec<i32> = (100..200).map(|x| run.rgb(x, 200)[1] as i32).collect();
    let step = row.windows(2).map(|p| (p[1] - p[0]).abs()).max();
    assert!(step.unwrap_or(0) <= 6, "{row:?}");
}

/// `effect aurora` animated on the GPU (its CPU fallback is a still
/// frame with a notice): it runs a clock, moves, and says nothing
/// (ref `gpu_aurora.png` at 1 s).
#[test]
fn aurora_is_animated_by_the_gpu() {
    let mut p = at_xy(0.0, 0.0, 240.0, 60.0);
    p.push((Prop::Style, kw("aurora")));
    let Some(mut run) = run(vec![(NodeKind::Effect, p, vec![])], (240, 60)) else {
        return;
    };
    run.settle(1000);
    assert!(run.r.wants_frame(S), "its clock runs");
    assert_matches_ref("gpu_aurora", &run.buf, REF_TOLERANCE);
    let first = run.buf.pixels.clone();
    run.settle(2000);
    assert_ne!(run.buf.pixels, first, "it moves");
    assert!(
        run.r.take_effect_notices().is_empty(),
        "no still-frame notice"
    );
}

/// `particles` above 1,000 alive (design.md: "above: GPU"): every one of
/// `rate × life` drawn, as sprites, with no capped notice (ref
/// `gpu_particles.png`).
#[test]
fn particles_above_a_thousand_are_drawn_by_the_gpu() {
    let mut p = at_xy(0.0, 0.0, 240.0, 60.0);
    p.extend([
        (Prop::Rate, num(4000.0)),
        (Prop::Life, PropValue::Duration(Duration::from_secs(1))),
        (Prop::Sprite, call("dot", vec![num(2.0)])),
        (Prop::Color, color("#f5c2e7")),
    ]);
    let Some(mut run) = run(vec![(NodeKind::Particles, p, vec![])], (240, 60)) else {
        return;
    };
    run.frame(2000);
    let lit = |px: &[u8]| px.chunks_exact(4).filter(|p| p[2] > 0x80).count();
    let cpu = lit(&run.buf.pixels);
    run.settle(2000);
    let gpu = lit(&run.buf.pixels);
    assert!(
        gpu > cpu * 3 / 2,
        "more alive than the CPU's 1,000: {gpu} vs {cpu}"
    );
    assert!(run.r.take_effect_notices().is_empty(), "no capped notice");
    assert_matches_ref("gpu_particles", &run.buf, REF_TOLERANCE);
}

/// A file that draws a noise field moving with time (design.md's
/// "aurora and noise fields": a noise field is a `.wgsl` shader on the
/// same path; decisions.md, m4-gpu-effects).
fn noise_code() -> Arc<ShaderCode> {
    Arc::new(ShaderCode {
        path: "noise.wgsl".into(),
        wgsl: "@group(1) @binding(0) var<uniform> u_cell: f32;\n\
               fn hash(p: vec2<f32>) -> f32 {\n\
                   return fract(sin(dot(p, vec2<f32>(12.9898, 78.233))) * 43758.5453);\n\
               }\n\
               @fragment\n\
               fn main(v: StrandVertex) -> @location(0) vec4<f32> {\n\
                   let n = hash(floor(v.pos.xy / max(u_cell, 1.0) + vec2<f32>(strand.time, 0.0)));\n\
                   return vec4<f32>(n, n, n, 1.0);\n\
               }\n"
        .into(),
        uniforms: ShaderCode::packed(vec![("u_cell".into(), UniformType::F32, 0)]),
    })
}

/// Each bundled effect, the 3-D tilt among them, and a `.wgsl` noise
/// field, starts the device only while it is
/// visible, and render holds its pixels only then. Hidden, either off
/// the bar or clipped out by an ancestor's `clip` while on the bar (the
/// pointer over the bar, so a tilt leans), it asks for nothing; in view
/// it asks, the device comes up and its pixels are held; hidden again
/// nothing wants the device and its pixels are freed, and the device is
/// kept for the next animation with no wake (gpu-first).
#[test]
fn bundled_effects_start_the_gpu_only_while_visible() {
    let Some(opts) = device() else {
        return;
    };
    let f = |name: &str, args| vec![(Prop::Filter, call(name, args))];
    let small = (240, 60, 40.0, 40.0);
    let kinds: Vec<(&str, NodeKind, Fx, Size4)> = vec![
        ("bloom", NodeKind::Box, f("bloom", vec![num(6.0)]), small),
        ("crt", NodeKind::Box, f("crt", vec![]), small),
        (
            "chromatic",
            NodeKind::Box,
            f("chromatic", vec![num(2.0)]),
            small,
        ),
        ("wobble", NodeKind::Box, f("wobble", vec![num(3.0)]), small),
        (
            "tilt",
            NodeKind::Box,
            vec![(Prop::Tilt, PropValue::Angle(20.0))],
            small,
        ),
        (
            "glass",
            NodeKind::Box,
            vec![(Prop::Backdrop, call("glass", vec![]))],
            small,
        ),
        (
            "aurora",
            NodeKind::Effect,
            vec![(Prop::Style, kw("aurora"))],
            small,
        ),
        (
            "particles",
            NodeKind::Particles,
            vec![
                (Prop::Rate, num(3000.0)),
                (Prop::Life, PropValue::Duration(Duration::from_secs(1))),
            ],
            small,
        ),
        (
            "noise field",
            NodeKind::Shader,
            vec![
                (Prop::Shader, PropValue::Shader(noise_code())),
                (
                    Prop::Uniforms,
                    PropValue::Uniforms(vec![("u_cell".into(), num(4.0))]),
                ),
            ],
            small,
        ),
    ];
    for (name, kind, fx, (w, h, bw, bh)) in kinds {
        for clipped in [false, true] {
            let name = format!(
                "{name} ({})",
                if clipped { "clipped" } else { "off the bar" }
            );
            // Its parent: the bar's left half clipping, or all of it not.
            let (pw, hidden) = if clipped {
                (w as f32 / 2.0, w as f32 / 2.0 + 10.0)
            } else {
                (w as f32, w as f32 + 500.0)
            };
            let fx = fx.clone();
            let mut run = run_tree(opts, (w, h), |b, root| {
                let mut holder = at_xy(0.0, 0.0, pw, h as f32);
                holder.push((Prop::Clip, PropValue::Bool(clipped)));
                let holder = b.node(NodeKind::Box, Some(root), holder);
                let mut p = at_xy(hidden, 10.0, bw, bh);
                p.push((Prop::Bg, color("#f5e0dc")));
                p.extend(fx);
                add(b, holder, vec![(kind, p, vec![])])
            });
            run.r.set_pointer(S, Some(LogicalPoint { x: 5.0, y: 30.0 }));
            let node = run.ids[0];
            assert!(run.frame(1000).is_empty(), "{name}: hidden, nothing asked");
            assert!(run.frame(1100).is_empty(), "{name}: hidden, nothing asked");
            assert!(!run.r.gpu_in_demand(), "{name}");
            assert_eq!(run.r.gpu_status(), GpuStatus::Unused, "{name}");
            assert!(run.r.apply(moved(node, 10.0)).is_empty());
            run.settle(1100);
            assert!(run.r.gpu_in_demand(), "{name}: visible, wanted");
            assert!(matches!(run.r.gpu_status(), GpuStatus::Up(_)), "{name}");
            assert!(run.r.gpu_pass_bytes() > 0, "{name}: its pixels held");
            assert!(run.r.apply(moved(node, hidden)).is_empty());
            assert!(run.frame(1200).is_empty(), "{name}");
            assert!(!run.r.gpu_in_demand(), "{name}: hidden again");
            assert_eq!(run.r.gpu_pass_bytes(), 0, "{name}: its pixels freed");
            // (gpu-first) The device is kept for the next animation: no
            // wake to drop it, nothing reported.
            assert_eq!(run.r.next_wake(), None, "{name}: no wake when idle");
            run.r.update();
            assert!(
                run.r.take_backend_changes().is_empty(),
                "{name}: the device is kept"
            );
            assert!(matches!(run.r.gpu_status(), GpuStatus::Up(_)), "{name}");
            drop(run.host.gpu.take());
        }
    }
}

/// A surface's width and height and a box's.
type Size4 = (u32, u32, f32, f32);

/// A pass failed on the device.
fn failed(key: u64) -> GpuReply {
    GpuReply::Failed {
        surface: None,
        key: Some(key),
        error: GpuError {
            kind: GpuErrorKind::Render,
            message: "a test failure".into(),
        },
    }
}

/// A bundled pass that fails on a working device (over the device's
/// texture size, a driver's compile error, a readback error) leaves its
/// node to its CPU version, as design.md's fallbacks have it (bloom a
/// glow, glass blur and tint, the others unfiltered, aurora still,
/// particles capped), rather than to no pixels; and it is not asked
/// again while its inputs stay.
#[test]
fn a_failed_bundled_pass_draws_its_cpu_version() {
    let f = |name: &str, args| vec![(Prop::Filter, call(name, args))];
    let over_stripes = |w: u32, h: f32, fx: Fx, bw: f32, bh: f32| {
        let mut nodes = stripes(w, h);
        let mut p = at_xy(20.0, 10.0, bw, bh);
        p.extend(fx);
        nodes.push((NodeKind::Box, p, vec![]));
        nodes
    };
    let one = |kind, fx: Fx| {
        let mut p = at_xy(10.0, 10.0, 200.0, 40.0);
        p.extend(fx);
        vec![(kind, p, vec![])]
    };
    let cases: Vec<(&str, Nodes, (u32, u32))> = vec![
        (
            "bloom",
            vec![tile(10.0, f("bloom", vec![num(6.0)]))],
            (240, 60),
        ),
        ("crt", vec![tile(10.0, f("crt", vec![]))], (240, 60)),
        (
            "chromatic",
            vec![tile(10.0, f("chromatic", vec![num(3.0)]))],
            (240, 60),
        ),
        (
            "wobble",
            vec![tile(10.0, f("wobble", vec![num(4.0)]))],
            (240, 60),
        ),
        (
            "glass",
            over_stripes(
                240,
                60.0,
                vec![(Prop::Backdrop, call("glass", vec![]))],
                120.0,
                40.0,
            ),
            (240, 60),
        ),
        (
            "aurora",
            one(NodeKind::Effect, vec![(Prop::Style, kw("aurora"))]),
            (240, 60),
        ),
        (
            "particles",
            one(
                NodeKind::Particles,
                vec![
                    (Prop::Rate, num(3000.0)),
                    (Prop::Life, PropValue::Duration(Duration::from_secs(1))),
                    (Prop::Sprite, call("dot", vec![num(2.0)])),
                    (Prop::Color, color("#f5c2e7")),
                ],
            ),
            (240, 60),
        ),
    ];
    for (name, nodes, size) in cases {
        let mut run = offline(nodes.clone(), size);
        // The same nodes where no GPU can draw.
        let mut cpu = offline(nodes, size);
        cpu.r.deliver_gpu(GpuReply::Unavailable(GpuError {
            kind: GpuErrorKind::NoAdapter,
            message: "no device".into(),
        }));
        let passes = run.frame(1000);
        assert_eq!(passes.len(), 1, "{name}: asked for");
        assert!(cpu.frame(1000).is_empty(), "{name}");
        assert!(run.buf.pixels == cpu.buf.pixels, "{name}: the CPU's first");
        run.r.deliver_gpu(failed(passes[0].key));
        run.r.take_effect_notices();
        let says = cpu.r.take_effect_notices();
        // Time goes on: a clocked pass (wobble, aurora, particles) is not
        // asked again at each frame either, its node takes its CPU form
        // (aurora still, without a clock; particles capped, with their
        // notice), and the warning is not repeated.
        for t in [1000, 1016, 1032, 1500, 2000] {
            assert!(run.frame(t).is_empty(), "{name}: not asked again at {t}");
            cpu.frame(t);
            assert!(
                run.buf.pixels == cpu.buf.pixels,
                "{name}: drawn as the CPU draws it at {t}"
            );
            assert_eq!(
                run.r.wants_frame(S),
                cpu.r.wants_frame(S),
                "{name}: its clock is the CPU version's at {t}"
            );
        }
        assert_eq!(
            run.r.take_effect_notices(),
            says,
            "{name}: the CPU's notices"
        );
        assert_eq!(run.r.gpu_pass_bytes(), 0, "{name}");
    }
}

/// A tilt whose pass fails keeps turning in 2-D, as with no GPU, and
/// asks for nothing more.
#[test]
fn a_tilt_whose_pass_fails_stays_2d() {
    let card = || {
        let mut p = at_xy(90.0, 10.0, 60.0, 40.0);
        p.extend([
            (Prop::Bg, color("#89b4fa")),
            (Prop::Tilt, PropValue::Angle(20.0)),
        ]);
        vec![(NodeKind::Box, p, vec![])]
    };
    let mut run = offline(card(), (240, 60));
    // The same card where no GPU can draw.
    let mut cpu = offline(card(), (240, 60));
    cpu.r.deliver_gpu(GpuReply::Unavailable(GpuError {
        kind: GpuErrorKind::NoAdapter,
        message: "no device".into(),
    }));
    let pointer = Some(LogicalPoint { x: 150.0, y: 30.0 });
    run.r.set_pointer(S, pointer);
    cpu.r.set_pointer(S, pointer);
    let mut t = 1000;
    let mut asked = 0;
    while t == 1000 || run.r.wants_frame(S) || cpu.r.wants_frame(S) {
        for p in run.frame(t) {
            asked += 1;
            assert_eq!(p.size, Size::new(1, 1), "the warm-up pass, once");
            run.r.deliver_gpu(failed(p.key));
        }
        assert!(cpu.frame(t).is_empty());
        t += 16;
        assert!(t < 5000, "settles");
    }
    assert_eq!(asked, 1, "asked once");
    assert!(run.frame(t).is_empty());
    cpu.frame(t);
    assert!(
        run.buf.pixels == cpu.buf.pixels,
        "turned in 2-D as on the CPU"
    );
}

/// Transparent pixels answering pass `p`.
fn answer(p: &strand_gpu::PassFrame) -> GpuReply {
    let (w, h) = (p.size.w, p.size.h);
    GpuReply::PassPixels {
        key: p.key,
        frame: p.id,
        pixels: Readback {
            width: w,
            height: h,
            stride: w * 4,
            bytes: vec![0; (w * h * 4) as usize],
        },
    }
}

/// A tilt hovered again after the device went (its thread ended) warms up in
/// 2-D, as its first hover did, rather than drawing its card flat until
/// a new device has answered (design.md: tilt's fallback is the 2-D
/// tilt).
#[test]
fn a_tilt_after_the_device_dropped_warms_up_in_2d() {
    let card = || {
        let mut p = at_xy(90.0, 10.0, 60.0, 40.0);
        p.extend([
            (Prop::Bg, color("#89b4fa")),
            (Prop::Tilt, PropValue::Angle(20.0)),
        ]);
        vec![(NodeKind::Box, p, vec![])]
    };
    let mut run = offline(card(), (240, 60));
    let mut cpu = offline(card(), (240, 60));
    cpu.r.deliver_gpu(GpuReply::Unavailable(GpuError {
        kind: GpuErrorKind::NoAdapter,
        message: "no device".into(),
    }));
    let on = Some(LogicalPoint { x: 150.0, y: 30.0 });
    let mut t = 1000;
    // Hovered: warmed up, then turned in 3-D with the device's pixels.
    run.r.set_pointer(S, on);
    let mut started = false;
    let mut full = false;
    while t == 1000 || run.r.wants_frame(S) {
        for p in run.frame(t) {
            if !started {
                run.r.deliver_gpu(GpuReply::Ready(AdapterInfo::default()));
                started = true;
            }
            full |= p.size != Size::new(1, 1);
            run.r.deliver_gpu(answer(&p));
        }
        t += 16;
        assert!(t < 5000, "settles");
    }
    assert!(full, "it turned in 3-D");
    // The hover ends; the card comes to rest.
    run.r.set_pointer(S, None);
    let rest = t;
    while t == rest || run.r.wants_frame(S) {
        for p in run.frame(t) {
            run.r.deliver_gpu(answer(&p));
        }
        t += 16;
        assert!(t < 10000, "comes to rest");
    }
    // The device goes (its thread ended).
    run.host.end(&mut run.r);
    assert_eq!(run.r.gpu_status(), GpuStatus::Unused);
    // Hovered again while the device starts (no reply yet): it turns in
    // 2-D, frame for frame as where no GPU can draw.
    let again = t;
    cpu.frame(again - 16);
    run.r.set_pointer(S, on);
    cpu.r.set_pointer(S, on);
    let mut asked = Vec::new();
    for i in 0..12 {
        let at = again + i * 16;
        asked.extend(run.frame(at));
        cpu.frame(at);
        assert!(
            run.buf.pixels == cpu.buf.pixels,
            "turned in 2-D while the device starts, at {at}"
        );
    }
    assert!(
        !asked.is_empty() && asked.iter().all(|p| p.size == Size::new(1, 1)),
        "only the warm-up pass: {:?}",
        asked.iter().map(|p| p.size).collect::<Vec<_>>()
    );
}

/// `node` moved to `x` at once.
fn moved(node: NodeId, x: f32) -> SceneDiff {
    let mut d = SceneDiff::new();
    d.push(SceneOp::SetProp {
        id: node,
        prop: Prop::X,
        value: num(x),
        transition: Transition::Instant,
    });
    d
}

/// A file that paints red within 4 px of `strand.pointer`.
fn pointer_code() -> Arc<ShaderCode> {
    Arc::new(ShaderCode {
        path: "pointer.wgsl".into(),
        wgsl: "@group(1) @binding(0) var<uniform> u_unused: f32;\n\
               @fragment\n\
               fn main(v: StrandVertex) -> @location(0) vec4<f32> {\n\
                   if (distance(v.pos.xy, strand.pointer) < 4.0) {\n\
                       return vec4<f32>(1.0, 0.0, 0.0, 1.0);\n\
                   }\n\
                   return vec4<f32>(0.0);\n\
               }\n"
        .into(),
        uniforms: ShaderCode::packed(vec![("u_unused".into(), UniformType::F32, 0)]),
    })
}

/// A `shader` node's `strand.pointer` is the pointer over its box (in
/// its buffer pixels), and a pointer motion repaints it.
#[test]
fn a_shader_follows_the_pointer() {
    let mut p = at_xy(10.0, 10.0, 60.0, 30.0);
    p.push((Prop::Shader, PropValue::Shader(pointer_code())));
    let Some(mut run) = run(vec![(NodeKind::Shader, p, vec![])], (240, 60)) else {
        return;
    };
    run.r
        .set_pointer(S, Some(LogicalPoint { x: 20.0, y: 20.0 }));
    run.settle(1000);
    assert_eq!(run.rgb(20, 20), [255, 0, 0], "under the pointer");
    assert_ne!(run.rgb(50, 20), [255, 0, 0]);
    run.r
        .set_pointer(S, Some(LogicalPoint { x: 50.0, y: 20.0 }));
    assert!(run.r.wants_frame(S), "a pointer motion repaints it");
    run.settle(1100);
    assert_eq!(run.rgb(50, 20), [255, 0, 0], "it followed");
    assert_ne!(run.rgb(20, 20), [255, 0, 0]);
}

/// (shader-children) One that holds something reads it in the box its
/// texture is of, drawn at half its size here.
#[test]
fn a_scaled_shader_over_what_it_holds_follows_the_pointer() {
    let mut p = at_xy(10.0, 10.0, 60.0, 30.0);
    p.push((Prop::Shader, PropValue::Shader(pointer_code())));
    p.push((Prop::Scale, num(0.5)));
    let held = vec![at_xy(0.0, 0.0, 60.0, 30.0)];
    let Some(mut run) = run(vec![(NodeKind::Shader, p, held)], (240, 60)) else {
        return;
    };
    run.r
        .set_pointer(S, Some(LogicalPoint { x: 48.0, y: 28.0 }));
    run.settle(1000);
    assert_eq!(run.rgb(48, 28), [255, 0, 0], "under the pointer");
}

/// A file that paints `u_tint`.
fn tint_code() -> Arc<ShaderCode> {
    Arc::new(ShaderCode {
        path: "tint.wgsl".into(),
        wgsl: "@group(1) @binding(0) var<uniform> u_tint: vec4<f32>;\n\
               @fragment\n\
               fn main(v: StrandVertex) -> @location(0) vec4<f32> {\n\
                   return u_tint;\n\
               }\n"
        .into(),
        uniforms: ShaderCode::packed(vec![("u_tint".into(), UniformType::Vec4, 0)]),
    })
}

/// A shader's uniforms spring like any animated prop (design.md: "a
/// `u_*` uniform animates like any prop"): a new tint is reached through
/// frames whose passes draw the colours between, then the pass stops
/// being asked for. Removed, it leaves by the uniforms of its `exit`.
#[test]
fn shader_uniforms_spring() {
    let tint = |c: &str| PropValue::Uniforms(vec![("u_tint".into(), color(c))]);
    let mut p = at_xy(10.0, 10.0, 40.0, 20.0);
    p.extend([
        (Prop::Shader, PropValue::Shader(tint_code())),
        (Prop::Uniforms, tint("#ff0000")),
        (
            Prop::Exit,
            PropValue::Pose(vec![(Prop::Uniforms, tint("#00ff00"))]),
        ),
    ]);
    let Some(mut run) = run(vec![(NodeKind::Shader, p, vec![])], (240, 60)) else {
        return;
    };
    run.settle(1000);
    assert_eq!(run.rgb(20, 20), [255, 0, 0]);
    let mut d = SceneDiff::new();
    d.set(run.ids[0], Prop::Uniforms, tint("#0000ff"));
    assert!(run.r.apply(d).is_empty());
    let mut t = 1000;
    let mut between = 0;
    run.r.update();
    while t == 1000 || run.r.wants_frame(S) {
        t += 16;
        assert!(t < 5000, "settles");
        run.settle(t);
        let [r, _, b] = run.rgb(20, 20);
        if r > 10 && b > 10 {
            between += 1;
        }
    }
    assert!(between >= 3, "frames between red and blue: {between}");
    assert_eq!(run.rgb(20, 20), [0, 0, 255], "the new tint");
    assert!(run.frame(t + 16).is_empty(), "settled: no more passes");
    let mut d = SceneDiff::new();
    d.push(SceneOp::Remove {
        id: run.ids[0],
        window: false,
    });
    assert!(run.r.apply(d).is_empty());
    run.r.update();
    let (mut greenest, gone) = (0, t + 5000);
    while greenest == 0 || run.r.wants_frame(S) {
        t += 16;
        assert!(t < gone, "it goes");
        run.settle(t);
        greenest = greenest.max(run.rgb(20, 20)[1]);
    }
    assert!(greenest > 200, "it went green first: {greenest}");
    assert_eq!(run.rgb(20, 20)[1], run.rgb(200, 50)[1], "and is gone");
}

/// A file that draws what its node holds mirrored, and `u_tint` where
/// that is transparent.
fn mirror_code() -> Arc<ShaderCode> {
    Arc::new(ShaderCode {
        path: "mirror.wgsl".into(),
        wgsl: "@group(1) @binding(0) var<uniform> u_tint: vec4<f32>;\n\
               @fragment\n\
               fn main(v: StrandVertex) -> @location(0) vec4<f32> {\n\
                   let uv = vec2<f32>(1.0 - v.uv.x, v.uv.y);\n\
                   let c = textureSampleLevel(strand_input, strand_sampler, uv, 0.0);\n\
                   return c + u_tint * (1.0 - c.a);\n\
               }\n"
        .into(),
        uniforms: ShaderCode::packed(vec![("u_tint".into(), UniformType::Vec4, 0)]),
    })
}

/// A `shader` at (10, 10), 60 by 40, holding a red box at its left end and
/// a green one right of it, its tint blue.
fn mirror() -> Nodes {
    let mut p = at_xy(10.0, 10.0, 60.0, 40.0);
    p.extend([
        (Prop::Shader, PropValue::Shader(mirror_code())),
        (
            Prop::Uniforms,
            PropValue::Uniforms(vec![("u_tint".into(), color("#0000ff"))]),
        ),
    ]);
    let held = |x: f32, c: &str| {
        let mut b = at_xy(x, 0.0, 20.0, 40.0);
        b.push((Prop::Bg, color(c)));
        b
    };
    vec![(
        NodeKind::Shader,
        p,
        vec![held(0.0, "#ff0000"), held(20.0, "#00ff00")],
    )]
}

const MIRRORED: [(u32, [u8; 3]); 3] = [(20, [0, 0, 255]), (40, [0, 255, 0]), (60, [255, 0, 0])];

/// (shader-children) A `shader` draws what it holds through its file, as
/// `strand_input`: as it is until its pixels are back, then as the file
/// draws it, a child's change included.
#[test]
fn a_shader_draws_what_it_holds() {
    let Some(mut run) = run(mirror(), (240, 60)) else {
        return;
    };
    run.frame(1000);
    assert_eq!(run.rgb(20, 30), [255, 0, 0], "as it is meanwhile");
    run.settle(1000);
    assert_eq!(MIRRORED.map(|(x, _)| (x, run.rgb(x, 30))), MIRRORED);
    assert!(run.frame(1016).is_empty(), "at rest it asks for nothing");
    let red = run.r.tree().get(run.ids[0]).unwrap().children[0];
    let mut d = SceneDiff::new();
    d.set(red, Prop::Bg, color("#ffffff"));
    assert!(run.r.apply(d).is_empty());
    run.r.update();
    let mut t = 1016;
    while t == 1016 || run.r.wants_frame(S) {
        t += 16;
        assert!(t < 5000, "settles");
        run.settle(t);
    }
    assert_eq!(run.rgb(60, 30), [255; 3], "its child's new colour");
}

/// (shader-children) Where the pass fails, or no GPU answers, what it
/// holds is drawn as it is.
#[test]
fn a_shader_whose_pass_fails_draws_what_it_holds_as_it_is() {
    let mut run = offline(mirror(), (240, 60));
    let passes = run.frame(1000);
    assert_eq!(passes.len(), 1, "its pass is asked for once");
    let px = passes[0].input.as_ref().expect("with what it holds");
    assert_eq!((px.width(), px.height()), (60, 40));
    run.r.deliver_gpu(failed(passes[0].key));
    run.r.update();
    run.frame(1016);
    assert_eq!(run.rgb(20, 30), [255, 0, 0]);
    assert_eq!(run.rgb(40, 30), [0, 255, 0]);
}

/// (shader-children) On a surface the GPU draws, the pass runs in the
/// frame, its input drawn there: nothing is asked for beside the frame.
/// So is one inside another that changes, whose pixels had come back while
/// the CPU drew the surface.
#[test]
fn a_promoted_surface_draws_what_a_shader_holds_in_its_frame() {
    for nested in [false, true] {
        let Some(opts) = device() else { return };
        let mut run = run_tree(opts, (240, 60), |b, root| {
            if !nested {
                return add(b, root, mirror());
            }
            let mut outer = mirror();
            outer[0].2.clear();
            let ids = add(b, root, outer);
            let mut inner = mirror();
            inner[0]
                .1
                .splice(..2, at_xy(0.0, 0.0, 60.0, 40.0).into_iter().take(2));
            add(b, ids[0], inner)
        });
        // Mirrored twice, each is where it was laid out.
        let want = match nested {
            false => MIRRORED,
            true => [(20, [255, 0, 0]), (40, [0, 255, 0]), (60, [0, 0, 255])],
        };
        run.settle(1000);
        assert_eq!(want.map(|(x, _)| (x, run.rgb(x, 30))), want, "read back");
        run.r.promote_now(S);
        run.host.send(&mut run.r);
        run.host
            .until(&mut run.r, |m| matches!(m, GpuReply::Attached { .. }));
        // Its tint goes to cyan: in the first frame only green moves.
        let mut d = SceneDiff::new();
        let tint = vec![("u_tint".into(), color("#00ffff"))];
        d.set(run.ids[0], Prop::Uniforms, PropValue::Uniforms(tint));
        assert!(run.r.apply(d).is_empty());
        run.r.update();
        for (ms, there) in [(1100, false), (5000, true)] {
            // The second paint shows the pixels the first asked for.
            for _ in 0..2 {
                run.buf.pixels.fill(0);
                run.buf
                    .paint_at(&mut run.r, S, 0, Duration::from_millis(ms));
                for q in run.r.take_gpu_requests() {
                    assert!(!matches!(q, GpuRequest::Pass(_)), "nested {nested}: {q:?}");
                    let frame = matches!(q, GpuRequest::Frame(_));
                    run.host.request(q);
                    if frame {
                        run.host
                            .until(&mut run.r, |m| matches!(m, GpuReply::Pixels { .. }));
                    }
                }
            }
            let drawn = want.map(|(x, _)| match run.rgb(x, 30) {
                [r, g, 255] if (g == 255) == there => (x, [r, 0, 255]),
                rgb => (x, rgb),
            });
            assert_eq!(drawn, want, "in the frame at {ms} ms, nested {nested}");
        }
    }
}

/// (shader-children) A large surface with a `shader` that holds something
/// is promoted at its first frame, nothing moving yet; one whose `shader`
/// holds nothing, or only a popup, a surface of its own, is not.
#[test]
fn a_surface_whose_shader_holds_something_is_promoted_at_its_first_frame() {
    for (holds, popup) in [(false, false), (false, true), (true, false)] {
        let mut nodes = mirror();
        if !holds {
            nodes[0].2.clear();
        }
        let mut run = run_tree(GpuOptions::default(), (800, 400), |b, root| {
            let ids = add(b, root, nodes);
            if popup {
                b.node(NodeKind::Popup, Some(ids[0]), vec![]);
            }
            ids
        });
        run.live = false;
        run.r.set_promotion(true);
        run.frame(1000);
        let promoted = run.r.take_backend_changes();
        assert_eq!(!promoted.is_empty(), holds, "{promoted:?}");
    }
}
