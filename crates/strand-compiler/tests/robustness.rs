//! The parser and the checker never panic, always terminate quickly, and
//! lexing stays lossless on arbitrary damaged input: 10,000 random edits of
//! the design fixtures, plus pathological nesting.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::{Duration, Instant};

use strand_compiler::diagnostic::{Style, render};
use strand_compiler::syntax::{dump, lexer, parse};
use strand_compiler::{FileId, SourceMap};
use strand_test_support::gate::Gates;

/// splitmix64: small, deterministic, good enough to drive edits.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// Fragments worth inserting: every token class, keywords in odd places,
/// unbalanced brackets and quotes, multi-byte characters.
const FRAGMENTS: &[&str] = &[
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    ",",
    ";",
    ":",
    ".",
    "\n",
    "\r\n",
    "\r",
    " ",
    "\t",
    "=>",
    "->",
    "<->",
    "?.",
    "??",
    "?",
    "~",
    "=",
    "==",
    "!=",
    "<",
    ">=",
    "&&",
    "||",
    "!",
    "-",
    "+=",
    "*",
    "/",
    "%",
    "&",
    "|",
    "'",
    "$",
    "$x",
    "$a.2",
    "#",
    "#fff",
    "#needle",
    "@",
    "@reset",
    "\"",
    "\"str\"",
    "\"\\u{",
    "//",
    "when ",
    "if ",
    "else ",
    "match ",
    "for ",
    " in ",
    " key ",
    "on ",
    "change ",
    "after ",
    "every ",
    "while ",
    "state ",
    "let ",
    "export ",
    "persist",
    "component ",
    "bar ",
    "tokens ",
    "extends ",
    "override ",
    "use ",
    "palette ",
    "service ",
    "from ",
    "dbus ",
    "permit ",
    "fn ",
    "keyframes ",
    "enter ",
    "exit ",
    "slot",
    "set ",
    "play ",
    "await ",
    "enum ",
    "type ",
    "true",
    "null",
    "_",
    "x",
    "Foo",
    "text ",
    "1",
    "0.5",
    "1.5s",
    "12px",
    "40%",
    "270deg",
    "4ch",
    "12pz",
    "1.",
    "…",
    "‹",
    "¤",
    "é",
    "\u{0}",
];

fn fixtures() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "strand"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect()
}

fn boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn mutate(rng: &mut Rng, src: &mut String) {
    let edits = 1 + rng.below(4);
    for _ in 0..edits {
        let at = boundary(src, rng.below(src.len() + 1));
        match rng.below(10) {
            // Delete a short range.
            0..=2 => {
                let end = boundary(src, at + 1 + rng.below(24));
                src.replace_range(at..end, "");
            }
            // Insert a fragment.
            3..=6 => src.insert_str(at, FRAGMENTS[rng.below(FRAGMENTS.len())]),
            // Truncate.
            7 => src.truncate(at),
            // Duplicate a range somewhere else.
            8 => {
                let end = boundary(src, at + rng.below(80));
                let chunk = src[at..end].to_string();
                let to = boundary(src, rng.below(src.len() + 1));
                src.insert_str(to, &chunk);
            }
            // Delete a whole line.
            _ => {
                let start = src[..at].rfind('\n').map_or(0, |i| i + 1);
                let end = src[at..].find('\n').map_or(src.len(), |i| at + i + 1);
                src.replace_range(start..end, "");
            }
        }
    }
}

/// Parses `src` with every invariant checked; returns how long parsing
/// took and the diagnostic codes.
fn check(src: &str, render_too: bool) -> (Duration, Vec<&'static str>) {
    let started = Instant::now();
    let result = catch_unwind(AssertUnwindSafe(|| parse(FileId::default(), src)));
    let elapsed = started.elapsed();
    let parsed = match result {
        Ok(p) => p,
        Err(_) => panic!("parser panicked on:\n----\n{src}\n----"),
    };
    let (tokens, _) = lexer::lex(src);
    let joined: String = tokens.iter().map(|t| t.span.text(src)).collect();
    assert_eq!(joined, src, "lexer lost bytes");
    for d in &parsed.diagnostics {
        assert!(
            !d.labels.is_empty(),
            "diagnostic without a label: {d:?}\n----\n{src}"
        );
        for l in &d.labels {
            let r = l.span.range();
            assert!(
                r.end <= src.len() && src.is_char_boundary(r.start) && src.is_char_boundary(r.end),
                "bad label span {r:?} in {d:?}"
            );
        }
    }
    // Every node lies inside its parent, even in a damaged tree: the LSP's
    // node-at-offset lookup and reload identity rely on it.
    let len = src.len() as u32;
    dump::tree(&parsed.file).walk(&mut |node, parent| {
        assert!(
            node.span.start <= node.span.end && node.span.end <= len,
            "bad span {:?} on `{}`\n----\n{src}\n----",
            node.span,
            node.label
        );
        if let Some(parent) = parent {
            assert!(
                parent.span.contains(node.span),
                "`{}` {:?} escapes `{}` {:?}\n----\n{src}\n----",
                node.label,
                node.span,
                parent.label,
                parent.span
            );
        }
    });
    // The checker runs on every damaged tree too (the reload pipeline and
    // the LSP check what does not parse cleanly).
    let map = SourceMap::single("fuzz.strand", String::from(src)).0;
    let compiled = match catch_unwind(AssertUnwindSafe(|| strand_compiler::compile(&map))) {
        Ok(c) => c,
        Err(_) => panic!("checker panicked on:\n----\n{src}\n----"),
    };
    for d in &compiled.diagnostics {
        assert!(!d.labels.is_empty(), "diagnostic without a label: {d:?}");
        for l in &d.labels {
            let r = l.span.range();
            assert!(
                r.end <= src.len() && src.is_char_boundary(r.start) && src.is_char_boundary(r.end),
                "bad label span {r:?} in {d:?}\n----\n{src}\n----"
            );
        }
    }
    if render_too {
        let out = catch_unwind(AssertUnwindSafe(|| {
            render(
                &parsed.diagnostics,
                &SourceMap::single("fuzz.strand", String::from(src)).0,
                Style::Plain,
            )
        }));
        assert!(out.is_ok(), "rendering panicked on:\n----\n{src}\n----");
    }
    (elapsed, parsed.diagnostics.iter().map(|d| d.code).collect())
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

/// 10,000 edits by default; `STRAND_FUZZ_ITERS` and `STRAND_FUZZ_SEED`
/// allow longer nightly runs.
#[test]
fn ten_thousand_random_edits() {
    let bases = fixtures();
    let iters = env_u64("STRAND_FUZZ_ITERS").unwrap_or(10_000);
    let mut rng = Rng(env_u64("STRAND_FUZZ_SEED").unwrap_or(0x5eed_5742_a9d0));
    let mut worst = Duration::ZERO;
    let started = Instant::now();
    for i in 0..iters {
        let mut src = bases[rng.below(bases.len())].clone();
        mutate(&mut rng, &mut src);
        // Sometimes keep damaging the same text.
        if rng.below(4) == 0 {
            mutate(&mut rng, &mut src);
        }
        worst = worst.max(check(&src, i % 50 == 0).0);
    }
    let total = started.elapsed();
    eprintln!("{iters} edits: total {total:?}, worst parse {worst:?}");
    // Generous bounds for unoptimised builds on a shared machine; a stuck
    // or quadratic parser blows through them by orders of magnitude.
    let mut gates = Gates::default();
    gates.check(worst < Duration::from_secs(1), || {
        format!("slowest parse took {worst:?}")
    });
    gates.check(total < Duration::from_secs(120), || {
        format!("10k parses took {total:?}")
    });
    gates.hold();
}

#[test]
fn random_bytes() {
    let mut rng = Rng(42);
    for _ in 0..2_000 {
        let len = rng.below(200);
        let src: String = (0..len)
            .map(|_| FRAGMENTS[rng.below(FRAGMENTS.len())])
            .collect();
        check(&src, false);
    }
}

#[test]
fn pathological_nesting_reports_instead_of_overflowing() {
    let n = 100_000;
    let mut gates = Gates::default();
    // Unclosed brackets that cannot start an item are skipped as junk,
    // not nested into, so they report something other than `too_deep`.
    for src in [
        "(".repeat(n),
        "[".repeat(n),
        format!("component X {}", "{".repeat(n)),
    ] {
        let (elapsed, codes) = check(&src, true);
        assert!(!codes.is_empty(), "nothing reported for {}", &src[..20]);
        gates.check(elapsed < Duration::from_secs(5), || {
            format!("{elapsed:?} on {}", &src[..20])
        });
    }
    let cases = [
        format!("component X {{ {} }}", "box {".repeat(n)),
        format!("let x = {}1", "!".repeat(n)),
        format!("let x = {}1", "-".repeat(n)),
        format!("let x = {}1", "a ?? ".repeat(n)),
        format!("let x = {}1", "a ? b : ".repeat(n)),
        format!("let x = {}1", "x => ".repeat(n)),
        format!("let x = {}1", "match a { _ => ".repeat(n)),
        format!("let x = a{}", ".b".repeat(n)),
        format!("let x = f{}", "(x)".repeat(n)),
        format!(
            "component X {{ on click {{ {} }} }}",
            "if a {} else ".repeat(n)
        ),
        format!("state x: {}int = 1", "[".repeat(n)),
        format!("let x = {}", "(".repeat(n) + &")".repeat(n)),
        format!(
            "component X {{ on click {{ {} }} }}",
            "for a in b { ".repeat(n)
        ),
        format!("component X {{ {} }}", "if a { ".repeat(n)),
        format!("let x = {}", "[".repeat(n)),
        format!("let x = {}1", "a + ".repeat(n)),
        // A chain on a parenthesised chain counts on top of it, so these
        // are thousands of levels deep, not a few hundred.
        format!(
            "let x = {}1{}",
            "(".repeat(120),
            format!("{})", " + 1".repeat(130)).repeat(120)
        ),
        format!(
            "let x = {}a{}",
            "(".repeat(120),
            format!("{})", ".b".repeat(130)).repeat(120)
        ),
        format!("let x = a{}{}", ".b".repeat(250), " + 1".repeat(250)),
    ];
    for src in &cases {
        // Run on a thread with the default 2 MiB stack used by test threads.
        let src2 = src.clone();
        let handle = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || check(&src2, true))
            .unwrap();
        let (elapsed, codes) = handle
            .join()
            .unwrap_or_else(|_| panic!("panicked on {}", &src[..60]));
        // Deep input is reported, never silently cut off, and once.
        assert!(
            codes.contains(&"syntax::too_deep"),
            "{codes:?} on {}",
            &src[..60]
        );
        assert!(codes.len() <= 2, "{codes:?} on {}", &src[..60]);
        // What did parse stays within the limit later passes rely on (a
        // dump spends two levels on each `else if`).
        let height = tree_height(&dump::tree(&parse(FileId::default(), src).file));
        assert!(height <= 2 * 256 + 8, "{height} levels on {}", &src[..60]);
        gates.check(elapsed < Duration::from_secs(5), || {
            format!("{elapsed:?} on {}", &src[..60])
        });
    }
    gates.hold();
}

/// The height of a dump tree, walked without recursion. A dump has more
/// levels than the AST (the item, the `let`), so callers allow some.
fn tree_height(root: &dump::TreeNode) -> usize {
    let mut stack = vec![(root, 1)];
    let mut height = 0;
    while let Some((node, depth)) = stack.pop() {
        height = height.max(depth);
        stack.extend(node.children.iter().map(|c| (c, depth + 1)));
    }
    height
}

/// The checker grows its stack per expression, so a tree deeper than the
/// parser allows (built here by hand) costs heap on a small thread instead
/// of overflowing it.
#[test]
fn the_checker_survives_a_tree_deeper_than_the_parser_allows() {
    use strand_compiler::check;
    use strand_compiler::syntax::ast::{BinaryOp, Expr, ExprKind, ItemKind};
    let src = "let x = 1\n";
    let mut parsed = parse(FileId::default(), src);
    let Some(ItemKind::Let(l)) = parsed.file.items.first_mut().map(|i| &mut i.kind) else {
        panic!("no let in {:?}", parsed.file);
    };
    let one = l.value.clone();
    for _ in 0..5_000 {
        let lhs = std::mem::replace(&mut l.value, one.clone());
        l.value = Expr {
            span: one.span,
            kind: ExprKind::Binary {
                op: BinaryOp::Add,
                lhs: Box::new(lhs),
                rhs: Box::new(one.clone()),
            },
        };
    }
    let schema = strand_compiler::schema::Schema::builtin();
    let modules = [check::Module {
        file: parsed.file_id,
        name: "deep",
        ast: &parsed.file,
        text: src,
    }];
    let errors = std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn_scoped(s, || {
                let checked = check::check(&modules, schema);
                let errors: Vec<_> = checked.diagnostics.iter().map(|d| d.code).collect();
                // The deep HIR is dropped on the test's own stack.
                (errors, checked)
            })
            .unwrap()
            .join()
            .unwrap()
    });
    assert!(errors.0.is_empty(), "{:?}", errors.0);
}

/// miette panics drawing a column past 65,535; such lines (minified or
/// generated configs) are reported one line each instead.
#[test]
fn errors_far_along_a_long_line_render() {
    for src in [
        format!("bar T {{ x: {}}} }}", " ".repeat(70_000)),
        format!("let x = {}1 +", "1 + ".repeat(20_000)),
        format!(
            "component A {{ text \"{}\" {{ width: 12pz }} }}",
            "é".repeat(70_000)
        ),
    ] {
        let (_, codes) = check(&src, true);
        assert!(!codes.is_empty());
        let parsed = parse(FileId::default(), &src);
        let out = render(
            &parsed.diagnostics,
            &SourceMap::single("long.strand", src.clone()).0,
            Style::Plain,
        );
        assert!(
            out.contains("long.strand:1:"),
            "{}",
            &out[..out.len().min(300)]
        );
        assert!(out.len() < 10_000, "the long line was drawn");
    }
}

/// Whether a `persist` state's type is data walks each record type once,
/// however many fields reach it: 28 levels of a record holding two of
/// the next were 2^28 walks of the last one, so a short file hung the
/// load.
#[test]
fn a_record_reached_by_many_paths_is_walked_once() {
    let levels = 28;
    let mut src = format!("type T{levels} {{ a: int; b: int }}\n");
    for i in (0..levels).rev() {
        src.push_str(&format!("type T{i} {{ a: T{n}; b: T{n} }}\n", n = i + 1));
    }
    src.push_str("state s: T0? = null persist\n");
    let (map, _) = SourceMap::single("dag.strand", src);
    let started = Instant::now();
    let out = strand_compiler::compile(&map);
    let elapsed = started.elapsed();
    assert!(
        out.diagnostics.is_empty(),
        "{}",
        render(&out.diagnostics, &map, Style::Plain)
    );
    gate(elapsed, Duration::from_secs(1), "a 28-level record DAG");
}

/// The gate of a test with one, at its end. These watch the whole compile
/// and no count could: the regression of 9ab60ef8 added 12% to the allocations
/// of its chain and 15 times to the time (decisions.md robustness).
#[track_caller]
fn gate(took: Duration, limit: Duration, what: &str) {
    let mut gates = Gates::default();
    gates.check(took < limit, || format!("{what}: {took:?} of {limit:?}"));
    gates.hold();
}

/// A large paste of broken code stays cheap: each unknown name's
/// did-you-mean once scanned every name in scope with a full edit
/// distance (6,000 lets and 3,000 unknowns took 31 s in a debug build).
/// Candidates are now ruled out by length and shared letters first, and a
/// file stops suggesting after its first 200 unknown names.
#[test]
fn many_unknown_names_stay_cheap() {
    let mut src = String::new();
    for i in 0..6000 {
        src.push_str(&format!("let value_{i} = {i}\n"));
    }
    for i in 0..3000 {
        src.push_str(&format!("let use_{i} = valeu_{i} + missing_name_{i}\n"));
    }
    let (map, _) = SourceMap::single("big.strand", src);
    let started = Instant::now();
    let out = strand_compiler::compile(&map);
    let elapsed = started.elapsed();
    assert_eq!(out.errors(), 6000);
    // The first 200 unknowns are 100 lines: each `valeu_i` gets `value_i`,
    // no `missing_name_i` is close to anything.
    let with_help = out.diagnostics.iter().filter(|d| d.help.is_some()).count();
    assert_eq!(with_help, 100);
    gate(
        elapsed,
        Duration::from_secs(15),
        "6,000 lets and 3,000 unknowns",
    );
}

/// Overloaded calls nested deep check in linear time: the overload is
/// chosen by the call's shape (`material(image: …)`), and calls the shape
/// cannot tell apart (`radial(x, 40%)`) try overloads only a bounded depth
/// deep. Each level once cost three checks of everything below it.
#[test]
fn nested_overloaded_calls_stay_cheap() {
    let depth = 24;
    let mut image = String::from("\"a.png\"");
    let mut mask = String::from("center");
    let mut colour = String::from("$accent");
    for _ in 0..depth {
        image = format!("material(image: {image})");
        mask = format!("radial({mask}, 40%)");
        colour = format!("oklch(from {colour}, l: l + 0.01)");
    }
    let src = format!("let p = {image}\nlet m = {mask}\nlet c = {colour}\n");
    let (map, _) = SourceMap::single("deep.strand", src);
    let started = Instant::now();
    let out = strand_compiler::compile(&map);
    let elapsed = started.elapsed();
    // `image:` takes a path, not a palette, at every level but the last.
    assert!(out.errors() > 0);
    gate(elapsed, Duration::from_secs(2), "nested overloaded calls");
}

/// (review) `reduce` learns its `init`'s type before it checks the call, so
/// one in another's `init` was checked twice at each level: 40 of them, a
/// line of a kilobyte, never ended.
#[test]
fn nested_reduce_calls_stay_cheap() {
    let mut x = String::from("0");
    for _ in 0..60 {
        x = format!("[0].reduce({x}, (a, b) => a + b)");
    }
    let (map, _) = SourceMap::single("deep.strand", format!("let t = {x}\n"));
    let started = Instant::now();
    let out = strand_compiler::compile(&map);
    let elapsed = started.elapsed();
    assert_eq!(out.errors(), 0, "{:?}", out.diagnostics.first());
    gate(elapsed, Duration::from_secs(2), "nested reduce calls");
}

/// Components whose parameters are inferred from callers are ordered in
/// linear time: a chain of 3,000 (each calling the next) checks about as
/// fast as the same chain with typed parameters.
#[test]
fn long_inferred_component_chains_stay_cheap() {
    let n = 3000;
    let mut src = String::new();
    for i in 0..n {
        if i + 1 < n {
            src.push_str(&format!("component C{i}(x) {{ C{} x }}\n", i + 1));
        } else {
            src.push_str(&format!("component C{i}(x) {{ text x }}\n"));
        }
    }
    src.push_str("bar Top { edge: top; C0 \"hi\" }\n");
    let (map, _) = SourceMap::single("chain.strand", src);
    let started = Instant::now();
    let out = strand_compiler::compile(&map);
    let elapsed = started.elapsed();
    assert_eq!(out.errors(), 0, "{:?}", out.diagnostics.first());
    gate(
        elapsed,
        Duration::from_secs(5),
        "a chain of 3,000 components",
    );
}

/// A long `extends` chain of token sets is checked without rebuilding
/// the chain per entry.
#[test]
fn long_token_extends_chains_stay_cheap() {
    let n = 4000;
    let mut src = String::from("tokens t0 { gap { k0: 1px } }\n");
    for i in 1..n {
        src.push_str(&format!(
            "tokens t{i} extends t{} {{ gap {{ k{i}: 1px }} override gap {{ k0: 2px }} }}\n",
            i - 1
        ));
    }
    let (map, _) = SourceMap::single("tokens.strand", src);
    let started = Instant::now();
    let out = strand_compiler::compile(&map);
    let elapsed = started.elapsed();
    assert_eq!(out.errors(), 0, "{:?}", out.diagnostics.first());
    gate(
        elapsed,
        Duration::from_secs(5),
        "a chain of 4,000 token sets",
    );
}

/// Whole-number states handed on through list literals (`a1 = [a0][0]`)
/// are followed like direct hand-offs, and hand-offs the checker does not
/// follow precisely (`[a0].first ?? 0`) are followed over-approximately
/// after a few passes: a chain of 800 never costs a pass per link.
#[test]
fn long_whole_number_hand_off_chains_stay_cheap() {
    let n = 800;
    let mut gates = Gates::default();
    for link in ["[{prev}][0]", "[{prev}].first ?? 0"] {
        let mut src = String::new();
        for i in 0..n {
            src.push_str(&format!("state a{i} = 0\n"));
        }
        src.push_str("bar B { edge: top; box { on click {\n  a0 = 0.5\n");
        for i in 1..n {
            let prev = format!("a{}", i - 1);
            src.push_str(&format!("  a{i} = {}\n", link.replace("{prev}", &prev)));
        }
        src.push_str("} } }\n");
        let (map, _) = SourceMap::single("chain.strand", src);
        let started = Instant::now();
        let out = strand_compiler::compile(&map);
        let elapsed = started.elapsed();
        assert_eq!(out.errors(), 0, "{link}: {:?}", out.diagnostics.first());
        gates.check(elapsed < Duration::from_secs(3), || {
            format!("{link}: {elapsed:?}")
        });
    }
    gates.hold();
}

/// A rolled-back overload attempt spends none of the did-you-mean budget:
/// every typo inside an ambiguous overloaded call gets its help.
#[test]
fn overload_attempts_keep_the_suggestion_budget() {
    let n = 100;
    let mut src = String::new();
    for i in 0..n {
        src.push_str(&format!("let m{i} = radial(batery, 40%)\n"));
    }
    let (map, _) = SourceMap::single("typos.strand", src);
    let out = strand_compiler::compile(&map);
    let typos: Vec<_> = out
        .diagnostics
        .iter()
        .filter(|d| d.code == "check::unknown_name")
        .collect();
    assert_eq!(typos.len(), n);
    for d in typos {
        assert_eq!(d.help.as_deref(), Some("did you mean `battery`?"));
    }
}

/// The over-approximate hand-offs of a late pass stop where no fraction
/// can pass: a long chain elsewhere does not turn `sel = a5.round()` into
/// a float, nor an index, a condition or a `.len`.
#[test]
fn late_pass_hand_offs_stop_at_whole_results() {
    let mut src = String::new();
    for i in 0..6 {
        src.push_str(&format!("state a{i} = 0\n"));
    }
    src.push_str(
        "state sel = 0\nstate at = 0\nstate n = 0\nstate pick = 0\nstate xs: [int] = [1, 2]\n",
    );
    src.push_str("bar B { edge: top; height: 32\n");
    src.push_str("  text \"x\" { max_lines: sel }\n  text \"y\" { max_lines: at }\n");
    src.push_str("  text \"z\" { max_lines: n }\n  text \"w\" { max_lines: pick }\n");
    src.push_str("  box { on click {\n    a0 = 0.5\n");
    for i in 1..6 {
        src.push_str(&format!("    a{i} = [a{}].first ?? 0\n", i - 1));
    }
    src.push_str("    sel = a5.round()\n    at = xs[a5.floor()] ?? 0\n");
    src.push_str("    n = [a5].len\n    pick = a5 > 1 ? 1 : 2\n  } }\n}\n");
    let (map, _) = SourceMap::single("late.strand", src);
    let out = strand_compiler::compile(&map);
    assert_eq!(out.errors(), 0, "{:#?}", out.diagnostics);
}
