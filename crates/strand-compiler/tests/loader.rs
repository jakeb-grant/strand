//! The loader: the largest consistent set, the last good tree and its
//! cache (`strand_compiler::reconcile::loader`).

use std::path::{Path, PathBuf};

use strand_compiler::reconcile::loader::Loader;
use strand_compiler::schema::Schema;

fn dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("strand-loader-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("conf")).unwrap();
    d
}

fn write(d: &Path, name: &str, text: &str) -> PathBuf {
    let p = d.join("conf").join(name);
    std::fs::write(&p, text).unwrap();
    p
}

fn loader(d: &Path) -> Loader {
    Loader::new(
        d.join("conf"),
        Schema::builtin().clone(),
        Some(d.join("cache")),
    )
}

const BAR: &str = "bar Top {\n  Clock { open: true }\n}\n";
const CLOCK: &str = "component Clock(open: bool = false) {\n  text open ? \"open\" : \"shut\"\n}\n";

#[test]
fn a_clean_config_commits_and_a_change_recommits() {
    let d = dir("clean");
    write(&d, "bar.strand", BAR);
    let clock = write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    let out = l.boot();
    assert!(out.build.is_some(), "{:?}", out.diagnostics);
    assert_eq!(out.committed.len(), 2);
    // Nothing changed: nothing to commit.
    assert!(l.changed([(clock.clone(), true)]).build.is_none());
    std::fs::write(&clock, CLOCK.replace("shut", "closed")).unwrap();
    let out = l.changed([(clock.clone(), true)]);
    assert_eq!(out.committed, [clock]);
    assert!(out.diagnostics.is_empty());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_broken_file_is_held_back_and_the_last_good_tree_stays() {
    let d = dir("broken");
    let bar = write(&d, "bar.strand", BAR);
    write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    let first = l.boot().build.unwrap();
    std::fs::write(&bar, "bar Top {\n  Clock { open: true }\n").unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.build.is_none());
    assert_eq!(out.held, std::slice::from_ref(&bar));
    assert!(out.errors() > 0);
    assert!(std::sync::Arc::ptr_eq(
        &l.last().unwrap().program,
        &first.program
    ));
    // The fix commits.
    std::fs::write(&bar, BAR.replace("true", "false")).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.build.is_some());
    assert!(out.held.is_empty());
    let _ = std::fs::remove_dir_all(d);
}

/// design.md, "What you see" 2: renaming a component's parameter in one
/// file breaks its caller in another. Saved alone, the rename is held
/// back with the caller's error; saved with the caller, both commit
/// together. A third file saved meanwhile commits on its own.
#[test]
fn the_largest_consistent_set_commits_and_the_rest_is_held() {
    let d = dir("set");
    let bar = write(&d, "bar.strand", BAR);
    let clock = write(&d, "clock.strand", CLOCK);
    let extra = write(&d, "extra.strand", "state n = 1\n");
    let mut l = loader(&d);
    assert!(l.boot().build.is_some());
    std::fs::write(&clock, CLOCK.replace("open", "expanded")).unwrap();
    std::fs::write(&extra, "state n = 2\n").unwrap();
    let out = l.changed([(clock.clone(), true), (extra.clone(), true)]);
    assert_eq!(out.committed, std::slice::from_ref(&extra));
    assert_eq!(out.held, std::slice::from_ref(&clock));
    let shown = strand_compiler::diagnostic::render_short(&out.diagnostics, &out.sources);
    assert!(shown.contains("bar.strand"), "{shown}");
    // The caller follows: both commit.
    std::fs::write(&bar, BAR.replace("open", "expanded")).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.build.is_some(), "{:?}", out.diagnostics);
    let mut both = out.committed.clone();
    both.sort();
    assert_eq!(both, [bar, clock]);
    let _ = std::fs::remove_dir_all(d);
}

/// A config broken at boot runs its last good version from the cache,
/// with the broken file held back on top of it; a file removed and
/// re-added follows.
#[test]
fn a_config_broken_at_boot_runs_its_last_good_version() {
    let d = dir("cache");
    let bar = write(&d, "bar.strand", BAR);
    let clock = write(&d, "clock.strand", CLOCK);
    {
        let mut l = loader(&d);
        assert!(l.boot().build.is_some());
        l.store_cache();
        assert!(l.cache_error().is_none(), "{:?}", l.cache_error());
    }
    std::fs::write(&bar, "bar Top {\n  Clock { open: tru }\n}\n").unwrap();
    let mut l = loader(&d);
    let out = l.boot();
    assert!(out.from_cache);
    let build = out.build.clone().expect("the cached build");
    assert!(build.program.files.iter().any(|f| f.module == "bar"));
    assert_eq!(out.held, std::slice::from_ref(&bar));
    assert!(out.errors() > 0);
    // Without a cache only what is consistent on its own runs: the
    // component file, not the broken bar.
    let mut bare = Loader::new(d.join("conf"), Schema::builtin().clone(), None);
    let out = bare.boot();
    assert!(!out.from_cache);
    let b = out.build.unwrap();
    assert!(!b.program.files.iter().any(|f| f.module == "bar"));
    // A removed file is a change too.
    std::fs::write(&bar, BAR.replace("true", "false")).unwrap();
    assert!(l.changed([(bar.clone(), true)]).build.is_some());
    std::fs::remove_file(&clock).unwrap();
    let out = l.changed([(clock.clone(), false)]);
    assert!(out.build.is_none(), "bar.strand needs Clock");
    assert_eq!(out.held, [clock]);
    let _ = std::fs::remove_dir_all(d);
}

/// The cache is keyed by the sources' hashes, the compiler version and
/// the schema hash: a schema with one more service extension does not
/// boot from what was cached against the builtin one.
#[test]
fn the_cache_follows_the_schema() {
    let d = dir("schema");
    write(&d, "bar.strand", BAR);
    write(&d, "clock.strand", CLOCK);
    let cache = d.join("cache");
    let root = d.join("conf");
    let c = strand_compiler::reconcile::loader::Cache::new(&cache, &root);
    {
        let mut l = Loader::new(&root, Schema::builtin().clone(), Some(cache.clone()));
        assert!(l.boot().build.is_some());
        l.store_cache();
    }
    assert!(c.load(Schema::builtin()).is_some());
    let mut other = Schema::builtin().clone();
    other
        .extend("service extra_test_service { level: float }")
        .unwrap();
    assert_ne!(other.fingerprint(), Schema::builtin().fingerprint());
    assert!(c.load(&other).is_none(), "cached against another schema");
    let _ = std::fs::remove_dir_all(d);
}

/// A commit leaves the cache to `store_cache`, which the compiler worker
/// calls once the build is sent on: the disk write is never on the path
/// from a save to its pixels (decisions.md, m5-open-reload). It writes
/// the last commit once, and nothing without one.
#[test]
fn the_cache_is_written_by_store_cache_after_the_commit() {
    let d = dir("deferred");
    write(&d, "bar.strand", BAR);
    let clock = write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    assert!(l.boot().build.is_some());
    assert!(
        !d.join("cache").exists(),
        "the boot's commit wrote the cache"
    );
    l.store_cache();
    assert!(l.cache_error().is_none(), "{:?}", l.cache_error());
    let first = cached_manifest(&d);
    std::fs::write(&clock, CLOCK.replace("shut", "closed")).unwrap();
    assert!(l.changed([(clock.clone(), true)]).build.is_some());
    assert_eq!(
        cached_manifest(&d),
        first,
        "the reload's commit wrote the cache"
    );
    l.store_cache();
    let second = cached_manifest(&d);
    assert_ne!(second, first, "the reload's sources are cached");
    // Nothing committed since: nothing written (a removed cache stays
    // removed until the next commit's store).
    let _ = std::fs::remove_dir_all(d.join("cache"));
    l.store_cache();
    assert!(!d.join("cache").exists(), "a second store wrote again");
    // The next commit is stored again.
    std::fs::write(&clock, CLOCK).unwrap();
    assert!(l.changed([(clock, true)]).build.is_some());
    l.store_cache();
    assert_eq!(cached_manifest(&d), first, "back to the first sources");
    let _ = std::fs::remove_dir_all(d);
}

/// The manifest of the one config cached under `d/cache`.
fn cached_manifest(d: &Path) -> String {
    let entry = std::fs::read_dir(d.join("cache"))
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .unwrap();
    std::fs::read_to_string(entry.path().join("manifest")).unwrap()
}

/// design.md, "The pipeline" 5: on error the live shell stays. A file
/// that cannot be read (here: not UTF-8, as a half-written save or a
/// stray binary would be) is held back at its last good text; it is
/// never committed as a deletion, and the last-good cache keeps it.
#[test]
fn an_unreadable_file_keeps_its_last_good_text() {
    let d = dir("unreadable");
    let bar = write(&d, "bar.strand", BAR);
    write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    let first = l.boot().build.unwrap();
    l.store_cache();
    let manifest = cached_manifest(&d);
    std::fs::write(&bar, [0xff, 0xfe, b'b', b'a', b'r']).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.build.is_none(), "committed {:?}", out.committed);
    assert_eq!(out.held, std::slice::from_ref(&bar));
    assert_eq!(out.unreadable.len(), 1);
    assert!(std::sync::Arc::ptr_eq(
        &l.last().unwrap().program,
        &first.program
    ));
    l.store_cache();
    assert_eq!(cached_manifest(&d), manifest);
    // Another file saved meanwhile commits with the bar still in it.
    let clock = d.join("conf").join("clock.strand");
    std::fs::write(&clock, CLOCK.replace("shut", "closed")).unwrap();
    let out = l.changed([(clock.clone(), true)]);
    let build = out.build.expect("the clock commits");
    assert_eq!(out.committed, [clock]);
    assert_eq!(out.held, std::slice::from_ref(&bar));
    assert!(
        build
            .sources
            .iter()
            .any(|(_, f)| f.name.ends_with("bar.strand")),
        "the bar is still in the build"
    );
    l.store_cache();
    assert!(cached_manifest(&d).contains("bar.strand"));
    // Readable again: it commits.
    std::fs::write(&bar, BAR.replace("true", "false")).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.build.is_some());
    assert!(out.held.is_empty() && out.unreadable.is_empty());
    let _ = std::fs::remove_dir_all(d);
}

/// A dangling `*.strand` link (a restow in progress) is reported by the
/// listing as unreadable: `strand reload` keeps the file it pointed at
/// running instead of dropping it.
#[test]
fn a_rescan_keeps_files_the_listing_cannot_read() {
    let d = dir("dangling");
    std::fs::create_dir_all(d.join("stow")).unwrap();
    let target = d.join("stow").join("bar.strand");
    std::fs::write(&target, BAR).unwrap();
    let bar = d.join("conf").join("bar.strand");
    std::os::unix::fs::symlink(&target, &bar).unwrap();
    write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    let first = l.boot().build.unwrap();
    std::fs::remove_file(&target).unwrap();
    let out = l.rescan();
    assert!(out.build.is_none(), "committed {:?}", out.committed);
    assert_eq!(out.held, std::slice::from_ref(&bar));
    assert!(std::sync::Arc::ptr_eq(
        &l.last().unwrap().program,
        &first.program
    ));
    // Restowed: back, and nothing to commit (same text).
    std::fs::write(&target, BAR).unwrap();
    let out = l.rescan();
    assert!(out.held.is_empty() && out.unreadable.is_empty());
    let _ = std::fs::remove_dir_all(d);
}

/// A broken save reverted to the last good text commits nothing (nothing
/// changed) but says the problem is gone (`cleared`), as does a file
/// readable again with its old text; a clean attempt after a clean one
/// does not.
#[test]
fn a_revert_to_the_last_good_text_clears_the_problems() {
    let d = dir("revert");
    let bar = write(&d, "bar.strand", BAR);
    write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    let boot = l.boot();
    assert!(!boot.cleared);
    // Broken, then the old bytes saved again.
    std::fs::write(&bar, "bar Top {\n  Clokc { open: true }\n}\n").unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.errors() > 0 && !out.cleared);
    std::fs::write(&bar, BAR).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.build.is_none(), "nothing changed against the last good");
    assert!(out.held.is_empty() && out.diagnostics.is_empty());
    assert!(out.cleared, "the problem is gone");
    // Saved again: nothing to clear any more.
    let out = l.changed([(bar.clone(), true)]);
    assert!(!out.cleared);
    // Unreadable, then readable again with its old text.
    std::fs::write(&bar, [0xff, 0xfe]).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert_eq!(out.unreadable.len(), 1);
    assert!(!out.cleared);
    std::fs::write(&bar, BAR).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.build.is_none() && out.unreadable.is_empty() && out.held.is_empty());
    assert!(out.cleared);
    let _ = std::fs::remove_dir_all(d);
}

/// `strand reload` on a broken config and then the watcher's own
/// re-listing find the same files: the second attempt repeats the
/// first's problems without compiling (one compile, one report). Any
/// attempt in between (a revert) makes the next one compile again.
#[test]
fn the_same_broken_files_are_not_compiled_twice() {
    let d = dir("repeat");
    let bar = write(&d, "bar.strand", BAR);
    write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    l.boot();
    let broken = "bar Top {\n  Clokc { open: true }\n}\n";
    std::fs::write(&bar, broken).unwrap();
    let first = l.changed([(bar.clone(), true)]);
    assert!(first.errors() > 0 && !first.repeated);
    let again = l.rescan();
    assert!(again.repeated, "the same files");
    assert_eq!(again.compile_time, std::time::Duration::ZERO);
    assert_eq!(again.errors(), first.errors());
    assert_eq!(again.held, first.held);
    assert!(!again.cleared);
    // A revert, then the same break: reported again, compiled again.
    std::fs::write(&bar, BAR).unwrap();
    assert!(l.changed([(bar.clone(), true)]).cleared);
    std::fs::write(&bar, broken).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.errors() > 0 && !out.repeated);
    // Another break: compiled.
    std::fs::write(&bar, broken.replace("Clokc", "Clk")).unwrap();
    let out = l.changed([(bar.clone(), true)]);
    assert!(out.errors() > 0 && !out.repeated);
    let _ = std::fs::remove_dir_all(d);
}

/// A config that compiles at boot is compiled once: the boot's check of
/// every file is the build it commits, and a change after it compiles
/// again as before.
#[test]
fn a_clean_boot_compiles_its_config_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use strand_compiler::reconcile::loader::ExtraCheck;
    let d = dir("once");
    write(&d, "bar.strand", BAR);
    let clock = write(&d, "clock.strand", CLOCK);
    let compiles = Arc::new(AtomicUsize::new(0));
    let n = compiles.clone();
    let mut l = loader(&d).with_check(ExtraCheck(Box::new(move |_| {
        n.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    })));
    let out = l.boot();
    assert!(out.build.is_some(), "{:?}", out.diagnostics);
    assert_eq!(out.committed.len(), 2);
    assert!(out.compile_time > std::time::Duration::ZERO);
    assert_eq!(compiles.load(Ordering::SeqCst), 1, "one compile at boot");
    std::fs::write(&clock, CLOCK.replace("shut", "closed")).unwrap();
    let out = l.changed([(clock.clone(), true)]);
    assert_eq!(out.committed, [clock]);
    assert_eq!(compiles.load(Ordering::SeqCst), 2);
    let _ = std::fs::remove_dir_all(d);
}

/// (M6, spec.md 4.2) A saved file that declares a second `Row` makes a
/// third file's bare `Row` ambiguous: `check::ambiguous_name` at the
/// use, the new file held back and the last good tree kept. Naming the
/// file (`a.Row`) commits both.
#[test]
fn a_second_declaration_that_makes_a_use_ambiguous_is_held_back() {
    let d = dir("ambiguous");
    write(&d, "a.strand", "component Row { text \"a\" }\n");
    let c = write(&d, "c.strand", "bar C { Row }\n");
    let mut l = loader(&d);
    let first = l.boot().build.unwrap();
    let b = write(&d, "b.strand", "component Row { text \"b\" }\n");
    let out = l.changed([(b.clone(), true)]);
    assert!(out.build.is_none(), "{:?}", out.diagnostics);
    assert_eq!(out.held, std::slice::from_ref(&b));
    let amb = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::ambiguous_name")
        .unwrap_or_else(|| panic!("{:?}", out.diagnostics));
    assert_eq!(
        amb.message,
        "`Row` is declared in 2 files, `a.strand` and `b.strand`, and not in this one"
    );
    let shown = strand_compiler::diagnostic::render_short(&out.diagnostics, &out.sources);
    assert!(shown.contains("c.strand"), "{shown}");
    assert!(std::sync::Arc::ptr_eq(
        &l.last().unwrap().program,
        &first.program
    ));
    // The use names its file: both commit, and `c` calls `a`'s `Row`.
    std::fs::write(&c, "bar C { a.Row }\n").unwrap();
    let out = l.changed([(c.clone(), true)]);
    assert!(out.build.is_some(), "{:?}", out.diagnostics);
    let mut both = out.committed.clone();
    both.sort();
    assert_eq!(both, [b, c]);
    let _ = std::fs::remove_dir_all(d);
}

/// (review) A config folder emptied to be filled again leaves the last good
/// config in the cache, and the cache is closed to other users.
#[cfg(unix)]
#[test]
fn an_emptied_folder_does_not_replace_the_last_good_config() {
    use std::os::unix::fs::PermissionsExt as _;
    let d = dir("emptied");
    let bar = write(&d, "bar.strand", BAR);
    let clock = write(&d, "clock.strand", CLOCK);
    let mut l = loader(&d);
    assert!(l.boot().build.is_some());
    l.store_cache();
    let first = cached_manifest(&d);
    for e in std::fs::read_dir(d.join("cache")).unwrap() {
        let mode = e.unwrap().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    for p in [&bar, &clock] {
        std::fs::remove_file(p).unwrap();
    }
    l.changed([(bar, false), (clock, false)]);
    l.store_cache();
    assert!(l.cache_error().is_none(), "{:?}", l.cache_error());
    assert_eq!(cached_manifest(&d), first);
    let _ = std::fs::remove_dir_all(d);
}
