//! The freeze review of `docs/spec.md` (decisions.md m5-docs, "spec.md marks what it cannot pin down"): each
//! point the draft marked **(unverified)** is settled here by what the
//! checker and the runtime do, and spec.md states it.
//!
//! - 7.1: a bare number where a length is expected is logical pixels;
//! - 7.2: which comparisons of numbers with units are accepted, for
//!   order and for equality alike;
//! - 6.5: a number key keeps its unit;
//! - 10.4: `@reset` resets its cell on every reload that commits the
//!   declaration with the attribute, not only the first;
//! - 11: a settings file that does not exist gives every field its
//!   default, and reading it creates nothing.

use std::rc::Rc;

use strand_compiler::SourceMap;
use strand_compiler::instantiate::{Instance, SceneMirror, Storage};
use strand_compiler::reconcile::Build;
use strand_compiler::vm::Value;
use strand_compiler::vm::schema_host::SchemaHost;
use strand_core::Runtime;
use strand_dev::workspace::{Analysis, ConfigKey, Input};

fn build(prev: Option<&Build>, files: &[(&str, &str)]) -> Build {
    let mut map = SourceMap::new();
    for (name, text) in files {
        map.add(*name, (*text).to_string());
    }
    Build::compile(prev, map).unwrap_or_else(|d| panic!("{d:#?}"))
}

/// A running instance on the schema host's mock services, one monitor.
struct Shell {
    rt: Runtime,
    inst: Instance,
    scene: SceneMirror,
    last: Build,
}

impl Shell {
    fn boot(files: &[(&str, &str)], storage: Storage) -> Shell {
        let rt = Runtime::new();
        let first = build(None, files);
        let host = Rc::new(SchemaHost::mock(&rt, &first.program.types));
        let screen = host.record(
            "Screen",
            &[
                ("id", Value::text("Mock | DP-1 | Display")),
                ("name", Value::text("DP-1")),
                ("make", Value::text("Mock")),
                ("model", Value::text("DP-1")),
                ("description", Value::text("Display")),
            ],
        );
        host.set(&rt, "screens.all", Value::list(vec![screen]))
            .unwrap();
        let inst = Instance::from_build(&rt, &first, host, storage);
        let mut shell = Shell {
            rt,
            inst,
            scene: SceneMirror::new(),
            last: first,
        };
        shell.flush();
        shell
    }

    fn flush(&mut self) {
        let u = self.inst.flush();
        assert!(u.errors.is_empty(), "{:?}", u.errors);
        self.scene.apply(&u.diff).unwrap();
    }

    fn reload(&mut self, files: &[(&str, &str)]) -> strand_compiler::reconcile::Report {
        let next = build(Some(&self.last), files);
        let report = self.inst.reload(&next);
        self.last = next;
        self.flush();
        report
    }
}

/// The diagnostics' codes for one file, checked as `strand check` does.
fn codes(text: &str) -> Vec<String> {
    told(text).into_iter().map(|(code, _)| code).collect()
}

/// The diagnostics' codes, and what they say with their help.
fn told(text: &str) -> Vec<(String, String)> {
    let dir = std::env::temp_dir().join(format!("strand-spec-{}", std::process::id()));
    let uri = format!("file://{}/bar.strand", dir.display());
    let an = Analysis::offline(
        ConfigKey::Single(uri.clone()),
        vec![Input::new(uri, "bar.strand".into(), text.into())],
        strand_dev::server::schema(),
    );
    an.compiled
        .diagnostics
        .iter()
        .map(|d| {
            let help = d.help.as_deref().unwrap_or_default();
            (d.code.to_string(), format!("{} | {help}", d.message))
        })
        .collect()
}

/// spec.md 7.1: `width: 90` is 90 logical pixels, the same value as
/// `width: 90px`; a percentage is not.
#[test]
fn a_bare_number_for_a_length_is_logical_pixels() {
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "bar Top {\n  box { width: 90 }\n  box { width: 90px }\n  box { width: 90% }\n}\n",
        )],
        Storage::none(),
    );
    let scene = shell.scene.render();
    let widths: Vec<&str> = scene
        .lines()
        .filter_map(|l| l.split_whitespace().find(|w| w.starts_with("width=")))
        .collect();
    assert_eq!(widths.len(), 3, "{scene}");
    assert_eq!(widths[0], widths[1], "{scene}");
    assert_ne!(widths[0], widths[2], "{scene}");
    drop(shell.rt);
}

/// spec.md 7.2: a comparison takes two plain numbers, two values of the
/// same kind, or a length, angle or percentage beside a plain number
/// (which takes its unit), and a length beside a percentage; a duration
/// compares only with a duration, and different units never mix.
#[test]
fn mixed_unit_comparisons() {
    let accepted = [
        "1 < 2.5",
        "10px < 20px",
        "10px < 20",
        "90deg > 45",
        "40% < 50",
        "40% < 50%",
        "10px < 50%",
        "1s < 500ms",
    ];
    let rejected = [
        "1s < 2",
        "2 < 1s",
        "10px < 1s",
        "90deg < 10px",
        "40% < 90deg",
    ];
    let file = |cmp: &str| format!("bar Top {{\n  text {cmp} ? \"a\" : \"b\"\n}}\n");
    for cmp in accepted {
        assert_eq!(codes(&file(cmp)), Vec::<String>::new(), "{cmp}");
    }
    for cmp in rejected {
        assert_eq!(codes(&file(cmp)), ["check::type_mismatch"], "{cmp}");
    }
    // A bare number is never a duration: the one diagnostic is the type
    // mismatch, where `2ms` checks clean.
    let prop = |p: &str| format!("bar Top {{\n  box {{ {p} }}\n}}\n");
    assert_eq!(codes(&prop("stagger: 2")), [STAGGER_BARE]);
    assert_eq!(codes(&prop("stagger: 2ms")), Vec::<String>::new());
}

/// spec.md 7.2 (review): beside a `float`, and where one is wanted, a
/// percentage is its fraction: `5%` is 0.05. It was 5, so `level += 5%` made
/// 0.5 into 5.5% and `level > 50%` was never true, with nothing said.
#[test]
fn a_percentage_beside_a_float_is_its_fraction() {
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "state level = 0.5\nstate step: float = 5%\nlet w = 10%\nbar Top {\n  \
             text num(level, 3) { on click { level += 5%; level -= step; level = level + w } }\n  \
             text level > 40% ? \"over\" : \"under\"\n  \
             text 15% < level ? \"above\" : \"below\"\n  \
             text level == 50% ? \"half\" : \"changed\"\n  \
             text num(0.5 - w, 3)\n}\n",
        )],
        Storage::none(),
    );
    assert_eq!(
        shell.scene.texts(),
        ["0.500", "over", "above", "half", "0.400"]
    );
    let n = shell.scene.find_text("0.500").unwrap();
    let mut shell = shell;
    shell.inst.event(n, "click", Vec::new());
    shell.flush();
    assert_eq!(
        shell.scene.texts(),
        ["0.600", "over", "above", "changed", "0.400"]
    );
    drop(shell.rt);
}

/// spec.md 7.2 (final-review): so it is wherever a value goes on its way to a
/// `float`: a declared `let`, an argument, a default, a result, a field, a
/// list's item, and each branch of a `?:`, `??` or `match` that goes there.
#[test]
fn a_percentage_is_its_fraction_wherever_a_float_takes_it() {
    let v = "0.050";
    for (decls, shown) in [
        ("let step: float = 5%", "step"),
        ("let p = 5%\nlet step: float = p", "step"),
        ("fn f(x: float) -> float { x }", "f(5%)"),
        ("fn f() -> float { 5% }", "f()"),
        ("fn f() -> float { let p = 5%; p }", "f()"),
        ("type D { n: float }\nlet d = D(n: 5%)", "d.n"),
        ("let xs: [float] = [5%]", "xs[0] ?? 9"),
        ("let xs: [float] = [half, 5%]", "xs[1] ?? 9"),
        (
            "let d: [text: float] = [\"a\": 5%, \"b\": half]",
            "d[\"a\"] ?? 9",
        ),
        ("state on = true", "on ? 5% : half"),
        ("state on = false", "on ? half : 5%"),
        ("state on = true", "match on { true => 5%, false => half }"),
        ("state p: percent? = 5%", "p ?? half"),
        ("state p: percent? = 5%\nlet q: float? = p", "q ?? 9"),
        ("state p: percent? = null\nlet q: float? = p", "q ?? 0.05"),
        ("state p: percent? = null", "p ?? 0.05"),
        ("state x: float? = null", "x ?? 5%"),
        ("", "min(half + 5%, 5%)"),
        ("", "clamp(half + 60%, 0%, 5%)"),
        ("", "[half].map(x => 5%).sum() + 0 * half"),
        ("", "-(half - 55%)"),
    ] {
        let shell = Shell::boot(
            &[(
                "bar.strand",
                &format!("state half = 0.5\n{decls}\nbar Top {{ text num({shown}, 3) }}\n"),
            )],
            Storage::none(),
        );
        assert_eq!(shell.scene.texts(), [v], "{decls}: {shown}");
        drop(shell.rt);
    }
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "component Gauge(at: float = 5%) { text num(at, 3) }\n\
             bar Top { Gauge {}\n Gauge { at: 50% } }\n",
        )],
        Storage::none(),
    );
    assert_eq!(shell.scene.texts(), [v, "0.500"]);
    drop(shell.rt);
}

/// spec.md 7.2 (final-review): the place a value goes to says what its
/// percentage is, not the branch or item beside it: `width: on ? 100% : 300`
/// is the whole width, and was 1 pixel.
#[test]
fn a_percentage_beside_a_number_stays_one_where_a_length_is_wanted() {
    let decls = "state on = true\nstate n = 3\nstate f = 300.0\nstate q: percent? = 100%\n\
                 state saved: float? = null\ntype D { w: length }\n\
                 fn typed() -> length { on ? 100% : 300 }\n\
                 fn takes(w: length) -> length { w }\n";
    let width = |decl: &str, value: &str| {
        let src = format!("{decls}{decl}\nbar Top {{ box {{ id: it; width: {value} }} }}\n");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        let scene = shell.scene.render();
        drop(shell.rt);
        let mut words = scene.split_whitespace();
        words.find(|w| w.starts_with("width=")).unwrap().to_string()
    };
    let whole = width("", "100%");
    assert_ne!(whole, width("", "100"));
    for (decl, value) in [
        ("", "on ? 100% : 300"),
        ("", "on ? 100% : 0"),
        ("", "!on ? 300 : 100%"),
        ("", "on ? 100% : f"),
        ("", "on ? (n == 3 ? 100% : 200) : 300"),
        ("", "!on ? 300 : (n == 3 ? 100% : 200)"),
        ("", "match n { 3 => 100%, _ => 0 }"),
        ("", "match n { 4 => 0, _ => 100% }"),
        ("", "q ?? 300"),
        ("", "saved ?? 100%"),
        ("let w: length = on ? 100% : 300", "w"),
        ("state w: length = 5\nlet v = w", "on ? 100% : v"),
        ("let d = D(w: on ? 100% : 300)", "d.w"),
        ("let ws: [length] = [300, 100%]", "ws[1] ?? 5"),
        ("", "typed()"),
        ("", "takes(on ? 100% : 300)"),
    ] {
        assert_eq!(width(decl, value), whole, "{decl}: {value}");
        let file = format!("{decls}{decl}\nbar Top {{ box {{ width: {value} }} }}\n");
        assert_eq!(codes(&file), Vec::<String>::new(), "{decl}: {value}");
    }
    let drawn = |body: &str, value: &str| {
        let body = body.replace("@", value);
        let src = format!("{decls}bar Top {{ box {{ {body} }} }}\n");
        assert_eq!(codes(&src), Vec::<String>::new(), "{body}");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        let scene = shell.scene.render();
        drop(shell.rt);
        scene
    };
    for body in [
        "radius: @",
        "x: @",
        "height: @",
        "max_width: @",
        "width: @ ~ 200ms",
        "width: 5; when on { width: @ }",
        "x: 0; enter { x: @ }",
        "row { gap: 3; box { width: @ } }",
    ] {
        let whole = drawn(body, "50%");
        assert!(whole.contains("50%"), "{body}: {whole}");
        for value in [
            "on ? 50% : 12",
            "!on ? 12 : 50%",
            "match n { 3 => 50%, _ => f }",
        ] {
            assert_eq!(drawn(body, value), whole, "{body}: {value}");
        }
    }
    // Where nothing says, it stays a percentage, and the check says so.
    for (decl, value) in [
        ("let w = on ? 100% : 300", "w"),
        ("let w = !on ? 300 : 100%", "w"),
        ("let w = match n { 3 => 100%, _ => 300 }", "w"),
        ("let w = q ?? 300", "w"),
        ("let w = saved ?? 100%", "w"),
        ("let ws = [100%, 300]", "ws[0] ?? 5"),
        ("let ws = [300, 100%]", "ws[1] ?? 5"),
        ("let ws = [\"a\": 300.0, \"b\": 100%]", "ws[\"b\"] ?? 5"),
        ("fn w() { on ? 100% : 300 }", "w()"),
    ] {
        assert_eq!(width(decl, value), whole, "{decl}: {value}");
        let file = format!("{decls}{decl}\nbar Top {{ box {{ width: {value} }} }}\n");
        assert_eq!(
            codes(&file),
            ["check::percent_or_number"],
            "{decl}: {value}"
        );
    }
}

/// spec.md 7.2 (final-review): a number that nothing says is a fraction makes
/// none of the percentage beside it, or written to it. Taken for one by its
/// type alone, `100% - (on ? 20% : 0)` was 1 pixel and `Card { w: 100% }`
/// with a default of 300 was one too.
#[test]
fn a_number_that_may_be_no_fraction_keeps_the_percentage() {
    let decls = "state on = true\nstate n = 3\nstate p = 30%\nstate q: percent? = 20%\n\
                 let half: float = 0.5\nlet gap = 20.0\n\
                 component Card(w = 300) { box { width: w } }\n\
                 component Fade(w = 0) { box { width: w } }\n";
    let widths = |src: &str| -> Vec<String> {
        let shell = Shell::boot(&[("bar.strand", src)], Storage::none());
        let scene = shell.scene.render();
        drop(shell.rt);
        let words = scene.split_whitespace();
        words
            .filter_map(|w| w.strip_prefix("width="))
            .map(str::to_string)
            .collect()
    };
    let warned = ["check::percent_or_number"].as_slice();
    for (decl, body, is, codes_are) in [
        // Beside a value that holds a percentage itself.
        ("", "box { width: 100% - (on ? 20% : 0) }", "80%", &[][..]),
        ("", "box { width: 80% - (on ? 0 : 20%) }", "80%", &[]),
        ("", "box { width: 100% - (q ?? 0) }", "80%", &[]),
        ("", "box { width: 50% + (on ? p : 0) }", "80%", &[]),
        (
            "",
            "box { width: (100% - (n == 3 ? 20% : 10)) }",
            "80%",
            &[],
        ),
        (
            "",
            "box { width: 100% - match n { 3 => 20%, _ => 0 } }",
            "80%",
            &[],
        ),
        (
            "let w = 100% - (on ? 20% : 0)",
            "box { width: w }",
            "80%",
            &[],
        ),
        (
            "let w = 160% * (on ? half : 1)",
            "box { width: w }",
            "80%",
            &[],
        ),
        (
            "let w = half * (on ? 160% : 50%)",
            "box { width: w }",
            "80%",
            &[],
        ),
        // Beside a number that says nothing.
        ("", "box { width: 100% - gap }", "80%", warned),
        (
            "component Less(g = 20) { box { width: 100% - g } }",
            "Less {}",
            "80%",
            warned,
        ),
        // Given to one that has no declared type.
        ("", "Card { w: 80% }", "80%", &[]),
        ("", "Card { w: on ? 80% : 200 }", "80%", warned),
        ("", "Fade { w: 80% }", "80%", warned),
        (
            "component Any(w) { box { width: w } }",
            "Any { w: 80% }\n Any { w: on ? 80% : 8% }",
            "80%",
            &[],
        ),
        (
            "",
            "row { for w in [80%] key w { box { width: w } } }",
            "80%",
            &[],
        ),
        // In a list, a dictionary, or a list of lists.
        (
            "let ws = !on ? [300, 200] : [80%, 50%]",
            "box { width: ws[0] ?? 5 }",
            "80%",
            warned,
        ),
        (
            "let ws = match n { 4 => [300], _ => [80%] }",
            "box { width: ws[0] ?? 5 }",
            "80%",
            warned,
        ),
        (
            "let ws = [[300], [80%]]",
            "box { width: (ws[1] ?? [])[0] ?? 5 }",
            "80%",
            warned,
        ),
        (
            "let ws = [300.5] + [80%]",
            "box { width: ws[1] ?? 5 }",
            "80%",
            warned,
        ),
        (
            "let ws = !on ? [\"a\": 300.0] : [\"a\": 80%]",
            "box { width: ws[\"a\"] ?? 5 }",
            "80%",
            warned,
        ),
    ] {
        let src = format!("{decls}{decl}\nbar Top {{ {body} }}\n");
        let widths = widths(&src);
        assert!(!widths.is_empty(), "{decl}: {body}");
        assert!(widths.iter().all(|w| w == is), "{decl}: {body}: {widths:?}");
        assert_eq!(codes(&src), codes_are, "{decl}: {body}");
    }
    // A token's first value is its only type.
    let token = |src: &str, path: &str| {
        let shell = Shell::boot(&[("bar.strand", src)], Storage::none());
        let value = format!("{:?}", shell.scene.tokens.lookup(path));
        let scene = shell.scene.render();
        drop(shell.rt);
        (value, scene)
    };
    let set = |first: &str, then: &str| {
        format!(
            "component Pill() tokens {{ w: {first} }} {{ box {{ width: $Pill.w }} }}\n\
             tokens base {{ gap: {first}; override Pill.w: {then} }}\nuse tokens base\n\
             bar Top {{ Pill {{}}\n box {{ set {{ $gap: {then} }}; width: $gap }} }}\n"
        )
    };
    for (first, codes_are) in [
        ("300", &[][..]),
        ("80%", &[]),
        (
            "0",
            &["check::percent_or_number", "check::percent_or_number"],
        ),
    ] {
        let src = set(first, "80%");
        assert_eq!(codes(&src), codes_are, "{first}");
        let (value, scene) = token(&src, "Pill.w");
        assert_eq!(value, "Some(Length(Percent(80.0)))", "{first}");
        assert!(scene.contains("80%"), "{first}: {scene}");
    }
    let (value, scene) = token(&set("0.5", "80%"), "Pill.w");
    assert!(value.contains("0.8"), "{value}");
    assert!(scene.contains("0.8"), "{scene}");
    for (decl, body, codes_are) in [
        // `reduce` goes on from its start.
        (
            "",
            "box { width: [30%, 50%].reduce(0, (a, x) => a + x) }",
            &[][..],
        ),
        (
            "",
            "box { width: [30%, 80%].reduce(300, (a, x) => x) }",
            &[],
        ),
        // Whole numbers go with it where plain ones do.
        ("", "Card { w: !on ? n * 40 : 80% }", warned),
        (
            "let ws: [float]? = null",
            "box { width: 80%; opacity: (ws ?? (on ? [] : []))[0] ?? 1 }",
            &[],
        ),
    ] {
        let src = format!("{decls}{decl}\nbar Top {{ {body} }}\n");
        assert_eq!(widths(&src), ["80%"], "{decl}: {body}");
        assert_eq!(codes(&src), codes_are, "{decl}: {body}");
    }
    // Where a `float` is wanted, the sum is still one of percentages.
    for (decl, body, codes_are) in [
        (
            "let by = on ? 20% : 0",
            "box { opacity: 100% - by }",
            warned,
        ),
        (
            "component Dim(by = 0) { box { opacity: 100% - by } }",
            "Dim { by: 20% }",
            &["check::percent_or_number", "check::percent_or_number"],
        ),
        ("", "box { opacity: (on ? 100% : 0) - 20% }", &[]),
        ("", "box { opacity: (on ? 300% : 0) - 220% }", &[]),
        ("", "box { opacity: 1.0 - (on ? 20% : 0) }", &[]),
    ] {
        let src = format!("{decls}{decl}\nbar Top {{ {body} }}\n");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        let scene = shell.scene.render();
        drop(shell.rt);
        assert!(scene.contains("opacity=0.8"), "{decl}: {body}: {scene}");
        assert_eq!(codes(&src), codes_are, "{decl}: {body}");
    }
    // Percentages made elsewhere stay so where `float`s are declared, which
    // the check says once.
    for (decl, read) in [
        ("let xs: [float] = ps", "xs[0] ?? 0"),
        ("let xs: [float] = on ? ps : [0.5]", "xs[0] ?? 0"),
        ("let xs: [float] = none ?? ps", "xs[0] ?? 0"),
        ("let xs: [float] = ps + [50%]", "xs[0] ?? 0"),
        ("fn first(xs: [float]) -> float { xs[0] ?? 0 }", "first(ps)"),
        ("fn same(x: float) -> float { x }", "ps.map(same)[0] ?? 0"),
        ("", "ps.map((x: float) => x)[0] ?? 0"),
    ] {
        let src = format!(
            "state on = true\nlet none: [percent]? = null\nlet ps = [20%, 70%]\n{decl}\n\
             bar Top {{ text num({read}, 1) }}\n"
        );
        assert_eq!(codes(&src), warned, "{decl}: {read}");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        assert_eq!(shell.scene.texts(), ["20.0"], "{decl}: {read}");
        drop(shell.rt);
    }
    for decl in [
        "let xs: [float] = [20%, 70%]",
        "let xs: [float] = ps.map(p => p / 100%)",
        "let xs: [float] = on ? [20%] : [0.5]",
        "let xs = on ? [0.2] : ([50%] + [n])",
    ] {
        let src = format!(
            "state on = true\nstate n = 30.5\nlet ps = [20%, 70%]\n{decl}\n\
             bar Top {{ text num(xs[0] ?? 0, 1) }}\n"
        );
        let mixed = if decl.contains('+') { warned } else { &[] };
        assert_eq!(codes(&src), mixed, "{decl}");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        assert_eq!(shell.scene.texts(), ["0.2"], "{decl}");
        drop(shell.rt);
    }
    // A pattern, and an item looked for, are read as the value is.
    for (decl, value) in [
        (
            "state w = 80%",
            "match w { 80% => \"is\", _ => \"is not\" }",
        ),
        (
            "let w = !on ? 300 : 80%",
            "match w { 80% => \"is\", _ => \"is not\" }",
        ),
        (
            "let w: float = 80%",
            "match w { 80% => \"is\", _ => \"is not\" }",
        ),
        (
            "let ws = !on ? [300] : [80%]",
            "ws.contains(80%) ? \"is\" : \"is not\"",
        ),
        (
            "let ws: [float] = [80%]",
            "ws.contains(80%) ? \"is\" : \"is not\"",
        ),
    ] {
        let src = format!("{decls}{decl}\nbar Top {{ text {value} }}\n");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        assert_eq!(shell.scene.texts(), ["is"], "{decl}: {value}");
        drop(shell.rt);
    }
    // Written to one in a handler.
    for (state, write, is, codes_are) in [
        ("state w = 300", "w = 80%", "80%", &[][..]),
        ("state w = 300.0", "w = on ? 80% : 5", "80%", warned),
        ("state w = 0", "w = 80%", "80%", warned),
        ("state w = 0", "w += 80%", "80%", warned),
        ("state w = 50.0", "w += 30%", "80%", &[]),
        ("state w = 30%", "w += on ? 50% : 0", "80%", &[]),
        ("state ws = [300]", "ws = [80%]", "80%", &[]),
        ("state ws = [300]", "ws[0] = 80%", "80%", &[]),
        ("state ws = [300]", "ws = []; ws.push(80%)", "80%", &[]),
        ("state ws = [300]", "ws.insert(0, 80%)", "80%", &[]),
        ("state w: length = 300", "w = 80%", "80%", &[]),
        ("state w: float = 300", "w = 80%", "0.8", &[]),
    ] {
        let read = if state.contains("ws") {
            "ws[0] ?? 5"
        } else {
            "w"
        };
        let src = format!(
            "state on = true\n{state}\nbar Top {{\n  box {{ width: {read} }}\n  \
             text \"go\" {{ on click {{ {write} }} }}\n}}\n"
        );
        assert_eq!(codes(&src), codes_are, "{state}: {write}");
        let mut shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        let go = shell.scene.find_text("go").unwrap();
        shell.inst.event(go, "click", Vec::new());
        shell.flush();
        let scene = shell.scene.render();
        drop(shell.rt);
        let wide = format!("width={is}");
        let found = scene.split_whitespace().any(|w| w == wide);
        assert!(found, "{state}: {write}: {scene}");
    }
}

/// spec.md 7.2 (final-review): a number that is a fraction is known for one
/// through a name, a list, a component's parameter or a lambda's.
#[test]
fn a_fraction_is_one_through_names_lists_and_parameters() {
    let decls = "state level = 0.6\nlet cores: [float] = [0.6, 0.7]\nlet same = level\n\
                 component Mild(v = 0.6) { text v > 50% ? \"over\" : \"under\" }\n\
                 fn of() { level * 1.0 }\n\
                 fn declared() -> int { let x: float = 70%; x > 50% ? 1 : 0 }\ntype D { v: float }\nlet ds = [D(v: 0.6)]\n";
    let over = |c: &str| format!("text {c} ? \"over\" : \"under\"");
    for body in [
        over("same > 50%"),
        over("of() > 50%"),
        over("level / 2 > 20%"),
        over("1.0 - level < 50%"),
        over("1 - level < 50%"),
        over("(cores[0] ?? 0) > 50%"),
        over("cores.sum() / 2 > 50%"),
        over("60px / 100px > 50%"),
        over("min(level, 1) > 50%"),
        over("cores.map(c => c > 50%)[0] ?? false"),
        over("cores.reduce(0, (n, c) => c > 50% ? n + 1 : n) == 2"),
        over("(ds.first?.v ?? 0) > 50%"),
        over("level > (level > 50% ? 50% : 70%)"),
        over("cores.map((c: float) => c > 50%)[0] ?? false"),
        over("cores.reduce(0, (a, c) => a + c) > 50%"),
        over("declared() == 1"),
        "Meter { v: level }".to_string(),
        "Mild {}".to_string(),
        "Mild { v: 60% }".to_string(),
        format!("for c in [0.6] key c {{ {} }}", over("c > 50%")),
        format!("for d in ds key d.v {{ {} }}", over("d.v > 50%")),
    ] {
        let meter = "component Meter(v) { text v > 50% ? \"over\" : \"under\" }\n";
        let meter = if body.starts_with("Meter") { meter } else { "" };
        let src = format!("{decls}{meter}bar Top {{ {body} }}\n");
        assert_eq!(codes(&src), Vec::<String>::new(), "{body}");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        assert_eq!(shell.scene.texts(), ["over"], "{body}");
        drop(shell.rt);
    }
    // One of percent is compared in percent, as a literal is.
    let decls = "state p = 60%\ncomponent Over(limit = 50) \
                 { text p > limit ? \"over\" : \"under\" }\n";
    for (body, codes_are) in [
        ("Over {}".to_string(), &[][..]),
        (over("p > (p > 10 ? 50% : 0)"), &[]),
        (
            over("p > (p > 10 ? 50 : 0.5)"),
            &["check::percent_or_number"],
        ),
    ] {
        let src = format!("{decls}bar Top {{ {body} }}\n");
        assert_eq!(codes(&src), codes_are, "{body}");
        let shell = Shell::boot(&[("bar.strand", &src)], Storage::none());
        assert_eq!(shell.scene.texts(), ["over"], "{body}");
        drop(shell.rt);
    }
}

/// spec.md 7.2 (final-review): what a percentage in the wrong place is told
/// is what puts it right: `1% - p`, as the first help had it, is no `1 - p`.
#[test]
fn a_misplaced_percentage_is_told_what_to_write() {
    for (body, says) in [
        (
            "slider { value: <-> v }",
            "reads and writes `float`, but this is `percent`",
        ),
        ("box { on click { v += 5 } }", "this holds a percentage"),
        ("box { opacity: 1 - v }", "`1.0 - p`"),
        ("box { width: 100% - 20 }", "`100% - 20%`"),
    ] {
        let file = format!("state v = 50%\nbar Top {{ {body} }}\n");
        let told = told(&file);
        assert_eq!(told.len(), 1, "{body}: {told:?}");
        assert_eq!(told[0].0, "check::type_mismatch", "{body}");
        assert!(told[0].1.contains(says), "{body}: {told:?}");
    }
}

/// spec.md 7.2 (final-review): a whole number beside a percentage is no
/// `float`: compared, it is read in percent, and `100% - 20` is a load error
/// as `100% - 20px` is. Taken for a `float`, it made that -19.
#[test]
fn a_whole_number_beside_a_percentage_is_no_fraction() {
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "state p = 40%\nbar Top {\n  text p > 30 ? \"over\" : \"under\"\n  \
             text 50 > p ? \"below\" : \"above\"\n  text p == 40 ? \"is\" : \"is not\"\n  \
             text p < 20 * 2 + 1 ? \"less\" : \"more\"\n  \
             text p < 0.5 ? \"less\" : \"more\"\n}\n",
        )],
        Storage::none(),
    );
    assert_eq!(shell.scene.texts(), ["over", "below", "is", "less", "less"]);
    drop(shell.rt);
    for body in [
        "width: 100% - 20",
        "width: 100% - (20)",
        "width: 100% - 10 * 2",
        "width: 20 + 50%",
        "width: -20 + 50%",
        "opacity: 1 - 5%",
        "opacity: (50%) + 10",
    ] {
        let file = format!("bar Top {{\n  box {{ {body} }}\n}}\n");
        assert_eq!(codes(&file), ["check::type_mismatch"], "{body}");
    }
    for body in ["opacity: 1.0 - 5%", "width: 100% / 2", "width: 100% * 2"] {
        let file = format!("bar Top {{\n  box {{ {body} }}\n}}\n");
        assert_eq!(codes(&file), Vec::<String>::new(), "{body}");
    }
}

/// spec.md 7.2 (review): a percentage is not added to a length, whose share
/// it is of not being known (`100% - 20px` was 80%), nor to an `int`.
#[test]
fn a_percentage_is_not_added_to_a_length() {
    let file = |body: &str| {
        format!("state w = 4px\nstate n: int = 1\nbar Top {{\n  box {{ {body} }}\n}}\n")
    };
    for body in [
        "width: 100% - 20px",
        "width: 20px + 100%",
        "width: 100% - w",
        "on click { w += 5% }",
        "on click { n += 5% }",
        "text num(n + 5%, 0)",
        "text num(20px % 3%, 0)",
    ] {
        assert_eq!(codes(&file(body)), ["check::type_mismatch"], "{body}");
    }
    for body in [
        "width: 100% - 20%",
        "width: 50% * 2",
        "width: 50% / 2",
        "width: n > 1 ? 20px : 50%",
    ] {
        assert_eq!(codes(&file(body)), Vec::<String>::new(), "{body}");
    }
}

/// The code `stagger: 2` is refused with.
const STAGGER_BARE: &str = "check::type_mismatch";

/// One bar of `src` on the mock services, laid out 120x64 and painted
/// with the renderer `strand run` uses: its pixels.
fn paint(src: &str) -> Vec<u8> {
    use strand_scene::{PaintTarget, Painter as _, Scale, Size, SurfaceId};
    let rt = Runtime::new();
    let first = build(None, &[("bar.strand", src)]);
    let host = Rc::new(SchemaHost::mock(&rt, &first.program.types));
    let screen = host.record(
        "Screen",
        &[
            ("id", Value::text("Mock | DP-1 | Display")),
            ("name", Value::text("DP-1")),
            ("make", Value::text("Mock")),
            ("model", Value::text("DP-1")),
            ("description", Value::text("Display")),
        ],
    );
    host.set(&rt, "screens.all", Value::list(vec![screen]))
        .unwrap();
    let inst = Instance::from_build(&rt, &first, host, Storage::none());
    let u = inst.flush();
    assert!(u.errors.is_empty(), "{:?}", u.errors);
    let mut scene = SceneMirror::new();
    scene.apply(&u.diff).unwrap();
    let font = std::fs::read(strand_text::test_font_path()).unwrap();
    let engine = strand_text::TextEngine::new(strand_text::FontConfig::isolated(vec![
        std::sync::Arc::new(font),
    ]));
    let mut render =
        strand_render::Renderer::new(strand_render::TextBackend::Inline(Box::new(engine)));
    assert!(render.apply(u.diff).is_empty());
    let bar = scene.roots()[0];
    let (w, h) = (120, 64);
    render.attach_surface(SurfaceId(1), bar);
    render.configure_surface(SurfaceId(1), Size::new(w, h), Scale::ONE);
    let mut px = vec![0u8; (w * h * 4) as usize];
    let target = PaintTarget::new(&mut px, Size::new(w, h), w * 4, Scale::ONE, 0).unwrap();
    render.paint(
        SurfaceId(1),
        &mut target.at(std::time::Duration::from_secs(1)),
    );
    drop(inst);
    px
}

/// spec.md 7.1: where an angle is expected a bare number is degrees:
/// `rotate: 45` paints what `rotate: 45deg` paints (radians or turns
/// would not), and not what `rotate: 0` or `rotate: 90deg` paints.
#[test]
fn a_bare_number_for_an_angle_is_degrees() {
    let bar = |r: &str| {
        paint(&format!(
            "bar Top {{\n  bg: #ffffff\n  box {{ x: 30; y: 12; width: 60; height: 12; \
             bg: #ff0000; rotate: {r} }}\n}}\n"
        ))
    };
    let bare = bar("45");
    assert!(bare == bar("45deg"), "rotate: 45 is not rotate: 45deg");
    assert!(bare != bar("0"), "rotate: 45 did not turn the box");
    assert!(bare != bar("90deg"));
}

/// spec.md 7.2: lengths in different units (`px`, `ch`, `%`) compare by
/// their numbers as written; a comparison resolves neither a `ch` against
/// a font nor a percentage against a size, so `2ch < 10px` is true
/// although 2ch is wider than 10px in any text font.
#[test]
fn lengths_in_different_units_compare_as_written() {
    for cmp in ["2ch < 10px", "10px > 2ch", "2ch < 10%", "4ch < 5ch"] {
        assert_eq!(
            codes(&format!("bar Top {{\n  text {cmp} ? \"a\" : \"b\"\n}}\n")),
            Vec::<String>::new(),
            "{cmp}"
        );
    }
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "bar Top {\n  text 2ch < 10px ? \"ch-as-written\" : \"ch-resolved\"\n  \
             text 30px < 2ch ? \"px-resolved\" : \"px-as-written\"\n}\n",
        )],
        Storage::none(),
    );
    assert!(
        shell.scene.find_text("ch-as-written").is_some()
            && shell.scene.find_text("px-as-written").is_some(),
        "{}",
        shell.scene.render()
    );
    drop(shell.rt);
}

/// A line that compares with `cmp`.
fn equality_file(cmp: &str) -> String {
    format!("bar Top {{\n  text {cmp} ? \"a\" : \"b\"\n}}\n")
}

/// spec.md 7.2: two numbers whose units mix compare for equality by
/// their numbers as written: lengths in different units, a percentage
/// beside a length, a bare number beside a length, angle or percentage,
/// and seconds beside milliseconds (lowering keeps durations in ms).
#[test]
fn equality_compares_numbers_as_written() {
    for cmp in [
        "1 == 1.0",
        "10px == 10",
        "10px != 20px",
        "2ch == 2px",
        "50% == 50px",
        "50% == 50",
        "90deg == 90",
        "1s == 1000ms",
        "1s != 2s",
    ] {
        assert_eq!(codes(&equality_file(cmp)), Vec::<String>::new(), "{cmp}");
    }
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "bar Top {\n  text 2ch == 2px ? \"ch-eq\" : \"ch-ne\"\n  \
             text 50% != 50px ? \"pct-ne\" : \"pct-eq\"\n  \
             text 1s == 1000ms ? \"s-eq\" : \"s-ne\"\n  \
             text 10px == 10 ? \"bare-eq\" : \"bare-ne\"\n}\n",
        )],
        Storage::none(),
    );
    for want in ["ch-eq", "pct-eq", "s-eq", "bare-eq"] {
        assert!(
            shell.scene.find_text(want).is_some(),
            "{want}: {}",
            shell.scene.render()
        );
    }
    drop(shell.rt);
}

/// spec.md 7.2: `==` and `!=` take numbers by the ordering rule, so units
/// that never mix are a load error for equality as for order (the checker
/// change proposed in decisions.md m5-docs3, round 3, landed by the
/// integrator: m5-integration-w3).
#[test]
fn equality_takes_numbers_by_the_ordering_rule() {
    for cmp in [
        "90deg == 90px",
        "90px != 90deg",
        "1s == 1000",
        "1000 == 1s",
        "1s == 1000px",
        "1s != 1000%",
        "40% == 90deg",
    ] {
        assert_eq!(
            codes(&equality_file(cmp)),
            ["check::type_mismatch"],
            "{cmp}"
        );
    }
}

/// spec.md 6.5: a key is an identity, not an equality: a number key keeps
/// its unit, so `2px` and `2ch` mount two copies although `2ch == 2px`.
#[test]
fn a_number_key_keeps_its_unit() {
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "bar Top {\n  for w in [2px, 2ch] key w {\n    text \"copy\"\n  }\n}\n",
        )],
        Storage::none(),
    );
    let copies = shell.scene.texts().iter().filter(|t| *t == "copy").count();
    assert_eq!(copies, 2, "{}", shell.scene.render());
    drop(shell.rt);
}

/// spec.md 10.4: `@reset` resets its cell on the reload that adds it, and
/// on every later reload that commits the declaration with it still
/// there, so it is meant to be removed after one save.
#[test]
fn at_reset_resets_on_every_reload_that_keeps_it() {
    let src = |reset: bool, other: &str| {
        format!(
            "{}state a = 1\nstate b = 1\nbar Top {{ text join(\" \", a, b, \"{other}\") }}\n",
            if reset { "@reset " } else { "" }
        )
    };
    let mut shell = Shell::boot(&[("t.strand", &src(false, "x"))], Storage::none());
    let set = |shell: &mut Shell| {
        shell.inst.set_value("t", "a", Value::int(7)).unwrap();
        shell.inst.set_value("t", "b", Value::int(7)).unwrap();
        shell.flush();
    };
    set(&mut shell);
    let report = shell.reload(&[("t.strand", &src(true, "x"))]);
    assert_eq!(report.reset, [("t.a".to_string(), "@reset".to_string())]);
    assert_eq!(shell.inst.value_of("t", "a").unwrap(), Value::int(1));
    assert_eq!(shell.inst.value_of("t", "b").unwrap(), Value::int(7));
    // A later edit of the same file that keeps the attribute resets it
    // again.
    set(&mut shell);
    let report = shell.reload(&[("t.strand", &src(true, "y"))]);
    assert_eq!(report.reset, [("t.a".to_string(), "@reset".to_string())]);
    assert_eq!(shell.inst.value_of("t", "a").unwrap(), Value::int(1));
    // So does a reload for another file's edit.
    set(&mut shell);
    let report = shell.reload(&[("t.strand", &src(true, "y")), ("u.strand", "state c = 1\n")]);
    assert_eq!(report.reset, [("t.a".to_string(), "@reset".to_string())]);
    assert_eq!(shell.inst.value_of("t", "a").unwrap(), Value::int(1));
    // Removed, the cell is kept again.
    set(&mut shell);
    let report = shell.reload(&[
        ("t.strand", &src(false, "y")),
        ("u.strand", "state c = 1\n"),
    ]);
    assert!(report.reset.is_empty(), "{report:?}");
    assert_eq!(shell.inst.value_of("t", "a").unwrap(), Value::int(7));
}

/// spec.md 11: a settings file that does not exist yet gives every field
/// its default, and reading it writes nothing.
#[test]
fn a_missing_settings_file_gives_every_default() {
    let dir = std::env::temp_dir().join(format!("strand-spec-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let shell = Shell::boot(
        &[(
            "bar.strand",
            "state prefs from \"prefs.toml\" { compact: bool = true; size: int = 3; name: text = \"n\" }\n\
             bar Top { text join(\" \", prefs.compact, prefs.size, prefs.name) }\n",
        )],
        Storage::in_dirs(dir.join("state"), dir.join("config")),
    );
    assert!(
        shell.scene.find_text("true 3 n").is_some(),
        "{}",
        shell.scene.render()
    );
    assert!(!dir.join("config/prefs.toml").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
