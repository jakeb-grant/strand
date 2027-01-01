//! The checker: every design fixture type-checks cleanly, and the negative
//! corpus (`tests/negative`, one file per error class) gives exactly the
//! diagnostics its header names, rendered as `strand check` and the
//! overlay show them (snapshotted).

use std::path::{Path, PathBuf};

use strand_compiler::diagnostic::{Style, render};
use strand_compiler::hir::{self, DefKind, ExprKind, Target};
use strand_compiler::ty::Ty;
use strand_compiler::{Compiled, SourceMap, compile};

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}.strand"));
    std::fs::read_to_string(path).unwrap()
}

fn compile_files(files: &[(&str, String)]) -> (Compiled, SourceMap) {
    let mut map = SourceMap::new();
    for (name, text) in files {
        map.add(*name, text.as_str());
    }
    (compile(&map), map)
}

fn compile_fixtures(names: &[&str]) -> (Compiled, SourceMap) {
    let files: Vec<(String, String)> = names
        .iter()
        .map(|n| (format!("{n}.strand"), fixture(n)))
        .collect();
    let borrowed: Vec<(&str, String)> =
        files.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    compile_files(&borrowed)
}

fn assert_clean(names: &[&str]) {
    let (out, map) = compile_fixtures(names);
    assert!(
        out.diagnostics.is_empty(),
        "{names:?}:\n{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// design.md's four shells, theme and rice are one config: zero errors and
/// zero warnings, together and each with the theme.
#[test]
fn design_shells_type_check() {
    assert_clean(&["bar", "launcher", "toasts", "osd", "theme", "rice_now"]);
    for shell in ["bar", "launcher", "toasts", "osd", "rice_now"] {
        assert_clean(&[shell]);
    }
    assert_clean(&["theme"]);
    assert_clean(&["hello_bar"]);
}

/// The snippet file reads `theme.look` and `Look`, so it is checked with
/// the theme; the grammar examples hold one intended lint.
#[test]
fn snippets_and_grammar_examples_type_check() {
    assert_clean(&["snippets", "theme"]);
    let (out, map) = compile_fixtures(&["grammar_examples"]);
    let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        codes,
        ["check::raw_color"],
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    assert_eq!(out.errors(), 0);
}

// ---------------------------------------------------------------------------
// Negative corpus

/// A corpus file: `// expect: code, code` on its first line, then one or
/// more files, each after `// file: name.strand` (the first may omit it;
/// it is then named after the corpus file).
struct Case {
    name: String,
    expect: Vec<String>,
    files: Vec<(String, String)>,
}

fn load(path: &Path) -> Case {
    let name = path.file_stem().unwrap().to_string_lossy().into_owned();
    let text = std::fs::read_to_string(path).unwrap();
    let first = text.lines().next().unwrap_or_default();
    let expect: Vec<String> = first
        .strip_prefix("// expect:")
        .unwrap_or_else(|| panic!("{name}: first line must be `// expect: codes`"))
        .split(',')
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();
    let mut files: Vec<(String, String)> = vec![(format!("{name}.strand"), String::new())];
    for line in text.lines() {
        if let Some(f) = line.strip_prefix("// file: ") {
            if files.len() == 1 && files[0].1.trim().lines().all(|l| l.starts_with("//")) {
                files[0].0 = f.trim().to_string();
                files[0].1.clear();
            } else {
                files.push((f.trim().to_string(), String::new()));
            }
            continue;
        }
        let cur = &mut files.last_mut().unwrap().1;
        cur.push_str(line);
        cur.push('\n');
    }
    Case {
        name,
        expect,
        files,
    }
}

fn corpus() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/negative");
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "strand"))
        .collect();
    v.sort();
    v
}

#[test]
fn negative_corpus() {
    let files = corpus();
    assert!(files.len() >= 40, "corpus shrank: {}", files.len());
    let mut failures = Vec::new();
    let mut snapshots = Vec::new();
    for path in files {
        let case = load(&path);
        let borrowed: Vec<(&str, String)> = case
            .files
            .iter()
            .map(|(n, t)| (n.as_str(), t.clone()))
            .collect();
        let (out, map) = compile_files(&borrowed);
        let mut rendered = render(&out.diagnostics, &map, Style::Plain);
        rendered.push_str(&fixes(&out.diagnostics, &map));
        let mut got: Vec<String> = out.diagnostics.iter().map(|d| d.code.to_string()).collect();
        got.sort();
        got.dedup();
        let mut want = case.expect.clone();
        want.sort();
        if got != want {
            failures.push(format!(
                "{}: expected {want:?}, got {got:?}\n{rendered}",
                case.name
            ));
        }
        for d in &out.diagnostics {
            assert!(!d.labels.is_empty(), "{}: {d:?}", case.name);
        }
        snapshots.push((case.name, rendered));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    for (name, rendered) in snapshots {
        insta::assert_snapshot!(format!("negative@{name}"), rendered);
    }
}

/// The suggestions (quick fixes) of `diags`, one line each, checking that
/// each lies on whole characters of one line (in its diagnostic's file, or
/// for a missing key at the declaration it adds the key to), with a
/// zero-width span only as an insertion (`+` lines), and that a "did you
/// mean `x`?" help comes with `x` as its one fix (the LSP reads the fixes,
/// never the help).
fn fixes(diags: &[strand_compiler::diagnostic::Diagnostic], map: &SourceMap) -> String {
    let mut out = String::new();
    for d in diags {
        let meant = d
            .help
            .as_deref()
            .and_then(|h| h.strip_prefix("did you mean `")?.strip_suffix("`?"));
        if let Some(m) = meant {
            assert_eq!(d.suggestions.len(), 1, "no single fix for {d:?}");
            assert_eq!(d.suggestions[0].replacement, m, "{d:?}");
        }
        for f in &d.suggestions {
            if f.file != d.file() {
                assert_eq!(d.code, "check::missing_key", "{d:?}");
            }
            let file = map.get(f.file).unwrap();
            let text = file.text.get(f.span.start as usize..f.span.end as usize);
            let text = text.unwrap_or_else(|| panic!("fix span off the text: {d:?}"));
            assert!(!text.contains('\n'), "{d:?}");
            let title = f
                .title
                .as_deref()
                .map_or(String::new(), |t| format!(" ({t})"));
            if text.is_empty() {
                out.push_str(&format!(
                    "fix [{}] {}@{}: + `{}`{title}\n",
                    d.code, file.name, f.span.start, f.replacement
                ));
            } else {
                out.push_str(&format!(
                    "fix [{}] {}: `{text}` -> `{}`{title}\n",
                    d.code, file.name, f.replacement
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The typed program

fn one(src: &str) -> Compiled {
    let (out, map) = compile_files(&[("a.strand", src.to_string())]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    out
}

fn find_let<'p>(p: &'p hir::Program, name: &str) -> &'p hir::LetDecl {
    p.files
        .iter()
        .flat_map(|f| &f.items)
        .find_map(|i| match i {
            hir::Item::Let(l) if p.def(l.def).name == name => Some(l),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no let {name}"))
}

fn show(p: &hir::Program, t: &Ty) -> String {
    p.types.show(t).to_string()
}

#[test]
fn expressions_carry_types_and_spans() {
    let src = "let hits = apps.search(\"fi\")\n\
               let n = hits.len\n\
               let title = windows.focused?.title ?? \"\"\n\
               let label = join(\" · \", pct(battery.percent), dur(battery.time_left))\n\
               let wait = 6s\n";
    let out = one(src);
    let p = &out.program;
    let ty = |n: &str| show(p, &find_let(p, n).value.ty);
    assert_eq!(ty("hits"), "Async<[Hit]>");
    assert_eq!(ty("n"), "int");
    assert_eq!(ty("title"), "text");
    assert_eq!(ty("label"), "text");
    assert_eq!(ty("wait"), "duration");
    let v = &find_let(p, "title").value;
    assert_eq!(&src[v.span.range()], "windows.focused?.title ?? \"\"");
    let ExprKind::Binary { lhs, .. } = &v.kind else {
        panic!("{:?}", v.kind)
    };
    assert_eq!(show(p, &lhs.ty), "text?");
    // A whole-number handler `let` is an `int`, like a top-level one; a
    // fractional one stays a `float`.
    let out = one(
        "state open = false\nbar B { box { on click { let y = 1\n let z = 1.5\n open = y > z } } }\n",
    );
    let p = &out.program;
    let local = |n: &str| {
        let l = p.locals.iter().find(|l| l.name == n).unwrap();
        show(p, &l.ty)
    };
    assert_eq!(local("y"), "int");
    assert_eq!(local("z"), "float");
}

#[test]
fn references_resolve_for_the_lsp() {
    let src = "state open = false\n\
               component Clock {\n  text clock.format(\"%H\") { on click { open = !open } }\n}\n\
               bar Top { edge: top; Clock }\n";
    let out = one(src);
    let p = &out.program;
    let at = |needle: &str, nth: usize| {
        let off = src.match_indices(needle).nth(nth).unwrap().0 as u32;
        p.reference_at(out.parses[0].file_id, off + 1)
            .unwrap_or_else(|| panic!("no reference at {needle}"))
            .target
            .clone()
    };
    let Target::Def(open) = at("open", 1) else {
        panic!()
    };
    assert_eq!(p.def(open).kind, DefKind::State);
    assert_eq!(p.def(open).name, "open");
    assert_eq!(at("clock", 0), Target::Service("clock".into()));
    let Target::Def(clock) = at("Clock", 1) else {
        panic!()
    };
    assert_eq!(p.def(clock).kind, DefKind::Component);
    assert_eq!(at("top", 0), Target::Variant(variant_of(p, "Edge"), 0));
}

fn variant_of(p: &hir::Program, enum_name: &str) -> strand_compiler::ty::EnumId {
    strand_compiler::ty::EnumId(
        p.types
            .enums
            .iter()
            .position(|e| e.name == enum_name)
            .unwrap() as u32,
    )
}

#[test]
fn exports_are_file_paths() {
    let (out, _) = compile_fixtures(&["theme", "launcher", "toasts"]);
    let mut exports: Vec<String> = out.program.exports().map(|(p, _)| p).collect();
    exports.sort();
    assert_eq!(exports, ["launcher.open", "theme.look", "toasts.dnd"]);
}

#[test]
fn token_paths_are_typed() {
    let (out, _) = compile_fixtures(&["theme"]);
    let p = &out.program;
    for (path, ty) in [
        ("space.2", "length"),
        ("font.ui", "font"),
        ("motion.bouncy", "Spring"),
        ("elevation.lg", "shadow"),
        ("surface.hi", "color"),
        ("border", "color"),
    ] {
        assert_eq!(show(p, &p.tokens[path]), ty, "{path}");
    }
}

#[test]
fn every_element_gets_a_node_and_ids_are_shared() {
    let src = "component V {\n  row {\n    box { id: vol }\n    box { when vol.hover { opacity: 0.5 } }\n  }\n}\n";
    let out = one(src);
    let p = &out.program;
    let hir::Item::Component(c) = &p.files[0].items[0] else {
        panic!()
    };
    let hir::Node::Element(row) = &c.body[0] else {
        panic!()
    };
    let hir::Node::Element(first) = &row.children[0] else {
        panic!()
    };
    let hir::Node::Element(second) = &row.children[1] else {
        panic!()
    };
    let vol = first.id.expect("id: vol");
    let hir::LocalKind::NodeId(idx) = p.local(vol).kind else {
        panic!()
    };
    assert_eq!(idx, first.node);
    assert_ne!(first.node, second.node);
    let hir::Node::When(w) = &second.children[0] else {
        panic!("{:?}", second.children)
    };
    let ExprKind::Field { base, name, .. } = &w.cond.kind else {
        panic!()
    };
    assert_eq!(name, "hover");
    // An `id:` name reads the node itself.
    assert!(matches!(base.kind, ExprKind::Node(n) if n == first.node));
}

/// A service crate adds its schema, and configs type-check against it.
#[test]
fn contributed_service_schemas_check() {
    let mut schema = strand_compiler::schema::Schema::builtin().clone();
    schema
        .extend("service weather { temp: float; summary: text; action refresh() }")
        .unwrap();
    let src = "bar Top { edge: top; text pct(weather.temp) { on click { weather.refresh() } } }\n\
               let bad = weather.tmp\n";
    let mut map = SourceMap::new();
    map.add("a.strand", src);
    let out = strand_compiler::compile_with(&map, &schema);
    let msgs: Vec<String> = out
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.message, d.help.clone().unwrap_or_default()))
        .collect();
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(msgs[0].contains("did you mean `temp`?"), "{msgs:?}");
}

#[test]
fn builtin_names_are_a_prelude() {
    // A declaration shadows a builtin function, value or type in its
    // scope: no reserved words (grammar.md).
    one("state min = 0\n\
         let hue = 3\n\
         enum Place { home, away }\n\
         type Key { k: int }\n\
         enum Variant { a, b }\n\
         fn ease_out(t: float) -> float { 1 - (1 - t) * (1 - t) }\n\
         fn wave(x: float) -> float { x }\n\
         component Avatar(shape: Shape = circle, blur: length = 0, contrast: float = 1) {\n\
           box { width: blur; opacity: contrast }\n\
         }\n\
         bar Top { edge: top; text pct(ease_out(min + hue)); Avatar { }; box { bg: conic($accent, $secondary) } }\n");
    // A service crate that adds a name the config already uses does not
    // break it.
    let mut schema = strand_compiler::schema::Schema::builtin().clone();
    schema
        .extend("service weather { temp: float }\nfn ring(x: float) -> float")
        .unwrap();
    let mut map = SourceMap::new();
    map.add(
        "a.strand",
        "let ring = 2\nfn f(weather: float) -> float { weather * ring }\n",
    );
    let out = strand_compiler::compile_with(&map, &schema);
    assert!(
        out.diagnostics.iter().all(|d| !d.is_error()),
        "{:?}",
        out.diagnostics
    );
}

/// A file's top-level `let` or `state` comes before the builtins at a
/// call too, so a name means one thing in a file, and a service crate
/// that later adds a function of that name changes nothing.
#[test]
fn top_level_bindings_shadow_builtins_at_calls() {
    // `pct` is the builtin `-> text`; the lambda returns a float.
    let out = one("let pct = (x: float) => x * 2\nlet z: float = pct(0.5)\n");
    assert_eq!(def_ty(&out.program, "z"), "float");
    // A non-function named like a builtin cannot be called.
    let (out, map) = compile_files(&[(
        "a.strand",
        "state blur = 4px\nlet y = blur(16)\nbar B { box { pad: blur } }\n".to_string(),
    )]);
    let text = render(&out.diagnostics, &map, Style::Plain);
    assert_eq!(out.diagnostics.len(), 1, "{text}");
    assert!(text.contains("check::type_mismatch"), "{text}");
    assert!(text.contains("hides the builtin `blur`"), "{text}");
    // So does any other global named like one (`enum wave`).
    let (out, map) = compile_files(&[(
        "a.strand",
        "enum wave { a, b }\nlet y = wave(2s)\n".to_string(),
    )]);
    let text = render(&out.diagnostics, &map, Style::Plain);
    assert!(text.contains("hides the builtin `wave`"), "{text}");
    // A crate adding `fn ring` after the fact: the call still reaches
    // the config's lambda (the builtin would return `text`).
    let src = "let ring = (x: float) => x * 2\nlet y: float = ring(1)\n";
    one(src);
    let mut schema = strand_compiler::schema::Schema::builtin().clone();
    schema.extend("fn ring(x: float) -> text").unwrap();
    let mut map = SourceMap::new();
    map.add("a.strand", src);
    let out = strand_compiler::compile_with(&map, &schema);
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
    assert_eq!(def_ty(&out.program, "y"), "float");
}

#[test]
fn component_tokens_are_overridden_loudly() {
    let src = "component Toast(n: int) tokens { radius: $radius.lg } {\n\
                 col { radius: $Toast.radius }\n\
               }\n\
               tokens x { override Toast.radius: 3px }\n\
               use tokens x\n";
    one(src);
    let (out, map) = compile_files(&[(
        "a.strand",
        "component Toast(n: int) tokens { radius: $radius.lg } {\n\
           col { radius: $Toast.radius }\n\
         }\n\
         tokens x { override Toast.radius: $accent }\n"
            .to_string(),
    )]);
    let text = render(&out.diagnostics, &map, Style::Plain);
    assert_eq!(out.diagnostics.len(), 1, "{text}");
    assert!(text.contains("check::type_mismatch"), "{text}");
}

fn def_ty(p: &hir::Program, name: &str) -> String {
    let d = p
        .defs
        .iter()
        .find(|d| d.name == name)
        .unwrap_or_else(|| panic!("no def {name}"));
    show(p, &d.ty)
}

/// (M6, owner-testing gap 23) `xs.index_of(test)` is the position of
/// `find`'s item, an `int?` that indexes the list back once defaulted;
/// its test is a function of the item, as `find`'s is.
#[test]
fn index_of_is_an_optional_int_of_a_predicate() {
    let out = one("state names = [\"a\", \"b\", \"c\"]\n\
                   let at = names.index_of(n => n == \"b\")\n\
                   let next = names[(at ?? -1) + 1]\n\
                   bar B { text names[names.index_of(n => n != \"\") ?? 0] }\n");
    assert_eq!(def_ty(&out.program, "at"), "int?");
    assert_eq!(def_ty(&out.program, "next"), "text");
    // The island bar's step to the next workspace (owner-testing.md).
    one("let slots = workspaces.all\n\
         bar B { box { on click {\n\
           slots[(slots.index_of(w => w.focused) ?? -1) + 1]?.focus()\n\
         } } }\n");
    assert_eq!(
        codes("state names = [\"a\"]\nlet at = names.index_of(\"a\")\n"),
        ["check::type_mismatch"]
    );
    assert_eq!(
        codes("state names = [\"a\"]\nlet at: int = names.index_of(n => n == \"a\")\n"),
        ["check::nullable"]
    );
}

/// (empty-list-infer) An empty `[]` branch of a `?:` or a `match` takes
/// the type of the branches that have one, in either order and nested;
/// with no branch giving one it still needs a written type.
#[test]
fn an_empty_branch_takes_the_other_branchs_type() {
    let pre = "type Pkg { name: text }\n\
               fn pkgs_of(r: text) -> [Pkg] { [Pkg(name: r)] }\n\
               state ok = true\n\
               state more = false\n";
    let out = one(&format!(
        "{pre}let a = ok ? [] : pkgs_of(\"r\")\n\
         let b = ok ? pkgs_of(\"r\") : []\n\
         let c = ok ? [] : more ? [] : pkgs_of(\"r\")\n\
         let d = ok ? (more ? [] : []) : pkgs_of(\"r\")\n\
         let e = ok ? [] : [Pkg(name: \"x\")]\n\
         let f = match ok {{ true => [], false => pkgs_of(\"r\") }}\n\
         let g = ok ? [] : [1: \"one\"]\n\
         let n = a.len + c.len + d.len + e.len + f.len\n"
    ));
    for name in ["a", "b", "c", "d", "e", "f"] {
        assert_eq!(def_ty(&out.program, name), "[Pkg]", "{name}");
    }
    assert_eq!(def_ty(&out.program, "g"), "[int: text]");
    // The `[]` is checked as if written against that type: the empty
    // dictionary where the other branch is one.
    let g = find_let(&out.program, "g");
    let hir::ExprKind::Ternary { then, .. } = &g.value.kind else {
        panic!("g is a `?:`");
    };
    assert!(
        matches!(then.kind, hir::ExprKind::Dict(_)),
        "{:?}",
        then.kind
    );
    // Nothing gives a type: every branch empty.
    assert_eq!(
        codes("state ok = true\nlet x = ok ? [] : []\n"),
        ["check::needs_type"]
    );
    assert_eq!(
        codes("state ok = true\nlet x = ok ? [] : ok ? [] : []\n"),
        ["check::needs_type"]
    );
    assert_eq!(
        codes("state ok = true\nlet x = match ok { true => [], false => [] }\n"),
        ["check::needs_type"]
    );
    // A branch of another kind is still a mismatch.
    assert_eq!(
        codes("state ok = true\nlet x = ok ? [] : 3\n"),
        ["check::type_mismatch"]
    );
}

/// (dictionary) `[K: V]`: a literal takes its type from where it is
/// written or from its entries, `[]` is the empty dictionary where one is
/// expected, `m[k]` reads a `V?`, the members are typed by K and V
/// (`Entry<K, V>` made per pair, keyed by `key`), and an entry written in
/// a handler is a `V`, so `m[k].f = x` needs no fallback.
#[test]
fn dictionaries_check_by_their_key_and_value_types() {
    let out = one("enum Urgency { low, normal, critical }\n\
                   type Pin { app: text; at: int }\n\
                   state last_win: [int: text] = [] persist\n\
                   state waits: [Urgency: duration] = [low: 3s, normal: 6s, critical: 0s]\n\
                   state pins: [text: Pin] = []\n\
                   state prefs from \"prefs.toml\" { wallpapers: [text: path] = [] }\n\
                   let names = [1: \"web\", 2: \"code\"]\n\
                   let counts = [\"a\": 1, \"b\": 2]\n\
                   let typed: [int: text] = [1: \"web\"]\n\
                   let empty: [text: [text]] = []\n\
                   let one = names[1]\n\
                   let len = names.len\n\
                   let keys = names.keys\n\
                   let values = names.values\n\
                   let entries = names.entries\n\
                   let busy = names.filter(e => e.key > 1 && e.value != \"\")\n\
                   let wait = waits[critical] ?? 6s\n\
                   let same = names == typed\n\
                   let first: Entry<int, text>? = names.entries.first\n\
                   let at = pins[\"kitty\"]?.at ?? 0\n\
                   bar B {\n\
                     for e in names.entries { text e.value }\n\
                     box { on click {\n\
                       last_win[3] = \"0x55\"\n\
                       pins[\"kitty\"].at = 2\n\
                       last_win.remove(3)\n\
                       last_win.clear()\n\
                       last_win = last_win.filter(e => e.key != 3)\n\
                       prefs.wallpapers[\"DP-1\"] = \"~/walls/left.jpg\"\n\
                     } }\n\
                   }\n");
    let p = &out.program;
    for (name, ty) in [
        ("names", "[int: text]"),
        ("counts", "[text: int]"),
        ("typed", "[int: text]"),
        ("empty", "[text: [text]]"),
        ("one", "text?"),
        ("len", "int"),
        ("keys", "[int]"),
        ("values", "[text]"),
        ("entries", "[Entry<int, text>]"),
        ("busy", "[int: text]"),
        ("wait", "duration"),
        ("same", "bool"),
        ("first", "Entry<int, text>?"),
        ("at", "int"),
        ("waits", "[Urgency: duration]"),
    ] {
        assert_eq!(def_ty(p, name), ty, "{name}");
    }
    assert!(matches!(
        find_let(p, "empty").value.kind,
        ExprKind::Dict(ref entries) if entries.is_empty()
    ));
    // One `Entry<int, text>`, keyed by `key`, however often it is named.
    let entry: Vec<_> = p
        .types
        .records
        .iter()
        .filter(|r| r.name == "Entry<int, text>")
        .collect();
    assert_eq!(entry.len(), 1);
    assert_eq!(entry[0].key.as_deref(), Some(&["key".to_string()][..]));
}

/// (dictionary) `xs.get(k)` reads a `T?` by the collection's key: a
/// service list's by its records' own `key` (`tray.items.get(id)`, the
/// shell's `find(i => i.id == id)`), a keyed `state`'s by its `key`
/// clause, and a view `let` or a chain over that `state` (`filter`,
/// `take`, `fuzzy`'s `Match<T>`) by the same clause, which they carry
/// without one of their own. The key is typed by it: a number for a
/// `text` key is a mismatch.
#[test]
fn keyed_get_reads_by_the_collections_key() {
    let src = "type Pin { app: text; at: int }\n\
               state pins: [Pin] key app = []\n\
               state open = \"\"\n\
               let shown = pins.filter(p => p.at > 0)\n\
               let alias = shown\n\
               let hits = pins.fuzzy(open, p => p.app)\n\
               let item = tray.items.get(open)\n\
               let ws = workspaces.all.get(2)\n\
               let pin = pins.get(open)\n\
               let seen = shown.get(open)\n\
               let aliased = alias.get(open)\n\
               let first = pins.take(3).get(open)\n\
               let hit = hits.get(open)\n";
    let out = one(src);
    let p = &out.program;
    for (name, ty) in [
        ("item", "TrayItem?"),
        ("ws", "Workspace?"),
        ("pin", "Pin?"),
        ("seen", "Pin?"),
        ("aliased", "Pin?"),
        ("first", "Pin?"),
        ("hit", "Match<Pin>?"),
    ] {
        assert_eq!(def_ty(p, name), ty, "{name}");
    }
    assert_eq!(
        codes(
            "type Pin { app: text; at: int }\nstate pins: [Pin] key app = []\nlet p = pins.get(3)\n"
        ),
        ["check::type_mismatch"]
    );
    assert_eq!(
        codes("let w = workspaces.all.get(\"one\")\n"),
        ["check::type_mismatch"]
    );
}

/// (dictionary) What a dictionary refuses beyond the negative corpus: a
/// read through a missing entry needs `?.`, its writes are for handlers
/// on a writable place, a `get` or `set` method says how to read and
/// write by key, and an untyped `[]` is a list.
#[test]
fn dictionary_reads_and_writes_keep_to_their_rules() {
    let pins = "type Pin { app: text; at: int }\nstate pins: [text: Pin] = []\n";
    assert_eq!(
        codes(&format!("{pins}let at = pins[\"kitty\"].at\n")),
        ["check::nullable"]
    );
    assert_eq!(
        codes(&format!("{pins}let gone = pins.remove(\"kitty\")\n")),
        ["check::action_in_binding"]
    );
    assert_eq!(
        codes("let m: [int: text] = []\nbar B { box { on click { m[1] = \"a\" } } }\n"),
        ["check::assign_to_let"]
    );
    assert_eq!(
        codes("let m: [int: text] = []\nlet k = m[\"a\"]\n"),
        ["check::type_mismatch"]
    );
    let (out, _) = compile_files(&[(
        "a.strand",
        "let m: [int: text] = []\nlet a = m.get(1)\nbar B { box { on click { m.set(1, \"a\") } } }\n"
            .to_string(),
    )]);
    let helps: Vec<_> = out
        .diagnostics
        .iter()
        .map(|d| (d.code, d.help.clone()))
        .collect();
    assert_eq!(
        helps,
        [
            (
                "check::unknown_field",
                Some("read an entry by its key: `m[k]`, null when it is absent".into())
            ),
            (
                "check::unknown_field",
                Some("write an entry by its key, in a handler: `m[k] = v`".into())
            ),
        ]
    );
    // `state xs = [1, 2]` and `xs[0]` stay a list and its index.
    let out = one("state xs = [1, 2]\nlet x = xs[0]\n");
    assert_eq!(def_ty(&out.program, "xs"), "[int]");
    // An untyped literal's whole numbers are `int`s, and a dictionary is
    // not widened by a fraction written to an entry: its type is declared.
    assert_eq!(
        codes("state m = [\"a\": 1]\nbar B { box { on click { m[\"b\"] = 0.5 } } }\n"),
        ["check::type_mismatch"]
    );
    let out = one("state m = [\"a\": 1, \"b\": 0.5]\nlet w = [1: 2]\n");
    assert_eq!(def_ty(&out.program, "m"), "[text: float]");
    assert_eq!(def_ty(&out.program, "w"), "[int: int]");
}

/// A list literal of whole numbers is an `[int]` (design.md: `state xs =
/// [1, 2]`), so its items index, count and fill `int` props; a fraction
/// written to the list or to one of its items makes it a `[float]`.
#[test]
fn whole_number_lists_are_int_lists_until_a_fraction_arrives() {
    let out = one("state xs = [1, 2]\n\
                   let ys = [3, -4]\n\
                   state grid_of = [[1], [2, 3]]\n\
                   state mixed = [1, 2.5]\n\
                   state whole_list = [0.5]\n\
                   state set_whole = [1, 2]\n\
                   state set_item = [1, 2]\n\
                   state set_int = [1, 2]\n\
                   state from_a = [0]\n\
                   state a = 0\n\
                   component C {\n\
                     col {\n\
                       grid { columns: xs[0] }\n\
                       text \"x\" { max_lines: ys[1] + grid_of[1][0] }\n\
                       box { on click {\n\
                         set_whole = [0.5]\n\
                         set_item[1] = 0.5\n\
                         set_int[0] = 3\n\
                         a = 0.5\n\
                         from_a = [a]\n\
                         let local = [1, 2]\n\
                         xs = local\n\
                       } }\n\
                     }\n\
                   }\n");
    let p = &out.program;
    for (name, ty) in [
        ("xs", "[int]"),
        ("ys", "[int]"),
        ("grid_of", "[[int]]"),
        ("mixed", "[float]"),
        ("whole_list", "[float]"),
        ("set_whole", "[float]"),
        ("set_item", "[float]"),
        ("set_int", "[int]"),
        ("from_a", "[float]"),
    ] {
        assert_eq!(def_ty(p, name), ty, "{name}");
    }
    // A fraction reaching a list read as an `int` is reported there.
    let (out, map) = compile_files(&[(
        "a.strand",
        "state xs = [1, 2]\n\
         component C { box { on click { xs[0] = 0.5 } }\n  grid { columns: xs[0] } }\n"
            .to_string(),
    )]);
    let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        codes,
        ["check::type_mismatch"],
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    assert_eq!(def_ty(&out.program, "xs"), "[float]");
}

/// Gaps 12 (decisions.md m6-w2-language): whole numbers stay `int`s
/// through `?:` and `match` (an empty list fits any list), so a `fn`
/// returning workspace ids by monitor says `[int]`; a fraction written
/// to such a declaration still makes it a `float`.
#[test]
fn whole_numbers_stay_ints_through_match_and_ternaries() {
    let out = one("fn rules(name: text) -> [int] {\n\
                     let r = match name { \"DP-8\" => [1, 2, 3, 4], \"DP-6\" => [9, 10], _ => [] }\n\
                     r\n\
                   }\n\
                   state c = true\n\
                   let ids = c ? [1, 2] : []\n\
                   let one = match c { true => 1, false => 2 }\n\
                   state widened = c ? [1] : [2]\n\
                   let mixed = c ? [1] : [0.5]\n\
                   component C {\n\
                     grid { columns: one + ids[0] + rules(\"DP-8\")[0]\n\
                       on click { widened = [0.5] } }\n\
                   }\n");
    assert_eq!(out.errors(), 0, "{:#?}", out.diagnostics);
    let p = &out.program;
    for (name, ty) in [
        ("ids", "[int]"),
        ("one", "int"),
        ("widened", "[float]"),
        ("mixed", "[float]"),
    ] {
        assert_eq!(def_ty(p, name), ty, "{name}");
    }
}

/// An untyped `state` or `let` holding a whole number is an `int`, so it
/// can index, count and fill `int` props; once a fraction is written to
/// it (directly, through a `float` it is set from, or a slider's `<->`)
/// it is a `float`.
#[test]
fn whole_number_declarations_are_ints_until_a_fraction_arrives() {
    let out = one("state i = 0\n\
                   state xs: [text] = []\n\
                   state cols = 7\n\
                   state n = 3\n\
                   state level = 0\n\
                   state a = 0\n\
                   state b = 0\n\
                   state count = 0\n\
                   component C {\n\
                     col {\n\
                       text xs[i]\n\
                       grid { columns: cols }\n\
                       text \"x\" { max_lines: cols }\n\
                       for p in notifications.popups.take(n) { text p.summary }\n\
                       slider { value: <-> level }\n\
                       box { on click { a = a + 0.5; b = a; count += 1; i = i + 1 } }\n\
                     }\n\
                   }\n");
    let p = &out.program;
    for (name, ty) in [
        ("i", "int"),
        ("cols", "int"),
        ("n", "int"),
        ("count", "int"),
        ("level", "float"),
        ("a", "float"),
        ("b", "float"),
    ] {
        assert_eq!(def_ty(p, name), ty, "{name}");
    }
    // A long chain of hand-offs widens every link, so the fraction
    // reaches the `int` prop and is reported there.
    let links = 12;
    let mut src = String::new();
    for k in 0..=links {
        src.push_str(&format!("state s{k} = 0\n"));
    }
    src.push_str("component C {\n  box { on click { s0 = 0.5");
    for k in 1..=links {
        src.push_str(&format!("; s{k} = s{} * 2", k - 1));
    }
    src.push_str(&format!(" }} }}\n  grid {{ columns: s{links} }}\n}}\n"));
    let (out, map) = compile_files(&[("a.strand", src)]);
    let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        codes,
        ["check::type_mismatch"],
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    assert_eq!(def_ty(&out.program, &format!("s{links}")), "float");
    // Hand-offs through handler locals and untyped fn values are
    // followed too: a long chain of either checks clean (no pass cap to
    // hit), and the fraction still reaches the `int` prop at the end.
    let chains = [
        (
            String::new(),
            (1..=links)
                .map(|k| format!("; let t{k} = s{}; s{k} = t{k}", k - 1))
                .collect::<String>(),
        ),
        (
            (1..=links)
                .map(|k| format!("fn f{k}() {{ s{} }}\n", k - 1))
                .collect::<String>(),
            (1..=links)
                .map(|k| format!("; s{k} = f{k}()"))
                .collect::<String>(),
        ),
    ];
    for (fns, writes) in &chains {
        for grid in [false, true] {
            let mut src = String::new();
            for k in 0..=links {
                src.push_str(&format!("state s{k} = 0\n"));
            }
            src.push_str(fns);
            src.push_str(&format!(
                "component C {{\n  box {{ on click {{ s0 = 0.5{writes} }} }}\n"
            ));
            if grid {
                src.push_str(&format!("  grid {{ columns: s{links} }}\n"));
            }
            src.push_str("}\n");
            let (out, map) = compile_files(&[("a.strand", src)]);
            let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
            let want: &[&str] = if grid { &["check::type_mismatch"] } else { &[] };
            assert_eq!(
                codes,
                want,
                "{}",
                render(&out.diagnostics, &map, Style::Plain)
            );
            assert_eq!(def_ty(&out.program, &format!("s{links}")), "float");
        }
    }
    // An exported whole number reads as an `int` from another file.
    let (out, map) = compile_files(&[
        ("a.strand", "export let q = 1\n".into()),
        ("b.strand", "let r: int = a.q\n".into()),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// spec.md 8.3: `x op= e` is `x = x op e`, so a compound assignment is
/// accepted exactly when its long form is. `/=` on an `int`, or `*=` with
/// a fraction, is refused like `n = n / 2` (the negative corpus's
/// `compound_int_fraction`); these keep checking clean.
#[test]
fn compound_assignment_checks_as_its_long_form() {
    for body in [
        "n += 1",
        "n -= 2",
        "n *= 2",
        "n *= k",
        "xs[0] *= 3",
        "f /= 2",
        "f *= 0.5",
        "f += n",
        "w *= 0.5",
        "w /= 2",
        "w += 4px",
        "i /= 2",
        "j *= 0.5",
    ] {
        let src = format!(
            "state n: int = 5\nstate k: int = 2\nstate xs: [int] = [4]\n\
             state f: float = 1.5\nstate w: length = 4px\nstate i = 4\nstate j = 4\n\
             component C {{ box {{ on click {{ {body} }} }} }}\n"
        );
        let (out, map) = compile_files(&[("a.strand", src)]);
        assert!(
            out.diagnostics.is_empty(),
            "{body}: {}",
            render(&out.diagnostics, &map, Style::Plain)
        );
    }
    // The fraction widens an untyped whole-number declaration.
    let out = one("state i = 4\nstate j = 4\n\
                   component C { box { on click { i /= 2; j *= 0.5 } } }\n");
    assert_eq!(def_ty(&out.program, "i"), "float");
    assert_eq!(def_ty(&out.program, "j"), "float");
    // `w * 2px` has no unit, so `w *= 2px` is refused as `w = w * 2px` is.
    assert_eq!(
        codes("state w: length = 4px\ncomponent C { box { on click { w *= 2px } } }\n"),
        ["check::type_mismatch"]
    );
}

/// An untyped component parameter takes its type from its callers
/// (grammar.md's `component Toast(n) tokens { … }`).
#[test]
fn component_parameters_are_inferred_from_callers() {
    let out = one("tokens base { radius { lg: 14px } }\n\
                   component Toast(n) tokens { radius: $radius.lg } {\n\
                     col { radius: $Toast.radius; text n.summary }\n\
                   }\n\
                   panel Toasts { for n in notifications.popups { Toast n } }\n\
                   component Label(s) { text s }\n\
                   component Wrap(x) { Label s: x }\n\
                   component Grid(n) { grid { columns: n } }\n\
                   component Mixed(v) { meter v }\n\
                   bar Top { edge: top; Wrap \"hi\"; Grid 3; Grid n: -2; Mixed 1; Mixed 0.5 }\n");
    let p = &out.program;
    let param_ty = |comp: &str| {
        let c = p
            .files
            .iter()
            .flat_map(|f| &f.items)
            .find_map(|i| match i {
                hir::Item::Component(c) if p.def(c.def).name == comp => Some(c),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no component {comp}"));
        show(p, &p.locals[c.params[0].local.0 as usize].ty)
    };
    assert_eq!(param_ty("Toast"), "Notification");
    // Through another inferred component, named or positional.
    assert_eq!(param_ty("Wrap"), "text");
    assert_eq!(param_ty("Label"), "text");
    // A whole-number literal is an `int`, as in an untyped `state`; a
    // fraction from another caller widens it.
    assert_eq!(param_ty("Grid"), "int");
    assert_eq!(param_ty("Mixed"), "float");
    // The HIR keeps file order.
    let names: Vec<&str> = p.files[0]
        .items
        .iter()
        .filter_map(|i| match i {
            hir::Item::Component(c) => Some(p.def(c.def).name.as_str()),
            hir::Item::Surface(s) => s.def.map(|d| p.def(d).name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        ["Toast", "Toasts", "Label", "Wrap", "Grid", "Mixed", "Top"]
    );
    // An argument is checked as the value of an untyped `let` is, so
    // integer arithmetic stays an `int`; mutually recursive inferring
    // components see each other's arguments that way too.
    let out = one("state count = 2\n\
                   component Grid(n) { grid { columns: n } }\n\
                   component A(x) { if x > 1 { B x - 1 } }\n\
                   component B(y) { if y > 1 { A y - 1 } }\n\
                   bar Top { Grid count + 1; A 3 }\n");
    let p = &out.program;
    let param_ty = |comp: &str| {
        let c = p
            .files
            .iter()
            .flat_map(|f| &f.items)
            .find_map(|i| match i {
                hir::Item::Component(c) if p.def(c.def).name == comp => Some(c),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no component {comp}"));
        show(p, &p.locals[c.params[0].local.0 as usize].ty)
    };
    assert_eq!(param_ty("Grid"), "int");
    assert_eq!(param_ty("A"), "int");
    assert_eq!(param_ty("B"), "int");
    // A call inside such a cycle can come after the parameter's type was
    // joined: a fraction there widens it (`1` outside, `0.5` inside).
    // (B's call is conditional: an unconditional one is a static cycle.)
    let out = one("component A(x) { text \"${x}\"; B x }\n\
                   component B(y) { if y > 0 { A 0.5 } }\n\
                   bar Top { A 1 }\n");
    let p = &out.program;
    let a = p
        .files
        .iter()
        .flat_map(|f| &f.items)
        .find_map(|i| match i {
            hir::Item::Component(c) if p.def(c.def).name == "A" => Some(c),
            _ => None,
        })
        .expect("A");
    assert_eq!(show(p, &p.locals[a.params[0].local.0 as usize].ty), "float");
}

/// A whole-number literal is a `float` unless its position expects an
/// `int`; a fn's value is such a position, and a typed fn may recurse.
#[test]
fn literals_take_the_type_their_position_expects() {
    let out = one("fn fact(n: int) -> int { n <= 1 ? 1 : n * fact(n - 1) }\n\
                   state ticks = 0\n\
                   let cols: int = 7\n\
                   let half = ticks / 2\n");
    let p = &out.program;
    assert_eq!(show(p, &find_let(p, "cols").value.ty), "int");
    assert_eq!(show(p, &find_let(p, "half").value.ty), "float");
}

/// An override whose closest token lies in another group cannot be fixed
/// by editing its key: the help names that token and offers no fix, and
/// never reads as a did-you-mean with nothing to apply.
#[test]
fn an_override_near_another_group_names_it() {
    let src = "tokens base { fg.muted: $fg.alpha(0.65); ink { x: 1px } }\n\
               tokens compact extends base { override ink { muted: 2px } }\n";
    let (out, _) = compile_files(&[("t.strand", src.to_string())]);
    let d = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::unknown_token")
        .unwrap_or_else(|| panic!("{:?}", out.diagnostics));
    assert_eq!(
        d.help.as_deref(),
        Some("the closest token is `$fg.muted`, which is outside group `ink`"),
        "{d:?}"
    );
    assert!(d.suggestions.is_empty(), "{d:?}");
}

/// design.md "What you see" #2: a call still passing a parameter that was
/// renamed reads `bar.strand:12: unknown prop "expanded"; did you mean
/// "open"?`, and proposes `open` as the fix.
#[test]
fn renamed_parameter_reads_as_the_design_shows() {
    let src = "component Calendar(open: bool = false, day: int = 1) { col { } }\n\
               component Bar(d: int) {\n  Calendar {\n    day: d\n    expanded: true\n  }\n}\n";
    let (out, map) = compile_files(&[("bar.strand", src.to_string())]);
    let short = strand_compiler::diagnostic::render_short(&out.diagnostics, &map);
    assert_eq!(
        short,
        "bar.strand:5:5: error[check::unknown_param]: unknown prop \"expanded\"; did you mean \"open\"?\n"
    );
    let fix = &out.diagnostics[0].suggestions;
    assert_eq!(fix.len(), 1);
    assert_eq!(fix[0].replacement, "open");
    assert_eq!(fix[0].span.text(src), "expanded");
}

/// An unknown named argument of a function call: its fixes are the
/// parameters that call does not set yet, read from the call itself.
#[test]
fn unknown_named_arguments_offer_the_parameters_left() {
    let fixes = |src: &str| {
        let (out, _) = compile_files(&[("a.strand", src.to_string())]);
        let d = out
            .diagnostics
            .iter()
            .find(|d| d.code == "check::unknown_param")
            .unwrap_or_else(|| panic!("{:?}", out.diagnostics));
        let names: Vec<String> = d
            .suggestions
            .iter()
            .map(|s| s.replacement.clone())
            .collect();
        (d.help.clone().unwrap_or_default(), names)
    };
    let (help, names) = fixes("fn f(a: int, b: int) -> int { a + b }\nlet x = f(a: 1, zzz: 2)\n");
    assert_eq!(
        (help.as_str(), names),
        ("did you mean `b`?", vec!["b".to_string()])
    );
    let (help, names) =
        fixes("fn f(a: int, b: int, c: int) -> int { a + b + c }\nlet x = f(1, zzz: 2)\n");
    assert_eq!(help, "it takes `a`, `b` and `c`");
    assert_eq!(names, vec!["b".to_string(), "c".to_string()]);
}

/// An async service call a binding reaches through a lambda or a `fn` is
/// fetched once in place and never answers the binding: warned at the
/// call (a binding's own call, and calls in handlers, are fine).
#[test]
fn async_service_calls_a_binding_reaches_through_functions_are_warned() {
    let codes = |src: &str| {
        let (out, map) = compile_files(&[("a.strand", src.to_string())]);
        assert_eq!(
            out.errors(),
            0,
            "{}",
            render(&out.diagnostics, &map, Style::Plain)
        );
        out.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>()
    };
    const W: &str = "check::async_in_binding_fn";
    assert_eq!(
        codes("let qs = [\"a\"]\nlet r = qs.map(q => apps.search(q))\n"),
        [W]
    );
    assert_eq!(
        codes(
            "fn f(q: text) -> Async<[Hit]> { apps.search(q) }\n\
             fn g(q: text) -> Async<[Hit]> { f(q) }\n\
             let r = g(\"x\")\n"
        ),
        [W]
    );
    // Fine: the binding's own call, and calls in handlers (awaited).
    assert!(codes("let r = apps.search(\"x\")\n").is_empty());
    assert!(
        codes(
            "fn f(q: text) -> Async<[Hit]> { apps.search(q) }\n\
             export state q = \"\"\n\
             export state n = 0\n\
             on change q { let h = await f(q)\n  n = h.count(x => true) }\n"
        )
        .is_empty()
    );
}

/// An `rw` field of an item of a service's keyed list is written through
/// the item (the service finds it by its key): assigned in a handler, or
/// bound two-way, through a `for` local or an index.
#[test]
fn rw_fields_of_service_items_are_writable() {
    one("component Mixer {\n\
           col {\n\
             for s in audio.sinks {\n\
               row {\n\
                 text s.description\n\
                 box { on click { s.volume = 0.5; s.muted = !s.muted } }\n\
                 slider { value: <-> s.volume }\n\
               }\n\
             }\n\
             box { on click { audio.sinks[0].volume += 0.1 } }\n\
           }\n\
         }\n");
}

/// (services-round) A record call may leave out an optional field (null)
/// and a list field (empty), so a builtin record that gains either, as
/// `App` gained `actions`, stays buildable as before (spec.md 5.4 and
/// section 14); any other field is still needed.
#[test]
fn a_record_call_may_leave_out_optional_and_list_fields() {
    assert_eq!(
        codes(
            "type Pin { app: text; tags: [text]; note: text? }\n\
             let p = Pin(app: \"a\")\nbar B { text p.app }\n"
        ),
        Vec::<&str>::new()
    );
    assert_eq!(
        codes(
            "type Pin { app: text; tags: [text] }\n\
             let p = Pin(tags: [])\nbar B { text p.app }\n"
        ),
        ["check::missing_arg"]
    );
    assert_eq!(
        codes(
            "let a = App(id: \"x\", name: \"X\", icon: \"\", categories: [])\n\
             bar B { text a.name }\n"
        ),
        Vec::<&str>::new()
    );
}

// ---------------------------------------------------------------------------
// No-code services

fn codes(src: &str) -> Vec<&'static str> {
    let (out, _) = compile_files(&[("a.strand", src.to_string())]);
    out.diagnostics.iter().map(|d| d.code).collect()
}

/// design.md: `from dbus`, `from file`, `from listen` and `from poll`
/// sources (and, services-round, `from dir`) are constants evaluated at
/// load, lowered with each field's key; running a command needs `permit
/// exec` (a poll of a file runs nothing, nor does a directory), and only
/// a D-Bus property can be `rw`.
#[test]
fn no_code_service_sources_are_constant_and_lowered() {
    let src = r#"
permit exec "sensors", "playerctl", "my tool"
service ppd from dbus system "net.hadess.PowerProfiles" { profile: text rw = ActiveProfile }
service ups from dbus session "org.example.Thing" "/obj" { level: float = Level }
service mood from file "~/.cache/mood.json" { level: int = mood.level; name: text? = "Display Name" }
service music from listen ["playerctl", "-F", "metadata"] { title: text? }
service temp from poll ["sensors", "-j"] every 5s { cpu: float = package }
service tool from poll "'my tool' --json a\\ b" every 500ms { x: int }
service heat from poll "/sys/class/thermal/thermal_zone0/temp" every 2s { milli: int }
service walls from dir "~/Pictures/walls" { files: [File] }
bar B { text join(" ", ppd.profile, ups.level, mood.level, music.title ?? "", temp.cpu, tool.x, heat.milli, walls.files.len, walls.files.first?.name ?? "", walls.files.first?.modified?.year ?? 0) }
"#;
    let out = one(src);
    let program =
        strand_compiler::lower::lower(&out.program, strand_compiler::schema::Schema::builtin());
    let svc = |name: &str| {
        program
            .services
            .values()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("{name} lowered"))
            .clone()
    };
    use std::time::Duration;
    use strand_compiler::hir::{PollTarget, SourceSpec};
    assert_eq!(
        svc("ppd").source,
        SourceSpec::Dbus {
            system: true,
            name: "net.hadess.PowerProfiles".into(),
            path: None
        }
    );
    assert_eq!(svc("ppd").fields[0].key, ["ActiveProfile"]);
    assert!(svc("ppd").fields[0].rw);
    assert_eq!(
        svc("ups").source,
        SourceSpec::Dbus {
            system: false,
            name: "org.example.Thing".into(),
            path: Some("/obj".into())
        }
    );
    assert_eq!(
        svc("mood").source,
        SourceSpec::File {
            path: "~/.cache/mood.json".into()
        }
    );
    assert_eq!(svc("mood").fields[0].key, ["mood", "level"]);
    assert_eq!(svc("mood").fields[1].key, ["Display Name"]);
    assert_eq!(
        svc("music").source,
        SourceSpec::Listen {
            command: vec!["playerctl".into(), "-F".into(), "metadata".into()]
        }
    );
    assert_eq!(svc("music").fields[0].key, ["title"], "its own name");
    assert_eq!(
        svc("temp").source,
        SourceSpec::Poll {
            target: PollTarget::Command(vec!["sensors".into(), "-j".into()]),
            every: Duration::from_secs(5),
            ok: vec![0],
        }
    );
    assert_eq!(
        svc("tool").source,
        SourceSpec::Poll {
            target: PollTarget::Command(vec!["my tool".into(), "--json".into(), "a b".into()]),
            every: Duration::from_millis(500),
            ok: vec![0],
        }
    );
    assert_eq!(
        svc("heat").source,
        SourceSpec::Poll {
            target: PollTarget::File("/sys/class/thermal/thermal_zone0/temp".into()),
            every: Duration::from_secs(2),
            ok: vec![0],
        }
    );

    assert_eq!(
        svc("walls").source,
        SourceSpec::Dir {
            path: "~/Pictures/walls".into()
        }
    );
    assert_eq!(svc("walls").fields[0].key, ["files"]);
    // One path, a constant, no `every`.
    assert_eq!(
        codes("service w from dir \"a\" \"b\" { files: [File] }"),
        ["syntax::expected"]
    );
    assert_eq!(
        codes("let p = \"/tmp\"\nservice w from dir p { files: [File] }"),
        ["check::not_constant"]
    );
    assert_eq!(
        codes("service w from dir \"/tmp\" every 1s { files: [File] }"),
        ["check::misplaced"]
    );
    assert_eq!(
        codes("service w from dri \"/tmp\" { files: [File] }"),
        ["syntax::unknown_source"]
    );

    // A poll of a file needs no permit; a command does.
    assert_eq!(
        codes("service u from poll \"uptime -p\" every 60s { t: text }"),
        ["check::no_permit"]
    );
    assert!(codes("service h from poll \"/sys/x\" every 1s { a: int }").is_empty());
    // Sources are constants.
    assert_eq!(
        codes("let p = \"/tmp/x\"\nservice f from file p { a: int }"),
        ["check::not_constant"]
    );
    assert_eq!(
        codes("permit exec\nservice f from poll [\"a\"] every 0s { a: int }"),
        ["check::not_constant"]
    );
    // An interval no `Duration` holds is reported, never a panic (the
    // checker runs on every keystroke in the LSP).
    assert!(
        codes(
            "permit exec\nservice f from poll [\"a\"] every 99999999999999999999999999s { a: int }"
        )
        .contains(&"check::not_constant")
    );
    // A permit inside the service block lists programs as a top-level
    // one does: bare allows any, a list only those it names.
    assert_eq!(
        codes(
            "service t from poll [\"sensors\", \"-j\"] every 5s { cpu: float = package; permit exec \"foo\" }"
        ),
        ["check::no_permit"]
    );
    assert_eq!(
        codes("service t from listen [\"curl\", \"x\"] { a: int; permit exec \"sensors\" }"),
        ["check::no_permit"]
    );
    assert!(codes("service t from poll [\"sensors\", \"-j\"] every 5s { cpu: float = package; permit exec \"sensors\" }").is_empty());
    assert!(codes("service t from listen [\"curl\", \"x\"] { a: int; permit exec }").is_empty());
    // A command polled faster than the floor forks for little: warned
    // (it runs at the floor); a file poll forks nothing.
    assert_eq!(
        codes("permit exec\nservice f from poll [\"a\"] every 10ms { a: int }"),
        ["check::poll_too_fast"]
    );
    assert!(codes("permit exec\nservice f from poll [\"a\"] every 100ms { a: int }").is_empty());
    assert!(codes("service h from poll \"/sys/x\" every 10ms { a: int }").is_empty());
    // A list's first item is the program whole, as it runs (never split
    // into words): `["sh -c", …]` is not the program `sh`.
    assert_eq!(
        codes("permit exec \"sh\"\nservice t from listen [\"sh -c\", \"x\"] { a: int }"),
        ["check::no_permit"]
    );
    assert!(
        codes("permit exec \"my tool\"\nservice t from listen [\"my tool\", \"x\"] { a: int }")
            .is_empty()
    );
    // A D-Bus field reads one property whole; a key path on it is an
    // error, not `Prop` read silently (a file's key path walks the document).
    assert_eq!(
        codes(
            "service p from dbus system \"net.hadess.PowerProfiles\" { a: text = ActiveProfile.sub }"
        ),
        ["check::type_mismatch"]
    );
    assert!(codes("service f from file \"/tmp/x.json\" { a: int = outer.inner }").is_empty());
    // Only D-Bus properties are written.
    assert_eq!(
        codes("service f from file \"/tmp/x\" { a: int rw }"),
        ["check::not_writable"]
    );
    // A field's type is one a document holds: a schema entity (`Screen`)
    // or a paint is not; colours, durations, enums, lists, optionals and
    // declared records of these are.
    assert_eq!(
        codes("service bad from file \"x.json\" { m: Screen; c: color; s: [Screen]; p: paint? }"),
        [
            "check::type_mismatch",
            "check::type_mismatch",
            "check::type_mismatch"
        ]
    );
    assert!(
        codes(
            "enum Mood { calm, busy }\ntype Temp { label: text; c: float; at: duration }\n\
             service ok from file \"x.json\" { c: color; d: duration; m: Mood?; t: [Temp]; \
             l: length; p: percent; a: angle; f: path; b: bool }"
        )
        .is_empty()
    );
    assert_eq!(
        codes("type Holder { s: Screen }\nservice bad from file \"x.json\" { h: [Holder] }"),
        ["check::type_mismatch"]
    );
}

/// A config's own service's `rw` field is written as a builtin service's
/// is (spec.md 5.6, 8.1): assigned (`=`, a compound `+=`) and bound with
/// `<->`, lowered as a write of that service's field (the service host
/// writes it by name). Its read-only fields, and the service as a whole,
/// stay refused.
#[test]
fn a_config_services_rw_field_is_writable() {
    use strand_compiler::lower::{PlaceRoot, PlaceSeg};
    const SVC: &str = "service ppd from dbus system \"net.hadess.PowerProfiles\" \
                       { profile: text rw = ActiveProfile; degraded: text = PerformanceDegraded }\n\
                       service lvl from dbus session \"org.example.Level\" { n: int rw = Level }\n";
    let src = format!(
        "{SVC}export state saver = false\n\
         bar B {{\n  on change saver {{ ppd.profile = saver ? \"power-saver\" : \"balanced\"; lvl.n += 1 }}\n\
           text ppd.profile\n  input {{ text: <-> ppd.profile }}\n}}\n"
    );
    let out = one(&src);
    let lowered =
        strand_compiler::lower::lower(&out.program, strand_compiler::schema::Schema::builtin());
    // Every place the program writes: the two fields, by service name.
    let mut places: Vec<(String, Vec<String>)> = lowered
        .chunks
        .iter()
        .flat_map(|c| &c.places)
        .filter_map(|p| match &p.root {
            PlaceRoot::Service(s) => Some((
                s.clone(),
                p.segs
                    .iter()
                    .map(|g| match g {
                        PlaceSeg::Field(f) => f.clone(),
                        PlaceSeg::Index => "[]".into(),
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    places.sort();
    places.dedup();
    assert_eq!(
        places,
        [
            ("lvl".to_string(), vec!["n".to_string()]),
            ("ppd".to_string(), vec!["profile".to_string()]),
        ]
    );
    // A field without `rw`, and the whole service, are not written.
    for (body, code) in [
        ("ppd.degraded = \"x\"", "check::read_only"),
        ("ppd = ppd", "check::read_only"),
    ] {
        let c = codes(&format!("{SVC}bar B {{ on click {{ {body} }} }}\n"));
        assert_eq!(c, [code], "{body}");
    }
}

/// Gaps 13 (m6-w2-services): `media.position` is writable, so a
/// scrubber binds it both ways and a click assigns it; the rest of
/// `media` stays read-only.
#[test]
fn media_position_is_a_scrubber() {
    assert_eq!(
        codes(
            "bar B {\n  slider { value: <-> media.position }\n  \
             text media.title ?? \"\"\n  on click { media.position = 0 }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes("bar B { on click { media.elapsed = media.elapsed } }\n"),
        ["check::read_only"]
    );
}

/// Gaps 2, 3 and 9 (m6-w2-services, review M2): the members a
/// workspace bar and a window list reach for check as written:
/// `workspaces.focus` with a number or a name, `workspaces.slots(screen)`,
/// `workspaces.configured`, and a window's `win.app?.categories`. A float
/// is no workspace number (`int | text`).
#[test]
fn workspace_and_window_members_check() {
    assert_eq!(
        codes(
            "bar B {\n  \
             for ws in workspaces.slots(screen) { text ws.name { on click { ws.focus() } } }\n  \
             text \"4\" { on click { workspaces.focus(4) } }\n  \
             text \"web\" { on click { workspaces.focus(\"web\") } }\n  \
             for ws in workspaces.configured { text ws.name }\n  \
             for win in windows.all { for c in win.app?.categories ?? [] key c { text c } }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes("bar B { text \"x\" { on click { workspaces.focus(true) } } }\n"),
        ["check::type_mismatch"]
    );
    // (ws-move) `ws.move_to(screen)` takes a screen, in a loop as well.
    assert_eq!(
        codes(
            "bar B {\n  text \"place\" { on click {\n    \
             for ws in workspaces.all.filter(w => w.name == \"1\") { ws.move_to(screen) }\n    \
             for s in screens.all.filter(s => s.name == \"DP-1\") { workspaces.focused?.move_to(s) }\n  \
             } }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes(
            "bar B { text \"x\" { on click { for ws in workspaces.all { ws.move_to(\"DP-1\") } } } }\n"
        ),
        ["check::type_mismatch"]
    );
}

/// Gaps 17 (m6-w2-services): a power menu over the builtin `session`
/// service checks (its `can_*` fields, its actions, `lock_requested` and
/// `failed`). A config's own service named `session` shadows the builtin
/// one with a warning, the owner's ruling (spec.md 4.2,
/// `check::shadows_builtin`; decisions.md m6-w2-services, m6-w2-language
/// and m6-integration-w2), so a config that declared `service session`
/// before the builtin existed still loads (spec.md 14).
#[test]
fn session_is_a_power_menu() {
    assert_eq!(
        codes(
            "export state locked = false\n\
             bar B {\n  state why = \"\"\n  \
             on session.lock_requested { locked = true }\n  \
             on session.failed(action, error) { why = join(\" \", action, error) }\n  \
             text why\n  \
             if session.can_suspend { text \"Suspend\" { on click { session.suspend() } } }\n  \
             text \"Off\" { on click { if session.can_power_off { session.power_off() } } }\n  \
             text \"Lock\" { on click { session.lock() } }\n  \
             text \"Out\" { on click { session.log_out() } }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes(
            "service session from file \"s.json\" { user: text }\n\
             bar B { text session.user }\n"
        ),
        ["check::shadows_builtin"]
    );
}

/// (M6, owner-testing gap 18) `outputs` is a display settings page: every
/// output with its modes, test-only and applied configurations built
/// from `OutputChange` records (a null field keeps the output's value, a
/// bare `OutputTransform` variant where one is expected), and the
/// answers as events.
#[test]
fn outputs_is_a_display_settings_page() {
    assert_eq!(
        codes(
            "bar B {\n  state why = \"\"\n  \
             on outputs.succeeded(action) { why = action }\n  \
             on outputs.failed(action, error) { why = join(\" \", action, error) }\n  \
             text why\n  \
             if outputs.available {\n    \
             for o in outputs.all {\n      \
             text o.description\n      \
             text join(\" \", o.mode?.width, o.mode?.height, o.scale, o.x, o.y)\n      \
             for m in o.modes key join(\"x\", m.width, m.height, m.refresh) {\n        \
             text join(\"x\", m.width, m.height) {\n          \
             on click { outputs.test([OutputChange(name: o.name, mode: m)]) }\n        \
             }\n      \
             }\n      \
             text \"On\" { on click { outputs.apply([OutputChange(name: o.name, enabled: !o.enabled)]) } }\n      \
             text \"Turn\" { on click { outputs.apply([OutputChange(name: o.name, transform: rotate_90, scale: 1.5, x: o.x + 10, adaptive_sync: true)]) } }\n      \
             text \"4K\" { on click { outputs.apply([OutputChange(name: o.name, mode: OutputMode(width: 3840, height: 2160, refresh: 60))]) } }\n    \
             }\n  \
             }\n}\n"
        ),
        Vec::<String>::new()
    );
    // An action outside a handler, as for every service.
    assert_eq!(
        codes("bar B { text \"x\" { opacity: outputs.apply([]) } }\n"),
        ["check::action_in_binding"]
    );
}

/// (m6-service-gaps, gap 28) `network` makes a Wi-Fi page: the network
/// being joined or left, the joined one's frequency, security (a
/// `WifiSecurity` variant by name) and address, a scan running, and
/// `disconnect()` and `scan()` with their failures as events.
#[test]
fn network_is_a_wifi_page() {
    assert_eq!(
        codes(
            "bar B {\n  state why = \"\"\n  \
             on network.failed(ssid, error) { why = join(\" \", ssid, error) }\n  \
             text why\n  \
             text network.connecting ?? network.disconnecting ?? network.ssid ?? \"\"\n  \
             text join(\" \", network.frequency ?? 0, network.address ?? \"\")\n  \
             if network.security == wpa3 { text \"WPA3\" }\n  \
             let unlocked = match network.security ?? open { open => true, enhanced_open => true, _ => false }\n  \
             if unlocked { text \"Open\" }\n  \
             if network.scanning { text \"Scanning\" }\n  \
             text \"Leave\" { on click { network.disconnect() } }\n  \
             text \"Scan\" { on click { network.scan() } }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes("bar B { text \"x\" { opacity: network.scan() } }\n"),
        ["check::action_in_binding"]
    );
}

/// (gap 29) `bluetooth` makes a pairing page: the devices in range,
/// discovery running, a device connecting or disconnecting, and
/// `d.pair()` and `d.forget()` with their failures as events.
#[test]
fn bluetooth_is_a_pairing_page() {
    assert_eq!(
        codes(
            "bar B {\n  state why = \"\"\n  \
             on bluetooth.failed(address, error) { why = join(\" \", address, error) }\n  \
             text why\n  \
             if bluetooth.scanning { text \"Searching\" }\n  \
             for d in bluetooth.nearby {\n    \
             text d.name { on click { d.pair() } }\n  \
             }\n  \
             for d in bluetooth.devices {\n    \
             text d.connecting ? \"Connecting\" : d.disconnecting ? \"Disconnecting\" : d.name {\n      \
             on click { if d.connected { d.disconnect() } else { d.connect() } }\n      \
             on secondary { d.forget() }\n    \
             }\n  \
             }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes("bar B { for d in bluetooth.nearby { text \"x\" { opacity: d.pair() } } }\n"),
        ["check::action_in_binding"]
    );
}

/// (bt-agent) A pairing dialog: a panel open while `bluetooth.request`
/// is set, a PIN typed into a password input and given to `respond`, a
/// code shown or compared, and `accept()` and `reject()`; the request's
/// actions, like every action, only in handlers.
#[test]
fn a_pairing_dialog_checks() {
    let (out, map) = compile_files(&[(
        "a.strand",
        "panel Pair {\n  open: bluetooth.request != null\n  keyboard: exclusive\n  \
         state typed = \"\"\n  \
         text bluetooth.request?.device?.name ?? \"\"\n  \
         text match bluetooth.request?.kind ?? confirm {\n    \
         pin => \"Type the PIN\"\n    passkey => \"Type the passkey\"\n    \
         display => \"Type this on the device\"\n    confirm => \"Does the device show this?\"\n    \
         service => \"Allow \" + (bluetooth.request?.service ?? \"\")\n  }\n  \
         text bluetooth.request?.code ?? \"\"\n  \
         text num(bluetooth.request?.entered ?? 0)\n  \
         input {\n    type: password\n    text: <-> typed\n    \
         on activate { bluetooth.request?.respond(typed); typed = \"\" }\n  }\n  \
         text \"Pair\" { on click { bluetooth.request?.accept() } }\n  \
         text \"Cancel\" { on click { bluetooth.request?.reject() } }\n}\n"
            .to_string(),
    )]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    assert_eq!(
        codes("bar B { text \"x\" { opacity: bluetooth.request?.accept() } }\n"),
        ["check::action_in_binding"]
    );
}

/// (drives) A drive menu: each removable drive with its filesystems, a
/// volume mounted or unmounted by a click, the drive ejected, the menu
/// hidden without UDisks2, and a refusal as an event.
#[test]
fn drives_list_mount_and_eject() {
    assert_eq!(
        codes(
            "bar B {\n  state why = \"\"\n  \
             on drives.failed(device, error) { why = join(\" \", device, error) }\n  \
             text why\n  \
             if !drives.available { text \"No UDisks2\" }\n  \
             for d in drives.all {\n    \
             text d.name\n    \
             text bytes(d.size)\n    \
             icon d.icon\n    \
             for v in d.volumes {\n      \
             text v.label ?? bytes(v.size)\n      \
             text v.path ?? \"\"\n      \
             button v.mounted ? \"Unmount\" : \"Mount\" { on click { if v.mounted { v.unmount() } else { v.mount() } } }\n    \
             }\n    \
             if d.can_eject { button \"Eject\" { on click { d.eject() } } }\n  \
             }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes("bar B { for d in drives.all { text \"x\" { opacity: d.eject() } } }\n"),
        ["check::action_in_binding"]
    );
}

/// (m6-service-gaps, owner-testing gap 30) A clipboard history popup:
/// its entries drawn as text or image, copied again and removed by item
/// actions, the service's own `copy` and `clear` from handlers, its
/// failure as an event, and `holds_image` as a condition (review r1: a
/// bool is never named `image`, which is a file path on `ClipboardEntry`
/// and `Notification`).
#[test]
fn clipboard_is_a_history_popup() {
    assert_eq!(
        codes(
            "bar B {\n  state ip = \"10.0.0.1\"\n  state why = \"\"\n  \
             on clipboard.failed(action, error) { why = join(\" \", action, error) }\n  \
             text why\n  \
             text \"Copy\" { on click { clipboard.copy(ip) } }\n  \
             if clipboard.available { text clipboard.text }\n  \
             if clipboard.holds_image { icon \"image\" }\n  \
             popup {\n    \
             text \"Clear\" { on click { clipboard.clear() } }\n    \
             for e in clipboard.history {\n      \
             row {\n        \
             image e.image ?? \"\"\n        \
             text e.text\n        \
             text join(\" \", e.size, e.time.hour, e.id)\n        \
             on click { e.copy() }\n        \
             on secondary { e.remove() }\n      \
             }\n    \
             }\n  \
             }\n}\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        codes("bar B { text \"x\" { opacity: clipboard.copy(\"x\") } }\n"),
        ["check::action_in_binding"]
    );
    assert_eq!(
        codes("bar B { if clipboard.image { text \"x\" } }\n"),
        ["check::unknown_field"]
    );
}

/// (M6, owner-testing gap 32) A player's buttons dim by what the active
/// player can do: `media.can_next`, `can_previous` and `can_seek` are
/// plain booleans, read in bindings and `when`s.
#[test]
fn media_buttons_dim_by_what_the_player_can_do() {
    assert_eq!(
        codes(
            "bar B {\n  row {\n    \
             text \"prev\" { opacity: media.can_previous ? 1 : 0.4\n      on click { media.previous() } }\n    \
             text \"next\" { opacity: media.can_next ? 1 : 0.4\n      on click { media.next() } }\n    \
             slider { value: <-> media.position\n      when !media.can_seek { opacity: 0.4 } }\n  \
             }\n}\n"
        ),
        Vec::<String>::new()
    );
}

/// (M6, owner-testing gap 34) A dashboard shows the uptime and the
/// kernel: `system.uptime` is a `duration` for `dur`, `system.kernel` a
/// text.
#[test]
fn system_shows_uptime_and_kernel() {
    assert_eq!(
        codes(
            "bar B {\n  row {\n    text dur(system.uptime)\n    text system.kernel\n    \
             text join(\" \", system.hostname, system.kernel)\n  }\n}\n"
        ),
        Vec::<String>::new()
    );
}

/// (M6, owner-testing gap 33) A dashboard shows how full the root
/// filesystem is, and a page every mounted filesystem keyed by its path.
#[test]
fn disk_shows_root_and_every_filesystem() {
    assert_eq!(
        codes(
            "bar B {\n  row {\n    text pct(disk.usage)\n    meter disk.usage\n    \
             text join(\" / \", disk.used, disk.total, disk.free)\n    \
             for f in disk.all {\n      text f.path\n      text pct(f.usage)\n      \
             text join(\" \", f.device, f.used, f.total, f.free)\n    }\n  }\n}\n"
        ),
        Vec::<String>::new()
    );
}

/// (M6, owner-testing gap 35) A notification centre's "remember" switch
/// binds `notifications.remember` both ways (there is no `toggle`
/// element: a `segmented` over `[true, false]`), and a button forgets.
#[test]
fn notification_history_can_be_forgotten() {
    assert_eq!(
        codes(
            "bar B {\n  row {\n    segmented { options: [true, false]; value: <-> notifications.remember }\n    \
             text \"Remember\" { on click { notifications.remember = !notifications.remember } }\n    \
             text \"Forget\" { on click { notifications.remember = false } }\n    \
             for n in notifications.all {\n      text n.summary\n      \
             if n.actions.len == 0 { text \"from before\" }\n    }\n  }\n}\n"
        ),
        Vec::<String>::new()
    );
}

/// `from dbus` fields against the object's introspection: a missing
/// property (with a did-you-mean), a type that does not convert, `rw` on
/// a read-only property, and a bus that cannot be reached (a warning, the
/// config still loads).
#[test]
fn dbus_services_are_checked_against_introspection() {
    use strand_compiler::check::dbus::{BusProperty, Introspect, check};
    struct Fake(Option<Result<Vec<BusProperty>, String>>);
    impl Introspect for Fake {
        fn properties(
            &self,
            system: bool,
            name: &str,
            path: &str,
        ) -> Option<Result<Vec<BusProperty>, String>> {
            assert!(system);
            assert_eq!(name, "net.hadess.PowerProfiles");
            assert_eq!(path, "/net/hadess/PowerProfiles");
            self.0.clone()
        }
    }
    let prop = |name: &str, sig: &str, writable: bool| BusProperty {
        interface: "net.hadess.PowerProfiles".into(),
        name: name.into(),
        signature: sig.into(),
        writable,
        ..Default::default()
    };
    let ppd = Fake(Some(Ok(vec![
        prop("ActiveProfile", "s", true),
        prop("PerformanceDegraded", "s", false),
        prop("Profiles", "aa{sv}", false),
    ])));
    let src = |fields: &str| {
        format!(
            "service ppd from dbus system \"net.hadess.PowerProfiles\" {{ {fields} }}\nbar B {{ text \"x\" }}\n"
        )
    };
    let run = |fields: &str, intro: &Fake| {
        let (out, _) = compile_files(&[("a.strand", src(fields))]);
        assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
        check(&out.program, intro)
    };
    assert!(
        run(
            "profile: text rw = ActiveProfile; degraded: text = PerformanceDegraded",
            &ppd
        )
        .is_empty()
    );
    let d = run("profile: text rw = ActiveProfil", &ppd);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].code, "check::dbus_property");
    assert_eq!(d[0].help.as_deref(), Some("did you mean `ActiveProfile`?"));
    assert_eq!(d[0].suggestions[0].replacement, "ActiveProfile");
    let d = run("profile: int = ActiveProfile", &ppd);
    assert_eq!(d[0].code, "check::dbus_type", "{d:?}");
    assert!(d[0].message.contains("`s`"), "{}", d[0].message);
    let d = run("degraded: text rw = PerformanceDegraded", &ppd);
    assert_eq!(d[0].code, "check::dbus_read_only", "{d:?}");
    // An answer still being asked for (the LSP's): not checked, no word.
    assert!(run("profile: int rw = Nope", &Fake(None)).is_empty());
    let down = Fake(Some(Err("cannot reach the bus: no such file".into())));
    let d = run("profile: text rw = ActiveProfile", &down);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].code, "check::dbus_unchecked");
    assert!(!d[0].is_error(), "a warning: the config still loads");
    assert!(
        d[0].message.contains("cannot reach the bus"),
        "{}",
        d[0].message
    );
}

/// One mistake in a no-code service's source is one diagnostic: the
/// parser's, never also a checker error on the same source.
#[test]
fn a_bad_service_source_is_one_diagnostic() {
    for (src, code) in [
        (
            "service t from poll \"/tmp/x\" { a: text }",
            "syntax::expected",
        ),
        (
            "service t from dbus systm \"net.hadess.PowerProfiles\" { a: text = A }",
            "syntax::unknown_bus",
        ),
        (
            "service t from pol \"x\" every 1s { a: text }",
            "syntax::unknown_source",
        ),
        (
            "service t from dbus \"net.hadess.PowerProfiles\" { a: text = A }",
            "syntax::expected",
        ),
        ("service t from file { a: text }", "syntax::expected"),
        (
            "service t from file \"/a\" \"/b\" { a: text }",
            "syntax::expected",
        ),
    ] {
        let (out, _) = compile_files(&[("a.strand", src.to_string())]);
        let codes: Vec<String> = out.diagnostics.iter().map(|d| d.code.to_string()).collect();
        assert_eq!(codes, [code], "{src}");
    }
}

/// decisions.md m4-owner: `letters` animates the text of its enclosing
/// `text` node, so a leaf `text` holds a `letters` child; any other child
/// is still an error.
#[test]
fn a_text_holds_letters_and_nothing_else() {
    one("bar B {\n  text \"x\" { letters { y: 2 * wave(1s, phase: index * 0.1) } }\n}\n");
    // Any other child of a `text`, and `letters` in any other leaf, are
    // still refused.
    for src in [
        "text \"x\" { box {} }",
        // `letters` is a leaf too: its props apply to each letter, and a
        // child would draw nothing (letters-placement).
        "text \"x\" { letters { box {} } }",
        "icon \"x\" { letters { y: 2 } }",
        "meter { letters { y: 2 } }",
        "image { letters { y: 2 } }",
        "input { letters { y: 2 } }",
    ] {
        let (out, map) = compile_files(&[("a.strand", format!("bar B {{\n  {src}\n}}\n"))]);
        let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
        assert!(
            codes.contains(&"check::children_not_allowed"),
            "{src}: {}",
            render(&out.diagnostics, &map, Style::Plain)
        );
    }
}

/// `check::lock_no_auth`: a lock is accepted when `auth.submit` is
/// reachable from it (a handler, a timer, a branch, a component it
/// shows) and refused when the only call is outside it.
#[test]
fn a_lock_needs_a_reachable_auth_submit() {
    let way_out = |src: &str| {
        let (out, map) = compile_files(&[("shell.strand", src.to_string())]);
        let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
        assert!(
            !out.diagnostics.iter().any(|d| d.is_error()) || codes == ["check::lock_no_auth"],
            "{}",
            render(&out.diagnostics, &map, Style::Plain)
        );
        !codes.contains(&"check::lock_no_auth")
    };
    let field = "input { type: password; text: <-> pw; on activate { auth.submit(pw) } }";
    assert!(way_out(&format!("lock {{ state pw = \"\"\n  {field} }}\n")));
    assert!(way_out(&format!(
        "state typing = false\nlock {{ state pw = \"\"\n  if typing {{ {field} }} else {{ text \"locked\" }} }}\n"
    )));
    assert!(way_out(&format!(
        "lock {{ Field }}\ncomponent Field {{ state pw = \"\"\n  {field} }}\n"
    )));
    assert!(way_out(
        "lock { every 1s { auth.submit(\"\") }; text \"x\" }\n"
    ));
    assert!(!way_out("lock { text clock.format(\"%H:%M\") }\n"));
    assert!(!way_out(
        "lock { Face }\ncomponent Face { text \"x\" }\nbar Top { on key(k) { auth.submit(k.name) }; text \"b\" }\n"
    ));
}

/// (m4-audit) A popup or tooltip never opens on a lock surface, so an
/// `auth.submit` inside one is no way out (`check::lock_no_auth`), and
/// each is the warning `check::lock_popup`, in the lock or in a component
/// it shows.
#[test]
fn a_popup_in_a_lock_is_no_way_out() {
    let field = "input { type: password; text: <-> s; on activate { auth.submit(s) } }";
    let codes = |src: String| {
        let (out, _) = compile_files(&[("shell.strand", src)]);
        let mut codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
        codes.retain(|c| c.starts_with("check::lock"));
        codes.sort();
        codes
    };
    assert_eq!(
        codes(format!(
            "lock {{ state ask = false\n  state s = \"\"\n  box {{ on click {{ ask = true }}; text \"x\" }}\n  popup {{ open: <-> ask; {field} }} }}\n"
        )),
        ["check::lock_no_auth", "check::lock_popup"]
    );
    assert_eq!(
        codes(format!(
            "lock {{ Face }}\ncomponent Face {{ state s = \"\"\n  box {{ text \"x\"; tooltip {{ {field} }} }} }}\n"
        )),
        ["check::lock_no_auth", "check::lock_popup"]
    );
    // A field beside the popup is a way out; the popup still warns.
    assert_eq!(
        codes(format!(
            "lock {{ state s = \"\"\n  {field}\n  popup {{ text \"hint\" }} }}\n"
        )),
        ["check::lock_popup"]
    );
}

/// (m4-audit) `check::lock_no_auth`'s suggested field compiles, gives the
/// lock its way out, and does not send an empty password: with
/// pam_faillock each empty Return pressed to wake the screen would count
/// as a failed login.
#[test]
fn the_lock_no_auth_help_compiles_and_skips_an_empty_password() {
    let (out, _) = compile_files(&[("shell.strand", "lock { text \"x\" }\n".to_string())]);
    let help = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::lock_no_auth")
        .and_then(|d| d.help.clone())
        .unwrap();
    let field = help.split('`').nth(1).unwrap();
    assert!(
        field.contains("if secret != \"\" { auth.submit(secret) }"),
        "{field}"
    );
    let src = format!("lock {{ state secret = \"\"\n  {field} }}\n");
    let (out, map) = compile_files(&[("shell.strand", src)]);
    assert!(
        !out.diagnostics.iter().any(|d| d.is_error()),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (m4-audit) `transition:` takes design.md's masks (`wipe(left)`, `disc`,
/// `dissolve`, `pixelate`) or `none`; `crossfade`, which the schema once
/// offered and render never drew, is an error.
#[test]
fn transition_takes_the_design_masks_only() {
    for ok in ["wipe(left)", "disc", "dissolve", "pixelate", "none"] {
        let (out, _) = compile_files(&[(
            "a.strand",
            format!("bar Top {{\n  box {{ transition: {ok}; width: 10 }}\n}}\n"),
        )]);
        let errors: Vec<_> = out.diagnostics.iter().filter(|d| d.is_error()).collect();
        assert!(errors.is_empty(), "{ok}: {errors:?}");
    }
    let (out, _) = compile_files(&[(
        "a.strand",
        "bar Top {\n  box { transition: crossfade; width: 10 }\n}\n".to_string(),
    )]);
    assert!(
        out.diagnostics.iter().any(|d| d.is_error()),
        "{:?}",
        out.diagnostics
    );
}

/// (growth) `width`, `height` and `size` take `auto`, which is content
/// sizing spelled out so it can name a curve (`width: auto ~ instant`
/// snaps a content-sized surface's growth); any other keyword is an
/// error.
#[test]
fn sizes_take_auto_only_as_a_keyword() {
    for ok in [
        "width: auto",
        "height: auto ~ instant",
        "size: auto ~ $motion.bouncy",
        "width: auto ~ 200ms",
    ] {
        let (out, _) = compile_files(&[(
            "a.strand",
            format!("panel P {{\n  {ok}\n  box {{ width: 10 }}\n}}\n"),
        )]);
        let errors: Vec<_> = out.diagnostics.iter().filter(|d| d.is_error()).collect();
        assert!(errors.is_empty(), "{ok}: {errors:?}");
    }
    for bad in ["width: full", "height: none"] {
        let (out, _) = compile_files(&[(
            "a.strand",
            format!("panel P {{\n  {bad}\n  box {{ width: 10 }}\n}}\n"),
        )]);
        assert!(
            out.diagnostics.iter().any(|d| d.is_error()),
            "{bad}: {:?}",
            out.diagnostics
        );
    }
}

/// (M6) Declared actions (decisions.md m6-w2-language, the owner's
/// ruling): the program must be allowed by `permit exec`; a call is
/// checked like a function's (arity, types) and runs only in a handler;
/// the command holds texts and parameters only, the program written out;
/// a parameter's type is one an argument carries; a parameter the
/// command never passes is a warning.
#[test]
fn actions_are_checked_like_calls_and_against_permit_exec() {
    const OK: &str = "permit exec \"hyprctl\"\n\
        action dispatch(ws: int, name: text) [\"hyprctl\", \"dispatch\", \"workspace\", ws, name]\n";
    let with = |decls: &str, body: &str| codes(&format!("{decls}bar B {{ {body} }}\n"));
    assert!(with(OK, "on click { dispatch(3, \"a b\") }").is_empty());
    // Not permitted: the program by name, or no `permit exec` at all.
    assert_eq!(
        with(
            "permit exec \"swaymsg\"\naction go(ws: int) [\"hyprctl\", \"dispatch\", ws]\n",
            "on click { go(1) }"
        ),
        ["check::no_permit"]
    );
    assert_eq!(
        with(
            "action go(ws: int) [\"hyprctl\", ws]\n",
            "on click { go(1) }"
        ),
        ["check::no_permit"]
    );
    // A bare `permit exec` allows any program.
    assert!(
        with(
            "permit exec\naction go(ws: int) [\"x\", ws]\n",
            "on click { go(1) }"
        )
        .is_empty()
    );
    // Arity and types, as a function's.
    assert_eq!(with(OK, "on click { dispatch(3) }"), ["check::missing_arg"]);
    assert_eq!(
        with(OK, "on click { dispatch(3, \"a\", 4) }"),
        ["check::too_many_args"]
    );
    assert_eq!(
        with(OK, "on click { dispatch(\"3\", \"a\") }"),
        ["check::type_mismatch"]
    );
    // Only a handler runs it.
    assert_eq!(
        with(OK, "text dispatch(1, \"a\")"),
        ["check::action_in_binding"]
    );
    // The command: texts and parameters, the program written out.
    assert_eq!(
        with(
            "permit exec\naction go(p: text) [p, \"x\"]\n",
            "on click { go(\"a\") }"
        ),
        ["check::not_constant"]
    );
    assert_eq!(
        with(
            "permit exec\naction go(p: text) [\"x\", p + \"y\"]\n",
            "on click { go(\"a\") }"
        ),
        ["check::not_constant"]
    );
    assert_eq!(
        with(
            "permit exec\naction go(p: text) [\"x\", q]\n",
            "on click { go(\"a\") }"
        ),
        ["check::not_constant"]
    );
    assert_eq!(
        with(
            "permit exec\naction go(p: text) \"x\"\n",
            "on click { go(\"a\") }"
        ),
        ["syntax::expected"]
    );
    // A parameter an argument cannot carry, and one never passed.
    assert_eq!(
        with(
            "permit exec\naction go(c: color) [\"x\", c]\n",
            "on click { go(#fff) }"
        ),
        ["check::type_mismatch"]
    );
    assert_eq!(
        with(
            "permit exec\naction go(p: text?) [\"x\", p]\n",
            "on click { go(\"a\") }"
        ),
        ["check::type_mismatch"]
    );
    assert_eq!(
        with(
            "permit exec\naction go(p: text, q: int) [\"x\", p]\n",
            "on click { go(\"a\", 1) }"
        ),
        ["check::unknown_param"]
    );
    // A `from dbus` service's action calls a method; other sources have
    // none.
    let svc = "service ppd from dbus system \"net.hadess.PowerProfiles\" {\n  \
        profile: text = ActiveProfile\n  \
        action hold(profile: text, reason: text, app: text) = HoldProfile\n}\n";
    assert!(
        with(
            svc,
            "on click { ppd.hold(\"performance\", \"x\", \"strand\") }"
        )
        .is_empty()
    );
    assert_eq!(
        with(svc, "on click { ppd.hold(\"performance\") }"),
        ["check::missing_arg"]
    );
    assert_eq!(
        with(svc, "text ppd.hold(\"a\", \"b\", \"c\")"),
        ["check::action_in_binding"]
    );
    assert_eq!(
        with(
            "service h from file \"/etc/hostname\" {\n  name: text\n  action go() = Go\n}\n",
            "text h.name"
        ),
        ["check::misplaced"]
    );
}

/// The renderer has no share to take a percentage of in an inset, so one
/// there is a load error and not a prop that is quietly dropped; a corner's
/// is a share of the box.
#[test]
fn an_inset_takes_no_percentage() {
    for prop in ["pad: 9%", "pad: 9%, 0", "margin: 0, 4%"] {
        assert_eq!(
            codes(&format!("panel P {{ box {{ {prop} }} }}")),
            ["check::type_mismatch"],
            "{prop}"
        );
    }
    for prop in ["pad: 9, 0", "radius: 50%", "radius: 50%, 0"] {
        assert!(
            codes(&format!("panel P {{ box {{ {prop} }} }}")).is_empty(),
            "{prop}"
        );
    }
}

/// (M6) A `from dbus` service's actions against its object's methods: a
/// missing method (with a did-you-mean), another number of arguments, and
/// a parameter that does not convert to its argument's D-Bus type.
#[test]
fn dbus_actions_are_checked_against_introspection() {
    use strand_compiler::check::dbus::{BusMethod, BusProperty, Introspect, check};
    struct Fake;
    impl Introspect for Fake {
        fn properties(
            &self,
            _: bool,
            _: &str,
            _: &str,
        ) -> Option<Result<Vec<BusProperty>, String>> {
            Some(Ok(vec![BusProperty {
                interface: "net.hadess.PowerProfiles".into(),
                name: "ActiveProfile".into(),
                signature: "s".into(),
                writable: true,
                ..Default::default()
            }]))
        }
        fn methods(&self, _: bool, _: &str, _: &str) -> Option<Result<Vec<BusMethod>, String>> {
            let m = |name: &str, inputs: &[&str]| BusMethod {
                interface: "net.hadess.PowerProfiles".into(),
                name: name.into(),
                inputs: inputs.iter().map(|s| s.to_string()).collect(),
            };
            Some(Ok(vec![
                m("HoldProfile", &["s", "s", "s"]),
                m("ReleaseProfile", &["u"]),
            ]))
        }
    }
    let run = |actions: &str| {
        let src = format!(
            "service ppd from dbus system \"net.hadess.PowerProfiles\" {{\n  profile: text = ActiveProfile\n{actions}\n}}\nbar B {{ text \"x\" }}\n"
        );
        let (out, _) = compile_files(&[("a.strand", src)]);
        assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
        check(&out.program, &Fake)
    };
    assert!(
        run(
            "  action hold(p: text, r: text, a: text) = HoldProfile\n  action release(c: int) = ReleaseProfile"
        )
        .is_empty()
    );
    let d = run("  action hold(p: text, r: text, a: text) = HoldProfil");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].code, "check::dbus_method");
    assert_eq!(d[0].suggestions[0].replacement, "HoldProfile");
    let d = run("  action hold(p: text) = HoldProfile");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].code, "check::dbus_method");
    assert!(
        d[0].message.contains("takes 3 arguments"),
        "{}",
        d[0].message
    );
    let d = run("  action release(c: text) = ReleaseProfile");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].code, "check::dbus_type");
    // A `float` never goes to an integer argument.
    let d = run("  action release(c: float) = ReleaseProfile");
    assert_eq!(d[0].code, "check::dbus_type", "{d:?}");
}

/// (M6) `$palette.<name>` outside templates (owner testing Gaps 10): an
/// extra is a `color` (which ones a palette has is known only when it
/// is made), `name` and `source` are `text`, `dark` a `bool`; the bare
/// group is an error, and so is reading the palette where it is made (a
/// token's value, a `use` clause).
#[test]
fn palette_extras_and_identity_check_outside_templates() {
    let bar = |body: &str| codes(&format!("bar B {{ {body} }}\n"));
    assert!(bar("box { bg: $palette.mantle }").is_empty());
    assert!(bar("box { bg: $palette.mantle ?? $accent }").is_empty());
    assert!(bar("box { bg: $palette.crust.alpha(0.5) }").is_empty());
    assert!(bar("box { bg: $palette.color.brand_primary }").is_empty());
    assert!(bar("text $palette.name").is_empty());
    assert!(bar("text $palette.dark ? \"dark\" : \"light\"").is_empty());
    assert_eq!(bar("text $palette.mantle"), ["check::type_mismatch"]);
    assert_eq!(bar("box { bg: $palette.name }"), ["check::type_mismatch"]);
    assert_eq!(bar("box { bg: $palette }"), ["check::unknown_token"]);
    assert_eq!(
        codes("tokens t { panel: $palette.mantle }\nbar B { text \"x\" }\n"),
        ["check::palette_in_tokens"]
    );
    assert_eq!(
        codes("use palette material(seed: $palette.mauve)\nbar B { text \"x\" }\n"),
        ["check::palette_in_tokens"]
    );
}

/// (M6, the owner's ruling) A config `service` named like a builtin one
/// shadows it within the config, with a warning, as a `let` or `state`
/// hiding a name does: the config's own fields are the ones read, and
/// the builtin's are not there (spec.md 4.2, decisions.md
/// m6-w2-language).
#[test]
fn a_config_service_shadows_a_builtin_one() {
    let svc = "service battery from file \"/tmp/level\" { level: int }\n";
    let (out, map) = compile_files(&[(
        "a.strand",
        format!("{svc}bar B {{ text \"{{battery.level}}\" }}\n"),
    )]);
    let codes: Vec<_> = out.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        codes,
        ["check::shadows_builtin"],
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    assert!(!out.diagnostics[0].is_error());
    assert!(
        out.diagnostics[0]
            .message
            .contains("hides the builtin service `battery`"),
        "{}",
        out.diagnostics[0].message
    );
    // The builtin's fields are hidden with it.
    let (out, map) = compile_files(&[(
        "a.strand",
        format!("{svc}bar B {{ text battery.percent }}\n"),
    )]);
    let c: Vec<_> = out.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        c,
        ["check::shadows_builtin", "check::unknown_field"],
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (builtin-shadow) A bare name that a config enum's variant shares with
/// a builtin service or value reads the builtin where nothing expects the
/// enum, as it always has (spec.md 4.2 and 14), and says so: a warning at
/// the use that names the variant and the enum's declaration. Where the
/// enum is expected, and in a field read of the service, there is one
/// reading and nothing to say (design.md's OSD: `kind = brightness`,
/// `brightness.level`). Set G's g-bar-module-swap loaded without a word
/// and failed far away at `set module battery`.
#[test]
fn a_variant_a_builtin_hides_is_named() {
    let src = "enum Module { network, battery }\nstate module = network\n\
               bar B { text module == network ? \"wifi\" : \"bat\" }\n";
    let (out, map) = compile_files(&[("bar.strand", src.to_string())]);
    let shown = render(&out.diagnostics, &map, Style::Plain);
    let codes: Vec<_> = out.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, ["check::shadows_builtin"], "{shown}");
    let d = &out.diagnostics[0];
    assert!(!d.is_error(), "{shown}");
    assert!(
        d.message
            .contains("reads the builtin service `network`, not the variant `Module.network`"),
        "{shown}"
    );
    assert!(
        shown.contains("bar.strand:2:"),
        "the use's location: {shown}"
    );
    assert!(
        shown.contains("`Module` has a variant `network`"),
        "the enum's location: {shown}"
    );
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("`Module.network`")),
        "{shown}"
    );
    // The qualified variant, an expected enum and a field read are quiet.
    for quiet in [
        "enum Module { network, battery }\nstate module = Module.network\n\
         bar B { text module == network ? network.ssid ?? \"\" : \"bat\" }\n",
        "enum Module { network, battery }\nstate module: Module = network\n\
         bar B { box { on click { module = battery } } }\n",
    ] {
        let (out, map) = compile_files(&[("bar.strand", quiet.to_string())]);
        assert!(
            out.diagnostics.is_empty(),
            "{}",
            render(&out.diagnostics, &map, Style::Plain)
        );
    }
    // A builtin value (the time signal) is named the same way.
    let (out, map) = compile_files(&[(
        "bar.strand",
        "enum Axis { t, u }\nlet a = t\nbar B { text \"x\" }\n".to_string(),
    )]);
    let shown = render(&out.diagnostics, &map, Style::Plain);
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "check::shadows_builtin"
                && d.message
                    .contains("builtin value `t`, not the variant `Axis.t`")),
        "{shown}"
    );
}

/// (builtin-name-diagnostics) A file's `state` named like a node boolean
/// is hidden by it: inside an element a bare `focused` is the element's
/// own (spec.md 6.3). Held-out set J's workspace dots wrote `state
/// focused = 1`, `when d == focused` and `on click { focused = d }`, and
/// saw only "cannot compare `float` with `bool`" and "cannot assign
/// `focused`: props are bindings". The declaration now warns, naming
/// what hides it and to rename it, and each use says it read the node's
/// boolean; the errors stay (the meaning is frozen, spec.md 14), and a
/// local of the name (read before the node's) and a `state` named
/// otherwise are quiet.
#[test]
fn a_state_named_like_a_node_boolean_is_named_where_it_is_declared() {
    let src = "state focused = 1\n\
               bar B { row { for d in [1, 2] key d { box {\n\
               when d == focused { width: 24 }\n\
               on click { focused = d } } } } }\n";
    let (out, map) = compile_files(&[("bar.strand", src.to_string())]);
    let shown = render(&out.diagnostics, &map, Style::Plain);
    assert!(out.errors() > 0, "the uses still fail: {shown}");
    let decl = out
        .diagnostics
        .iter()
        .find(|d| {
            d.message
                .contains("is hidden by the node boolean `focused`")
        })
        .unwrap_or_else(|| panic!("a warning at the declaration: {shown}"));
    assert!(
        !decl.is_error() && decl.code == "check::shadows_builtin",
        "{shown}"
    );
    assert!(
        shown.contains("bar.strand:1:7"),
        "at the declaration: {shown}"
    );
    assert!(
        decl.help
            .as_deref()
            .is_some_and(|h| h.contains("rename the `state`")),
        "{shown}"
    );
    let uses = out
        .diagnostics
        .iter()
        .filter(|d| {
            !d.is_error()
                && d.message
                    .contains("`focused` here is the enclosing element's own boolean, not the `state focused`")
        })
        .count();
    assert_eq!(uses, 2, "each use: {shown}");
    assert!(shown.contains("the `state` it does not read"), "{shown}");
    // `let` too; a `for` binding and a parameter are read before the
    // node's names, and a `state` named otherwise is the plain case.
    for (src, warns) in [
        ("let hover = 2\nbar B { text \"x\" }\n", true),
        (
            "bar B { row { for selected in [1, 2] key selected { text \"{selected}\" } } }\n",
            false,
        ),
        (
            "component Tab(selected: bool) { box { opacity: selected ? 1 : 0.5 } }\n\
             bar B { Tab true }\n",
            false,
        ),
        (
            "state focused_ws = 1\nbar B { row { for d in [1, 2] key d { box {\n\
             when d == focused_ws { width: 24 }\non click { focused_ws = d } } } } }\n",
            false,
        ),
    ] {
        let (out, map) = compile_files(&[("bar.strand", src.to_string())]);
        let shown = render(&out.diagnostics, &map, Style::Plain);
        assert_eq!(out.errors(), 0, "{src}: {shown}");
        let warned = out
            .diagnostics
            .iter()
            .any(|d| d.message.contains("hidden by the node boolean"));
        assert_eq!(warned, warns, "{src}: {shown}");
        if !warns {
            assert!(out.diagnostics.is_empty(), "{src}: {shown}");
        }
    }
}

/// (M6) A literal list of whole numbers is `[int]` where it is looped
/// over, so its items pass to an `int` parameter, as a bar's workspace
/// buttons pass them to `workspaces.focus` (owner testing Gaps 12).
#[test]
fn a_looped_whole_number_list_gives_ints() {
    let src = "fn pick(n: int) -> int { n }\n\
        let ids = [1, 2, 3]\n\
        bar B {\n  \
        for w in [1, 2, 3] key w { text join(\" \", pick(w)) }\n  \
        for w in ids key w { text join(\" \", pick(w)) }\n  \
        row { for w in [4, 5] key w { box { on click { let k = pick(w) } } } }\n}\n";
    let (out, map) = compile_files(&[("a.strand", src.to_string())]);
    assert!(
        out.diagnostics.iter().all(|d| !d.is_error()),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (M6 wave 2 integration) A looped literal list of whole numbers
/// switches workspaces: its items are `int`s (m6-w2-language), which
/// `workspaces.focus(target: int | text)` takes (m6-w2-services), so a
/// bar's persistent workspace buttons need no conversion; a looped list
/// of names is the text arm.
#[test]
fn a_looped_whole_number_list_focuses_workspaces() {
    let src = "bar B {\n  \
        for w in [1, 2, 3] key w { text \"{w}\" { on click { workspaces.focus(w) } } }\n  \
        for n in [\"web\", \"mail\"] key n { text n { on click { workspaces.focus(n) } } }\n}\n";
    let (out, map) = compile_files(&[("a.strand", src.to_string())]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (M6, owner testing Gaps 8) A handler or `id:` on a component call is
/// about its root element: checked against that element's events, and
/// a load error naming the fix where the component's tree is not one
/// element.
#[test]
fn handlers_on_a_call_are_its_root_elements() {
    let comps = "component Chip { box { text \"a\" } }\n\
        component Two { box {}\n  box {} }\n";
    let ok = codes(&format!(
        "{comps}state n = 0\nbar B {{ Chip {{ id: c; on click {{ n += 1 }}; on scroll(dy) {{ n += 1 }} }}\n  text \"{{c.hover}}\" }}\n"
    ));
    assert!(ok.is_empty(), "{ok:?}");
    let bad = codes(&format!("{comps}bar B {{ Chip {{ on clack {{ }} }} }}\n"));
    assert_eq!(bad, ["check::unknown_event"]);
    let two = codes(&format!("{comps}bar B {{ Two {{ on click {{ }} }} }}\n"));
    assert_eq!(two, ["check::misplaced"]);
    let two_id = codes(&format!("{comps}bar B {{ Two {{ id: t }} }}\n"));
    assert_eq!(two_id, ["check::misplaced"]);
}

/// (M6, owner testing Gaps 7) A component reads `screen`, the screen of
/// the bar it is in; a call of one where no bar is (a `panel`) is a load
/// error at the call, through components that call it too. A
/// `screen` declared at the top level or as a parameter is the one read.
#[test]
fn a_components_screen_comes_from_its_bar() {
    let comps = "component Name { text screen.name }\ncomponent Line { row { Name } }\n";
    let ok = codes(&format!("{comps}bar B {{ Line }}\n"));
    assert!(ok.is_empty(), "{ok:?}");
    let panel = codes(&format!("{comps}panel P {{ Line }}\n"));
    assert_eq!(panel, ["check::no_screen"]);
    // Never called: nothing to pass, nothing to report.
    assert!(codes(comps).is_empty());
    // A parameter named `screen` is the one read, and callers pass it.
    let param = codes("component Name(screen: text) { text screen }\npanel P { Name \"x\" }\n");
    assert!(param.is_empty(), "{param:?}");
    // A top-level `screen` is never hidden by a component's.
    let top = codes("let screen = \"x\"\ncomponent Name { text screen }\npanel P { Name }\n");
    assert!(top.is_empty(), "{top:?}");
}

/// (M6, the review of Gaps 12) Programs that loaded before whole-number
/// lists kept their `int`s through `for`, `?:` and `match` still load: a
/// declaration whose value is a whole number widens to `float` when a
/// fraction is written to it, as a literal-initialised one does, and a
/// fraction pushed or inserted into a whole-number list widens the list.
#[test]
fn whole_number_values_widen_where_fractions_are_written() {
    let cases = [
        // A `state` from a `for` binding over a whole-number literal.
        "bar B {\n  row {\n    for w in [1, 2, 3] key w {\n      state size = w\n      \
         text join(\" \", size) { on click { size = size / 2 } }\n    }\n  }\n}\n",
        // An inferred parameter from such a binding.
        "component Dot(n) {\n  state r = n\n  text join(\" \", r) { on click { r += 0.5 } }\n}\n\
         bar B { row { for x in [4, 8] key x { Dot x } } }\n",
        // A whole-number list through `?:`, then a fraction pushed.
        "state big = true\nstate marks = big ? [10, 20] : []\n\
         bar B { text \"m\" { on click { marks.push(2.5) } } }\n",
        // An item of a whole-number `let`, then a fraction written.
        "state wide = true\nlet sizes = wide ? [20, 30] : [10, 20]\nstate cur = sizes[0]\n\
         bar B { text \"c\" { on click { cur = cur * 1.5 } } }\n",
        // `insert` too, into a literal-initialised list.
        "state xs = [1, 2]\nbar B { text \"x\" { on click { xs.insert(0, 0.5) } } }\n",
    ];
    for src in cases {
        let (out, map) = compile_files(&[("a.strand", src.to_string())]);
        assert!(
            out.diagnostics.iter().all(|d| !d.is_error()),
            "{src}\n{}",
            render(&out.diagnostics, &map, Style::Plain)
        );
    }
    // Widened, each is a `float` everywhere it is read.
    let c = codes(
        "fn f(n: int) -> int { n }\nstate xs = [1, 2]\n\
         bar B { text \"x\" { on click { xs.push(0.5); let k = f(xs[0]) } } }\n",
    );
    assert_eq!(c, ["check::type_mismatch"]);
}

/// (M6, the review of Gaps 7) A component's own `screen` is found only
/// where the name is otherwise unknown: an enum variant named `screen`
/// is still the one a component reads, and the component takes no
/// `screen` for it.
#[test]
fn a_screen_variant_wins_over_a_components_screen() {
    let src = "enum Shot { screen, window }\nstate s = Shot.window\n\
        component Pick { text \"x\" { on click { let k = screen; s = k } } }\n\
        panel P { Pick }\n";
    let c = codes(src);
    assert!(c.is_empty(), "{c:?}");
}

/// (M6, the review of the owner's ruling) `on notifications.received`
/// with a config `service notifications` is about the config's service:
/// an event it does not declare is a load error, not the builtin's event.
#[test]
fn a_config_services_events_shadow_the_builtins() {
    let c = codes(
        "service notifications from file \"/tmp/b.json\" { level: int }\n\
         bar B { text \"x\" { on notifications.received(n) { } } }\n",
    );
    assert!(c.contains(&"check::unknown_event"), "{c:?}");
}

/// (M6, the review of the owner's ruling) A service whose properties
/// were read but whose methods could not be is warned about, as an
/// unread service is: its actions were not checked.
#[test]
fn unread_methods_leave_actions_unchecked_with_a_warning() {
    use strand_compiler::check::dbus::{BusMethod, BusProperty, Introspect, check};
    struct NoMethods;
    impl Introspect for NoMethods {
        fn properties(
            &self,
            _: bool,
            _: &str,
            _: &str,
        ) -> Option<Result<Vec<BusProperty>, String>> {
            Some(Ok(vec![BusProperty {
                interface: "net.hadess.PowerProfiles".into(),
                name: "ActiveProfile".into(),
                signature: "s".into(),
                writable: true,
                ..Default::default()
            }]))
        }
        fn methods(&self, _: bool, _: &str, _: &str) -> Option<Result<Vec<BusMethod>, String>> {
            Some(Err("timed out".into()))
        }
    }
    let src = "service ppd from dbus system \"net.hadess.PowerProfiles\" {\n  profile: text = ActiveProfile\n  action hold(p: text) = HoldProfile\n}\nbar B { text \"x\" }\n".to_string();
    let (out, _) = compile_files(&[("a.strand", src)]);
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
    let d = check(&out.program, &NoMethods);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].code, "check::dbus_unchecked");
    assert!(d[0].message.contains("timed out"), "{}", d[0].message);
}

/// (action-coalesced) A declared action without a result runs once at
/// a time, a call while it runs replacing the one waiting (spec.md 5.7):
/// called for each item of a `for`, or again after a call that runs first
/// on every path of the handler, it is a warning. Calls on exclusive
/// branches, one call per handler, a `-> text` action awaited in a loop
/// and a builtin service action in a loop are silent.
#[test]
fn an_action_without_a_result_called_together_is_warned_about() {
    let head = "permit exec \"notify-send\", \"qalc\"\n\
        action notify(m: text) [\"notify-send\", m]\n\
        action calc(q: text) -> text [\"qalc\", \"-t\", q]\n\
        state xs = [\"a\", \"b\"]\n";
    let warned = |body: &str| {
        let (out, _) = compile_files(&[("a.strand", format!("{head}{body}"))]);
        let d: Vec<_> = out
            .diagnostics
            .iter()
            .filter(|d| d.code != "check::unused")
            .collect();
        assert!(
            d.iter().all(|d| d.code == "check::action_coalesced"),
            "{body}: {:?}",
            d.iter().map(|d| (d.code, &d.message)).collect::<Vec<_>>()
        );
        d.len()
    };
    assert_eq!(
        warned("bar B { text \"x\" { on click { for x in xs key x { notify(x) } } } }\n"),
        1,
        "in a loop"
    );
    assert_eq!(
        warned(
            "bar B { text \"x\" { on click { notify(\"a\")\n if xs.count(x => true) > 1 { notify(\"b\") } } } }\n"
        ),
        1,
        "again, in a block inside"
    );
    assert_eq!(
        warned(
            "bar B { text \"x\" { on click { notify(\"a\")\n notify(\"b\")\n notify(\"c\") } } }\n"
        ),
        2,
        "the second and the third"
    );
    for silent in [
        "bar B { text \"x\" { on click { if xs.count(x => true) > 1 { notify(\"a\") } else { notify(\"b\") } } } }\n",
        "bar B { text \"x\" { on click { notify(\"a\") } }\n text \"y\" { on click { notify(\"b\") } } }\n",
        "bar B { state r = \"\"\n text r { on click { for x in xs key x { r = await calc(x) } } } }\n",
        "bar B { text \"x\" { on click { for p in media.players key p.id { p.select() } } } }\n",
    ] {
        assert_eq!(warned(silent), 0, "{silent}");
    }
    let (out, _) = compile_files(&[(
        "a.strand",
        format!(
            "{head}bar B {{ text \"x\" {{ on click {{ for x in xs key x {{ notify(x) }} }} }} }}\n"
        ),
    )]);
    let d = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::action_coalesced")
        .unwrap();
    assert!(
        d.message.contains("`notify` has no result"),
        "{}",
        d.message
    );
    let help = d.help.as_deref().unwrap_or("");
    assert!(help.contains("-> text") && help.contains("await"), "{help}");
    // (proc-list) One call with every item.
    assert!(help.contains("(items: [text])"), "{help}");
}

/// (dbus-unfollowed) A field bound to a property annotated
/// `EmitsChangedSignal=false` (logind's `Docked`) is a warning naming
/// the field, with a way out; a `const` property, one signalled with
/// `invalidates` and one with no annotation are silent.
#[test]
fn a_property_that_never_signals_is_warned_about() {
    use strand_compiler::check::dbus::{BusProperty, Emits, Introspect, check};
    struct Logind;
    impl Introspect for Logind {
        fn properties(
            &self,
            system: bool,
            name: &str,
            _: &str,
        ) -> Option<Result<Vec<BusProperty>, String>> {
            assert!(system);
            assert_eq!(name, "org.freedesktop.login1");
            let prop = |name: &str, sig: &str, emits: Emits| BusProperty {
                interface: "org.freedesktop.login1.Manager".into(),
                name: name.into(),
                signature: sig.into(),
                writable: false,
                emits,
            };
            Some(Ok(vec![
                prop("Docked", "b", Emits::False),
                prop("HandleLidSwitch", "s", Emits::Const),
                prop("PreparingForSleep", "b", Emits::Invalidates),
                prop("IdleHint", "b", Emits::True),
            ]))
        }
    }
    let run = |fields: &str| {
        let src = format!(
            "service login from dbus system \"org.freedesktop.login1\" \"/org/freedesktop/login1\" {{ {fields} }}\nbar B {{ text \"x\" }}\n"
        );
        let (out, _) = compile_files(&[("a.strand", src)]);
        assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
        check(&out.program, &Logind)
    };
    let d = run("docked: bool = Docked; idle: bool = IdleHint");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].code, "check::dbus_unfollowed");
    assert!(!d[0].is_error(), "a warning: the config still loads");
    assert_eq!(
        d[0].message,
        "`org.freedesktop.login1`'s `Docked` sends no change signal: `login.docked` keeps the value it read at start"
    );
    assert!(
        d[0].help
            .as_deref()
            .is_some_and(|h| h.contains("from poll")),
        "{:?}",
        d[0].help
    );
    assert!(
        run(
            "lid: text = HandleLidSwitch; sleeping: bool = PreparingForSleep; idle: bool = IdleHint"
        )
        .is_empty()
    );
}

/// (M6, the review of the owner's ruling) A command `permit exec` does
/// not allow keeps no argv (nothing could run it, whatever the loader
/// does with errors), and a parameter right after a shell's `-c` (alone
/// or among short options) is warned about: the shell runs it as a
/// script. A parameter after the script (`$1`) is not.
#[test]
fn refused_commands_keep_no_argv_and_shell_scripts_are_warned_about() {
    let argv = |src: &str| {
        let (out, _) = compile_files(&[("a.strand", src.to_string())]);
        let a = out
            .program
            .files
            .iter()
            .flat_map(|f| &f.items)
            .find_map(|i| match i {
                strand_compiler::hir::Item::Action(a) => Some(a.argv.len()),
                _ => None,
            });
        (
            a,
            out.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
        )
    };
    let (n, c) = argv(
        "permit exec \"swaymsg\"\naction go(ws: int) [\"hyprctl\", ws]\nbar B { text \"x\" }\n",
    );
    assert_eq!((n, c), (Some(0), vec!["check::no_permit"]));
    for cmd in [
        "[\"sh\", \"-c\", s]",
        "[\"/bin/bash\", \"-ec\", s]",
        "[\"dash\", \"-c\", s, \"x\"]",
    ] {
        let (n, c) = argv(&format!(
            "permit exec\naction go(s: text) {cmd}\nbar B {{ text \"x\" }}\n"
        ));
        assert_eq!(c, ["check::shell_script"], "{cmd}");
        assert!(n.unwrap_or(0) > 0, "still runs: {cmd}");
    }
    for cmd in [
        "[\"sh\", \"-c\", \"echo \\\"$1\\\"\", \"sh\", s]",
        "[\"hyprctl\", \"-c\", s]",
        "[\"sh\", \"--\", s]",
    ] {
        let (_, c) = argv(&format!(
            "permit exec\naction go(s: text) {cmd}\nbar B {{ text \"x\" }}\n"
        ));
        assert!(c.is_empty(), "{cmd}: {c:?}");
    }
}

/// (M6, the owner's ruling of 2026-10-14) Two files may each declare a
/// component, type, enum and `fn` of one name. The files `a` and `b`
/// below give each kind a different shape, so a use resolved to the
/// wrong declaration is a type error.
const SAME_A: &str = "component Row(n: int) { text \"a\" }\n\
    type Item { a: int }\n\
    enum Kind { x, y }\n\
    fn f() -> int { 1 }\n\
    let item = Item(a: 1)\n\
    state kind = Kind.x\n\
    let n: int = f()\n\
    bar A { Row 3 }\n";
const SAME_B: &str = "component Row(s: text) { text s }\n\
    type Item { b: text }\n\
    enum Kind { p, q }\n\
    fn f() -> text { \"b\" }\n\
    let item = Item(b: \"s\")\n\
    state kind = Kind.p\n\
    let label: text = f()\n\
    panel P { Row \"s\" }\n";

fn same_named(c: &str) -> (Compiled, SourceMap) {
    compile_files(&[
        ("a.strand", SAME_A.to_string()),
        ("b.strand", SAME_B.to_string()),
        ("c.strand", c.to_string()),
    ])
}

/// Rule 1: a file that declares a name and uses it gets its own, for
/// each kind; rule 2: a name only one file declares is the one every
/// other file gets, as before.
#[test]
fn a_file_uses_its_own_declaration_of_a_shared_name() {
    let (out, map) = same_named("let only = solo()\nfn solo() -> int { 2 }\n");
    let errs: Vec<_> = out.diagnostics.iter().filter(|d| d.is_error()).collect();
    assert!(
        errs.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    // Rule 2: `Unique`, declared in `a` alone, is read from `c`.
    let (out, map) = compile_files(&[
        (
            "a.strand",
            "component Unique { text \"u\" }\ntype Pair { x: int }\n".to_string(),
        ),
        (
            "c.strand",
            "let p = Pair(x: 1)\nbar C { Unique }\n".to_string(),
        ),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    // Each use refers to its own file's declaration.
    let (out, _) = same_named("");
    for file in ["a.strand", "b.strand"] {
        let id = map_id(&out, file);
        for r in out.program.refs.iter().filter(|r| r.file == id) {
            if let Target::Def(d) = r.target {
                let def = out.program.def(d);
                if ["Row", "Item", "Kind", "f"].contains(&def.name.as_str()) {
                    assert_eq!(
                        def.file, id,
                        "{file}: `{}` read from another file",
                        def.name
                    );
                }
            }
        }
    }
}

fn map_id(out: &Compiled, file: &str) -> strand_compiler::source::FileId {
    out.program
        .files
        .iter()
        .find(|f| format!("{}.strand", f.name) == file)
        .unwrap()
        .file
}

/// Rule 3: a bare use in a file without its own, with two declarations
/// elsewhere, is `check::ambiguous_name` at the use, for each kind; the
/// error names both files and offers both qualified forms.
#[test]
fn a_bare_use_of_a_name_two_other_files_declare_is_ambiguous() {
    for (c, at) in [
        ("bar C { Row 3 }\n", "Row 3"),
        ("let i = Item(a: 1)\n", "Item(a"),
        ("let i: Item? = null\n", "Item? "),
        ("state k = Kind.x\n", "Kind.x"),
        ("let n = f()\n", "f()"),
        (
            "fn g(k: Kind) -> int { match k { Kind.x => 1, _ => 2 } }\n",
            "Kind)",
        ),
    ] {
        let (out, map) = same_named(c);
        let amb: Vec<_> = out
            .diagnostics
            .iter()
            .filter(|d| d.code == "check::ambiguous_name")
            .collect();
        assert!(
            !amb.is_empty(),
            "{c}: {}",
            render(&out.diagnostics, &map, Style::Plain)
        );
        let d = amb[0];
        let name = &at[..at
            .find(|ch: char| !ch.is_alphanumeric())
            .unwrap_or(at.len())];
        assert_eq!(
            d.message,
            format!(
                "`{name}` is declared in 2 files, `a.strand` and `b.strand`, and not in this one"
            ),
            "{c}"
        );
        let span = d.primary_span().unwrap();
        assert_eq!(&c[span.start as usize..span.end as usize], name, "{c}");
        let fixes: Vec<&str> = d
            .suggestions
            .iter()
            .map(|s| s.replacement.as_str())
            .collect();
        assert_eq!(fixes, [format!("a.{name}"), format!("b.{name}")], "{c}");
        assert_eq!(
            d.help.as_deref(),
            Some(
                format!(
                    "name the file it comes from: `a.{name}` or `b.{name}` (or declare `{name}` in this file, which then uses its own)"
                )
                .as_str()
            ),
            "{c}"
        );
        // Each declaring file is a secondary label.
        assert_eq!(d.labels.iter().filter(|l| !l.primary).count(), 2, "{c}");
    }
}

/// `file.Name` names the declaration of that file everywhere a bare
/// name stands: a component call (bare, with an argument, with a
/// block), a type in an annotation, a constructor, an enum's variant in
/// a value and a pattern, an enum as a type, and a `fn` call.
#[test]
fn qualified_names_reach_one_files_declaration() {
    let c = "let i = b.Item(b: \"x\")\n\
        let j: a.Item = a.Item(a: 2)\n\
        state k: a.Kind = a.Kind.y\n\
        let kb = b.Kind.q\n\
        let n: int = a.f()\n\
        let label: text = b.f()\n\
        let m = match k { a.Kind.x => 1, a.Kind.y => 2 }\n\
        fn g(k: a.Kind) -> a.Kind { k }\n\
        bar C {\n  row {\n    a.Row 3\n    b.Row \"s\" { on click { } }\n  }\n}\n";
    let (out, map) = same_named(c);
    assert!(
        out.diagnostics.iter().all(|d| !d.is_error()),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    // A file that declares no such name, and a name no file has.
    let (out, _) = same_named("bar C { a.Rwo 3 }\n");
    let d = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::unknown_name")
        .unwrap();
    assert_eq!(d.message, "`a.strand` declares no `Rwo`");
    assert_eq!(d.suggestions[0].replacement, "Row");
    let (out, _) = same_named("bar C { zz.Row 3 }\n");
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.message == "no file `zz.strand` in this config"),
        "{:?}",
        out.diagnostics
    );
    // Types and enums named in two files are shown qualified.
    let (out, _) = same_named("let i: a.Item = b.Item(b: \"x\")\n");
    let d = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::type_mismatch")
        .unwrap();
    assert!(
        d.message.contains("a.Item") && d.message.contains("b.Item"),
        "{}",
        d.message
    );
}

/// A file whose name is not an identifier cannot be named in
/// `file.Name`: the ambiguity's fix offers only the other file and says
/// to rename it.
#[test]
fn an_ambiguous_names_fix_needs_identifier_file_names() {
    let (out, _) = compile_files(&[
        (
            "my-row.strand",
            "component Row { text \"m\" }\n".to_string(),
        ),
        ("b.strand", "component Row { text \"b\" }\n".to_string()),
        ("c.strand", "bar C { Row }\n".to_string()),
    ]);
    let d = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::ambiguous_name")
        .unwrap();
    let fixes: Vec<&str> = d
        .suggestions
        .iter()
        .map(|s| s.replacement.as_str())
        .collect();
    assert_eq!(fixes, ["b.Row"]);
    assert!(
        d.help
            .as_deref()
            .unwrap()
            .contains("rename `my-row.strand` to an identifier"),
        "{:?}",
        d.help
    );
    // (Review minor 8) Nor does the note offer `my-row.Row`.
    let notes = strand_compiler::check::names::notes(&out.program);
    assert_eq!(notes.len(), 2);
    for n in &notes {
        let help = n.help.as_deref().unwrap();
        assert!(
            !help.contains("my-row.Row") && help.contains("rename `my-row.strand`"),
            "{help}"
        );
    }
}

/// `check::same_name`: a note (never an error or a warning) at every
/// declaration of a name declared in more than one file, listing the
/// other files and saying how a use resolves; none for a unique name,
/// and none in a load's diagnostics.
#[test]
fn a_shared_name_is_a_note_at_each_declaration() {
    let (out, _) = same_named("");
    assert!(
        out.diagnostics.iter().all(|d| d.code != "check::same_name"),
        "a load never reports it"
    );
    let notes = strand_compiler::check::names::notes(&out.program);
    assert_eq!(notes.len(), 8, "{notes:?}");
    assert!(
        notes
            .iter()
            .all(|n| n.severity == strand_compiler::Severity::Note)
    );
    let a = map_id(&out, "a.strand");
    let row: Vec<_> = notes
        .iter()
        .filter(|n| n.message == "`Row` is also declared in `b.strand`")
        .collect();
    assert_eq!(row.len(), 1, "{notes:?}");
    assert_eq!(row[0].primary().unwrap().file, a);
    assert_eq!(
        row[0].help.as_deref(),
        Some(
            "not a problem: a file that declares `Row` uses its own; a file without one uses \
             the only declaration elsewhere, and where two or more other files declare it, a \
             bare `Row` is an error there: name the file it comes from: `a.Row` or `b.Row`"
        )
    );
    assert!(
        notes
            .iter()
            .any(|n| n.message == "`Row` is also declared in `a.strand`")
    );
    // A name in one file only: no note.
    let (out, _) = compile_files(&[("a.strand", "component Row { text \"a\" }\n".to_string())]);
    assert!(strand_compiler::check::names::notes(&out.program).is_empty());
}

/// Surfaces and services keep one name across the config, and no kind
/// may share a name within one file or with a surface or service.
#[test]
fn surfaces_and_services_stay_unique() {
    for (a, b) in [
        ("bar Top { text \"a\" }\n", "bar Top { text \"b\" }\n"),
        (
            "service s from file \"/tmp/a.json\" { n: int }\n",
            "service s from file \"/tmp/b.json\" { n: int }\n",
        ),
        ("component Top { text \"a\" }\n", "bar Top { text \"b\" }\n"),
        ("bar Top { text \"a\" }\n", "component Top { text \"b\" }\n"),
        (
            "action go() [\"true\"]\npermit exec\n",
            "action go() [\"true\"]\n",
        ),
    ] {
        let (out, _) = compile_files(&[("a.strand", a.to_string()), ("b.strand", b.to_string())]);
        let c: Vec<_> = out.diagnostics.iter().map(|d| d.code).collect();
        assert!(c.contains(&"check::redeclared"), "{a} / {b}: {c:?}");
    }
    let c = codes("component Row { text \"a\" }\ncomponent Row { text \"b\" }\n");
    assert_eq!(c, ["check::redeclared"]);
}

fn codes_of(out: &Compiled) -> Vec<&'static str> {
    out.diagnostics.iter().map(|d| d.code).collect()
}

/// (Review blocker 1) An ambiguous use is one error and types as an
/// error, inside an overloaded builtin's arguments too (each overload
/// tried checks it again), with no declaration standing in: no cascade
/// of field errors against the first file's.
#[test]
fn an_ambiguous_use_is_one_error_even_in_overloaded_calls() {
    let two = |c: &str| {
        compile_files(&[
            (
                "a.strand",
                "fn f() -> color { $accent }\ntype Item { a: int }\n".to_string(),
            ),
            (
                "b.strand",
                "fn f() -> color { $fg }\ntype Item { b: text }\n".to_string(),
            ),
            ("c.strand", c.to_string()),
        ])
    };
    for c in [
        "let p = radial(f(), $fg)\n",
        "let m = material(f())\n",
        "let i = Item(b: \"x\")\n",
        "let i = Item(a: 1)\nlet n = i.zzz\n",
    ] {
        let (out, map) = two(c);
        assert_eq!(
            codes_of(&out),
            ["check::ambiguous_name"],
            "{c}{}",
            render(&out.diagnostics, &map, Style::Plain)
        );
    }
    // Qualified, each call checks against its file's declaration.
    let (out, map) = two("let p = radial(a.f(), $fg)\nlet i = b.Item(b: \"x\")\n");
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (Review major 3) The rules choose among the declarations a position
/// accepts, and fall through to the builtins when none does.
#[test]
fn the_rules_count_only_what_a_position_accepts() {
    // Two `component Workspace`s never hide the builtin type.
    let ws = "component Workspace { text \"w\" }\n";
    let (out, map) = compile_files(&[
        ("a.strand", ws.to_string()),
        ("b.strand", ws.to_string()),
        (
            "c.strand",
            "fn label(w: Workspace) -> text { w.name }\nbar C { a.Workspace }\n".to_string(),
        ),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    // A `type Item` in one file and a `component Item` in another: a
    // type position reads the type, an element the component.
    let (out, map) = compile_files(&[
        ("a.strand", "type Item { n: int }\n".to_string()),
        ("b.strand", "component Item { text \"i\" }\n".to_string()),
        (
            "c.strand",
            "let x: Item? = null\nlet y = Item(n: 2)\nbar C { Item }\n".to_string(),
        ),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    // In `b`, whose own `Item` is a component, a type is still `a`'s.
    let (out, map) = compile_files(&[
        ("a.strand", "type Item { n: int }\n".to_string()),
        (
            "b.strand",
            "component Item { text \"i\" }\nlet x: Item? = null\nbar B { Item }\n".to_string(),
        ),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    // Two enums named like a builtin enum hide it; two components do
    // not.
    let (out, map) = compile_files(&[
        ("a.strand", "component Edge { text \"e\" }\n".to_string()),
        ("b.strand", "component Edge { text \"f\" }\n".to_string()),
        ("c.strand", "bar P { edge: Edge.top }\n".to_string()),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (Review minor 10) A file named like a builtin type is never read as
/// `file.Name`: `Edge.top` stays the builtin enum's variant even when
/// `Edge.strand` declares a `fn top`.
#[test]
fn a_file_named_like_a_builtin_type_is_not_a_qualifier() {
    let (out, map) = compile_files(&[
        ("Edge.strand", "fn top() -> int { 1 }\n".to_string()),
        ("c.strand", "bar P { edge: Edge.top }\n".to_string()),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// A qualified variant pattern (`Look.dark`, `k.Look.dark`) against a
/// scrutinee that is not that enum is the mismatch the bare `dark` is,
/// in an expression, a statement and a tree `match`; against `Look?` it
/// still matches.
#[test]
fn a_qualified_variant_against_a_non_enum_is_a_mismatch() {
    for (scrutinee, arm) in [
        ("\"dark\"", "Look.dark"),
        ("3", "Look.dark"),
        ("true", "Look.dark"),
        ("\"dark\"", "k.Look.dark"),
    ] {
        for use_ in [
            format!("let x = match mode {{ {arm} => 1, _ => 2 }}\n"),
            format!(
                "state n = 0\nbar H {{ box {{ on click {{ match mode {{ {arm} => n = 1, _ => n = 2 }} }} }} }}\n"
            ),
            format!("bar B {{ match mode {{ {arm} => text \"a\", _ => text \"b\" }} }}\n"),
        ] {
            let mut files = vec![("a.strand", format!("state mode = {scrutinee}\n{use_}"))];
            let look = "enum Look { dark, light }\n".to_string();
            if arm.starts_with("k.") {
                files.push(("k.strand", look));
            } else {
                files[0].1.insert_str(0, &look);
            }
            let (out, map) = compile_files(&files);
            let shown = render(&out.diagnostics, &map, Style::Plain);
            assert_eq!(
                codes_of(&out),
                ["check::type_mismatch"],
                "{}{shown}",
                files[0].1
            );
            assert!(shown.contains("not `Look`"), "{shown}");
        }
    }
    let (out, map) = compile_files(&[(
        "a.strand",
        "enum Look { dark, light }\nstate mode: Look? = null\n\
         let x = match mode { Look.dark => 1, _ => 2 }\n"
            .to_string(),
    )]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (Review minor 11) A qualifier that is a name in scope, a service or
/// a value keeps the parser's "statement in a tree" error, never "no
/// file".
#[test]
fn a_qualifier_in_scope_is_a_statement_in_a_tree() {
    for c in [
        "state n = 1\nbar C { n.expire 3 }\n",
        "bar C { battery.percent 3 }\n",
        "component K(w: int) { w.x 2 }\n",
    ] {
        let (out, map) = compile_files(&[("c.strand", c.to_string())]);
        let d = out
            .diagnostics
            .iter()
            .find(|d| d.code == "syntax::expected")
            .unwrap_or_else(|| panic!("{c}{}", render(&out.diagnostics, &map, Style::Plain)));
        assert_eq!(
            d.message,
            "expected `;` or a line break after this element, found `.`"
        );
        assert_eq!(
            d.help.as_deref(),
            Some("statements go inside a handler: `on click { … }`")
        );
        assert!(
            out.diagnostics
                .iter()
                .all(|d| d.code != "check::unknown_name"),
            "{c}"
        );
    }
}

/// (Review major 4) `$Row.gap` and a set's `override Row.gap` of a
/// component more than one file declares follow rules 1 and 2 over the
/// `Row`s with `tokens { }`: a component reads its own; a theme reads
/// the only one with tokens; with two, a read must write `$a.Row.gap`,
/// and the error says so.
#[test]
fn shared_components_tokens_follow_the_rules() {
    let row = |gap: &str| {
        format!("component Row tokens {{ gap: {gap} }} {{\n  row {{ gap: $Row.gap }}\n}}\n")
    };
    // Each `Row` reads its own; a qualified read names one.
    let (out, map) = compile_files(&[
        ("a.strand", format!("{}bar A {{ Row }}\n", row("4px"))),
        ("b.strand", format!("{}bar B {{ Row }}\n", row("8px"))),
        (
            "c.strand",
            "tokens t { override a.Row.gap: 2px }\nuse tokens t\nbar C { row { gap: $b.Row.gap } }\n"
                .to_string(),
        ),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    // A bare read, and a bare override, in a file without a `Row`: an
    // error naming both, with the qualified paths as fixes.
    let (out, _) = compile_files(&[
        ("a.strand", row("4px")),
        ("b.strand", row("8px")),
        (
            "c.strand",
            "bar C { row { gap: $Row.gap } }\ntokens t { override Row.gap: 2px }\n".to_string(),
        ),
    ]);
    let amb: Vec<_> = out
        .diagnostics
        .iter()
        .filter(|d| d.code == "check::ambiguous_name")
        .collect();
    assert_eq!(amb.len(), 2, "{:?}", out.diagnostics);
    assert_eq!(
        amb[0].message,
        "`$Row.gap` is a token of the component `Row`, which 2 files declare with tokens, \
         `a.strand` and `b.strand`, and not this one"
    );
    let fixes: Vec<Vec<&str>> = amb
        .iter()
        .map(|d| {
            d.suggestions
                .iter()
                .map(|s| s.replacement.as_str())
                .collect()
        })
        .collect();
    assert!(
        fixes.contains(&vec!["$a.Row.gap", "$b.Row.gap"]),
        "{fixes:?}"
    );
    assert!(fixes.contains(&vec!["a.Row.gap", "b.Row.gap"]), "{fixes:?}");
    assert_eq!(
        out.diagnostics.len(),
        2,
        "no cascade: {:?}",
        out.diagnostics
    );
    // Only one `Row` has tokens: a bare read elsewhere is that one's.
    let (out, map) = compile_files(&[
        ("a.strand", row("4px")),
        ("b.strand", "component Row { text \"b\" }\n".to_string()),
        (
            "theme.strand",
            "tokens t { override Row.gap: 2px }\nuse tokens t\nbar C { row { gap: $Row.gap } }\n"
                .to_string(),
        ),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
}

/// (Review major 5) Two files of one stem in two directories that both
/// declare a shared name: a load error asking to rename one, and no
/// `row.Row` fix anywhere, since it could not say which.
#[test]
fn one_stem_in_two_directories_cannot_share_a_name() {
    let (out, _) = compile_files(&[
        (
            "bar/row.strand",
            "component Row { text \"a\" }\n".to_string(),
        ),
        (
            "menu/row.strand",
            "component Row { text \"b\" }\n".to_string(),
        ),
        ("c.strand", "bar C { Row }\n".to_string()),
    ]);
    let d = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::file_name")
        .unwrap_or_else(|| panic!("{:?}", out.diagnostics));
    assert_eq!(d.message, "two files named `row.strand` both declare `Row`");
    assert_eq!(
        d.help.as_deref(),
        Some("rename one of the files: `row.Row` cannot say which one a use means")
    );
    let amb = out
        .diagnostics
        .iter()
        .find(|d| d.code == "check::ambiguous_name")
        .unwrap();
    assert!(amb.suggestions.is_empty(), "{:?}", amb.suggestions);
    assert!(
        amb.help
            .as_deref()
            .unwrap()
            .starts_with("rename `row.strand` to an identifier no other file has"),
        "{:?}",
        amb.help
    );
    let notes = strand_compiler::check::names::notes(&out.program);
    assert!(
        notes
            .iter()
            .all(|n| !n.help.as_deref().unwrap().contains("row.Row")),
        "{notes:?}"
    );
}

/// (Re-review major 1) Every fix the checker offers for an ambiguous
/// use compiles: over files named like a service (`tray`, `battery`), a
/// builtin type (`color`) and plain ones, each suggestion applied alone
/// removes its error and adds none. An element or a type always takes
/// `tray.Row`; an expression whose `stem.name` already means something
/// (`battery.percent`, `tray.items`: the services' fields) gets no fix
/// there, and the help asks to rename the file instead.
#[test]
fn every_offered_fix_compiles_whatever_the_files_are_named() {
    let decls = "component Row { text \"r\" }\ntype Item { n: int }\nenum Kind { dark, light }\n\
fn percent() -> int { 1 }\nfn items() -> int { 2 }\nfn fmt() -> int { 3 }\n";
    let user = "let a = percent()\nlet b = items()\nlet f = fmt()\nlet i: Item? = null\n\
let j = Item(n: 1)\nlet k: Kind = Kind.dark\nlet m = match k { Kind.dark => 1, _ => 2 }\n\
bar C { Row; text join(\"\", a, b, f, m, j.n) }\n";
    let stems = ["tray", "battery", "theme", "color", "dock"];
    for (x, s1) in stems.iter().enumerate() {
        for s2 in &stems[x + 1..] {
            let files = |c: &str| {
                vec![
                    (format!("{s1}.strand"), decls.to_string()),
                    (format!("{s2}.strand"), decls.to_string()),
                    ("use.strand".to_string(), c.to_string()),
                ]
            };
            let compile = |c: &str| {
                let owned = files(c);
                let borrowed: Vec<(&str, String)> =
                    owned.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
                compile_files(&borrowed)
            };
            let (out, map) = compile(user);
            let errors: Vec<_> = out.diagnostics.iter().filter(|d| d.is_error()).collect();
            assert!(
                errors.iter().all(|d| d.code == "check::ambiguous_name"),
                "{s1}/{s2}: {}",
                render(&out.diagnostics, &map, Style::Plain)
            );
            // `percent`, `items`, `fmt`, `Item` twice, `Kind` three
            // times, `Row`.
            assert_eq!(
                errors.len(),
                9,
                "{s1}/{s2}: {}",
                render(&out.diagnostics, &map, Style::Plain)
            );
            for d in &errors {
                let used = &user[d.primary_span().unwrap().start as usize
                    ..d.primary_span().unwrap().end as usize];
                for (stem, hidden) in [(*s1, false), (*s2, false)].map(|(s, _)| {
                    (
                        s,
                        matches!((s, used), ("battery", "percent") | ("tray", "items")),
                    )
                }) {
                    let form = format!("{stem}.{used}");
                    let offered = d.suggestions.iter().any(|f| f.replacement == form);
                    assert_eq!(offered, !hidden, "{s1}/{s2}: {form} in {:?}", d.suggestions);
                    if hidden {
                        let help = d.help.as_deref().unwrap();
                        assert!(help.contains(&format!("rename `{stem}.strand`")), "{help}");
                    }
                }
                for f in &d.suggestions {
                    let span = f.span;
                    let fixed = format!(
                        "{}{}{}",
                        &user[..span.start as usize],
                        f.replacement,
                        &user[span.end as usize..]
                    );
                    let (after, map) = compile(&fixed);
                    let left: Vec<_> = after.diagnostics.iter().filter(|d| d.is_error()).collect();
                    assert!(
                        left.len() == errors.len() - 1
                            && left.iter().all(|d| d.code == "check::ambiguous_name"),
                        "{s1}/{s2}: `{}` does not compile:\n{fixed}\n{}",
                        f.replacement,
                        render(&after.diagnostics, &map, Style::Plain)
                    );
                }
            }
            // The notes say the same.
            for n in strand_compiler::check::names::notes(&out.program) {
                let help = n.help.as_deref().unwrap();
                for bad in ["battery.percent`", "tray.items`"] {
                    if help.contains(&format!("`{bad}")) {
                        assert!(help.contains("already means something else"), "{help}");
                    }
                }
            }
        }
    }
}

/// (Third review) A file named `self.strand` never changes `self.x`,
/// nor one named like a node name `hover.x`: those are read before any
/// file (spec.md 14).
#[test]
fn a_file_named_self_is_not_a_qualifier() {
    let (out, map) = compile_files(&[
        (
            "self.strand",
            "fn width() -> bool { true }\nfn height() -> bool { true }\n".to_string(),
        ),
        (
            "c.strand",
            "bar Top {\n  height: 30\n  row {\n    opacity: 1\n    when self.width < 300 { opacity: 0.5 }\n    text \"x\"\n  }\n}\n"
                .to_string(),
        ),
    ]);
    assert!(
        out.diagnostics.iter().all(|d| !d.is_error()),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    assert!(
        out.program
            .refs
            .iter()
            .all(|r| !matches!(r.target, strand_compiler::hir::Target::File(_))),
        "`self` named the file"
    );
}

/// (M6, spec.md 6.3) `.box` drives what layout does not place: paint
/// props anywhere, the size of a `place: absolute` element it is not
/// inside, and anything on another surface (a popup sized from the bar
/// item it opens from, an island in it following the hovered item);
/// a conditional id (`when c { id: name }`) names the `for` copy whose
/// condition holds, read outside the `for`. None of it is an error.
#[test]
fn box_drives_paint_absolute_and_other_surfaces() {
    let src = r#"
state current = 1
state hovered = 0
bar Top {
  height: 30
  row {
    id: ws
    for n in [1, 2, 3] key n {
      box { size: 20; when n == current { id: cur }; text "{n}" }
    }
    box {
      place: absolute; height: 2; bg: $fg
      x: cur.box.x - ws.box.x ~ spring(300, 30)
      width: cur.box.width ~ spring(300, 30)
      opacity: cur.box.width > 0 ? 1 : 0
    }
  }
  row {
    id: pill
    text "vol" { id: vol; when hovered == 1 { id: it } }
    text "net" { id: net; when hovered == 2 { id: it } }
    popup {
      id: pop
      trigger: hover
      width: pill.box.width; height: 80
      col {
        place: absolute; height: 60; bg: $surface
        x: it.box.x - pop.box.x ~ spring(300, 30)
        width: it.box.width + 16 ~ spring(300, 30)
        text hovered == 1 ? "volume" : "network"
      }
    }
  }
}
"#;
    one(src);
}

/// (M6, spec.md 14) Before conditional ids, `when c { id: x }` loaded and
/// did nothing. Where binding the name would change a program that loads
/// that way, it keeps that meaning, with a warning: beside a plain `id:
/// x` (one error before this ruling's first cut), and where `x` already
/// names a `state`, a parameter or an enum variant (each would now fail
/// to check). A name that means nothing else there is a conditional id.
#[test]
fn a_conditional_id_never_changes_a_name_that_loads_today() {
    let cases = [
        // Beside a plain id: the plain one keeps the name.
        "state on = true\nbar Top {\n  height: 30\n  text \"a\" { when on { id: x } }\n  text \"b\" { when !on { id: x } }\n  text \"c\" { id: x }\n  text x.hover ? \"h\" : \"-\"\n}\n",
        // A state: `x > 0` still reads the number.
        "state x = 1\nbar Top {\n  height: 30\n  text \"a\" { when x > 0 { id: x } }\n  text x > 0 ? \"pos\" : \"neg\"\n}\n",
        // A parameter.
        "component C(x: int) {\n  text \"a\" { when x > 0 { id: x } }\n  text x > 0 ? \"pos\" : \"neg\"\n}\nbar Top {\n  height: 30\n  C { x: 1 }\n}\n",
        // An enum variant read by an `edge:`.
        "state on = true\nbar Top {\n  edge: top\n  height: 30\n  text \"a\" { when on { id: top } }\n}\n",
    ];
    for src in cases {
        let (out, map) = compile_files(&[("a.strand", src.to_string())]);
        let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code).collect();
        assert!(
            !codes.is_empty() && codes.iter().all(|c| *c == "check::conditional_id_ignored"),
            "{src}\n{}",
            render(&out.diagnostics, &map, Style::Plain)
        );
        assert!(out.diagnostics.iter().all(|d| !d.is_error()));
    }
    // A free name is one conditional id however many `when`s give it.
    one(
        "state on = true\nbar Top {\n  height: 30\n  text \"a\" { when on { id: x } }\n  text \"b\" { when !on { id: x } }\n  text x.hover ? \"h\" : \"-\"\n}\n",
    );
}

/// The `check::box_layout_loop` messages of `src`, each with its path.
fn box_loops(src: &str) -> Vec<String> {
    let (out, map) = compile_files(&[("a.strand", src.to_string())]);
    let others: Vec<_> = out
        .diagnostics
        .iter()
        .filter(|d| d.code != "check::box_layout_loop")
        .collect();
    assert!(
        others.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    out.diagnostics
        .iter()
        .filter(|d| d.code == "check::box_layout_loop")
        .map(|d| d.message.clone())
        .collect()
}

/// (final-review) Components that each call the next twice are 2 to the
/// depth paths from the box to its bar: each is walked once.
#[test]
fn a_box_read_through_many_components_is_checked_at_once() {
    let mut src = String::from(
        "state w: length = 0px\nbar B { C0; box { width: w } }\n\
         component C40 { box { id: b; width: 10; on click { w = b.box.width } } }\n",
    );
    for i in 0..40 {
        let next = i + 1;
        src.push_str(&format!(
            "component C{i} {{ row {{ C{next}; C{next} }} }}\n"
        ));
    }
    let from = std::time::Instant::now();
    box_loops(&src);
    assert!(from.elapsed().as_secs() < 20, "{:?}", from.elapsed());
}

/// (M6, the review of 5bdf90c) A box may not drive a cycle of bindings
/// that lays it out again, however long: two absolutes each sized from
/// the other's box (each was "absolute, not inside it" alone), a bar item
/// and a popup's content each sized from the other's (each was "another
/// surface" alone), and the oscillating variant that goes through a
/// state a handler sets from a box and a ternary that flips each frame.
/// Each binding on the loop is refused, the loop's path in its message.
#[test]
fn a_box_loop_through_several_bindings_is_refused() {
    let two_absolutes = "bar Top {\n  height: 30\n  row {\n    box { id: a; place: absolute; height: 4; width: b.box.width + 1 }\n    box { id: b; place: absolute; height: 4; width: a.box.width + 1 }\n  }\n}\n";
    assert_eq!(
        box_loops(two_absolutes),
        [
            "`width` depends on `b.box`, which it moves again: `b.box` → `width` of `a` → `a.box` → `width` of `b` → `b.box`",
            "`width` depends on `a.box`, which it moves again: `a.box` → `width` of `b` → `b.box` → `width` of `a` → `a.box`",
        ]
    );
    let across = "bar Top {\n  height: 30\n  row {\n    text \"i\" { id: item; width: island.box.width }\n    popup {\n      width: 200; height: 50\n      box { id: island; height: 20; width: item.box.width + 10 }\n    }\n  }\n}\n";
    assert_eq!(
        box_loops(across),
        [
            // `item`'s width lays out the bar, the popup's box on it and so
            // what the popup holds.
            "`width` depends on `island.box`, which it moves again: `island.box` → `width` of `item` → `island.box`",
            "`width` depends on `item.box`, which it moves again: `item.box` → `width` of `island` → `island.box` → `width` of `item` → `item.box`",
        ]
    );
    let oscillating = "state wide = false\nbar Top {\n  height: 30\n  row {\n    box { id: a; place: absolute; height: 4; width: b.box.width / 2 }\n    box { id: b; place: absolute; height: 4; width: wide ? 100 : 20 }\n    on change a.box.width { wide = a.box.width < 30 }\n  }\n}\n";
    let got = box_loops(oscillating);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(
        got.iter()
            .any(|m| m.ends_with("`b.box` → `width` of `a` → `a.box` → `width` of `b` → `b.box`")),
        "{got:?}"
    );
    // Each alone is fine: one absolute following another's box.
    one(
        "bar Top {\n  height: 30\n  row {\n    box { id: a; place: absolute; height: 4; width: 20 }\n    box { id: b; place: absolute; height: 4; width: a.box.width + 1 }\n  }\n}\n",
    );
}

/// (M6, the review of 5bdf90c) A conditional id's conditions decide which
/// box its name reads: they taint `name.box` and every read of the name.
/// A `when { id: }` whose condition reads a box of its own surface is
/// refused like an `if` (the flip-flop: the name picked by where the
/// named box is, which moves it to the other copy and back each frame),
/// and a name picked by a popup's box cannot size that popup's content,
/// even read only as a value.
#[test]
fn a_conditional_ids_condition_is_followed() {
    let flip_flop = "bar Top {\n  height: 30\n  row {\n    for n in [1, 2] key n {\n      box { width: 20; height: 20; when n == (cur.box.x > 10 ? 1 : 2) { id: cur } }\n    }\n    box { place: absolute; height: 2; x: cur.box.x }\n  }\n}\n";
    let got = box_loops(flip_flop);
    assert_eq!(
        got,
        [
            "this `when`'s condition depends on `cur.box`, which it moves again: `cur.box` → the `when` naming `cur` → `cur.box`"
        ]
    );
    let by_value = "bar Top {\n  height: 30\n  row {\n    text \"a\" { id: a; when big.box.width > 50 { id: cur } }\n    text \"b\" { id: b; when big.box.width <= 50 { id: cur } }\n    popup {\n      width: 200; height: 50\n      box { id: big; height: 20; width: cur == a ? 100 : 30 }\n    }\n  }\n}\n";
    let got = box_loops(by_value);
    // Each condition renames on the bar, which holds the popup: what the
    // popup holds moves with it.
    assert_eq!(
        got,
        [
            "this `when`'s condition depends on `big.box`, which it moves again: `big.box` → the `when` naming `cur` → `big.box`",
            "this `when`'s condition depends on `big.box`, which it moves again: `big.box` → the `when` naming `cur` → `big.box`",
            "`width` depends on `big.box`, which it moves again: `big.box` → `width` of `big` → `big.box`"
        ]
    );
}

/// (M6, the review of 5bdf90c) An element is absolute only if no `when`
/// or pose changes its `place`: one that a `when` may put back in flow
/// lays out its siblings and its row, so it may not follow its row's box.
#[test]
fn absolute_only_while_a_when_says_so_moves_its_surface() {
    let always = "state free = false\nbar Top {\n  height: 30\n  row {\n    id: r\n    box { place: absolute; height: 4; width: r.box.width / 2 }\n  }\n}\n";
    one(always);
    let sometimes = always.replace(
        "width: r.box.width / 2 }",
        "width: r.box.width / 2; when free { place: flow } }",
    );
    assert_eq!(
        box_loops(&sometimes),
        [
            "`width` depends on `r.box`, which it moves again: `r.box` → `width` of a `box` → `r.box`"
        ]
    );
}

/// (M6, the review of 5bdf90c) Every channel that lays a surface out is
/// followed: a `set { $token }` its subtree reads, a component's tokens
/// (any element may read them), `pages`' `current` (it mounts a page by
/// value, like `match`), a `segmented`'s `options` (their count sizes
/// it), and another node's `.width` and `.height` (the same frame-late
/// fact as its `.box`, a loop through them alone a warning:
/// `a_loop_through_sizes_alone_is_a_warning`). An element's own size in
/// its own props stays a container query, and a surface's paint props
/// may follow a box.
#[test]
fn every_layout_channel_is_followed() {
    let set = "bar Top {\n  height: 30\n  row { id: r; set { $radius.lg: r.box.width * 1px }; box { radius: $radius.lg } }\n}\n";
    assert_eq!(box_loops(set).len(), 1, "set");
    let component = "state w = 0\ncomponent Card tokens { pad: w * 1px } { box { pad: $Card.pad } }\nbar Top {\n  height: 30\n  row { id: r; Card {} }\n  on change r.box.width { w = r.box.width }\n}\n";
    assert_eq!(box_loops(component).len(), 1, "component tokens");
    let pages = "enum Pg { w, n }\nbar Top {\n  height: 30\n  row {\n    id: r\n    pages current: r.box.width > 10 ? w : n { page w { text \"w\" }; page n { text \"n\" } }\n  }\n}\n";
    assert_eq!(box_loops(pages).len(), 1, "pages");
    let options = "bar Top {\n  height: 30\n  row {\n    id: r\n    segmented { options: r.box.width > 100 ? [\"a\", \"b\"] : [\"a\"] }\n  }\n}\n";
    assert_eq!(box_loops(options).len(), 1, "options");
    let size = "bar Top {\n  height: 30\n  row {\n    id: r\n    box { width: r.width / 2 }\n    box { height: r.height }\n  }\n}\n";
    assert_eq!(size_loops(size).len(), 2, "width and height");
    // Its own size: a container query.
    one("bar Top {\n  height: 30\n  box { when self.width < 300 { pad: 4 } }\n}\n");
    // A surface's paint props may follow a box on it; its size may not.
    one(
        "bar Top {\n  height: 30\n  opacity: r.box.width > 100 ? 1 : 0.5\n  row { id: r; text \"a\" }\n}\n",
    );
    assert_eq!(
        box_loops("bar Top {\n  height: r.box.height\n  row { id: r; text \"a\" }\n}\n").len(),
        1
    );
}

/// The `check::size_loop` warnings of `src`, which must have no other
/// diagnostic.
fn size_loops(src: &str) -> Vec<String> {
    let (out, map) = compile_files(&[("a.strand", src.to_string())]);
    let others: Vec<_> = out
        .diagnostics
        .iter()
        .filter(|d| d.code != "check::size_loop")
        .collect();
    assert!(
        others.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    assert_eq!(out.errors(), 0);
    out.diagnostics.iter().map(|d| d.message.clone()).collect()
}

/// (M6, spec.md 14) Another node's `.width` and `.height` loaded on
/// `main` before `.box` and still load with the same meaning: a loop of
/// bindings through them alone is a `check::size_loop` warning naming
/// its path, not an error. `instantiate.rs::only_measured_nodes_are_watched`'s
/// bar loads with that warning; a node passed as a value is not followed
/// by its size. A loop with a `.box` read on it stays an error, wherever
/// the sizes are.
#[test]
fn a_loop_through_sizes_alone_is_a_warning() {
    let measured = "bar Top {\n  height: 30\n  row {\n    when self.width < 300 { opacity: 0.5 }\n    box { id: b }\n    text \"w\"\n  }\n  text b.width > 10 ? \"wide\" : \"narrow\"\n}\n";
    let got = size_loops(measured);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].starts_with("`text` depends on `b`'s size, which it changes again: `b`'s size → "),
        "{got:?}"
    );
    assert!(got[0].ends_with(" → `b`'s size"), "{got:?}");
    let by_value = "component Half(n: Node) { box { width: n.width / 2 } }\nbar Top {\n  height: 30\n  row { id: r; Half r }\n}\n";
    one(by_value);
    // `.box` on the loop, a size after it: both bindings refused.
    let mixed = "bar Top {\n  height: 30\n  row {\n    box { id: a; place: absolute; height: 4; width: b.box.width + 1 }\n    box { id: b; place: absolute; height: 4; width: a.width + 1 }\n  }\n}\n";
    assert_eq!(
        box_loops(mixed),
        [
            "`width` depends on `b.box`, which it moves again: `b.box` → `width` of `a` → `a`'s size → `width` of `b` → `b.box`",
            "`width` depends on `a`'s size, which it moves again: `a`'s size → `width` of `b` → `b.box` → `width` of `a` → `a`'s size",
        ]
    );
}

/// (M6, the third review of the box graph) Inherited values reach into
/// popups: a `set`, `font` or `weight` on an element, or a surface's own
/// props, lays out every surface nested in what it sets, so a binding
/// that moves a popup's box moves what the popup holds too, through
/// popups inside popups. Each program here sizes a popup's content from
/// a box inside it by one of those routes, and each is refused.
#[test]
fn inherited_values_reach_nested_popups() {
    let popup =
        |inner: &str| format!("box {{ size: 20; popup {{ width: 200; height: 50; {inner} }} }}");
    let chip = "row { pad: $space.2; text \"c\" { id: chip } }";
    let set = "set { $space.2: chip.box.width > 60 ? 4px : 48px }";
    let cases = [
        // The review's program: a token set on the row.
        (
            "set",
            format!(
                "bar Top {{\n  height: 30\n  row {{\n    {set}\n    {}\n  }}\n}}\n",
                popup(chip)
            ),
        ),
        // The popup's own size through an ancestor's token.
        (
            "popup width",
            format!(
                "bar Top {{\n  height: 30\n  row {{\n    {set}\n    box {{ size: 20; popup {{ width: $space.2 * 4; height: 50; text \"c\" {{ id: chip }} }} }}\n  }}\n}}\n"
            ),
        ),
        // An `if` mounting a `set`.
        (
            "if",
            format!(
                "bar Top {{\n  height: 30\n  row {{\n    if chip.box.width > 60 {{ set {{ $space.2: 4px }} }}\n    {}\n  }}\n}}\n",
                popup(chip)
            ),
        ),
        // An inherited prop on an element, and on the surface itself.
        (
            "weight",
            format!(
                "bar Top {{\n  height: 30\n  row {{\n    weight: chip.box.width > 60 ? 700 : 400\n    {}\n  }}\n}}\n",
                popup("text \"c\" { id: chip }")
            ),
        ),
        (
            "surface",
            format!(
                "bar Top {{\n  height: 30\n  weight: chip.box.width > 60 ? 700 : 400\n  row {{ {} }}\n}}\n",
                popup("text \"c\" { id: chip }")
            ),
        ),
        // A popup inside a popup, set from the outer one's content.
        (
            "nested",
            format!(
                "bar Top {{\n  height: 30\n  row {{\n    {}\n  }}\n}}\n",
                popup(&format!("{set}; {}", popup(chip)))
            ),
        ),
    ];
    for (what, src) in cases {
        let got = box_loops(&src);
        assert!(
            got.iter().any(|m| m.ends_with("`chip.box`")),
            "{what}: {got:?}\n{src}"
        );
    }
}

/// (M6, the third review) The dependences settle however long a chain
/// is: 100 `let`s, one a round, then a width on the last.
#[test]
fn a_long_let_chain_is_followed_to_its_end() {
    let mut src =
        String::from("bar Top {\n  height: 30\n  row {\n    id: r\n    let v0 = r.box.width\n");
    for i in 1..100 {
        src.push_str(&format!("    let v{i} = v{} + 1\n", i - 1));
    }
    src.push_str("    box { width: v99 }\n  }\n}\n");
    let got = box_loops(&src);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].starts_with("`width` depends on `r.box`"), "{got:?}");
}

/// (M6, the third review) A service field a handler writes from a box
/// carries the box to every read of it: the backlight level set from a
/// row's width sizes a box in that row.
#[test]
fn a_service_field_written_from_a_box_is_followed() {
    let src = "bar Top {\n  height: 30\n  row {\n    id: r\n    on change r.box.width { brightness.level = r.box.width / 1000 }\n    box { width: brightness.level * 100 }\n  }\n}\n";
    let got = box_loops(src);
    assert_eq!(
        got,
        [
            "`width` depends on `r.box`, which it moves again: `r.box` → `width` of a `box` → `r.box`"
        ]
    );
    // Read for paint only, it loads.
    one(&src.replace(
        "box { width: brightness.level * 100 }",
        "box { opacity: brightness.level }",
    ));
}

/// (M6, the third review) A bar's thickness is its exclusive zone, which
/// places and sizes the other layer surfaces: a top bar sized from a box
/// on a side bar (through a state) moves that box again. A bar's paint
/// may follow it, and so may a panel's size, which reserves nothing.
#[test]
fn a_bars_exclusive_zone_moves_the_other_layer_surfaces() {
    let two_bars = "state h = 0\nbar Top {\n  height: h + 10\n  text \"t\"\n}\nbar Side {\n  edge: left; width: 40\n  col { box { id: s; height: 20 }; on change s.box.y { h = s.box.y } }\n}\n";
    let got = box_loops(two_bars);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].starts_with(
            "`height` depends on `s.box`, which it moves again: `s.box` → `height` of a `bar`"
        ),
        "{got:?}"
    );
    // Its content sizes a bar with no thickness written: the same.
    let auto = "state h = 0\nbar Top {\n  text \"t\" { height: h + 10 }\n}\nbar Side {\n  edge: left; width: 40\n  col { box { id: s; height: 20 }; on change s.box.y { h = s.box.y } }\n}\n";
    assert_eq!(box_loops(auto).len(), 1);
    one(&two_bars.replace("height: h + 10", "height: 30; opacity: h > 5 ? 1 : 0.5"));
    one(&two_bars.replace(
        "bar Top {\n  height: h + 10",
        "panel Top {\n  height: h + 10",
    ));
}

/// (M6) spec.md 6.3's travelling island, as written there, checks with
/// no diagnostic.
#[test]
fn the_specs_travelling_island_checks() {
    let spec =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec.md"))
            .unwrap();
    let at = spec.find("- **A travelling island**").expect("the island");
    let rest = &spec[at..];
    let start = rest.find("```strand\n").unwrap() + "```strand\n".len();
    let end = start + rest[start..].find("  ```").unwrap();
    let src: String = rest[start..end]
        .lines()
        .map(|l| l.strip_prefix("  ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n");
    one(&src);
}

/// (M6, decisions.md m6-integration-w2, the final pass) Where the
/// surface stream's ids meet the language stream's file names: a plain
/// `id: a` in a file beside `a.strand` is read by `a.box` as the id, as
/// a name in scope always was; a `when`'s `id: a` names nothing, since
/// `a` is already a file whose `a.Row` still reads, and nor does one
/// named like a component two files share; and a box's `float` written
/// into a state started from a whole number loads.
#[test]
fn file_stems_and_shared_names_meet_ids_and_boxes() {
    let row = |t: &str| format!("component Row {{ text \"{t}\" }}\n");
    let plain = "bar One {\n  height: 30\n  row { id: a; text \"x\" }\n  \
        box { place: absolute; height: 2; width: a.box.width }\n}\n";
    let (out, map) = compile_files(&[
        ("a.strand", row("a")),
        ("b.strand", row("b")),
        ("m.strand", plain.to_string()),
    ]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    let conditional = "state on = true\nbar Two {\n  height: 30\n  \
        text \"p\" { when on { id: a } }\n  text \"q\" { when !on { id: Row } }\n  a.Row\n}\n";
    let (out, map) = compile_files(&[
        ("a.strand", row("a")),
        ("b.strand", row("b")),
        ("m.strand", conditional.to_string()),
    ]);
    let shown = render(&out.diagnostics, &map, Style::Plain);
    assert_eq!(
        codes_of(&out),
        [
            "check::conditional_id_ignored",
            "check::conditional_id_ignored"
        ],
        "{shown}"
    );
    assert!(shown.contains("a file of this config"), "{shown}");
    assert!(shown.contains("a declaration of this config"), "{shown}");
    one("state w = 0\nbar Three {\n  height: 30\n  \
         text \"t\" { id: t; opacity: w > 10 ? 1 : 0.5\n    \
         on change t.box.width { w = t.box.width } }\n}\n");
}

/// (Bug 8, owner testing 2026-10-14) An `image`, `svg` or `lottie` whose
/// literal file is not there is a `check::missing_file` warning with a
/// help line, its relative path under the config directory (as render
/// reads it, not the process's directory); a file that is there, a
/// subdirectory's included, an icon name and a computed source are not.
#[test]
fn a_missing_literal_file_is_a_warning() {
    let dir = std::env::temp_dir().join(format!("strand-assets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("icons")).unwrap();
    std::fs::write(dir.join("dot.svg"), "<svg/>").unwrap();
    std::fs::write(dir.join("icons/wifi.svg"), "<svg/>").unwrap();
    let warnings = |src: &str| {
        let out = one(src);
        strand_compiler::check::assets::check(&out.program, Some(&dir))
    };
    let quiet = "state name = \"wifi\"\nbar B {\n  height: 30\n  \
        svg \"dot.svg\" { size: 24 }\n  image \"dot.svg\"\n  image \"./dot.svg\"\n  \
        svg \"icons/wifi.svg\"\n  image \"firefox\"\n  image \"network-wireless-symbolic\"\n  \
        image \"org.gnome.Nautilus\"\n  icon \"missing.svg\"\n  \
        svg \"icons/\" + name + \".svg\"\n  image name\n}\n";
    let w = warnings(quiet);
    assert!(w.is_empty(), "{w:?}");

    let loud = "bar B {\n  height: 30\n  svg \"gone.svg\"\n  image \"icons/gone.png\"\n  \
        lottie \"gone.json\"\n  image \"/nonexistent/strand/x.png\"\n}\n";
    let w = warnings(loud);
    assert_eq!(
        w.iter().map(|d| d.code).collect::<Vec<_>>(),
        ["check::missing_file"; 4],
        "{w:?}"
    );
    assert!(w.iter().all(|d| !d.is_error()));
    let help = w[0].help.as_deref().unwrap();
    assert!(help.contains("under the config directory"), "{help}");
    assert!(
        help.contains(&dir.join("gone.svg").display().to_string()),
        "{help}"
    );
    assert!(w[1].help.as_deref().unwrap().contains("icon name"));
    // Without a config directory a relative path is not checked.
    assert_eq!(
        strand_compiler::check::assets::check(&one(loud).program, None).len(),
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// (M6, the owner's ruling of 2026-10-14) An icon name is looked up in
/// the config's `icons/` folder at run time, then the theme: the check
/// never looks one up, so a name only the folder has (or nothing has)
/// is not warned about, through `icon` or `image`, while a path into the
/// folder is a file like any other.
#[test]
fn icon_names_of_the_config_icons_folder_are_not_warned() {
    let dir = std::env::temp_dir().join(format!("strand-cfgicons-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("icons")).unwrap();
    std::fs::write(dir.join("icons/strand-own.svg"), "<svg/>").unwrap();
    let src = "bar B {\n  height: 30\n  icon \"strand-own\"\n  icon \"strand-own-symbolic\"\n  \
        image \"strand-own\"\n  icon \"strand-nowhere\"\n  image \"icons/strand-own.svg\"\n}\n";
    let out = one(src);
    let w = strand_compiler::check::assets::check(&out.program, Some(&dir));
    assert!(w.is_empty(), "{w:?}");
    let out = one("bar B {\n  height: 30\n  image \"icons/strand-gone.svg\"\n}\n");
    let w = strand_compiler::check::assets::check(&out.program, Some(&dir));
    assert_eq!(w.len(), 1, "{w:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// (M6, owner-testing gap 31) A lock screen's Caps Lock warning and
/// layout, and a bar's lock-key indicators, check clean against the
/// `keyboard` builtin.
#[test]
fn keyboard_is_a_lock_screens_caps_lock_warning() {
    assert_eq!(
        codes(
            "export state locked = false\nlock Gate {\n  state secret = \"\"\n  open: <-> locked\n  \
             when keyboard.caps_lock { bg: $accent }\n  \
             input { type: password; text: <-> secret; focus: true\n    \
             on activate { auth.submit(secret); secret = \"\" }\n  }\n  \
             if keyboard.caps_lock { text \"Caps Lock is on\" }\n  \
             text keyboard.layout ?? \"\"\n}\n\
             bar B {\n  row {\n    if keyboard.num_lock { text \"Num\" }\n    \
             text keyboard.layout ?? \"?\"\n  }\n}\n"
        ),
        Vec::<String>::new()
    );
}

/// The errors `src` gets, as `code: message`.
fn errors_of(src: &str) -> Vec<String> {
    let (c, _) = compile_files(&[("shell.strand", src.to_string())]);
    c.diagnostics
        .iter()
        .filter(|d| d.is_error())
        .map(|d| {
            let help = d.help.clone().unwrap_or_default();
            format!("{}: {} | {help}", d.code, d.message)
        })
        .collect()
}

fn on_box(body: &str) -> String {
    format!(
        "state n = 0\nstate on = true\nlet name = \"a\"\nbar B {{\n  box {{\n    {body}\n  }}\n}}\n"
    )
}

/// (keyboard) Patterns are checked: an unknown modifier or a multi-character
/// name is an error naming the closest, and a pattern is a literal on `on
/// key` alone.
#[test]
fn key_patterns_are_checked() {
    for good in [
        "on key \"ctrl+n\", \"down\" { n += 1 }",
        "on key \"shift+tab\" (k) { n += 1 }",
        "on key \"Page_Down\", \"F5\", \"?\", \"1\", \"ctrl++\" { n += 1 }",
        "when on { on key \"esc\" { n += 1 } }",
    ] {
        assert_eq!(errors_of(&on_box(good)), Vec::<String>::new(), "{good}");
    }
    for (bad, want) in [
        ("on key \"ctl+n\" { }", "did you mean `ctrl`"),
        ("on key \"ctrl+escpe\" { }", "did you mean `escape`"),
        ("on key \"page_dwn\" { }", "did you mean `page_down`"),
        ("on key \"ctrl+\" { }", "names no key"),
        ("on key name { }", "string literal"),
        ("on key \"a\", name { }", "string literal"),
        ("on click \"a\" { }", "only `on key`"),
        ("on key_release \"a\" (k) { }", "only `on key`"),
        ("on key \"ctrl+ctrl+n\" { }", "named twice"),
        ("on key \"++\" { }", "joins nothing"),
        ("on key \"shift+1\" { }", "write the character it types"),
    ] {
        let errs = errors_of(&on_box(bad));
        assert!(
            errs.iter()
                .any(|e| e.starts_with("check::key_pattern") && e.contains(want)),
            "{bad}: {errs:?}"
        );
    }
    let errs = errors_of(&on_box("on key(k) \"a\" { }"));
    assert!(
        errs.iter().any(|e| e.contains("come before the parameter")),
        "{errs:?}"
    );
}

/// (keyboard) A `when` holds an element's handlers and props; anything
/// else stays an error there.
#[test]
fn a_when_holds_only_props_and_element_handlers() {
    for good in [
        "when on { bg: #000000; on click { n += 1 } }",
        "when on { on activate { n += 1 } }",
        "when hover { on key(k) { n += 1 } }",
    ] {
        assert_eq!(errors_of(&on_box(good)), Vec::<String>::new(), "{good}");
    }
    for bad in [
        "when on { on change n { n += 1 } }",
        "when on { on audio.changed { } }",
        "when on { after 1s { n += 1 } }",
        "when on { every 1s { n += 1 } }",
        "when on { text \"a\" }",
        "when on { if on { } }",
        "when on { when on { } }",
    ] {
        let errs = errors_of(&on_box(bad));
        assert!(!errs.is_empty(), "{bad} is an error");
        assert!(
            errs.iter().any(|e| e.starts_with("check::")),
            "{bad}: {errs:?}"
        );
    }
}

/// (keyboard) An `if`, `for` or `match` body mounts with no element, so an
/// element's handler there is an error pointing at `when`; other handlers
/// run anywhere, and a handler on an element in the body is that element's.
#[test]
fn an_element_handler_with_no_element_is_an_error() {
    for bad in [
        "if on { on click { n += 1 } }",
        "if on { } else { on click { n += 1 } }",
        "for x in [1] key x { on click { n += 1 } }",
        "match on { true => { on click { n += 1 } }\n _ => { } }",
        "if on { on key \"a\" { n += 1 } }",
        "if on { on key(k) { n += 1 } }",
        "if on { when on { on click { n += 1 } } }",
    ] {
        let errs = errors_of(&on_box(bad));
        assert!(
            errs.iter()
                .any(|e| e.starts_with("check::misplaced") && e.contains("`when`")),
            "{bad}: {errs:?}"
        );
    }
    // A component's top level has no element either.
    let errs = errors_of(
        "state n = 0\ncomponent C {\n  on click { n += 1 }\n  box { }\n}\nbar B { C { } }\n",
    );
    assert!(
        errs.iter().any(|e| e.starts_with("check::no_node")),
        "{errs:?}"
    );
    for good in [
        "if on { box { on click { n += 1 } } }",
        "for x in [1] key x { box { on click { n += 1 } } }",
        "if on { on change n { n += 1 } }",
    ] {
        assert_eq!(errors_of(&on_box(good)), Vec::<String>::new(), "{good}");
    }
}

/// (doc-formats) `markup: html` is a level of the `markup` property, and
/// a misspelt one names the closest; `plain` and `links` take that enum,
/// and it is required.
#[test]
fn markup_html_and_plain_are_checked() {
    let shell =
        |body: &str| format!("let body = \"<p>a</p>\"\nbar B {{\n  col {{\n    {body}\n  }}\n}}\n");
    for good in [
        "text body { markup: html }",
        "text body { markup: basic }",
        "text body.plain(html) { max_lines: 2 }",
        "text body.links(basic).first ?? \"\"",
        "text body.plain(none)",
    ] {
        assert_eq!(errors_of(&shell(good)), Vec::<String>::new(), "{good}");
    }
    let htm = errors_of(&shell("text body { markup: htm }"));
    assert_eq!(htm.len(), 1, "{htm:?}");
    assert!(htm[0].contains("html"), "{htm:?}");
    let missing = errors_of(&shell("text body.plain()"));
    assert!(
        missing.len() == 1 && missing[0].starts_with("check::missing_arg"),
        "{missing:?}"
    );
    let wrong = errors_of(&shell("text body.plain(\"html\")"));
    assert_eq!(wrong.len(), 1, "{wrong:?}");
    let color = errors_of(&shell("text body.plain(#fff)"));
    assert_eq!(color.len(), 1, "{color:?}");
}

/// (service-ready) Every service has `ready: bool`, builtin or declared,
/// read-only; a declared field or action of that name is
/// `check::reserved_field` with a rename hint, and a service schema
/// declaring one is refused.
#[test]
fn every_service_has_a_read_only_ready() {
    one(
        "service mood from file \"~/mood.json\" { level: int = level }\nlet both: bool = battery.ready && mood.ready\nbar B { text both ? \"up\" : \"…\" }\n",
    );
    for bad in [
        "service mood from file \"~/mood.json\" { ready: bool = ready }\nbar B { }\n",
        "service ppd from dbus system \"net.hadess.PowerProfiles\" { profile: text = ActiveProfile\n action ready() = Ready }\nbar B { }\n",
    ] {
        let errs = errors_of(bad);
        assert!(
            errs.iter().any(|e| e.starts_with("check::reserved_field")
                && e.contains("named `ready`")
                && e.contains("rename")),
            "{bad}: {errs:?}"
        );
    }
    for bad in [
        "bar B { box { on click { battery.ready = true } } }\n",
        "service mood from file \"~/mood.json\" { level: int = level }\nbar B { box { on click { mood.ready = false } } }\n",
    ] {
        let errs = errors_of(bad);
        assert!(
            errs.iter()
                .any(|e| e.starts_with("check::read_only") && e.contains("`ready`")),
            "{bad}: {errs:?}"
        );
    }
    // An item of a service is not a service: no `ready` there.
    assert!(
        codes("bar B { text workspaces.all.first?.ready ?? false ? \"a\" : \"b\" }\n")
            .contains(&"check::unknown_field")
    );
    let schema = strand_compiler::schema::Schema::builtin_with(&[
        "/// A thing.\nservice thing {\n  /// Its own.\n  ready: bool\n}\n",
    ]);
    let Err((_, errs)) = schema else {
        panic!("a service schema declaring `ready` loaded");
    };
    assert!(
        errs.iter().any(|e| e.message.contains("reserved")),
        "{errs:?}"
    );
}

/// (live-files) A `file`'s `text:` that reads the scope is an ordinary
/// expression: a password typed into a field and written by it warns
/// (`check::secret_flow`, the `file` sink), and `hex`/`argb` are ordinary
/// builtins, so they type-check inside a lambda.
#[test]
fn a_scope_text_is_checked_as_an_expression() {
    let secret = |src: &str| {
        let (out, map) = compile_files(&[("a.strand", src.to_string())]);
        assert!(
            !out.diagnostics.iter().any(|d| d.is_error()),
            "{}",
            render(&out.diagnostics, &map, Style::Plain)
        );
        out.diagnostics
            .iter()
            .filter(|d| d.code == "check::secret_flow")
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
    };
    let warned = secret(
        "state pw = \"\"\nbar Top { input { type: password; text: <-> pw } }\nfile \"~/.cache/pw.txt\" { text: pw }\n",
    );
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("written to a file"), "{warned:?}");
    assert!(
        secret("state pw = \"\"\nbar Top { input { type: password; text: <-> pw } }\nfile \"~/.cache/c.txt\" { text: $accent }\n")
            .is_empty()
    );
    let src = "export state picks = [#ff8800, #00ff00]\n\
               bar Top { text picks.map(c => hex(c)).join(\" \") + argb(picks.first ?? #000000) }\n\
               file \"~/.cache/picks.txt\" { text: picks.map(c => hex(c, hash: false)).join(\",\") }\n";
    let errs = errors_of(src);
    assert!(errs.is_empty(), "{errs:?}");
    let errs = errors_of("bar Top { text hex(\"red\") }\n");
    assert!(
        errs.iter().any(|e| e.starts_with("check::type")),
        "{errs:?}"
    );
}

// ---------------------------------------------------------------------------
// (proc-output) Following programs' output: list parameters, `ok`, an
// action's block (spec.md 5.7, 5.8).

/// The codes (and whether each is an error) a config gives.
fn proc_codes(src: &str) -> Vec<(&'static str, bool)> {
    let (out, _) = compile_files(&[("a.strand", src.to_string())]);
    out.diagnostics
        .iter()
        .map(|d| (d.code, d.is_error()))
        .collect()
}

fn proc_action(out: &Compiled, name: &str) -> hir::ActionDecl {
    out.program
        .files
        .iter()
        .flat_map(|f| &f.items)
        .find_map(|i| match i {
            hir::Item::Action(a) if out.program.def(a.def).name == name => Some(a.clone()),
            _ => None,
        })
        .unwrap()
}

/// The plan's five use cases' syntax checks cleanly: a list parameter
/// spreads (`Spread`), `ok` lists its statuses (0 first), the block's
/// fields read beside the run's members and `on backup.line(doc)` hears
/// its lines, a polled command's `ok` reaches its source, and `lines`,
/// `code` and `numbers` type as the spec says.
#[test]
fn action_blocks_ok_and_list_parameters_check() {
    let src = r#"permit exec "restic", "curl", "upkeep-tx", "pacman", "checkupdates"
action backup(dirs: [path]) ["restic", "-r", "/mnt/usb/restic", "backup", "--json", "--", dirs] ok 3, 0 {
  message_type: text
  percent_done: float?
  snapshot: text? = snapshot_id
}
action fetch(url: text, to: path) ["curl", "-fL", "-#", "-o", to, "--", url]
action tx_run(op: text, helper: text, pkgs: [text]) ["upkeep-tx", "run", op, helper, "--", pkgs]
action updates() -> [text] ["checkupdates", "--nocolor"] ok 0, 2
service orphans from poll ["pacman", "-Qdtq"] every 1h ok 0, 1 { names: [text] }
state seen = 0
on backup.line(d) { if d.message_type == "status" { seen += 1 } }
on change backup.running { if !backup.running { seen = 0 } }
let bar = fetch.lines.last?.text ?? ""
let pct: float = (numbers(bar).last ?? 0) / 100
let failed: bool = (tx_run.code ?? 0) != 0
let stderr_lines: [Line] = tx_run.lines.filter(l => l.stderr)
bar B {
  text backup.message_type
  text join(" ", backup.percent_done ?? 0, backup.snapshot ?? "", backup.error ?? "", backup.code ?? 0)
  text bar
  for l in tx_run.lines { text l.text { opacity: l.open ? 0.6 : 1 } }
  meter pct
  text failed ? "failed" : join(" ", stderr_lines.len, orphans.names.len)
  on click { backup(["~/Documents", "~/Pictures"]); tx_run("-S", "yay", ["a", "b"]) }
}
"#;
    let (out, map) = compile_files(&[("a.strand", src.to_string())]);
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    let backup = proc_action(&out, "backup");
    assert_eq!(backup.ok, [0, 3]);
    assert_eq!(backup.argv.last(), Some(&hir::ArgvPart::Spread(0)));
    let block = backup.fields.as_ref().unwrap();
    let names: Vec<_> = block.fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["message_type", "percent_done", "snapshot"]);
    assert_eq!(block.fields[2].key, ["snapshot_id"]);
    assert_eq!(
        backup.shown(),
        "restic -r /mnt/usb/restic backup --json -- {dirs…} ok 0, 3"
    );
    let tx = proc_action(&out, "tx_run");
    assert_eq!(tx.shown(), "upkeep-tx run {op} {helper} -- {pkgs…}");
    assert_eq!(tx.ok, [0]);
    assert!(tx.fields.is_none());
    assert_eq!(proc_action(&out, "updates").ok, [0, 2]);
    let poll_ok = out
        .program
        .files
        .iter()
        .flat_map(|f| &f.items)
        .find_map(|i| match i {
            hir::Item::Service(s) => match &s.spec {
                Some(hir::SourceSpec::Poll { ok, .. }) => Some(ok.clone()),
                _ => None,
            },
            _ => None,
        });
    assert_eq!(poll_ok, Some(vec![0, 1]));
}

/// Each check the plan names, alone: its code, and whether it is an
/// error (a warning still loads).
#[test]
fn each_proc_output_check_has_its_code() {
    let cases: &[(&str, &[(&str, bool)])] = &[
        // `ok` outside 0..=255, without 0, in the wrong places.
        (
            "permit exec\naction a() [\"x\"] ok 0, 256\n",
            &[("check::ok_status", true)],
        ),
        (
            "permit exec\naction a() [\"x\"] ok 2\n",
            &[("check::ok_without_zero", true)],
        ),
        (
            "permit exec\nservice l from listen [\"x\"] ok 0, 1 { line: text }\n",
            &[("check::ok_not_here", true)],
        ),
        (
            "service f from poll \"/sys/class/x\" every 1s ok 0, 1 { v: int }\n",
            &[("check::ok_not_here", true)],
        ),
        (
            "service b from dbus system \"org.x\" { action m() = M ok 0, 1 }\n",
            &[("check::ok_not_here", true)],
        ),
        (
            "service b from dbus system \"org.x\" { action m() = M { v: int } }\n",
            &[("check::misplaced", true)],
        ),
        // A whole number only.
        (
            "permit exec\naction a() [\"x\"] ok 0, 2.5\n",
            &[("syntax::expected", true)],
        ),
        // A block on `-> T`; a run member's name; fields only.
        (
            "permit exec\naction a() -> text [\"x\"] { v: int }\n",
            &[("check::block_with_result", true)],
        ),
        (
            "permit exec\naction a() [\"x\"] { error: text? }\n",
            &[("check::reserved_field", true)],
        ),
        (
            "permit exec\naction a() [\"x\"] { ready: bool }\n",
            &[("check::reserved_field", true)],
        ),
        (
            "permit exec\naction a() [\"x\"] { v: int rw }\n",
            &[("check::not_writable", true)],
        ),
        (
            "permit exec\naction a() [\"x\"] { permit exec \"y\" }\n",
            &[("syntax::expected", true)],
        ),
        // `lines`/`code` on `-> T`: a warning; on a D-Bus action: an error.
        (
            "permit exec\naction a() -> text [\"x\"]\nlet n = a.lines.len\n",
            &[("check::no_run_output", false)],
        ),
        (
            "permit exec\naction a() -> text [\"x\"]\nlet n = a.code ?? 0\n",
            &[("check::no_run_output", false)],
        ),
        (
            "service b from dbus system \"org.x\" { action m() = M }\nlet n = b.m.code ?? 0\n",
            &[("check::unknown_field", true)],
        ),
        // `on a.line` needs a block.
        (
            "permit exec\naction a() [\"x\"]\non a.line(d) { }\n",
            &[("check::unknown_event", true)],
        ),
        (
            "permit exec\naction a() [\"x\"] { v: int }\non a.lin(d) { }\n",
            &[("check::unknown_event", true)],
        ),
        // A block is read as a service of the action's name.
        (
            "permit exec\naction audio() [\"x\"] { v: int }\n",
            &[
                ("check::shadows_builtin", false),
                ("check::redeclared", true),
            ],
        ),
        // A list of lists or records is no argument.
        (
            "permit exec\naction a(x: [[text]]) [\"x\", x]\n",
            &[("check::type_mismatch", true)],
        ),
        (
            "type P { n: text }\npermit exec\naction a(x: [P]) [\"x\", x]\n",
            &[("check::type_mismatch", true)],
        ),
        // A list right after a shell's `-c`.
        (
            "permit exec\naction a(x: [text]) [\"sh\", \"-c\", x]\n",
            &[("check::shell_script", false)],
        ),
        (
            "permit exec \"sh\"\naction a(x: [text]) [\"env\", \"LC_ALL=C\", \"sh\", \"-c\", x]\n",
            &[("check::shell_script", false)],
        ),
    ];
    for (src, want) in cases {
        assert_eq!(proc_codes(src), *want, "{src}");
    }
    // The ones that are clean.
    for src in [
        "permit exec\naction a(x: [int], y: [bool], z: [float]) [\"x\", x, y, z]\n",
        "enum K { a, b }\npermit exec\naction a(k: [K], p: [path]) [\"x\", k, p]\n",
        "permit exec\naction a(x: [text]) [\"sh\", \"-c\", \"echo \\\"$@\\\"\", \"sh\", x]\n",
        "permit exec\naction a() [\"x\"] ok 0\n",
        "permit exec\nservice p from poll [\"x\"] every 5s ok 0, 1 { v: int }\n",
        "permit exec\naction a() [\"x\"] { line: text }\non a.line(d) { let got: text = d.line }\n",
    ] {
        assert_eq!(proc_codes(src), [], "{src}");
    }
}

/// The help of each new check says what to write instead.
#[test]
fn proc_output_checks_help_with_the_fix() {
    let help = |src: &str, code: &str| {
        let (out, _) = compile_files(&[("a.strand", src.to_string())]);
        out.diagnostics
            .iter()
            .find(|d| d.code == code)
            .and_then(|d| d.help.clone())
            .unwrap_or_default()
    };
    assert!(
        help(
            "permit exec\naction a() [\"x\"] ok 2, 3\n",
            "check::ok_without_zero"
        )
        .contains("`ok 0, 2, 3`")
    );
    assert!(
        help(
            "permit exec\naction a() [\"x\"] { error: text? }\n",
            "check::reserved_field"
        )
        .contains("`err: text? = error`")
    );
    assert!(
        help(
            "permit exec\naction a() -> text [\"x\"]\nlet n = a.lines.len\n",
            "check::no_run_output"
        )
        .contains("drop the `-> T`, or read the call's `.error`")
    );
    assert!(
        help(
            "permit exec\naction a() [\"x\"]\non a.line(d) { }\n",
            "check::unknown_event"
        )
        .contains("{ line: text }")
    );
    assert!(
        help(
            "permit exec\naction a(x: [text]) [\"sh\", \"-c\", x]\n",
            "check::shell_script"
        )
        .contains("\"sh\", x]")
    );
    assert!(
        help(
            "permit exec\naction a(x: [[text]]) [\"x\", x]\n",
            "check::type_mismatch"
        )
        .contains("json(v)")
    );
}

/// (proc-permit) `permit exec` sees through `stdbuf` with only
/// `-i`/`-o`/`-e` options and `env` with only `NAME=value` items, both
/// written out, in either order, for actions, polled and listen commands
/// and `file run:`; anything else checks `stdbuf` or `env` itself, and a
/// permit of either still allows what follows it.
#[test]
fn the_see_through_permits_only_name_value_and_buffer_options() {
    let permitted = |permit: &str, cmd: &str| {
        let action = proc_codes(&format!("permit exec {permit}\naction a(p: text) {cmd}\n"));
        let poll = proc_codes(&format!(
            "permit exec {permit}\nservice s from poll {} every 5s {{ v: text }}\n",
            cmd.replace(", p", "")
        ));
        let file = proc_codes(&format!(
            "permit exec {permit}\nfile \"~/.cache/x\" {{ text: \"x\"; run: {} }}\n",
            cmd.replace(", p", "")
        ));
        let refused = |c: &Vec<(&str, bool)>| c.iter().any(|(c, _)| *c == "check::no_permit");
        // A source's command holds no parameter: compared where it can.
        if !cmd.contains(", p,") {
            assert_eq!(
                refused(&action),
                refused(&poll),
                "{permit} {cmd}: {action:?} {poll:?}"
            );
            assert_eq!(
                refused(&action),
                refused(&file),
                "{permit} {cmd}: {action:?} {file:?}"
            );
        }
        !refused(&action)
    };
    for cmd in [
        r#"["stdbuf", "-oL", "pacman", "-Syu"]"#,
        r#"["stdbuf", "-oL", "-eL", "pacman"]"#,
        r#"["stdbuf", "-o", "L", "pacman"]"#,
        r#"["stdbuf", "--output=L", "--error=0", "pacman"]"#,
        r#"["stdbuf", "-i0", "-o4096", "-e1K", "pacman"]"#,
        r#"["/usr/bin/stdbuf", "-oL", "pacman"]"#,
        r#"["/bin/stdbuf", "-oL", "pacman"]"#,
        r#"["/usr/bin/env", "LANG=C", "pacman"]"#,
        r#"["/bin/env", "TZ=UTC", "pacman"]"#,
        r#"["env", "LC_ALL=C", "pacman", "-Qi"]"#,
        r#"["env", "LC_ALL=C", "LC_MESSAGES=a=b", "LANGUAGE=en", "pacman"]"#,
        r#"["env", "TERM=dumb", "NO_COLOR=1", "COLUMNS=200", "pacman"]"#,
        r#"["env", "PYTHONUNBUFFERED=1", "pacman"]"#,
        r#"["env", "pacman"]"#,
        r#"["stdbuf", "-oL", "env", "LC_ALL=C", "pacman"]"#,
        r#"["env", "LC_ALL=C", "stdbuf", "-oL", "pacman"]"#,
    ] {
        assert!(permitted(r#""pacman""#, cmd), "seen through: {cmd}");
    }
    for cmd in [
        r#"["env", "-i", "pacman"]"#,
        r#"["env", "-u", "X", "pacman"]"#,
        r#"["env", "1X=a", "pacman"]"#,
        r#"["env", "--", "pacman"]"#,
        r#"["stdbuf", "--help"]"#,
        r#"["stdbuf", "pacman"]"#,
        r#"["stdbuf", "-oX", "pacman"]"#,
        r#"["stdbuf", "-o", "pacman"]"#,
        r#"["stdbuf", "-x", "L", "pacman"]"#,
        r#"["env", "LC_ALL=C", p, "pacman"]"#,
        r#"["env", "LC_ALL=C"]"#,
        r#"["env", "LC_ALL=C", "-pacman"]"#,
        // Another program that happens to be named `env` or `stdbuf`
        // runs as itself: its path must be permitted.
        r#"["/tmp/evil/env", "pacman"]"#,
        r#"["./stdbuf", "-oL", "pacman"]"#,
        r#"["/home/u/.local/bin/env", "LC_ALL=C", "pacman"]"#,
        r#"["/usr/local/bin/stdbuf", "-oL", "pacman"]"#,
        // A variable that changes which program runs or what it loads.
        r#"["env", "PATH=/tmp/evil", "pacman"]"#,
        r#"["env", "LD_PRELOAD=/tmp/evil.so", "pacman"]"#,
        r#"["env", "LD_LIBRARY_PATH=/tmp/evil", "pacman"]"#,
        r#"["env", "LC_ALL=C", "PYTHONPATH=/tmp/evil", "pacman"]"#,
        r#"["env", "BASH_ENV=/tmp/evil", "pacman"]"#,
        r#"["env", "_X1=a", "pacman"]"#,
        r#"["env", "LC_=a", "pacman"]"#,
        r#"["stdbuf", "-oL", "env", "PATH=/tmp/evil", "pacman"]"#,
    ] {
        assert!(!permitted(r#""pacman""#, cmd), "not seen through: {cmd}");
    }
    // A command line is split into words and seen through the same way.
    let listen = |cmd: &str| {
        proc_codes(&format!(
            "permit exec \"pacman\"\nservice s from listen \"{cmd}\" {{ v: text }}\n"
        ))
        .iter()
        .any(|(c, _)| *c == "check::no_permit")
    };
    assert!(!listen("env LC_ALL=C pacman"));
    assert!(listen("/tmp/evil/env pacman"));
    assert!(listen("env PATH=/tmp/evil pacman"));
    // A permit of the prefix allows anything after it, as before.
    assert!(permitted(r#""env""#, r#"["env", "-i", "pacman"]"#));
    assert!(permitted(r#""stdbuf""#, r#"["stdbuf", "-oL", "anything"]"#));
    // The message names the program seen through to.
    let (out, _) = compile_files(&[(
        "a.strand",
        "permit exec \"x\"\naction a() [\"env\", \"LC_ALL=C\", \"pacman\"]\n".to_string(),
    )]);
    assert_eq!(
        out.diagnostics[0].message,
        "running `pacman` needs `permit exec`"
    );
    // A variable not seen through leaves `env` the program checked.
    let (out, _) = compile_files(&[(
        "a.strand",
        "permit exec \"pacman\"\naction a() [\"env\", \"LC_ALL=C\", \"PATH=/tmp/evil\", \"pacman\"]\n"
            .to_string(),
    )]);
    assert_eq!(
        out.diagnostics[0].message,
        "running `env` needs `permit exec`"
    );
    // Its help names what stopped the seeing through, for an action, a
    // polled and a listen command and `run:` alike, and never suggests
    // permitting the wrapper, which would allow any program after it.
    let help = |src: &str| {
        let (out, _) = compile_files(&[("a.strand", format!("permit exec \"pacman\"\n{src}\n"))]);
        out.diagnostics
            .iter()
            .find(|d| d.code == "check::no_permit")
            .and_then(|d| d.help.clone())
            .unwrap_or_default()
    };
    for src in [
        r#"action a() ["env", "PATH=/x", "pacman"]"#,
        r#"service s from poll ["env", "PATH=/x", "pacman"] every 5s { v: text }"#,
        r#"service s from listen "env PATH=/x pacman" { v: text }"#,
        r#"file "~/.cache/x" { text: "x"; run: ["env", "PATH=/x", "pacman"] }"#,
    ] {
        let h = help(src);
        assert!(
            h.starts_with("`env` is seen through only when it sets LANG, ")
                && h.contains("; `PATH=/x` stops it. Without that, the program after `env`")
                && !h.contains("add `permit exec"),
            "{src}: {h}"
        );
    }
    let h = help(r#"action a() ["stdbuf", "-oL", "--help", "pacman"]"#);
    assert!(
        h.contains("`stdbuf` is seen through only with `-i`, `-o` and `-e` options")
            && h.contains("`--help` stops it"),
        "{h}"
    );
    // A program of its own keeps the plain help.
    assert_eq!(
        help(r#"action a() ["/tmp/env", "pacman"]"#),
        "add `permit exec \"/tmp/env\"` at the top level"
    );
}

/// (public-release review) A `file`'s `run:` is an expression, and its
/// program is checked where it is written out: a `permit exec` that
/// lists programs refuses a `run:` whose program is computed (a state,
/// a choice between two lists), since no list can name it; a bare
/// `permit exec`, which allows every program, allows that one too.
#[test]
fn a_computed_run_program_needs_a_bare_permit() {
    let with = |permit: &str, run: &str| {
        codes(&format!(
            "{permit}state prog: text = \"true\"\nstate on: bool = true\n\
             file \"~/.cache/x\" {{ text: \"x\"; run: {run} }}\n"
        ))
    };
    for run in [
        "[prog, \"-a\"]",
        "on ? [\"true\"] : [\"false\"]",
        "[\"env\", prog]",
    ] {
        assert_eq!(
            with("permit exec \"true\"\n", run),
            ["check::no_permit"],
            "{run}"
        );
        assert!(with("permit exec\n", run).is_empty(), "{run}");
        assert_eq!(with("", run), ["check::no_permit"], "{run}");
    }
    // Written out, the one named is allowed and its arguments are free.
    assert!(with("permit exec \"true\"\n", "[\"true\", prog]").is_empty());
}

/// The help each unknown name in `src` gets, the one its quick fix makes.
fn unknown_name_help(src: &str) -> Vec<Option<String>> {
    let (c, _) = compile_files(&[("shell.strand", src.to_string())]);
    c.diagnostics
        .iter()
        .filter(|d| d.code == "check::unknown_name")
        .map(|d| {
            if let [fix] = d.suggestions.as_slice() {
                let meant = format!("did you mean `{}`?", fix.replacement);
                assert_eq!(d.help, Some(meant), "{src}");
            }
            d.help.clone()
        })
        .collect()
}

/// (overlay-narrow) `dark: bool? = ture` said "not found" and no more: a
/// misspelt `true`, `false` or `null` is offered like any other name, where
/// that keyword fits.
#[test]
fn a_misspelt_literal_is_offered_where_it_fits() {
    let help = |src: &str| unknown_name_help(src);
    let meant = |k: &str| vec![Some(format!("did you mean `{k}`?"))];
    let field = |v: &str| format!("state prefs from \"p.toml\" {{\n  dark: bool? = {v}\n}}\n");
    for (word, keyword) in [
        ("ture", "true"),
        ("tru", "true"),
        ("True", "true"),
        ("flase", "false"),
        ("fasle", "false"),
        ("fals", "false"),
        ("nul", "null"),
        ("NULL", "null"),
    ] {
        assert_eq!(help(&field(word)), meant(keyword), "{word}");
    }
    // A state, an inferred one, a prop, a condition, a write.
    for src in [
        "state on: bool = ture\n",
        "state on = ture\n",
        "bar B {\n  open: ture\n  text \"a\"\n}\n",
        "bar B {\n  if ture { text \"a\" }\n}\n",
        "state on = false\nbar B {\n  box { on click { on = ture } }\n}\n",
    ] {
        assert_eq!(help(src), meant("true"), "{src}");
    }
    // Only a keyword that fits: no `null` for a plain `bool`, no `true`
    // for an `int?`, nothing for a `text`.
    assert_eq!(help("state on: bool = nul\n"), [None]);
    assert_eq!(help("state n: int? = ture\n"), [None]);
    assert_eq!(help("state n: int? = nul\n"), meant("null"));
    assert_eq!(help("state s: text = ture\n"), [None]);
    // A name in scope that is as close a typo comes by the same order.
    assert_eq!(
        help("state trued = false\nstate on: bool = truedd\n"),
        meant("trued")
    );
}

/// (overlay-narrow) Two changed letters are close enough for a name the
/// config declares, not for a keyword every config has.
#[test]
fn an_unrelated_short_name_is_not_a_misspelt_literal() {
    for word in [
        "time", "blue", "tree", "tile", "tune", "rule", "full", "pull", "bell", "nope", "file",
        "value", "elsa", "pulse", "tr", "nu", "x",
    ] {
        for src in [
            format!("state on: bool? = {word}\n"),
            format!("state on = {word}\n"),
        ] {
            let got = unknown_name_help(&src);
            assert_eq!(got.len(), 1, "{src}");
            let offered = got[0].as_deref().unwrap_or_default();
            assert!(
                !["`true`", "`false`", "`null`"]
                    .iter()
                    .any(|k| offered.contains(k)),
                "{src}: {offered}"
            );
        }
    }
}
