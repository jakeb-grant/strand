//! (final-review) What a live reload leaves behind: a shell edited all day
//! holds what one just started does. Its own binary, whose allocator counts
//! the bytes in use.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};

use strand_compiler::SourceMap;
use strand_compiler::instantiate::{Instance, SceneMirror, Storage};
use strand_compiler::reconcile::Build;
use strand_compiler::source::find_files;
use strand_compiler::vm::Value;
use strand_compiler::vm::schema_host::SchemaHost;
use strand_core::Runtime;

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: every call goes to the system's allocator as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        // SAFETY: the caller's.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        // SAFETY: the caller's.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// The Desktop example, its first file saved with `note` in it.
fn compile(prev: Option<&Build>, note: usize) -> Build {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/desktop");
    let mut map = SourceMap::new();
    for (i, p) in find_files(&dir).unwrap().files.iter().enumerate() {
        let mut text = std::fs::read_to_string(p).unwrap();
        if i == 0 {
            text.push_str(&format!("\n// {note}\n"));
        }
        map.add(p.strip_prefix(&dir).unwrap().display().to_string(), text);
    }
    Build::compile_with(prev, map, &strand_dev::server::schema())
        .unwrap_or_else(|d| panic!("{d:#?}"))
}

/// Every state kept over a reload had one more cleanup from it, and each of
/// those the whole instance before: 6 kB a save here.
#[test]
fn a_shell_saved_all_day_does_not_grow() {
    let mut build = compile(None, 0);
    let rt = Runtime::new();
    let host = Rc::new(SchemaHost::mock(&rt, &build.program.types));
    let screen = host.record(
        "Screen",
        &[
            ("name", Value::text("DP-1")),
            ("width", Value::float(1920.0)),
            ("height", Value::float(1080.0)),
            ("scale", Value::float(1.0)),
        ],
    );
    host.set(&rt, "screens.all", Value::list(vec![screen]))
        .unwrap();
    let mut inst = Instance::from_build(&rt, &build, host.clone(), Storage::none());
    let mut scene = SceneMirror::new();
    scene.apply(&inst.flush().diff).unwrap();
    let mut save = |times: usize| {
        for i in 0..times {
            let next = compile(Some(&build), i % 2 + 1);
            inst.reload(&next);
            build = next;
            scene.apply(&inst.flush().diff).unwrap();
        }
        LIVE.load(Ordering::Relaxed)
    };
    // The first ones fill what later ones use again.
    let before = save(20);
    let each = (save(40) - before) / 40;
    println!("{each} bytes a save");
    assert!(each < 4_000, "{each} bytes held for each save");
}
