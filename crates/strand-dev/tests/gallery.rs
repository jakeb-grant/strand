//! The gallery's shells (`examples/`, decisions.md gallery) check: each
//! folder is one config a reader copies whole, so it has no error and no
//! warning, and every file in it is formatted.
//!
//! The checks are the language server's, offline, as the guide's are
//! (guide.rs says which two of `strand check`'s that leaves out).

use std::path::{Path, PathBuf};

use strand_compiler::diagnostic::{Style, render};
use strand_compiler::source::find_files;
use strand_dev::workspace::{Analysis, ConfigKey, Input};

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

/// What is wrong with the config in `dir`, a line or a rendered
/// diagnostic each; empty when nothing is.
fn faults(dir: &Path) -> Vec<String> {
    let found = find_files(dir).unwrap();
    let mut faults: Vec<String> = found
        .errors
        .iter()
        .map(|(p, e)| format!("{}: {e}", p.display()))
        .collect();
    if found.files.is_empty() {
        faults.push(format!("{} holds no .strand file", dir.display()));
    }
    let mut inputs = Vec::new();
    for p in &found.files {
        let text = std::fs::read_to_string(p).unwrap();
        match strand_compiler::fmt::format(&text) {
            Ok(formatted) if formatted == text => {}
            Ok(_) => faults.push(format!("`strand fmt` would change {}", p.display())),
            Err(e) => faults.push(format!("{} does not format: {e:?}", p.display())),
        }
        inputs.push(Input::new(
            format!("file://{}", p.display()),
            p.display().to_string(),
            text.into(),
        ));
    }
    let an = Analysis::offline(
        ConfigKey::Dir(dir.to_path_buf()),
        inputs,
        strand_dev::server::schema(),
    );
    if !an.compiled.diagnostics.is_empty() {
        faults.push(render(&an.compiled.diagnostics, &an.map, Style::Plain));
    }
    faults
}

#[test]
fn every_shell_of_the_gallery_checks() {
    let mut shells: Vec<PathBuf> = std::fs::read_dir(examples())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    shells.sort();
    assert!(!shells.is_empty(), "examples/ holds no shell");
    let faults: Vec<String> = shells.iter().flat_map(|d| faults(d)).collect();
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

#[test]
fn a_shell_with_a_fault_is_told() {
    let dir = std::env::temp_dir().join(format!("strand-gallery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("parts")).unwrap();
    std::fs::write(dir.join("shell.strand"), "bar Top { edge: top; Clock }\n").unwrap();
    // Only in a subfolder, so it is read too.
    std::fs::write(
        dir.join("parts/clock.strand"),
        "component Clock {\n  text clocc.time\n}\n",
    )
    .unwrap();
    let told = faults(&dir).join("\n");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(told.contains("clocc"), "{told}");
}
