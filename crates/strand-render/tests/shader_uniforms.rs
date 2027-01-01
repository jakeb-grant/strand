//! (uniform-moves) A `shader`'s `u_…` props from the config to the pass:
//! each holds and moves as any prop does. The GPU is played by the test.
#![cfg(feature = "gpu")]

mod common;

use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use common::*;
use strand_compiler::instantiate::{Instance, Storage};
use strand_compiler::reconcile::loader::Loader;
use strand_compiler::schema::Schema;
use strand_compiler::vm::Value;
use strand_compiler::vm::schema_host::SchemaHost;
use strand_core::Runtime;
use strand_gpu::{GpuReply, GpuRequest, Readback};
use strand_render::Renderer;
use strand_scene::*;

const S: SurfaceId = SurfaceId(1);

/// A panel holding a `shader` whose file reads `u_a`, `u_b` and `u_c`.
struct Shell {
    inst: Instance,
    r: Renderer,
    buf: Buffer,
    ms: u64,
    /// What the last pass was given for each.
    last: [f32; 3],
}

impl Shell {
    fn new(state: &str, body: &str) -> Shell {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("strand-uniforms-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let shell = format!("{state}\npanel P {{ width: 200; height: 60; open: true\n{body}\n}}\n");
        std::fs::write(d.join("shell.strand"), shell).unwrap();
        let wgsl = "@group(1) @binding(0) var<uniform> u_a: f32;\n\
                    @group(1) @binding(1) var<uniform> u_b: f32;\n\
                    @group(1) @binding(2) var<uniform> u_c: f32;\n\
                    @fragment\n\
                    fn main(v: StrandVertex) -> @location(0) vec4<f32> {\n\
                        return vec4<f32>(u_a + u_b + u_c);\n\
                    }\n";
        std::fs::write(d.join("x.wgsl"), wgsl).unwrap();
        let out = Loader::new(&d, Schema::builtin().clone(), None).boot();
        let build = out.build.unwrap_or_else(|| panic!("{:?}", out.diagnostics));
        let _ = std::fs::remove_dir_all(&d);
        let rt = Runtime::new();
        let host = Rc::new(SchemaHost::mock(&rt, &build.program.types));
        let inst = Instance::from_build(&rt, &build, host, Storage::none());
        let mut r = renderer();
        r.set_promotion(false);
        let u = inst.flush();
        assert!(u.errors.is_empty(), "{:?}", u.errors);
        assert!(r.apply(u.diff).is_empty());
        let root = r.tree().surface_nodes().next().unwrap();
        r.attach_surface(S, root);
        let buf = Buffer::new(200, 60, Scale::ONE);
        let mut s = Shell {
            inst,
            r,
            buf,
            ms: 1000,
            last: [0.0; 3],
        };
        s.frames(1);
        s
    }

    fn flush(&mut self) {
        let u = self.inst.flush();
        assert!(u.errors.is_empty(), "{:?}", u.errors);
        assert!(self.r.apply(u.diff).is_empty());
    }

    fn set(&mut self, name: &str, v: bool) {
        self.inst.set(name, Value::Bool(v)).unwrap();
        self.flush();
    }

    /// `n` frames, 20 ms apart, each pass answered.
    fn frames(&mut self, n: u64) {
        for _ in 0..n {
            self.ms += 20;
            let at = Duration::from_millis(self.ms);
            self.buf.paint_at(&mut self.r, S, 0, at);
            for q in self.r.take_gpu_requests() {
                let GpuRequest::Pass(p) = q else { continue };
                self.last = p.pass.uniforms[..3].try_into().unwrap();
                let (w, h) = (p.size.w, p.size.h);
                let bytes = vec![99; (w * h * 4) as usize];
                self.r.deliver_gpu(GpuReply::PassPixels {
                    key: p.key,
                    frame: p.id,
                    pixels: Readback {
                        width: w,
                        height: h,
                        stride: w * 4,
                        bytes,
                    },
                });
            }
            let _ = self.r.take_backend_changes();
        }
    }

    /// Whether its `shader` is still in the scene.
    fn there(&self) -> bool {
        let t = self.r.tree();
        let root = t.surface_nodes().next().unwrap();
        !t.get(root).unwrap().children.is_empty()
    }
}

fn near(got: [f32; 3], want: [f32; 3]) -> bool {
    got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.03)
}

/// Two `when` blocks that hold both count, each uniform moves along its
/// own `~`, and neither moves one that reads the clock.
#[test]
fn each_uniform_holds_and_moves_by_itself() {
    let mut s = Shell::new(
        "export state a = false\nexport state b = false",
        "shader \"x.wgsl\" { width: 100; height: 40
           u_a: 0 ~ ease(linear, 200ms); u_b: 0 ~ ease(linear, 1s); u_c: t
           when a { u_a: 1 ~ ease(linear, 200ms) }
           when b { u_b: 1 ~ ease(linear, 1s) } }",
    );
    s.frames(50);
    assert!(near(s.last, [0.0, 0.0, 1.0]), "{:?}", s.last);
    s.set("shell.a", true);
    s.set("shell.b", true);
    s.frames(5);
    assert!(near(s.last, [0.5, 0.1, 1.1]), "{:?}", s.last);
    // One changed again leaves the other on its way.
    s.set("shell.a", false);
    s.frames(20);
    assert!(near(s.last, [0.0, 0.5, 1.5]), "{:?}", s.last);
}

/// An exit's uniforms move over the node's own, and it ends with them: not
/// with one that reads the clock, nor one on a longer way. One only the
/// pose sets comes from the zero the file read.
#[test]
fn an_exit_ends_with_the_uniforms_it_sets() {
    for own in [
        "u_b: 0.5; u_c: t; u_a: 0 ~ ease(linear, 200ms)",
        "u_b: 0.5; u_c: (slow ? 1 : 0) ~ 2s; u_a: 0 ~ ease(linear, 200ms)",
        "u_b: 0.5",
        "",
    ] {
        let mut s = Shell::new(
            "export state on = true\nexport state slow = false",
            &format!(
                "if on {{ shader \"x.wgsl\" {{ width: 100; height: 40; {own}; exit {{ u_a: 1 }} }} }}"
            ),
        );
        s.set("shell.slow", true);
        s.frames(3);
        s.set("shell.on", false);
        s.frames(4);
        let [a, b, _] = s.last;
        assert!(s.there() && a > 0.1 && a < 0.99, "{own}: {a} on its way");
        assert_eq!(b, if own.is_empty() { 0.0 } else { 0.5 }, "{own}");
        s.frames(16);
        assert!(!s.there(), "{own}: it ended");
    }
}

/// One that reads another element's box, or its own size, is there as the
/// panel shows, not on its way from the zero it read before the layout.
/// The one beside it keeps its `~`.
#[test]
fn a_uniform_of_a_box_shows_at_its_place() {
    let mut s = Shell::new(
        "export state on = true",
        "row { box { width: 60; height: 10 } box { id: hot; width: 30; height: 10 }
           shader \"x.wgsl\" { width: 50; height: 40; u_a: hot.box.x; u_b: self.width
             u_c: (on ? 0 : 1) ~ ease(linear, 200ms) } }",
    );
    for (n, b) in s.r.take_layout_facts() {
        s.inst.set_box(n, b);
    }
    s.set("shell.on", false);
    s.frames(5);
    assert!(near(s.last, [60.0, 50.0, 0.5]), "{:?}", s.last);
}
