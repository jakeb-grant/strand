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

/// `files`, the first saved with `note` in it.
fn compile(files: &[(String, String)], prev: Option<&Build>, note: usize) -> Build {
    let mut map = SourceMap::new();
    for (i, (name, text)) in files.iter().enumerate() {
        let note = if i == 0 {
            format!("\n// {note}\n")
        } else {
            String::new()
        };
        map.add(name.clone(), format!("{text}{note}"));
    }
    Build::compile_with(prev, map, &strand_dev::server::schema())
        .unwrap_or_else(|d| panic!("{d:#?}"))
}

/// The bytes each save of `files` leaves behind.
fn left_by_a_save(files: &[(String, String)], storage: Storage) -> isize {
    let mut build = compile(files, None, 0);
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
    let mut inst = Instance::from_build(&rt, &build, host.clone(), storage);
    let mut scene = SceneMirror::new();
    scene.apply(&inst.flush().diff).unwrap();
    let mut save = |times: usize| {
        for i in 0..times {
            let next = compile(files, Some(&build), i % 2 + 1);
            inst.reload(&next);
            build = next;
            scene.apply(&inst.flush().diff).unwrap();
        }
        LIVE.load(Ordering::Relaxed)
    };
    // The first ones fill what later ones use again.
    let before = save(20);
    (save(40) - before) / 40
}

/// Every state kept over a reload had one more cleanup from it, and each of
/// those the whole instance before: 6 kB a save of the Desktop example. So
/// had every saved one (`persist`), 3.8 kB a save for these 20. One test, as the
/// allocator counts for the whole process.
#[test]
fn a_shell_saved_all_day_does_not_grow() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/desktop");
    let desktop: Vec<(String, String)> = (find_files(&dir).unwrap().files.iter())
        .map(|p| {
            let name = p.strip_prefix(&dir).unwrap().display().to_string();
            (name, std::fs::read_to_string(p).unwrap())
        })
        .collect();
    let each = left_by_a_save(&desktop, Storage::none());
    println!("desktop: {each} bytes a save");
    assert!(each < 4_000, "{each} bytes held for each save");

    let states: String = (0..20)
        .map(|i| format!("state s{i}: int = {i} persist\n"))
        .collect();
    let saved = [(
        "bar.strand".to_string(),
        format!("{states}bar Top {{ text num(s0) }}\n"),
    )];
    let dir = std::env::temp_dir().join(format!("strand-reload-memory-{}", std::process::id()));
    let storage = Storage::in_dirs(dir.join("state"), dir.join("config"));
    let each = left_by_a_save(&saved, storage);
    println!("saved states: {each} bytes a save");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(each < 1_000, "{each} bytes held for each save");
}
