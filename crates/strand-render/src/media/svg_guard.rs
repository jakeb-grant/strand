//! (review) What an SVG is held to before it is drawn. The path of one may
//! come from any program on the session bus (a notification's picture, a
//! tray item's icon, a player's cover), and the parser and the renderer
//! under us bound little themselves: elements nested a few thousand deep,
//! or masks each masked by the next, overflow the stack, which ends the
//! whole shell; a filter of four billion octaves, or patterns drawn in
//! patterns, keep the one thread that reads pictures for good.
//!
//! [`with_tree`] is the one way an SVG is parsed: [`strand_icons::xml`]'s
//! scan of the text, then [`measure`] of the document (how deep its
//! elements and what they refer to nest, and how many there are with every
//! reference followed), then usvg. [`draw`] is the one way it is drawn: the
//! layers it holds at once and the pixels its filters visit are added up
//! first. All of it is set far above any drawing seen (thousands of times
//! an icon's), so what is refused is a file made to be refused.
//!
//! What this counts is not all that can take long: a style sheet's
//! selectors, a dash a thousandth of a pixel long, a path that crosses
//! itself at every edge. So only a [`plain`] SVG is drawn in the shell's
//! own process, where there is another to draw the rest
//! ([`crate::image::draw_svgs_apart`]).

use std::collections::HashMap;

use resvg::{tiny_skia, usvg};
use usvg::roxmltree::{Document, Node, NodeId, ParsingOptions};

/// How deep elements may nest, each reference (`use`, a mask, a clip path,
/// a pattern, a marker, a filter's image) counted as nesting what it names.
const MAX_LEVELS: u32 = 1000;

/// Nesting up to here is parsed and drawn on the caller's stack (2 MiB on
/// the image worker), past it on a thread with [`STACK`].
const LEVELS_INLINE: u32 = 128;

/// The stack of a deeply nested SVG's own thread.
#[cfg(not(target_family = "wasm"))]
const STACK: usize = 32 << 20;

/// How many elements there may be with every reference followed, 64 bytes
/// of attributes counted as one more. usvg holds some 500 bytes for each.
const MAX_ELEMENTS: u64 = 2_000_000;

/// The longest [`plain`] SVG, the most stops its gradients may have, and the
/// most pixels its elements may cover were each as large as the box: about
/// a second's.
const MAX_PLAIN: usize = 32 << 10;
const MAX_PLAIN_STOPS: usize = 64;
const MAX_PLAIN_PIXELS: u64 = 1 << 27;

/// How many times a style rule may be held against an element.
const MAX_MATCHES: u64 = 50_000_000;

/// What a declared entity may expand to in all.
const ENTITY_BYTES: usize = 16 << 20;

/// The bytes of the layers alive at once.
const MAX_LAYER_BYTES: f64 = (1u64 << 30) as f64;

/// What drawing may cost, in steps of about a nanosecond.
const MAX_STEPS: f64 = 1e10;

/// Parses `text` and calls `f` with its tree, or says why not.
pub(crate) fn with_tree<R: Send>(
    text: &str,
    f: impl FnOnce(&usvg::Tree) -> R + Send,
) -> Result<R, String> {
    let doc = parse(text)?;
    let levels = measure(&doc, MAX_ELEMENTS)?;
    let run = || {
        usvg::Tree::from_xmltree(&doc, &super::svg::options())
            .map(|tree| f(&tree))
            .map_err(|e| e.to_string())
    };
    if levels <= LEVELS_INLINE {
        return run();
    }
    #[cfg(target_family = "wasm")]
    return Err(format!("it nests {levels} deep"));
    #[cfg(not(target_family = "wasm"))]
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("strand-svg".into())
            .stack_size(STACK)
            .spawn_scoped(s, run)
            .map_err(|e| e.to_string())?
            .join()
            .unwrap_or_else(|p| std::panic::resume_unwind(p))
    })
}

/// (review) Whether drawing `text` into `px` pixels can only take a moment,
/// whatever its numbers: a short file of shapes in colours and gradients,
/// with nothing that is drawn again elsewhere (`use`, a mask, a pattern),
/// styled by rules or dashed. Read by the names of its elements alone, in any
/// namespace, so one that is not known is not plain. Most symbolic icons
/// are.
pub(crate) fn plain(text: &str, px: u64) -> bool {
    const DRAWN: &[&str] = &[
        "svg",
        "g",
        "path",
        "rect",
        "circle",
        "ellipse",
        "line",
        "polyline",
        "polygon",
        "defs",
        "linearGradient",
        "radialGradient",
        "stop",
        "title",
        "desc",
        "metadata",
    ];
    // What Inkscape and others write beside a drawing.
    const NOTES: &[&str] = &[
        "namedview",
        "grid",
        "guide",
        "page",
        "perspective",
        "RDF",
        "Work",
        "format",
        "type",
        "creator",
        "Agent",
        "rights",
        "date",
        "license",
        "License",
        "permits",
        "requires",
    ];
    // An entity or an escape could spell what is looked for below.
    if text.len() > MAX_PLAIN || text.contains(['&', '\\']) {
        return false;
    }
    let dashed = text.match_indices("stroke-dasharray").any(|(i, name)| {
        let value = text[i + name.len()..]
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '=' | '"' | '\''));
        !value.starts_with("none")
    });
    if dashed {
        return false;
    }
    let (mut stops, mut covered) = (0, 0u64);
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        if rest.starts_with(['/', '?']) {
            continue;
        }
        if let Some(comment) = rest.strip_prefix("!--") {
            let Some(end) = comment.find("-->") else {
                return false;
            };
            rest = &comment[end..];
            continue;
        }
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '/' | '>'));
        let name = &rest[..end.unwrap_or(rest.len())];
        let name = name.rsplit(':').next().unwrap_or(name);
        stops += usize::from(name == "stop");
        covered = covered.saturating_add(px);
        if !(DRAWN.contains(&name) || NOTES.contains(&name))
            || stops > MAX_PLAIN_STOPS
            || covered > MAX_PLAIN_PIXELS
        {
            return false;
        }
    }
    true
}

fn parse(text: &str) -> Result<Document<'_>, String> {
    strand_icons::xml::scan(text.as_bytes(), ENTITY_BYTES)?;
    let options = ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    Document::parse_with_options(text, options).map_err(|e| e.to_string())
}

/// The tree of an SVG held in another's `data:` URL. The outer one's
/// measure counts the URL's length for each time it is drawn, so this one
/// may have no more elements than its length gives, references followed;
/// it nests little enough for the stack it is met on, and holds no other.
pub(crate) fn nested(data: &[u8]) -> Option<usvg::Tree> {
    let doc = parse(std::str::from_utf8(data).ok()?).ok()?;
    let levels = measure(&doc, data.len() as u64 / 8).ok()?;
    if levels > LEVELS_INLINE {
        return None;
    }
    let mut options = super::svg::options();
    options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
    usvg::Tree::from_xmltree(&doc, &options).ok()
}

// --- The document -----------------------------------------------------------

/// What a style rule's selector ends in: the elements it may style, or
/// more.
enum Subject<'a> {
    Any,
    Tag(&'a str),
    Class(&'a str),
    Id(&'a str),
}

/// The style rules that name an element by id or say `inherit`, and how
/// many there are.
#[derive(Default)]
struct Styles<'a> {
    rules: Vec<Rule<'a>>,
    count: u64,
}

struct Rule<'a> {
    subjects: Vec<Subject<'a>>,
    named: Vec<Named<'a>>,
    inherits: bool,
}

/// How often what an element refers to is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Times {
    Once,
    /// `fill` and `stroke` are handed down: for each element in it.
    Each,
    /// A marker is too, and drawn at each point of a path.
    Point,
}

/// A reference in a value: the id, and how often it is drawn.
type Named<'a> = (&'a str, Times);

/// The ids `url(#…)` names in `value`, `prop` the property it is the value
/// of (`None`: `value` is declarations, which name their own).
fn urls<'a>(prop: Option<&str>, value: &'a str, out: &mut Vec<Named<'a>>) {
    let mut from = 0;
    while let Some(at) = value[from..].find("url(") {
        let start = from + at + 4;
        let end = value[start..].find(')').map_or(value.len(), |e| start + e);
        let name = value[start..end].trim_matches(|c: char| c.is_whitespace() || "'\"".contains(c));
        let prop = prop.unwrap_or_else(|| {
            let decl = value[..start].rfind(';').map_or(0, |i| i + 1);
            &value[decl..start]
        });
        if let Some(id) = name.strip_prefix('#') {
            let times = if prop.contains("marker") {
                Times::Point
            } else if prop.contains("fill") || prop.contains("stroke") {
                Times::Each
            } else {
                Times::Once
            };
            out.push((id.trim(), times));
        }
        from = end;
    }
}

impl<'a> Styles<'a> {
    fn read(css: &'a str) -> Styles<'a> {
        let mut s = Styles::default();
        for rule in css.split('}') {
            let Some((selectors, body)) = rule.split_once('{') else {
                continue;
            };
            s.count += 1;
            let mut named = Vec::new();
            urls(None, body, &mut named);
            let inherits = body.contains("inherit");
            if named.is_empty() && !inherits {
                continue;
            }
            let subjects = selectors.split(',').map(|one| {
                let last = one
                    .trim()
                    .rsplit(|c: char| c.is_whitespace() || ">+~".contains(c))
                    .next()
                    .unwrap_or_default();
                let word = |from: usize| {
                    let rest = &last[from..];
                    let end = rest.find(['.', '#', '[', ':']).unwrap_or(rest.len());
                    &rest[..end]
                };
                if last.contains(['*', '/', ']', '(', '@']) {
                    Subject::Any
                } else if let Some(i) = last.find('.') {
                    Subject::Class(word(i + 1))
                } else if let Some(i) = last.find('#') {
                    Subject::Id(word(i + 1))
                } else if word(0).is_empty() {
                    Subject::Any
                } else {
                    Subject::Tag(word(0))
                }
            });
            s.rules.push(Rule {
                subjects: subjects.collect(),
                named,
                inherits,
            });
        }
        s
    }

    /// What the rules that may style `n` name; whether one says `inherit`.
    fn named(&self, n: Node<'_, '_>, out: &mut Vec<Named<'a>>) -> bool {
        let mut inherits = false;
        for rule in &self.rules {
            let styled = rule.subjects.iter().any(|s| match s {
                Subject::Any => true,
                Subject::Tag(t) => n.tag_name().name() == *t,
                Subject::Id(i) => n.attribute("id") == Some(*i),
                Subject::Class(c) => n
                    .attribute("class")
                    .is_some_and(|v| v.split_whitespace().any(|w| w == *c)),
            });
            if styled {
                out.extend(rule.named.iter().copied());
                inherits |= rule.inherits;
            }
        }
        inherits
    }
}

/// One element measured.
#[derive(Clone, Copy, Default)]
struct Size {
    /// How deep it nests by itself, and with what it refers to.
    height: u32,
    levels: u32,
    /// Its elements by itself, what it `use`s among them; the points of
    /// their paths; and its elements with what they refer to.
    own: u64,
    points: u64,
    all: u64,
}

/// How deep `doc` nests with every reference followed, or why it is
/// refused: too deep, more than `most` elements that way, or a reference
/// to what holds it. The walk keeps its own stack and measures each element once.
fn measure(doc: &Document<'_>, most: u64) -> Result<u32, String> {
    #[derive(Clone, Copy)]
    enum State {
        New,
        Open,
        Done(Size),
    }
    let css: String = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "style")
        .flat_map(|n| n.children().filter_map(|c| c.text()))
        .collect::<Vec<_>>()
        .join("\n");
    let styles = Styles::read(&css);
    let nodes = doc.descendants().count();
    if styles.count.saturating_mul(nodes as u64) > MAX_MATCHES {
        return Err("it has too many style rules".into());
    }
    let mut ids: HashMap<&str, Vec<NodeId>> = HashMap::new();
    for n in doc.descendants().filter(Node::is_element) {
        if let Some(id) = n.attribute("id") {
            ids.entry(id).or_default().push(n.id());
        }
    }
    let mut state = vec![State::New; nodes];
    // What an element refers to: nodes, each with how often it is drawn.
    let refers = |n: Node<'_, '_>, out: &mut Vec<(NodeId, Times)>| {
        let mut named: Vec<Named<'_>> = Vec::new();
        let mut at = Some(n);
        while let Some(e) = at {
            let mut inherits = false;
            for a in e.attributes() {
                let (name, value) = (a.name(), a.value());
                inherits |= value.contains("inherit");
                if name == "href" {
                    let follows = matches!(
                        e.tag_name().name(),
                        "use" | "pattern" | "mask" | "clipPath" | "marker" | "filter" | "feImage"
                    );
                    if let (true, Some(id)) = (follows, value.trim().strip_prefix('#')) {
                        named.push((id, Times::Once));
                    }
                } else {
                    urls((name != "style").then_some(name), value, &mut named);
                }
            }
            inherits |= styles.named(e, &mut named);
            // `mask="inherit"` takes what the parent refers to.
            at = inherits.then(|| e.parent_element()).flatten();
        }
        for (id, times) in named {
            for t in ids.get(id).into_iter().flatten() {
                out.push((*t, times));
            }
        }
    };
    let root = doc.root_element();
    let mut todo = vec![(root.id(), false)];
    let mut edges = 0u64;
    let mut to = Vec::new();
    while let Some((id, visited)) = todo.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        let at = id.get_usize();
        match state[at] {
            State::Done(_) => continue,
            State::Open if !visited => return Err("a part of it refers to itself".into()),
            _ => {}
        }
        to.clear();
        refers(n, &mut to);
        if !visited {
            state[at] = State::Open;
            todo.push((id, true));
            edges += to.len() as u64;
            if edges > most {
                return Err("it has too many references".into());
            }
            todo.extend(to.iter().map(|(t, _)| (*t, false)));
            let children = n.children().filter(Node::is_element);
            todo.extend(children.map(|c| (c.id(), false)));
            continue;
        }
        let size = |id: NodeId| match state[id.get_usize()] {
            State::Done(s) => s,
            _ => Size::default(),
        };
        let len = |of: &[&str]| -> u64 {
            let named = n
                .attributes()
                .filter(|a| of.is_empty() || of.contains(&a.name()));
            named.map(|a| a.value().len() as u64).sum()
        };
        let own = 1 + len(&[]) / 64;
        let mut s = Size {
            own,
            // `h1` is a point.
            points: 1 + len(&["d", "points"]) / 2,
            all: own,
            ..Size::default()
        };
        for c in n.children().filter(Node::is_element) {
            let c = size(c.id());
            s.height = s.height.max(c.height);
            s.levels = s.levels.max(c.levels);
            s.own = s.own.saturating_add(c.own);
            s.points = s.points.saturating_add(c.points);
            s.all = s.all.saturating_add(c.all);
        }
        let name = n.tag_name().name();
        if name.ends_with("Gradient") {
            // Its stops are read for each shape, each beside the others.
            s.all = s.all.saturating_add(s.own.saturating_mul(s.own) / 1024);
        }
        if name == "use" {
            // What is used is its child: what `use` hands down reaches it.
            for (t, _) in &to {
                let t = size(*t);
                s.height = s.height.max(t.height);
                s.own = s.own.saturating_add(t.own);
                s.points = s.points.saturating_add(t.points);
            }
        }
        // The dashes are read again for each shape inside.
        let dashes = len(&["stroke-dasharray", "style"]) / 64;
        s.all = s.all.saturating_add(dashes.saturating_mul(s.own));
        for (t, times) in &to {
            let t = size(*t);
            // Handed down, each element inside refers to it.
            let (depth, times) = match times {
                Times::Once => (0, 1),
                Times::Each => (s.height, s.own),
                Times::Point => (s.height, s.own.saturating_add(s.points)),
            };
            s.levels = s.levels.max(depth + t.levels);
            s.all = s.all.saturating_add(t.all.saturating_mul(times));
        }
        s.height += 1;
        s.levels += 1;
        if s.levels > MAX_LEVELS {
            return Err(format!("it nests deeper than {MAX_LEVELS} elements"));
        }
        if s.all > most || s.all.saturating_mul(styles.count) > MAX_MATCHES {
            return Err("it has too many elements".into());
        }
        state[at] = State::Done(s);
    }
    match state[root.id().get_usize()] {
        State::Done(s) => Ok(s.levels),
        _ => Ok(0),
    }
}

// --- The drawing ------------------------------------------------------------

/// Draws `tree` into `pm` by `t`, or says why not.
pub(crate) fn draw(
    tree: &usvg::Tree,
    t: tiny_skia::Transform,
    pm: &mut tiny_skia::PixmapMut<'_>,
) -> Result<(), String> {
    let canvas = (pm.width() as f32, pm.height() as f32);
    let mut cost = Cost {
        // resvg's own bound on a layer: five times the canvas each way.
        layer: (canvas.0 * 5.0, canvas.1 * 5.0),
        steps: 0.0,
    };
    cost.nodes(tree.root(), t, canvas, 0.0)?;
    resvg::render(tree, t, pm);
    Ok(())
}

/// What drawing a tree takes, added up as resvg would draw it.
struct Cost {
    layer: (f32, f32),
    steps: f64,
}

/// `(w, h)` in pixels, as an area.
fn area((w, h): (f32, f32)) -> f64 {
    f64::from(w) * f64::from(h)
}

impl Cost {
    /// `steps` more, with layers of `held` bytes alive.
    fn add(&mut self, steps: f64, held: f64) -> Result<(), String> {
        self.steps += steps;
        // A sum that is no number passes neither.
        if self.steps <= MAX_STEPS && held <= MAX_LAYER_BYTES {
            return Ok(());
        }
        Err("drawing it takes too long or too much memory".into())
    }

    /// `g`'s children drawn into a layer of `size`.
    fn nodes(
        &mut self,
        g: &usvg::Group,
        t: tiny_skia::Transform,
        size: (f32, f32),
        held: f64,
    ) -> Result<(), String> {
        for n in g.children() {
            match n {
                usvg::Node::Group(g) => self.group(g, t, size, held)?,
                usvg::Node::Path(p) => self.path(p, t, size, held)?,
                usvg::Node::Text(x) => self.group(x.flattened(), t, size, held)?,
                usvg::Node::Image(i) => {
                    if let usvg::ImageKind::SVG(tree) = i.kind() {
                        let (px, held) = (area(size), held + area(size) * 4.0);
                        self.add(px * 2.0, held)?;
                        self.nodes(tree.root(), t, size, held)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn group(
        &mut self,
        g: &usvg::Group,
        t: tiny_skia::Transform,
        size: (f32, f32),
        held: f64,
    ) -> Result<(), String> {
        let t = t.pre_concat(g.transform());
        self.add(100.0, held)?;
        if !g.should_isolate() {
            return self.nodes(g, t, size, held);
        }
        let Some(b) = g.layer_bounding_box().transform(t) else {
            return Ok(());
        };
        let size = (
            (b.width() + 5.0).min(self.layer.0),
            (b.height() + 5.0).min(self.layer.1),
        );
        let px = area(size);
        let held = held + px * 4.0;
        self.add(px * 6.0, held)?;
        self.nodes(g, t, size, held)?;
        for f in g.filters() {
            self.filter(f, t, size, held)?;
        }
        if let Some(c) = g.clip_path() {
            self.clip(c, t, size, held)?;
        }
        let mut mask = g.mask();
        while let Some(m) = mask {
            // One layer and its coverage, and those of the mask's own mask.
            self.add(px * 4.0, held + px * 6.0)?;
            self.nodes(m.root(), t, size, held + px * 6.0)?;
            mask = m.mask();
        }
        Ok(())
    }

    fn clip(
        &mut self,
        c: &usvg::ClipPath,
        t: tiny_skia::Transform,
        size: (f32, f32),
        held: f64,
    ) -> Result<(), String> {
        let (px, held) = (area(size), held + area(size) * 5.0);
        self.add(px * 4.0, held)?;
        self.clipped(c.root(), t.pre_concat(c.transform()), size, held)?;
        match c.clip_path() {
            Some(c) => self.clip(c, t, size, held),
            None => Ok(()),
        }
    }

    /// A clip path's children: a clipped one takes a layer of its own.
    fn clipped(
        &mut self,
        g: &usvg::Group,
        t: tiny_skia::Transform,
        size: (f32, f32),
        held: f64,
    ) -> Result<(), String> {
        for n in g.children() {
            match n {
                usvg::Node::Path(p) => self.path(p, t, size, held)?,
                usvg::Node::Group(g) => {
                    let t = t.pre_concat(g.transform());
                    let held = held + g.clip_path().map_or(0.0, |_| area(size) * 4.0);
                    self.add(100.0, held)?;
                    self.clipped(g, t, size, held)?;
                    if let Some(c) = g.clip_path() {
                        self.clip(c, t, size, held)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn path(
        &mut self,
        p: &usvg::Path,
        t: tiny_skia::Transform,
        size: (f32, f32),
        held: f64,
    ) -> Result<(), String> {
        let px = p.stroke_bounding_box().transform(t).map_or(0.0, |b| {
            area((b.width().min(size.0), b.height().min(size.1)))
        });
        // A flat colour goes several pixels to a step.
        self.add(100.0 + 20.0 * p.data().len() as f64 + px / 8.0, held)?;
        let paints = [p.fill().map(|f| f.paint()), p.stroke().map(|s| s.paint())];
        for paint in paints.into_iter().flatten() {
            let tile = match paint {
                usvg::Paint::Pattern(tile) => tile,
                // Worked out at each pixel, between its stops.
                usvg::Paint::LinearGradient(g) => {
                    self.add(px * (2.0 + g.stops().len() as f64 / 16.0), held)?;
                    continue;
                }
                usvg::Paint::RadialGradient(g) => {
                    self.add(px * (2.0 + g.stops().len() as f64 / 16.0), held)?;
                    continue;
                }
                usvg::Paint::Color(_) => continue,
            };
            let (sx, sy) = t.pre_concat(tile.transform()).get_scale();
            // Not held to the canvas by resvg.
            let size = (tile.rect().width() * sx, tile.rect().height() * sy);
            let held = held + area(size) * 4.0;
            self.add(area(size) + px * 4.0, held)?;
            let t = tiny_skia::Transform::from_scale(sx, sy);
            self.nodes(tile.root(), t, size, held)?;
        }
        Ok(())
    }

    fn filter(
        &mut self,
        f: &usvg::filter::Filter,
        t: tiny_skia::Transform,
        size: (f32, f32),
        held: f64,
    ) -> Result<(), String> {
        use usvg::filter::Kind;
        let Some(b) = f.rect().transform(t) else {
            return Ok(());
        };
        let size = (b.width().min(size.0) + 1.0, b.height().min(size.1) + 1.0);
        let px = area(size);
        // Each primitive's result is kept to the filter's end.
        let held = held + px * 4.0 * (f.primitives().len() as f64 + 3.0);
        for p in f.primitives() {
            let (sx, sy) = t.get_scale();
            let per_pixel = match p.kind() {
                Kind::Turbulence(n) => 20.0 * f64::from(n.num_octaves()),
                // The window each pixel looks at, never past the layer.
                Kind::Morphology(m) => area((
                    (2.0 * (m.radius_x().get() * sx).ceil()).min(size.0),
                    (2.0 * (m.radius_y().get() * sy).ceil()).min(size.1),
                )),
                Kind::ConvolveMatrix(m) => {
                    4.0 * f64::from(m.matrix().columns()) * f64::from(m.matrix().rows())
                }
                _ => 0.0,
            };
            self.add(px * (16.0 + per_pixel), held)?;
            if let Kind::Image(i) = p.kind() {
                self.nodes(i.root(), t, size, held)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses and draws `body` in a 100 px SVG, on a stack of the image
    /// worker's size; how many pixels it marked.
    fn drawn(body: &str) -> Result<usize, String> {
        let text = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"100\" height=\"100\">{body}</svg>"
        );
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                with_tree(&text, |tree| {
                    let mut pm = tiny_skia::Pixmap::new(100, 100).unwrap();
                    draw(tree, tiny_skia::Transform::identity(), &mut pm.as_mut())?;
                    Ok(pm.pixels().iter().filter(|p| p.alpha() > 0).count())
                })?
            })
            .unwrap()
            .join()
            .unwrap()
    }

    const RECT: &str = "<rect width=\"10\" height=\"10\" fill=\"#fff\"/>";

    /// What drawings use is drawn: a mask, a clip path, a pattern, a
    /// marker, `use`, filters, a style sheet, groups in groups.
    #[test]
    fn ordinary_drawings_are_drawn() {
        for (what, body) in [
            ("a mask", format!("<mask id=\"m\">{RECT}</mask><g mask=\"url(#m)\">{RECT}</g>")),
            ("a clip path", format!("<clipPath id=\"c\">{RECT}</clipPath><g clip-path=\"url(#c)\">{RECT}</g>")),
            ("a pattern", "<pattern id=\"p\" width=\"4\" height=\"4\" patternUnits=\"userSpaceOnUse\"><rect width=\"4\" height=\"4\"/></pattern><g fill=\"url(#p)\"><rect width=\"10\" height=\"10\"/></g>".to_string()),
            ("a marker", "<marker id=\"k\" markerWidth=\"9\" markerHeight=\"9\"><rect width=\"9\" height=\"9\"/></marker><path d=\"M1 1 L50 50\" stroke=\"#000\" marker-end=\"url(#k)\"/>".into()),
            ("a use", format!("<defs><g id=\"r\">{RECT}</g></defs><use xlink:href=\"#r\"/>")),
            ("a blur", format!("<filter id=\"f\"><feGaussianBlur stdDeviation=\"3\"/><feOffset dx=\"2\"/></filter><g filter=\"url(#f)\">{RECT}</g>")),
            ("noise", format!("<filter id=\"f\"><feTurbulence baseFrequency=\"0.05\" numOctaves=\"8\"/></filter><g filter=\"url(#f)\">{RECT}</g>")),
            ("a grown edge", format!("<filter id=\"f\"><feMorphology operator=\"dilate\" radius=\"4\"/></filter><g filter=\"url(#f)\">{RECT}</g>")),
            ("a style sheet", format!("<style>.a, g > .b {{ clip-path: url(#c) }} rect {{ fill: #123 }}</style><clipPath id=\"c\"><rect class=\"r\" width=\"5\" height=\"5\"/></clipPath><g class=\"a\">{RECT}</g>")),
            ("a gradient others build on", "<linearGradient id=\"a\"><stop stop-color=\"#fff\"/><stop offset=\"1\"/></linearGradient><linearGradient id=\"b\" xlink:href=\"#a\"/><rect width=\"9\" height=\"9\" fill=\"url(#b)\"/>".into()),
            ("an entity", format!("<g font-family=\"&amp;\">{RECT}</g>")),
            ("a hundred groups", format!("{}{RECT}{}", "<g opacity=\".99\">".repeat(100), "</g>".repeat(100))),
            ("a link to the top", format!("<g id=\"top\"><a xlink:href=\"#top\">{RECT}</a></g>")),
        ] {
            let n = drawn(&body);
            assert!(n.as_ref().is_ok_and(|n| *n > 0), "{what}: {n:?}");
        }
    }

    /// `n` definitions, each drawing the next `fan` times, by `name(i)`.
    fn chain(
        n: usize,
        fan: usize,
        def: impl Fn(usize, &str) -> String,
        refer: impl Fn(usize) -> String,
    ) -> String {
        (0..n)
            .map(|i| def(i, &refer(i + 1).repeat(fan)))
            .chain([def(n, RECT), refer(0)])
            .collect()
    }

    type Def = fn(usize, &str) -> String;
    type Refer = fn(usize) -> String;

    const CHAINS: [(&str, Def, Refer); 8] = [
        (
            "masks",
            |i, b| format!("<mask id=\"d{i}\">{b}</mask>"),
            |i| format!("<g mask=\"url(#d{i})\">{RECT}</g>"),
        ),
        (
            "clip paths",
            |i, b| format!("<clipPath id=\"d{i}\">{b}</clipPath>"),
            |i| format!("<rect width=\"10\" height=\"10\" clip-path=\"url(#d{i})\"/>"),
        ),
        (
            "patterns",
            |i, b| format!("<pattern id=\"d{i}\" width=\"1\" height=\"1\">{b}</pattern>"),
            |i| format!("<g fill=\"url(#d{i})\"><rect width=\"10\" height=\"10\"/></g>"),
        ),
        (
            "patterns on shapes",
            |i, b| format!("<pattern id=\"d{i}\" width=\"1\" height=\"1\">{b}</pattern>"),
            |i| format!("<rect width=\"10\" height=\"10\" fill=\"url(#d{i})\"/>"),
        ),
        (
            "filters",
            |i, b| {
                format!(
                    "<g id=\"e{i}\">{b}</g><filter id=\"d{i}\"><feImage xlink:href=\"#e{i}\"/></filter>"
                )
            },
            |i| format!("<g filter=\"url(#d{i})\">{RECT}</g>"),
        ),
        (
            "uses",
            |i, b| format!("<g id=\"d{i}\">{b}</g>"),
            |i| format!("<use xlink:href=\"#d{i}\"/>"),
        ),
        (
            "markers",
            |i, b| format!("<marker id=\"d{i}\" markerWidth=\"9\" markerHeight=\"9\">{b}</marker>"),
            |i| format!("<path d=\"M1 1 L9 9\" stroke=\"#000\" marker-start=\"url(#d{i})\"/>"),
        ),
        (
            "masks a style sheet names",
            |i, b| {
                format!("<style>.c{i} {{ mask: url(#d{i}) }}</style><mask id=\"d{i}\">{b}</mask>")
            },
            |i| format!("<g class=\"c{i}\">{RECT}</g>"),
        ),
    ];

    /// What refers to the next, which refers to the next: a hundred
    /// thousand is refused, and the most let through fits its stack.
    #[test]
    fn a_long_chain_of_references_does_not_overflow() {
        for (what, def, refer) in CHAINS {
            let r = drawn(&chain(20_000, 1, def, refer));
            assert!(r.is_err(), "{what}: {r:?}");
            // As deep as is let through (what each link nests differs).
            for links in [450, 320, 240] {
                let _ = drawn(&chain(links, 1, def, refer));
            }
        }
        let r = drawn(&format!(
            "{}{RECT}{}",
            "<g>".repeat(120),
            "</g>".repeat(120)
        ));
        assert!(r.is_ok(), "{r:?}");
    }

    /// Each drawing the next ten times, twenty deep, is as many elements as
    /// there are grains of sand, in 5 kB.
    #[test]
    fn references_that_multiply_are_refused() {
        for (what, def, refer) in CHAINS {
            let r = drawn(&chain(20, 10, def, refer));
            assert!(r.is_err(), "{what}: {r:?}");
        }
    }

    /// The rest: what asks for more time or memory than any picture, by
    /// other means.
    #[test]
    fn a_drawing_that_would_not_end_is_refused() {
        let filter = |f: &str| {
            format!(
                "<filter id=\"f\" x=\"-9\" y=\"-9\" width=\"20\" height=\"20\">{f}</filter><rect width=\"100\" height=\"100\" filter=\"url(#f)\"/>"
            )
        };
        let layers = |n: usize| {
            format!(
                "{}{RECT}<rect x=\"-900\" y=\"-900\" width=\"2000\" height=\"2000\"/>{}",
                "<g opacity=\".9\">".repeat(n),
                "</g>".repeat(n)
            )
        };
        let shared: String = (0..60)
            .map(|i| {
                format!(
                    "<g id=\"l{i}\">{}<use xlink:href=\"#l{}\"/>{}</g>",
                    "<g opacity=\".9\"><rect x=\"-900\" width=\"2000\" height=\"900\"/>".repeat(15),
                    i + 1,
                    "</g>".repeat(15)
                )
            })
            .collect();
        for (what, body) in [
            ("endless noise", filter("<feTurbulence baseFrequency=\"0\" numOctaves=\"4000000000\"/>")),
            ("a window as large as the layer", filter(&"<feMorphology operator=\"dilate\" radius=\"9999\"/>".repeat(3))),
            ("a huge tile", "<pattern id=\"p\" width=\"60000\" height=\"30000\" patternUnits=\"userSpaceOnUse\"><path d=\"M0 0h9v9z\"/></pattern><rect width=\"9\" height=\"9\" fill=\"url(#p)\"/>".into()),
            ("layers in layers", format!("{shared}<g id=\"l60\"/><use xlink:href=\"#l0\"/>")),
            ("a mask in itself", format!("<mask id=\"m\"><g mask=\"url(#m)\">{RECT}</g></mask><g mask=\"url(#m)\">{RECT}</g>")),
            ("too many rules", format!("<style>{}</style>{}", "a{b:c}".repeat(20_000), RECT.repeat(20_000))),
            ("a declared element", format!("{RECT}&x;")),
        ] {
            let r = drawn(&body);
            assert!(r.is_err(), "{what}: {r:?}");
        }
        assert!(drawn(&layers(20)).is_ok());
    }

    /// (review) What is counted has to be what usvg makes: a reference that
    /// reaches further than the element it is written on (`inherit` in a
    /// style sheet, a paint handed down through `use`), and what is made
    /// anew for each shape, each vertex or each stop.
    #[test]
    fn what_multiplies_out_of_sight_is_refused() {
        let rects = RECT.replace(" fill=\"#fff\"", "").repeat(10);
        let inherit: String = (0..22)
            .map(|i| {
                format!(
                    "<mask id=\"d{i}\"><g mask=\"url(#d{})\"><path d=\"M0 0h9v9z\"/></g></mask>",
                    i + 1
                )
            })
            .collect();
        let handed: String = (0..7)
            .map(|i| {
                format!(
                    "<pattern id=\"d{i}\" width=\"1\" height=\"1\"><g fill=\"url(#d{})\"><use xlink:href=\"#r\"/></g></pattern>",
                    i + 1
                )
            })
            .collect();
        let stops = |n: usize| "<stop offset=\".5\"/>".repeat(n);
        let path = "<path d=\"M0 0h9v9z\"/>";
        for (what, body) in [
            (
                "a style sheet's inherit",
                format!(
                    "<style>path{{mask:inherit}}</style>{inherit}<mask id=\"d22\">{RECT}</mask><g mask=\"url(#d0)\">{path}</g>"
                ),
            ),
            (
                "a paint handed through use",
                format!(
                    "<defs><g id=\"r\">{rects}</g></defs>{handed}<pattern id=\"d7\" width=\"1\" height=\"1\">{RECT}</pattern><g fill=\"url(#d0)\">{path}</g>"
                ),
            ),
            (
                "stops for each shape",
                format!(
                    "<linearGradient id=\"g\">{}</linearGradient><g fill=\"url(#g)\">{}</g>",
                    (0..20_000)
                        .map(|i| format!("<stop offset=\"{}\"/>", i as f32 / 2e4))
                        .collect::<String>(),
                    path.repeat(5000)
                ),
            ),
            (
                "a marker at each vertex",
                format!(
                    "<marker id=\"k\" markerWidth=\"9\" markerHeight=\"9\">{rects}</marker><path d=\"M0 0{}\" stroke=\"#000\" marker-mid=\"url(#k)\"/>",
                    "h1".repeat(300_000)
                ),
            ),
            (
                "equal stops",
                format!(
                    "<radialGradient id=\"g\" r=\"0\">{}</radialGradient><g fill=\"url(#g)\">{}</g>",
                    stops(30_000),
                    path.repeat(20)
                ),
            ),
            (
                "dashes for each shape",
                format!(
                    "<g stroke=\"#000\" stroke-dasharray=\"{}\">{}</g>",
                    "1 ".repeat(100_000),
                    path.repeat(3000)
                ),
            ),
        ] {
            let r = drawn(&body);
            assert!(r.is_err(), "{what}: {r:?}");
        }
    }

    /// (review) Only shapes in colours are drawn in the shell's process.
    #[test]
    fn only_shapes_in_colours_are_plain() {
        let svg = |body: &str| {
            format!(
                "<?xml version=\"1.0\"?><!-- a <use> in a note --><svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:s=\"http://www.w3.org/2000/svg\">{body}</svg>"
            )
        };
        for body in [
            RECT,
            "<g opacity=\".5\"><path style=\"stroke-dasharray:none;fill:#000\" d=\"M0 0h9\"/></g>",
            "<path stroke-dasharray=\"none\" d=\"M0 0h9\"/>",
            "<defs><linearGradient id=\"a\"><stop/><stop offset=\"1\"/></linearGradient></defs><circle r=\"9\" fill=\"url(#a)\"/>",
            "<sodipodi:namedview><inkscape:grid/></sodipodi:namedview><metadata><rdf:RDF><cc:Work><dc:format>image/svg+xml</dc:format></cc:Work></rdf:RDF></metadata>",
        ] {
            assert!(plain(&svg(body), 512 * 512), "{body}");
        }
        assert!(!plain(&svg(&RECT.repeat(20)), 4096 * 4096));
        let dtd = format!("<!DOCTYPE svg [<!ENTITY a \"b\">]>{}", svg(RECT));
        for text in [
            svg("<style>a{}</style>"),
            svg("<use/>"),
            svg("<s:use/>"),
            svg("<mask/>"),
            svg("<image/>"),
            svg("<g stroke-dasharray=\"1\"/>"),
            svg("<g style=\"stroke-&#100;asharray:1\"/>"),
            svg("<g style=\"stroke-\\64 asharray:1\"/>"),
            svg("<g stroke-dasharray=\"none\"/><g stroke-dasharray=\".1\"/>"),
            svg("<g/><!-- "),
            svg(&"<stop/>".repeat(65)),
            svg(&RECT.repeat(1000)),
            dtd,
        ] {
            assert!(!plain(&text, 1), "{}", &text[..text.len().min(300)]);
        }
    }

    /// An SVG inside an SVG (a `data:` URL) is held to the same: usvg
    /// parsed it by itself. What is refused is left out of the drawing.
    #[test]
    fn an_svg_in_a_data_url_is_held_to_the_same() {
        let inside = |body: &str| {
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' width='90' height='90'>{}</svg>",
                body.replace('"', "'")
            );
            let url = svg
                .replace('<', "%3C")
                .replace('>', "%3E")
                .replace('#', "%23");
            drawn(&format!(
                "{RECT}<image width=\"90\" height=\"90\" xlink:href=\"data:image/svg+xml,{url}\"/>"
            ))
        };
        let (_, def, refer) = CHAINS[0];
        let whole = "<rect width=\"90\" height=\"90\"/>";
        assert_eq!(inside(whole), Ok(8100));
        assert_eq!(
            inside(&format!("{whole}{}</g>", "<g>".repeat(50_000))),
            Ok(100)
        );
        assert_eq!(
            inside(&format!("{whole}{}", chain(2000, 1, def, refer))),
            Ok(100)
        );
        assert_eq!(
            inside(&format!("{whole}{}", chain(20, 10, def, refer))),
            Ok(100)
        );
        let noise = "<filter id=\"f\"><feTurbulence numOctaves=\"4000000000\"/></filter><rect width=\"9\" height=\"9\" filter=\"url(#f)\"/>";
        assert!(inside(noise).is_err());
    }

    /// Entities that hold elements, or each other, are refused by the scan.
    #[test]
    fn a_dtd_cannot_hide_nesting() {
        let g = "<g>".repeat(50_000);
        let e = "</g>".repeat(50_000);
        for dtd in [
            format!("<!ENTITY x \"{g}{e}\">"),
            "<!ENTITY y \"aaaaaaaaaa\"><!ENTITY x \"&y;&y;&y;\">".to_string(),
            format!("<!ENTITY x \"{}\">", "a".repeat(100_000)),
        ] {
            let text = format!(
                "<!DOCTYPE svg [{dtd}]><svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\">{}</svg>",
                "&x;".repeat(1000)
            );
            assert!(with_tree(&text, |_| ()).is_err());
        }
        // Illustrator's: names for its namespaces.
        let text = "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\" [<!ENTITY ns_svg \"http://www.w3.org/2000/svg\">]><svg xmlns=\"&ns_svg;\" width=\"9\" height=\"9\"><path d=\"M0 0h9v9z\"/></svg>";
        assert_eq!(with_tree(text, |t| t.root().has_children()), Ok(true));
    }
}
