//! (shader-children) A `shader` that holds something, through the whole
//! loop: what its passes change is damaged, its surface is promoted and
//! demoted, and it comes to rest.
#![cfg(feature = "gpu")]

mod common;
mod gpu_host;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use gpu_host::device;
use strand_gpu::{Gpu, GpuOptions, GpuReply, GpuRequest};
use strand_render::Renderer;
use strand_scene::shader::{ShaderCode, UniformType};
use strand_scene::*;

const S: SurfaceId = SurfaceId(1);
type Fx = Vec<(Prop, PropValue)>;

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
fn with(mut a: Fx, b: Fx) -> Fx {
    a.extend(b);
    a
}

/// Swaps red and blue, times `u_dim`.
fn swap_code() -> Arc<ShaderCode> {
    file(
        "swap.wgsl",
        "@group(1) @binding(0) var<uniform> u_dim: f32;\n\
         @fragment\n\
         fn main(v: StrandVertex) -> @location(0) vec4<f32> {\n\
             let c = textureSampleLevel(strand_input, strand_sampler, v.uv, 0.0);\n\
             return vec4<f32>(c.b * u_dim, c.g * u_dim, c.r * u_dim, c.a);\n\
         }\n",
    )
}
/// As it is.
fn same_code() -> Arc<ShaderCode> {
    file(
        "same.wgsl",
        "@group(1) @binding(0) var<uniform> u_dim: f32;\n\
         @fragment\n\
         fn main(v: StrandVertex) -> @location(0) vec4<f32> {\n\
             return textureSampleLevel(strand_input, strand_sampler, v.uv, 0.0) * u_dim;\n\
         }\n",
    )
}
fn file(path: &str, wgsl: &str) -> Arc<ShaderCode> {
    Arc::new(ShaderCode {
        path: path.into(),
        wgsl: wgsl.into(),
        uniforms: ShaderCode::packed(vec![("u_dim".into(), UniformType::F32, 0)]),
    })
}
fn dim(v: f32) -> PropValue {
    PropValue::Uniforms(vec![("u_dim".into(), num(v))])
}
fn sh(code: Arc<ShaderCode>) -> Fx {
    vec![
        (Prop::Shader, PropValue::Shader(code)),
        (Prop::Uniforms, dim(1.0)),
    ]
}

struct Rig {
    r: Renderer,
    buf: Buffer,
    gpu: Option<Gpu>,
    opts: GpuOptions,
    ids: Vec<NodeId>,
    t: u64,
    promotes: usize,
    demotes: usize,
    frames: usize,
    passes: usize,
    failed: usize,
    painted: usize,
}

impl Rig {
    fn new(
        opts: GpuOptions,
        (w, h): (u32, u32),
        scale: Scale,
        build: impl FnOnce(&mut Builder, NodeId) -> Vec<NodeId>,
    ) -> Rig {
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
        let mut r = renderer();
        r.set_promotion(false);
        assert!(r.apply(b.diff).is_empty());
        r.attach_surface(S, r.tree().roots()[0]);
        Rig {
            r,
            buf: Buffer::new(w, h, scale),
            gpu: None,
            opts,
            ids,
            t: 1000,
            promotes: 0,
            demotes: 0,
            frames: 0,
            passes: 0,
            failed: 0,
            painted: 0,
        }
    }
    fn start(&mut self) {
        if self.gpu.is_none() {
            self.gpu = Some(Gpu::spawn(Box::new(|| {}), self.opts));
        }
    }
    fn until(&mut self, want: impl Fn(&GpuReply) -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            while let Some(m) = self.gpu.as_mut().and_then(Gpu::try_recv) {
                let hit = want(&m);
                if matches!(m, GpuReply::Failed { .. }) {
                    self.failed += 1;
                }
                self.r.deliver_gpu(m);
                if hit {
                    return;
                }
            }
            assert!(std::time::Instant::now() < end, "no reply");
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    fn flush(&mut self) {
        for _ in 0..4 {
            let reqs = self.r.take_gpu_requests();
            let changes = self.r.take_backend_changes();
            if reqs.is_empty() && changes.is_empty() {
                return;
            }
            self.start();
            let mut n = 0;
            for q in reqs {
                match &q {
                    GpuRequest::Frame(_) => {
                        self.frames += 1;
                        n += 1
                    }
                    GpuRequest::Pass(_) => {
                        self.passes += 1;
                        n += 1
                    }
                    _ => {}
                }
                self.gpu.as_ref().unwrap().send(q);
            }
            for _ in 0..n {
                self.until(|m| {
                    matches!(
                        m,
                        GpuReply::Pixels { .. }
                            | GpuReply::PassPixels { .. }
                            | GpuReply::Failed { .. }
                            | GpuReply::Presented { .. }
                    )
                });
            }
            for c in changes {
                match c {
                    BackendChange::Promote(s) => {
                        self.promotes += 1;
                        self.gpu.as_ref().unwrap().send(GpuRequest::Attach {
                            surface: s,
                            handles: None,
                            size: self.buf.size,
                            scale: self.buf.scale,
                            opaque: false,
                        });
                        self.until(|m| matches!(m, GpuReply::Attached { .. }));
                    }
                    BackendChange::Demote(s) => {
                        self.demotes += 1;
                        self.gpu.as_ref().unwrap().send(GpuRequest::Release(s));
                        self.until(|m| matches!(m, GpuReply::Released(_)));
                    }
                    BackendChange::Start => {}
                }
            }
        }
    }
    /// One turn of the loop: true if it painted.
    fn turn(&mut self, age: u8) -> bool {
        self.r.update();
        self.flush();
        self.r.update();
        let wanted = self.r.wants_frame(S);
        self.t += 16;
        if wanted {
            self.painted += 1;
            self.buf
                .paint_at(&mut self.r, S, age, Duration::from_millis(self.t));
        }
        self.flush();
        wanted
    }
    /// Turns until nothing is wanted; false if it never rests.
    fn rest(&mut self, age: u8) -> bool {
        let mut quiet = 0;
        for _ in 0..400 {
            if self.turn(age) {
                quiet = 0;
            } else {
                quiet += 1;
                if quiet == 3 {
                    return true;
                }
            }
        }
        false
    }
    fn promote(&mut self) {
        self.r.promote_now(S);
        self.flush();
    }
    fn set(&mut self, id: NodeId, p: Prop, v: PropValue) {
        let mut d = SceneDiff::new();
        d.set(id, p, v);
        assert!(self.r.apply(d).is_empty());
    }
    fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let [b, g, r, _] = self.buf.px(x, y);
        [r, g, b]
    }
}

/// On a promoted surface, a shader a CPU-drawn group holds (`mask:`, a
/// CPU `filter:`) is read back: its pixels are drawn when they come.
#[test]
fn a_shader_in_a_cpu_group_of_a_promoted_surface_is_drawn() {
    let Some(opts) = device() else { return };
    let mut bad = Vec::new();
    for (name, fx) in [
        (
            "mask",
            (Prop::Mask, call("fade", vec![kw("bottom"), num(4.0)])),
        ),
        ("blur", (Prop::Filter, call("blur", vec![num(1.0)]))),
        (
            "brightness",
            (Prop::Filter, call("brightness", vec![num(0.9)])),
        ),
    ] {
        let mut rig = Rig::new(opts, (240, 60), Scale::ONE, |b, root| {
            let mut p = at_xy(10.0, 5.0, 80.0, 50.0);
            p.push(fx);
            let w = b.node(NodeKind::Box, Some(root), p);
            let s = b.node(
                NodeKind::Shader,
                Some(w),
                with(at_xy(0.0, 0.0, 80.0, 50.0), sh(swap_code())),
            );
            b.node(
                NodeKind::Box,
                Some(s),
                with(
                    at_xy(0.0, 0.0, 80.0, 50.0),
                    vec![(Prop::Bg, color("#ff0000"))],
                ),
            );
            vec![s]
        });
        rig.promote();
        assert!(rig.rest(1), "{name} rests");
        let got = rig.rgb(50, 30);
        if got[2] < 180 || got[0] > 90 {
            bad.push((name, got));
        }
    }
    assert!(bad.is_empty(), "red is drawn blue, at rest: {bad:?}");
}

/// On a CPU surface, what sticks out of the shader's box was drawn
/// before the pass's pixels came: it goes with them.
#[test]
fn what_sticks_out_of_a_shader_goes_with_its_pixels() {
    let Some(opts) = device() else { return };
    let mut rig = Rig::new(opts, (240, 60), Scale::ONE, |b, root| {
        let s = b.node(
            NodeKind::Shader,
            Some(root),
            with(at_xy(60.0, 10.0, 80.0, 40.0), sh(same_code())),
        );
        b.node(
            NodeKind::Box,
            Some(s),
            with(
                at_xy(-10.0, 0.0, 100.0, 40.0),
                vec![(Prop::Bg, color("#cdd6f4"))],
            ),
        );
        vec![s]
    });
    // The first frame, before the pass's pixels (past its 8 ms hold).
    rig.buf
        .paint_at(&mut rig.r, S, 0, Duration::from_millis(1000));
    rig.flush();
    assert!(rig.rest(1));
    let by_damage = rig.rgb(55, 30);
    rig.buf.pixels.fill(0);
    rig.buf
        .paint_at(&mut rig.r, S, 0, Duration::from_millis(rig.t + 16));
    assert_eq!(
        by_damage,
        rig.rgb(55, 30),
        "painted by its damage, and whole"
    );
}

/// A file the GPU refuses (12 uniforms), or any GPU frame that fails:
/// the surface goes back to the CPU and rests there.
#[test]
fn a_shader_the_gpu_refuses_rests() {
    let Some(opts) = device() else { return };
    let (mut src, mut sum, mut slots) = (String::new(), String::from("0.0"), Vec::new());
    for i in 0..12 {
        src.push_str(&format!(
            "@group(1) @binding({i}) var<uniform> u_{i}: f32;\n"
        ));
        sum.push_str(&format!(" + u_{i}"));
        slots.push((format!("u_{i}"), UniformType::F32, i));
    }
    src.push_str(&format!(
        "@fragment\nfn main(v: StrandVertex) -> @location(0) vec4<f32> {{\n\
         return textureSampleLevel(strand_input, strand_sampler, v.uv, 0.0) * ({sum});\n}}\n"
    ));
    let code = Arc::new(ShaderCode {
        path: "twelve.wgsl".into(),
        wgsl: src,
        uniforms: ShaderCode::packed(slots),
    });
    let mut rig = Rig::new(opts, (800, 400), Scale::ONE, |b, root| {
        let all = at_xy(0.0, 0.0, 800.0, 400.0);
        let s = b.node(
            NodeKind::Shader,
            Some(root),
            with(all.clone(), vec![(Prop::Shader, PropValue::Shader(code))]),
        );
        b.node(
            NodeKind::Box,
            Some(s),
            with(all, vec![(Prop::Bg, color("#ff0000"))]),
        );
        vec![s]
    });
    rig.r.set_promotion(true);
    let mut quiet = 0;
    for _ in 0..60 {
        quiet = if rig.turn(1) { 0 } else { quiet + 1 };
    }
    assert!(
        quiet > 3,
        "nothing moves, yet in 60 turns: {} frames, {} promotions, {} demotions",
        rig.painted,
        rig.promotes,
        rig.demotes
    );
}

/// A surface under 0.2 Mpx (a toast, an OSD): while the shader's size
/// or scale moves, its frames go on being the file's. (One frame is let
/// pass: the hand-off to a readback surface, which no presented one has.)
#[test]
fn a_small_surface_shows_the_file_while_its_shader_scales() {
    let Some(opts) = device() else { return };
    let mut bad = Vec::new();
    for (what, prop, to) in [("scale", Prop::Scale, 0.6), ("height", Prop::Height, 20.0)] {
        let mut rig = Rig::new(opts, (240, 60), Scale::ONE, |b, root| {
            let s = b.node(
                NodeKind::Shader,
                Some(root),
                with(at_xy(10.0, 5.0, 100.0, 50.0), sh(swap_code())),
            );
            b.node(
                NodeKind::Box,
                Some(s),
                with(
                    at_xy(0.0, 0.0, 100.0, 50.0),
                    vec![(Prop::Bg, color("#ff0000"))],
                ),
            );
            vec![s]
        });
        rig.r.set_promotion(true);
        rig.rest(1);
        let id = rig.ids[0];
        rig.set(id, prop, num(to));
        let (mut frames, mut raw) = (0, 0);
        for _ in 0..40 {
            if rig.turn(1) {
                frames += 1;
                let c = rig.rgb(60, 20);
                raw += usize::from(c[0] > 150 && c[2] < 100);
            }
        }
        if raw > 1 {
            bad.push(format!(
                "{what}: {raw} of {frames} frames show the red child as it is"
            ));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
