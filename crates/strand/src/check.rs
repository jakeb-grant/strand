//! `strand check [dir]`: parse, resolve and type-check every `.strand` file
//! in the config directory as one program, and report diagnostics (with
//! did-you-mean fixes) without running anything; (check-settings) the
//! settings files it reads are read as the running shell reads them.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use strand_compiler::SourceMap;
use strand_compiler::diagnostic::{Diagnostic, Style, render};
use strand_compiler::source::find_files;
use strand_compiler::syntax::Parse;
use strand_compiler::syntax::ast::ItemKind;

/// Finds the lock's PAM helper: [`strand_auth::default_helper`], the
/// lookup `strand run` uses; tests pass their own.
type HelperLookup = fn() -> Option<PathBuf>;

/// What a check found.
#[derive(Debug, Default)]
pub struct Report {
    pub files: usize,
    pub errors: usize,
    pub warnings: usize,
    /// (M6) Notes: not problems (a name declared in more than one file).
    pub notes: usize,
    /// Rendered diagnostics and the summary line.
    pub text: String,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.errors == 0
    }
}

/// `$XDG_CONFIG_HOME/strand`, else `$HOME/.config/strand`.
pub fn default_dir(xdg_config_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let xdg = xdg_config_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    xdg.or_else(|| {
        home.filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config"))
    })
    .map(|base| base.join("strand"))
}

/// Checks every `.strand` file under `dir` as one config and renders what
/// it found. Which files count is [`strand_compiler::source::find_files`],
/// the same rule the loader and watcher use. If `dir` is a file, see
/// [`check_file`] (with the default config directory from the
/// environment).
pub fn check_dir(dir: &Path, style: Style) -> Result<Report, String> {
    check_dir_with(dir, style, strand_auth::default_helper)
}

fn check_dir_with(dir: &Path, style: Style, helper: HelperLookup) -> Result<Report, String> {
    if dir.is_file() {
        let root = default_dir(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        );
        return check_file(dir, root.as_deref(), style, helper);
    }
    check_config(dir, None, style, helper)
}

/// Checks one file as part of its config, so its references to other
/// files resolve: the config is `default_root` if the file is inside it,
/// else the file's directory. Every file of that config is compiled, and
/// only the diagnostics that point into `file` are reported. A file the config's
/// module set does not include (hidden, or too deep) is checked alone.
fn check_file(
    file: &Path,
    default_root: Option<&Path>,
    style: Style,
    helper: HelperLookup,
) -> Result<Report, String> {
    let canonical = std::fs::canonicalize(file)
        .map_err(|e| format!("strand check: cannot read {}: {e}", file.display()))?;
    let inside_default = default_root
        .and_then(|r| std::fs::canonicalize(r).ok())
        .filter(|r| canonical.starts_with(r));
    let root = match inside_default {
        Some(r) => r,
        None => canonical
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
    };
    let in_set = find_files(&root).is_ok_and(|found| {
        found
            .files
            .iter()
            .any(|f| std::fs::canonicalize(f).is_ok_and(|f| f == canonical))
    });
    if in_set {
        check_config(&root, Some(&canonical), style, helper)
    } else {
        check_config(file, None, style, helper)
    }
}

/// Checks the config at `dir`; with `focus`, reports only the diagnostics
/// with a label (primary or secondary) in that file (a canonical path).
fn check_config(
    dir: &Path,
    focus: Option<&Path>,
    style: Style,
    helper: HelperLookup,
) -> Result<Report, String> {
    let found = find_files(dir).map_err(|e| {
        // A directory that is not there yet: the command that makes one.
        let why = (!dir.exists())
            .then(|| crate::run::not_a_config_dir(dir))
            .flatten()
            .unwrap_or_else(|| format!("cannot read {}: {e}", dir.display()));
        format!("strand check: {why}")
    })?;
    let mut report = Report {
        files: found.files.len(),
        ..Report::default()
    };
    // Problems elsewhere in the config are not this file's.
    let whole = focus.is_none();
    // Plugin schema files skipped or stale (decisions.md m5-plugins).
    for w in crate::services::served().warnings.iter().filter(|_| whole) {
        report.warnings += 1;
        let _ = writeln!(report.text, "warning: plugin schema: {w}\n");
    }
    for (path, e) in found.errors.iter().filter(|_| whole) {
        report.errors += 1;
        let _ = writeln!(report.text, "error: cannot read {}: {e}\n", path.display());
    }
    for path in found.too_deep.iter().filter(|_| whole) {
        report.warnings += 1;
        let _ = writeln!(
            report.text,
            "warning: {} holds .strand files but is more than {} directories deep, \
             so they are not loaded\n",
            path.display(),
            strand_compiler::source::MAX_DEPTH,
        );
    }
    if found.files.is_empty() && found.errors.is_empty() {
        return Err(format!(
            "strand check: no .strand files in {}",
            dir.display()
        ));
    }
    let mut map = SourceMap::new();
    let mut focus_id = None;
    for path in &found.files {
        let name = path.display().to_string();
        let src = match strand_compiler::source::read_file(path) {
            Ok(src) => src,
            Err(e) => {
                report.errors += 1;
                let _ = writeln!(report.text, "error: {name}: {e}\n");
                continue;
            }
        };
        let id = map.add(name, src);
        if focus.is_some_and(|f| std::fs::canonicalize(path).is_ok_and(|p| p == f)) {
            focus_id = Some(id);
        }
    }
    let mut compiled = strand_compiler::compile_with(&map, crate::services::schema());
    // `shader "x.wgsl"` files, checked with naga as the loader does.
    compiled.check_shaders(&|p: &str| {
        use strand_compiler::check::shaders;
        shaders::read_file(&shaders::resolve(p, dir))
    });
    let mut diags = compiled.diagnostics;
    // `from dbus` services against the bus's introspection (a warning
    // when the bus cannot be reached).
    diags.extend(strand_compiler::check::dbus::check(
        &compiled.program,
        &crate::services::custom::BusIntrospector::default(),
    ));
    // `from file`/`from poll` paths that name a program (read, not run).
    diags.extend(strand_compiler::check::paths::check(
        &compiled.program,
        Some(dir),
    ));
    // (M5) `file`s' literal `template:` paths against their files.
    diags.extend(strand_compiler::check::files::templates(
        &compiled.program,
        Some(dir),
    ));
    // An `image`'s, `svg`'s or `lottie`'s literal file that is not there.
    diags.extend(strand_compiler::check::assets::check(
        &compiled.program,
        Some(dir),
    ));
    // (check-settings) Each settings file the config reads, read as the
    // running shell reads it; the files read join the map, so a problem
    // shows its line.
    let config_dir = if dir.is_file() {
        dir.parent()
    } else {
        Some(dir)
    };
    diags.extend(strand_compiler::check::settings::check(
        &compiled.program,
        config_dir,
        &mut map,
    ));
    // (M6) A component, type, enum or `fn` declared in more than one
    // file: a note at each declaration (spec.md 4.2).
    diags.extend(strand_compiler::check::names::notes(&compiled.program));
    if focus.is_some() {
        // A diagnostic is the file's if any of its labels is there: the
        // first declaration of a name redeclared in another file, a call
        // site of a parameter whose callers disagree.
        // (M6) A same-name note, and an ambiguous use, are the file's only
        // where they point: each declaration has its own note, and the
        // use is fixed where it is written, not where its labels show the
        // declarations.
        diags.retain(|d| {
            if d.severity == strand_compiler::Severity::Note || d.code == "check::ambiguous_name" {
                d.primary().is_some_and(|l| Some(l.file) == focus_id)
            } else {
                d.labels.iter().any(|l| Some(l.file) == focus_id)
            }
        });
    }
    // The install's, not a file's: reported whichever file is checked.
    diags.extend(lock_helper(&compiled.parses, helper));
    for d in &diags {
        match d.severity {
            strand_compiler::Severity::Error => report.errors += 1,
            strand_compiler::Severity::Warning => report.warnings += 1,
            strand_compiler::Severity::Note => report.notes += 1,
        }
    }
    report.text.push_str(&render(&diags, &map, style));
    report
        .text
        .push_str(&actions(&compiled.program, &map, focus_id));
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let notes = if report.notes > 0 {
        format!(", {}", plural(report.notes, "note"))
    } else {
        String::new()
    };
    let _ = match focus {
        Some(f) => writeln!(
            report.text,
            "strand check: {} (checked with the {} in {}): {}, {}{}",
            f.display(),
            plural(report.files, "file"),
            dir.display(),
            plural(report.errors, "error"),
            plural(report.warnings, "warning"),
            notes,
        ),
        None => writeln!(
            report.text,
            "strand check: {} in {}: {}, {}{}",
            plural(report.files, "file"),
            dir.display(),
            plural(report.errors, "error"),
            plural(report.warnings, "warning"),
            notes,
        ),
    };
    Ok(report)
}

/// (M6) Every declared action's command (decisions.md m6-w2-language):
/// what the config's handlers can run, each on a line with its
/// parameters, a parameter shown as `{name}` where it is one argument,
/// and where it is declared. Only `focus`'s with a file. Empty when
/// there are none.
fn actions(
    program: &strand_compiler::hir::Program,
    map: &SourceMap,
    focus: Option<strand_compiler::source::FileId>,
) -> String {
    use strand_compiler::hir::Item;
    use strand_compiler::ty::Ty;
    let mut lines = Vec::new();
    for f in &program.files {
        for item in &f.items {
            let Item::Action(a) = item else {
                continue;
            };
            if a.argv.is_empty() || focus.is_some_and(|id| id != a.file) {
                continue;
            }
            let def = program.def(a.def);
            let params = match &def.ty {
                Ty::Fn(sig) => sig
                    .params
                    .iter()
                    .map(|p| format!("{}: {}", p.name, program.types.show(&p.ty)))
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => String::new(),
            };
            let at = map.get(a.file).map(|src| {
                let start = (a.span.start as usize).min(src.text.len());
                let line = src.text[..start].matches('\n').count() + 1;
                format!("{}:{line}", src.name)
            });
            lines.push(format!(
                "  {}({params}) runs: {}{}",
                def.name,
                a.shown(),
                at.map(|a| format!("  ({a})")).unwrap_or_default()
            ));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "actions (each parameter is one argument, never split, a list one per item):\n{}\n\n",
        lines.join("\n")
    )
}

/// `check::lock_no_helper`: the config has a `lock` and no `strand-auth`
/// helper is installed where strand looks for it. `strand run` warns at
/// start and still locks (failing closed), so the only way out would be
/// a TTY; check is where the user hears it before installing the config
/// (decisions.md, m4-close-helper). One error, on the first `lock`, and
/// config-wide: checking any one file of the config reports it too.
fn lock_helper(parses: &[Parse], helper: HelperLookup) -> Option<Diagnostic> {
    let (file, span) = parses.iter().find_map(|p| {
        p.file.items.iter().find_map(|item| match &item.kind {
            ItemKind::Surface(s) if s.kind.name == "lock" => Some((p.file_id, s.kind.span)),
            _ => None,
        })
    })?;
    if helper().is_some() {
        return None;
    }
    Some(
        Diagnostic::error(
            "check::lock_no_helper",
            "no `strand-auth` helper is installed: this `lock` would lock the session \
             with no way to unlock it but a TTY",
        )
        .with_label_in(
            file,
            span,
            "this `lock` needs the helper to check a password",
        )
        .with_help(format!(
            "install it: {} (strand looks beside its own executable, then in \
             /usr/libexec/strand, /usr/lib/strand and /usr/local/libexec/strand)",
            helper_install_hint(std::env::current_exe().ok().as_deref())
        )),
    )
}

/// How to put the `strand-auth` helper where `strand_auth::default_helper`
/// finds it first: beside the running strand (`exe`). It never looks in
/// `~/.cargo/bin` or on `PATH` for the program passwords are handed to
/// (whatever a `PATH` entry names would get them), so the hint names the
/// directory: `cargo install --root` the prefix whose `bin` holds
/// strand, else a copy of the built helper into strand's directory. An
/// installed release holds the helper already, so one without it is
/// told to install again.
pub(crate) fn helper_install_hint(exe: Option<&Path>) -> String {
    let Some(dir) = exe.and_then(Path::parent) else {
        return "build it (`cargo build --release -p strand-auth`) and put \
                target/release/strand-auth in the directory that holds strand"
            .into();
    };
    match dir.parent() {
        // The install script's `versions/<version>/`, which held it.
        Some(versions) if versions.file_name().is_some_and(|n| n == "versions") => format!(
            "run the install script again, which puts it back in {} \
             (https://strand.jacobgrant.dev/start/install.html)",
            dir.display()
        ),
        Some(prefix) if dir.file_name().is_some_and(|n| n == "bin") => format!(
            "from the strand checkout, `cargo install --locked --path crates/strand-auth \
             --root {}` puts it in {}, beside this strand",
            prefix.display(),
            dir.display()
        ),
        _ => format!(
            "from the strand checkout, `cargo build --release -p strand-auth`, then copy \
             target/release/strand-auth into {}, beside this strand",
            dir.display()
        ),
    }
}

pub(crate) const USAGE: &str = "usage: strand check [dir | file]\n\n\
    Parses and type-checks every .strand file under the directory (default \
    $XDG_CONFIG_HOME/strand) as one config and prints diagnostics, and reads \
    each settings file it declares as the running shell would; exits \
    non-zero on errors. Given a file, checks it with the rest of its config \
    (the default directory if the file is in it, else the file's directory) \
    and prints the diagnostics in that file, and a missing lock helper.\n";

/// Runs `strand check` with its arguments (after `check`). Returns the text
/// for stderr and whether the check passed.
pub fn run(args: &[String], style: Style) -> (String, bool) {
    let dir = match args {
        [] => match default_dir(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        ) {
            Some(d) => d,
            None => {
                return (
                    "strand check: set XDG_CONFIG_HOME or HOME, or pass a directory\n".into(),
                    false,
                );
            }
        },
        [flag] if flag == "-h" || flag == "--help" => return (USAGE.into(), true),
        [dir] if !dir.starts_with('-') => PathBuf::from(dir),
        _ => return (USAGE.into(), false),
    };
    match check_dir(&dir, style) {
        Ok(report) => {
            let ok = report.ok();
            (report.text, ok)
        }
        Err(e) => (format!("{e}\n"), false),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A fresh directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("strand-check-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, rel: &str, text: &str) {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// (M5) `strand check` checks a `file`'s literal template path: a
    /// missing template is an error naming it.
    #[test]
    fn a_files_template_is_checked() {
        let d = TempDir::new();
        d.write(
            "theme.strand",
            "file \"out/c.css\" { template: \"c.tmpl\" }\n",
        );
        let r = check_dir(&d.0, Style::Plain).unwrap();
        assert_eq!(r.errors, 1, "{}", r.text);
        assert!(
            r.text.contains("cannot read the template `c.tmpl`"),
            "{}",
            r.text
        );
        d.write("c.tmpl", "{{ $accent }}\n");
        let r = check_dir(&d.0, Style::Plain).unwrap();
        assert!(r.ok(), "{}", r.text);
    }

    /// (M6) `strand check` lists every declared action's command with its
    /// parameters, and an action whose program `permit exec` does not
    /// allow is an error naming it, and not listed.
    #[test]
    fn actions_are_listed_and_checked_against_permit_exec() {
        let d = TempDir::new();
        d.write(
            "bar.strand",
            "permit exec \"hyprctl\"\n\
             action dispatch(ws: int) [\"hyprctl\", \"dispatch\", \"workspace\", ws]\n\
             action say(msg: text) [\"notify-send\", \"Strand says\", msg]\n\
             bar B { on click { dispatch(3) } }\n",
        );
        let r = check_dir(&d.0, Style::Plain).unwrap();
        assert_eq!(r.errors, 1, "{}", r.text);
        assert!(
            r.text.contains("running `notify-send` needs `permit exec`"),
            "{}",
            r.text
        );
        // (M6, the review) A refused command never runs, so it is not
        // listed as one that does.
        assert!(
            r.text
                .contains("  dispatch(ws: int) runs: hyprctl dispatch workspace {ws}")
                && !r.text.contains("say(msg: text) runs:"),
            "{}",
            r.text
        );
        assert!(r.text.contains("bar.strand:2)"), "{}", r.text);
    }

    /// (M6, spec.md 4.2) A component declared in two files is a note at
    /// each declaration, counted apart from errors and warnings; a third
    /// file's bare use of it is the ambiguity error with its fix.
    #[test]
    fn a_name_in_two_files_is_a_note_and_its_bare_use_an_error() {
        let d = TempDir::new();
        d.write("a.strand", "component Row { text \"a\" }\nbar A { Row }\n");
        d.write("b.strand", "component Row { text \"b\" }\nbar B { Row }\n");
        let r = check_dir(&d.0, Style::Plain).unwrap();
        assert_eq!((r.errors, r.warnings, r.notes), (0, 0, 2), "{}", r.text);
        assert!(r.ok());
        assert!(
            r.text.contains("`Row` is also declared in `b.strand`")
                && r.text.contains("`Row` is also declared in `a.strand`")
                && r.text
                    .contains("not a problem: a file that declares `Row` uses its own"),
            "{}",
            r.text
        );
        assert!(
            r.text.contains("0 errors, 0 warnings, 2 notes"),
            "{}",
            r.text
        );
        d.write("c.strand", "bar C { Row }\n");
        let r = check_dir(&d.0, Style::Plain).unwrap();
        assert_eq!(r.errors, 1, "{}", r.text);
        assert!(
            r.text.contains(
                "`Row` is declared in 2 files, `a.strand` and `b.strand`, and not in this one"
            ) && r
                .text
                .contains("name the file it comes from: `a.Row` or `b.Row`"),
            "{}",
            r.text
        );
        // (Review minor 14) `strand check a.strand` counts `a`'s own note
        // only, not `b`'s, which names `a.strand` in a secondary label,
        // nor `c`'s ambiguous use, which shows `a`'s declaration.

        let r = check_file(
            &d.0.join("a.strand"),
            None,
            Style::Plain,
            strand_auth::default_helper,
        )
        .unwrap();
        assert_eq!((r.errors, r.warnings, r.notes), (0, 0, 1), "{}", r.text);
        assert!(
            r.text.contains("`Row` is also declared in `b.strand`")
                && !r.text.contains("`Row` is also declared in `a.strand`"),
            "{}",
            r.text
        );
    }

    #[test]
    fn default_dir_prefers_xdg() {
        assert_eq!(
            default_dir(Some("/x".into()), Some("/home/u".into())),
            Some(PathBuf::from("/x/strand"))
        );
        assert_eq!(
            default_dir(None, Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.config/strand"))
        );
        // The XDG spec ignores relative values.
        assert_eq!(
            default_dir(Some("rel".into()), Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.config/strand"))
        );
        assert_eq!(default_dir(None, None), None);
    }

    #[test]
    fn finds_strand_files_to_depth_three() {
        let t = TempDir::new();
        t.write("bar.strand", "");
        t.write("a/b/c/deep.strand", "");
        t.write("a/b/c/d/too_deep.strand", "");
        t.write(".git/hidden.strand", "");
        t.write(".hidden.strand", "");
        t.write("notes.txt", "");
        std::os::unix::fs::symlink(t.0.join("bar.strand"), t.0.join("z_alias.strand")).unwrap();
        let found = find_files(&t.0).unwrap();
        assert!(found.errors.is_empty());
        let names: Vec<_> = found
            .files
            .iter()
            .map(|p| p.strip_prefix(&t.0).unwrap().to_string_lossy().into_owned())
            .collect();
        // The link to bar.strand is the same file, so it loads once.
        assert_eq!(names, ["a/b/c/deep.strand", "bar.strand"]);
        // The directory skipped for depth is named, so a warning can say
        // why its file is not loaded; `.git` is hidden, not too deep.
        assert_eq!(found.too_deep, [t.0.join("a/b/c/d")]);
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert!(report.ok());
        assert_eq!(report.warnings, 1);
        assert!(
            report.text.contains("a/b/c/d holds .strand files"),
            "{}",
            report.text
        );
    }

    #[test]
    fn a_deeper_link_does_not_hide_the_real_directory() {
        // With a sorted depth-first walk, `a/b/link` reached `z` first at
        // depth 3, and `z/sub` (depth 4 through the link) was then never
        // scanned: stowing a link silently dropped a module.
        let t = TempDir::new();
        t.write("z/sub/deep.strand", "");
        t.write("top.strand", "");
        std::fs::create_dir_all(t.0.join("a/b")).unwrap();
        std::os::unix::fs::symlink("../../z", t.0.join("a/b/link")).unwrap();
        let found = find_files(&t.0).unwrap();
        assert!(found.errors.is_empty(), "{:?}", found.errors);
        let names: Vec<_> = found
            .files
            .iter()
            .map(|p| p.strip_prefix(&t.0).unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["top.strand", "z/sub/deep.strand"]);
        // The canonical directories scanned include the link target once.
        let z = std::fs::canonicalize(t.0.join("z")).unwrap();
        assert_eq!(found.dirs.iter().filter(|d| **d == z).count(), 1);
    }

    #[test]
    fn a_dangling_strand_link_is_reported() {
        let t = TempDir::new();
        t.write("ok.strand", "state x = 1\n");
        std::os::unix::fs::symlink(t.0.join("gone.strand"), t.0.join("bar.strand")).unwrap();
        std::os::unix::fs::symlink(t.0.join("gone.txt"), t.0.join("notes.txt")).unwrap();
        let found = find_files(&t.0).unwrap();
        assert_eq!(found.errors.len(), 1, "{:?}", found.errors);
        assert!(found.errors[0].0.ends_with("bar.strand"));
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert!(!report.ok());
        assert!(report.text.contains("bar.strand"), "{}", report.text);
    }

    #[test]
    fn unreadable_subdirectories_do_not_stop_the_check() {
        use std::os::unix::fs::PermissionsExt;
        let t = TempDir::new();
        t.write("ok.strand", "state x = 1\n");
        t.write("locked/inner.strand", "state y = 1\n");
        let locked = t.0.join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root can read anything; the rule is only observable as a user.
        let readable = std::fs::read_dir(&locked).is_ok();
        let report = check_dir(&t.0, Style::Plain);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let report = report.unwrap();
        if !readable {
            assert_eq!(report.files, 1);
            assert_eq!(report.errors, 1);
            assert!(report.text.contains("cannot read"), "{}", report.text);
            assert!(report.text.contains("locked"), "{}", report.text);
        }
    }

    #[test]
    fn a_single_file_can_be_checked() {
        let t = TempDir::new();
        t.write("one.strand", "state x = \n");
        let report = check_dir(&t.0.join("one.strand"), Style::Plain).unwrap();
        assert_eq!(report.files, 1);
        assert!(!report.ok());
        assert!(report.text.contains("one.strand:1:"), "{}", report.text);
    }

    /// A file is checked with the rest of its config: names other files
    /// declare resolve, and only its own diagnostics are reported.
    #[test]
    fn a_file_is_checked_with_its_config() {
        let t = TempDir::new();
        t.write(
            "theme.strand",
            "enum Look { light, dark }\nexport state look = light\ncomponent Dot { box {} }\nlet unused = nope\n",
        );
        t.write(
            "bar.strand",
            "bar Top {\n  text theme.look == dark ? \"d\" : \"l\"\n  Dot\n}\n",
        );
        // No default root: the file's directory is its config.
        let report = check_file(
            &t.0.join("bar.strand"),
            None,
            Style::Plain,
            strand_auth::default_helper,
        )
        .unwrap();
        assert_eq!(report.errors, 0, "{}", report.text);
        assert_eq!(report.files, 2, "{}", report.text);
        assert!(
            report.text.contains("bar.strand (checked with the 2 files"),
            "{}",
            report.text
        );
        // theme.strand's own error is reported when it is the file asked for.
        let report = check_file(
            &t.0.join("theme.strand"),
            None,
            Style::Plain,
            strand_auth::default_helper,
        )
        .unwrap();
        assert_eq!(report.errors, 1, "{}", report.text);
        assert!(
            report.text.contains("unknown name `nope`"),
            "{}",
            report.text
        );
        // Inside the default config directory, the whole of it counts.
        t.write("widgets/use.strand", "bar Side { Dot }\n");
        let report = check_file(
            &t.0.join("widgets/use.strand"),
            Some(&t.0),
            Style::Plain,
            strand_auth::default_helper,
        )
        .unwrap();
        assert_eq!(report.errors, 0, "{}", report.text);
        assert_eq!(report.files, 3, "{}", report.text);
        // Outside it, only its own directory.
        let report = check_file(
            &t.0.join("widgets/use.strand"),
            None,
            Style::Plain,
            strand_auth::default_helper,
        )
        .unwrap();
        assert_eq!(report.errors, 1, "{}", report.text);
        assert!(
            report.text.contains("unknown element `Dot`"),
            "{}",
            report.text
        );
        // A surface name declared in two files is both files' error,
        // though the primary label is on the second declaration (a
        // component's is a note: spec.md 4.2).
        let t = TempDir::new();
        t.write("a.strand", "bar Card { box {} }\n");
        t.write("b.strand", "bar Card { box {} }\n");
        for f in ["a.strand", "b.strand"] {
            let report = check_file(
                &t.0.join(f),
                None,
                Style::Plain,
                strand_auth::default_helper,
            )
            .unwrap();
            assert_eq!(report.errors, 1, "{f}: {}", report.text);
            assert!(!report.ok(), "{f}");
        }
    }

    #[test]
    fn clean_config_passes() {
        let t = TempDir::new();
        t.write("bar.strand", "bar Top {\n  edge: top; height: 32\n}\n");
        t.write(
            "widgets/clock.strand",
            "component Clock { text clock.format(\"%H:%M\") }\n",
        );
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert!(report.ok());
        assert_eq!(report.files, 2);
        assert!(report.text.contains("2 files"), "{}", report.text);
        assert!(report.text.contains("0 errors"), "{}", report.text);
    }

    /// (review) A config somebody was sent names its settings file: one
    /// that never ends or never answers is refused unread, since opening
    /// the folder in an editor is enough to have it read.
    #[test]
    fn a_settings_path_that_is_no_file_is_refused() {
        let t = TempDir::new();
        let fifo = t.0.join("s.toml");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());
        t.write("a.strand", "state s from \"s.toml\" { a: bool = false }\n");
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = t.0.clone();
        std::thread::spawn(move || tx.send(check_dir(&dir, Style::Plain).unwrap().text));
        let text = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the check ends");
        assert!(text.contains("not a regular file"), "{text}");
        let big = std::fs::File::create(t.0.join("big.toml")).unwrap();
        big.set_len(1 << 40).unwrap();
        t.write(
            "a.strand",
            "state s from \"big.toml\" { a: bool = false }\n",
        );
        let text = check_dir(&t.0, Style::Plain).unwrap().text;
        assert!(text.contains("larger than"), "{text}");
    }

    /// (check-settings) `strand check` reads the settings files the
    /// config declares, beside it and through a symlink, as `strand run`
    /// would: a typo'd key in a `[[profiles."a + b".mons]]` table is a
    /// warning shown at its line in the TOML file (the check still
    /// passes, as the shell still runs, keeping that field's last good
    /// value), a file that is not TOML an error (the shell takes nothing
    /// from it), a missing file nothing; checking the declaring file
    /// alone reports them too.
    #[test]
    fn settings_files_are_read_as_the_shell_reads_them() {
        let t = TempDir::new();
        t.write(
            "monitors.strand",
            "type Mon { name: text; scale: float }\n\
             type Profile { mons: [Mon] }\n\
             state mons from \"monitors.toml\" { profiles: [text: Profile] = [] }\n\
             state later from \"later.toml\" { on: bool = false }\n\
             bar Top { edge: top; height: 32 }\n",
        );
        // The file a dotfiles manager links in.
        t.write(
            "kept/monitors.toml",
            "# monitors\n\n[profiles.\"a + b\"]\n\n[[profiles.\"a + b\".mons]]\n\
             name = \"a\"\nscael = 1.5\n",
        );
        std::os::unix::fs::symlink(t.0.join("kept/monitors.toml"), t.0.join("monitors.toml"))
            .unwrap();
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert!(report.ok(), "{}", report.text);
        assert_eq!(report.warnings, 1, "{}", report.text);
        assert!(
            report.text.contains("monitors.toml:7:"),
            "the TOML line\n{}",
            report.text
        );
        // The renderer wraps a long message at the terminal's width.
        let flat = report
            .text
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            flat.contains(r#"`profiles`: "a + b": mons[0]: unknown field "scael""#),
            "{}",
            report.text
        );
        let alone = check_file(
            &t.0.join("monitors.strand"),
            None,
            Style::Plain,
            strand_auth::default_helper,
        )
        .unwrap();
        assert_eq!(alone.warnings, 1, "{}", alone.text);
        // Not TOML: an error, and the check fails.
        t.write("kept/monitors.toml", "[profiles.\"a + b\"\n");
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert!(!report.ok(), "{}", report.text);
        assert_eq!(report.errors, 1, "{}", report.text);
        let flat = report
            .text
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(flat.contains("is not valid TOML"), "{}", report.text);
    }

    #[test]
    fn errors_are_rendered_with_file_line_and_caret() {
        let t = TempDir::new();
        t.write("good.strand", "state x = 0\n");
        t.write("bad.strand", "component A {\n  box { width: 12pz }\n}\n");
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert!(!report.ok());
        assert_eq!(report.errors, 1);
        assert!(report.text.contains("bad.strand:2:"), "{}", report.text);
        assert!(
            report.text.contains("did you mean `px`?"),
            "{}",
            report.text
        );
        assert!(report.text.contains("1 error,"), "{}", report.text);
    }

    #[test]
    fn invalid_utf8_is_an_error() {
        let t = TempDir::new();
        std::fs::write(t.0.join("bin.strand"), [0xff, 0xfe]).unwrap();
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert_eq!(report.errors, 1);
        assert!(report.text.contains("not valid UTF-8"));
        // (review) Nor is a file with no end, by its length or by itself.
        std::fs::remove_file(t.0.join("bin.strand")).unwrap();
        t.write("long.strand", &" ".repeat((1 << 20) + 1));
        std::os::unix::fs::symlink("/proc/self/pagemap", t.0.join("proc.strand")).unwrap();
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert_eq!(report.errors, 2, "{}", report.text);
        assert!(report.text.contains("larger than"), "{}", report.text);
    }

    #[test]
    fn missing_or_empty_dirs_fail() {
        let t = TempDir::new();
        assert!(
            check_dir(&t.0, Style::Plain)
                .unwrap_err()
                .contains("no .strand files")
        );
        // Not there yet: the command that makes one, as `strand run` says.
        let nope = t.0.join("nope");
        let e = check_dir(&nope, Style::Plain).unwrap_err();
        assert!(e.contains("does not exist"), "{e}");
        assert!(
            e.contains(&format!("`strand new {}`", nope.display())),
            "{e}"
        );
        // (review) A file's name mistyped is no place for a new shell.
        let e = check_dir(&t.0.join("bra.strand"), Style::Plain).unwrap_err();
        assert!(e.ends_with("bra.strand does not exist"), "{e}");
        let (text, ok) = run(&["--frob".into()], Style::Plain);
        assert!(!ok && text.contains("usage"));
        // Asking for help is not a failure.
        for flag in ["-h", "--help"] {
            let (text, ok) = run(&[flag.into()], Style::Plain);
            assert!(ok && text.contains("usage"), "{flag}");
        }
    }

    /// design.md's four shells, theme and rice as one config, and its
    /// hello bar as another, type-check with no diagnostics.
    #[test]
    fn design_examples_check_clean() {
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../strand-compiler/tests/fixtures");
        let configs: [&[&str]; 2] = [
            &["bar", "launcher", "toasts", "osd", "theme", "rice_now"],
            &["hello_bar"],
        ];
        for files in configs {
            let t = TempDir::new();
            for f in files {
                let text = std::fs::read_to_string(fixtures.join(format!("{f}.strand"))).unwrap();
                t.write(&format!("{f}.strand"), &text);
            }
            let report = check_dir(&t.0, Style::Plain).unwrap();
            assert!(report.ok(), "{}", report.text);
            assert_eq!(report.warnings, 0, "{}", report.text);
        }
    }

    #[test]
    fn type_errors_have_did_you_mean_across_files() {
        let t = TempDir::new();
        t.write(
            "theme.strand",
            "enum Look { light, dark }\nexport state look = light\n",
        );
        t.write(
            "bar.strand",
            "bar Top {\n  edge: top\n  text theme.look == drak ? \"d\" : \"l\"\n  whn hover { bg: $accent }\n}\n",
        );
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert_eq!(report.errors, 2, "{}", report.text);
        assert!(report.text.contains("bar.strand:3:"), "{}", report.text);
        assert!(
            report.text.contains("did you mean `dark`?"),
            "{}",
            report.text
        );
        assert!(
            report.text.contains("did you mean `when`?"),
            "{}",
            report.text
        );
    }

    /// A lock whose password reaches `auth`, as auth.schema documents it.
    const LOCK: &str = "lock {\n  state secret = \"\"\n  input { type: password; text: <-> secret\n    on activate { if secret != \"\" { auth.submit(secret) }; secret = \"\" }\n  }\n}\n";

    fn no_helper() -> Option<PathBuf> {
        None
    }

    fn a_helper() -> Option<PathBuf> {
        Some(PathBuf::from("/usr/libexec/strand/strand-auth"))
    }

    /// (m4-close-helper) A config with a `lock` and no `strand-auth`
    /// helper fails the check, naming the install command, on the lock's
    /// file; with a helper, or with no `lock`, it passes.
    #[test]
    fn a_lock_without_the_helper_is_an_error() {
        let t = TempDir::new();
        t.write("bar.strand", "bar Top { text \"x\" }\n");
        t.write("lock.strand", LOCK);
        let report = check_dir_with(&t.0, Style::Plain, no_helper).unwrap();
        assert_eq!(report.errors, 1, "{}", report.text);
        // The help wraps to the report's width wherever the hint's path
        // (this test binary's directory) puts the breaks, so the words are
        // looked for with the whitespace taken out.
        let unwrapped: String = report.text.split_whitespace().collect();
        for want in [
            "check::lock_no_helper",
            "lock.strand:1:",
            "beside this strand",
            "/usr/libexec/strand",
        ] {
            let want: String = want.split_whitespace().collect();
            assert!(unwrapped.contains(&want), "{want}: {}", report.text);
        }
        assert!(!report.ok());
        let report = check_dir_with(&t.0, Style::Plain, a_helper).unwrap();
        assert!(report.ok(), "{}", report.text);
        assert_eq!(report.warnings, 0, "{}", report.text);
        // Checking one file reports it whichever file it is: the error is
        // the install's, and its label points at the lock's file.
        for file in ["lock.strand", "bar.strand"] {
            let path = t.0.join(file);
            let report = check_file(&path, None, Style::Plain, no_helper).unwrap();
            assert_eq!(report.errors, 1, "{file}: {}", report.text);
            assert!(report.text.contains("lock.strand:1:"), "{}", report.text);
            let report = check_file(&path, None, Style::Plain, a_helper).unwrap();
            assert!(report.ok(), "{file}: {}", report.text);
        }
        // No `lock`, no helper needed: the lookup is not even asked.
        let t = TempDir::new();
        t.write("bar.strand", "bar Top { text \"x\" }\n");
        fn unasked() -> Option<PathBuf> {
            panic!("the helper was looked up for a config with no lock")
        }
        let report = check_dir_with(&t.0, Style::Plain, unasked).unwrap();
        assert!(report.ok(), "{}", report.text);
    }

    /// (strand-fixes) The install hint names the directory strand looks
    /// in first, beside itself: a `cargo install --root` for a strand in
    /// a prefix's `bin`, else a copy into its directory.
    #[test]
    fn the_helper_hint_names_the_directory_beside_strand() {
        let hint = helper_install_hint(Some(Path::new("/home/u/.local/bin/strand")));
        assert!(
            hint.contains(
                "cargo install --locked --path crates/strand-auth --root /home/u/.local`"
            ),
            "{hint}"
        );
        assert!(
            hint.contains("in /home/u/.local/bin, beside this strand"),
            "{hint}"
        );
        let hint = helper_install_hint(Some(Path::new("/src/strand/target/release/strand")));
        assert!(!hint.contains("cargo install"), "{hint}");
        assert!(
            hint.contains("copy target/release/strand-auth into /src/strand/target/release"),
            "{hint}"
        );
        let hint = helper_install_hint(Some(Path::new(
            "/home/u/.local/share/strand/versions/0.2.0/strand",
        )));
        assert!(hint.contains("run the install script again"), "{hint}");
        assert!(!hint.contains("cargo"), "{hint}");
        assert!(helper_install_hint(None).contains("cargo build --release -p strand-auth"));
    }

    /// The public `check_dir` asks the same lookup `strand run` does
    /// (`strand_auth::default_helper`), so the check is on for real users.
    #[test]
    fn check_dir_looks_up_the_real_helper() {
        let t = TempDir::new();
        t.write("lock.strand", LOCK);
        let report = check_dir(&t.0, Style::Plain).unwrap();
        let missing = strand_auth::default_helper().is_none();
        assert_eq!(report.errors, usize::from(missing), "{}", report.text);
        assert_eq!(
            report.text.contains("check::lock_no_helper"),
            missing,
            "{}",
            report.text
        );
    }

    #[test]
    fn redeclaring_across_files_names_both() {
        let t = TempDir::new();
        t.write("a.strand", "panel Dot { box {} }\n");
        t.write("b.strand", "panel Dot { box {} }\n");
        let report = check_dir(&t.0, Style::Plain).unwrap();
        assert_eq!(report.errors, 1, "{}", report.text);
        assert!(report.text.contains("declared twice"), "{}", report.text);
        assert!(report.text.contains("a.strand"), "{}", report.text);
        assert!(report.text.contains("b.strand"), "{}", report.text);
    }
}
