//! The `=== steps` section of a scenario: one verb per line (docs/eval.md,
//! "Step vocabulary"). Instant steps act at the tick the next time step
//! starts, before logic steps; time steps advance the virtual clock.
//!
//! `#` starts a comment when it stands alone (`rest   # boot`), so `#bars`
//! stays a selector and `#ff8800` a colour.

use std::fmt;
use std::time::Duration;

use strand_render::probe::Axes;

use crate::scenario::BackendMode;
use crate::select::{Selector, unescape};

/// One step, with the line it is on (1-based, in the scenario file).
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub line: u32,
    /// The line as written, comment dropped.
    pub text: String,
    pub kind: StepKind,
}

/// A point in a surface's logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// A pointer button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// When a released text reaches the renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Via {
    /// Just before the next paint (the default).
    #[default]
    Paint,
    /// Then `Renderer::update` between frames: the runtime's `text_ready`
    /// path.
    Waker,
}

/// What an `intend` line says a node does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intention {
    Moves,
    Enters,
    Exits,
    Changes,
}

/// What an `expect` line asserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectKind {
    /// Its visual box (on `axis`, else x, y, w and h) does not move.
    Still,
    /// It shows now.
    Visible,
    /// It does not show now.
    Hidden,
    /// Its visual box (on `axis`, else any) moves.
    Moves,
}

/// An axis of a node's look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    W,
    H,
    Opacity,
    Scale,
}

impl Axis {
    pub fn parse(s: &str) -> Option<Axis> {
        Some(match s {
            "x" => Axis::X,
            "y" => Axis::Y,
            "w" | "width" => Axis::W,
            "h" | "height" => Axis::H,
            "opacity" | "op" => Axis::Opacity,
            "scale" => Axis::Scale,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Axis::X => "x",
            Axis::Y => "y",
            Axis::W => "w",
            Axis::H => "h",
            Axis::Opacity => "opacity",
            Axis::Scale => "scale",
        }
    }

    /// The probe's bit for it.
    pub fn bits(self) -> Axes {
        match self {
            Axis::X => Axes::X,
            Axis::Y => Axes::Y,
            Axis::W => Axes::W,
            Axis::H => Axes::H,
            Axis::Opacity => Axes::OPACITY,
            Axis::Scale => Axes::SCALE,
        }
    }
}

/// What a step does.
#[derive(Clone, Debug, PartialEq)]
pub enum StepKind {
    // State and services.
    Set {
        path: String,
        value: String,
    },
    Toggle {
        path: String,
    },
    Emit {
        path: String,
        args: Vec<String>,
    },
    Notify {
        summary: String,
        body: Option<String>,
        app: Option<String>,
        urgency: Option<String>,
    },
    // Input.
    Pointer {
        at: Point,
        on: Option<Selector>,
    },
    Press {
        button: Button,
    },
    Release {
        button: Button,
    },
    Click {
        at: Point,
        on: Option<Selector>,
        button: Button,
    },
    Scroll {
        dy: f64,
    },
    /// A touchpad swipe: `dy` logical px spread evenly over `ms`, one
    /// axis frame a tick, then the fingers lift (which may fling).
    Swipe {
        dy: f64,
        ms: u32,
    },
    /// (eval-live) The pointer leaves every surface.
    Leave,
    // (report) The keyboard.
    /// `key NAME [+ctrl|+shift|+alt|+super…] [down|up]`: a key on the
    /// focused surface, pressed and released unless `down` or `up`.
    Key {
        name: String,
        mods: KeyMods,
        phase: KeyPhase,
    },
    /// `type N [over MS]`: N placeholder `x`s typed on the focused
    /// surface, at once or spread over MS (a time step).
    Type {
        n: u32,
        ms: Option<u32>,
    },
    /// `paste N`: a paste of N placeholder `x`s (ctrl+v, then the
    /// clipboard's text, which the router takes only for the input that
    /// asked).
    Paste {
        n: u32,
    },
    /// `focus <surface>`: the compositor gives that surface the keyboard.
    Focus {
        on: Selector,
    },
    /// `unfocus`: no surface of the shell has the keyboard.
    Unfocus,
    /// (window) `window <surface> <W|W!|_>,<H|H!|_> [maximized]
    /// [fullscreen] [tiled] [activated] [decorated] [bounds <W>,<H>]`:
    /// the compositor configures that window so (`None`: `window
    /// <surface> close`, its close).
    Window {
        on: Selector,
        configure: Option<crate::surfaces::WindowState>,
    },
    /// `answer <service.method> <JSON>` (or `error "<text>"`): the next
    /// call of that method is answered with it, ahead of the mock's own.
    Answer {
        method: String,
        answer: Result<String, String>,
    },
    /// (lockmon) `end action <name>`: the oldest command of action
    /// `name` the sandbox counts as running ends (the sandbox runs no
    /// command: one runs from its call until this step or `stop()`).
    /// (action-error) `failed "<why>"`: it failed, which `rec.error` reads.
    /// (proc-run) `code N`: the status it ended with, which `rec.code`
    /// reads (`end action <name> [code N] [failed "<why>"]`).
    EndAction {
        action: String,
        failed: Option<String>,
        code: Option<i64>,
    },
    /// (proc-run) `line action <name> [stderr] [open] "<text>"`: the
    /// command of action `name` the sandbox counts as running printed a
    /// line (on stderr; with no line break yet, so the next line of that
    /// stream redraws it), which `rec.lines` reads.
    LineAction {
        action: String,
        stderr: bool,
        open: bool,
        text: String,
    },
    // Perturbations.
    TextHold {
        filter: Option<String>,
    },
    TextRelease {
        filter: Option<String>,
        via: Via,
    },
    TextLate {
        n: u32,
        filter: Option<String>,
        via: Via,
    },
    Drop {
        n: u32,
        surface: Option<Selector>,
        /// (fidelity) `output=NAME`: of the surfaces `surface` names, the
        /// one on that screen (a replay's late frame on a bar shown on
        /// every screen), the focus left where it is.
        output: Option<String>,
    },
    Jitter(Vec<f64>),
    // Environment.
    ReduceMotion(bool),
    Scale(f64),
    Hz(u32),
    /// (fidelity) `screen NAME`: the compositor's focused output is that
    /// screen of `screens`: a surface named on several screens (a `bar`
    /// on every one) is taken on it, and a `screens: focused` surface
    /// maps on it.
    Screen(String),
    Backend(BackendMode),
    // Annotation.
    Mark(String),
    Shot(String),
    Log(String),
    Intend {
        sel: Selector,
        what: Intention,
        axes: Axes,
    },
    Expect {
        what: ExpectKind,
        sel: Selector,
        axis: Option<Axis>,
        from: u32,
    },
    /// (step-time) `at S`: the next instant step acts with the boot
    /// clock, which logic's kept history is timed on, at `S` from tick
    /// 0 instead of at its tick's time, as does the rest of that
    /// tick's logic (a replay's change timed between ticks live).
    At(Duration),
    // Time.
    Frames(u32),
    Wait(u32),
    Rest {
        max: u32,
    },
    Glide {
        from: Point,
        to: Point,
        ms: u32,
        on: Option<Selector>,
    },
    Drag {
        from: Point,
        to: Point,
        ms: u32,
        on: Option<Selector>,
    },
}

/// (report) The modifiers a `key` step holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyMods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub logo: bool,
}

/// (report) What a `key` step does with its key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyPhase {
    /// Pressed and released.
    #[default]
    Tap,
    Down,
    Up,
}

/// `rest` without `max`: ticks before it fails `settle`.
pub const REST_MAX: u32 = 600;

impl StepKind {
    /// It advances the virtual clock.
    pub fn is_time(&self) -> bool {
        matches!(
            self,
            StepKind::Frames(_)
                | StepKind::Wait(_)
                | StepKind::Rest { .. }
                | StepKind::Glide { .. }
                | StepKind::Drag { .. }
                | StepKind::Swipe { .. }
                | StepKind::Type { ms: Some(_), .. }
        )
    }

    /// It changes state, input or the environment: a segment starts at
    /// it (docs/eval.md, "Checks").
    pub fn opens_segment(&self) -> bool {
        !matches!(
            self,
            StepKind::Mark(_)
                | StepKind::Shot(_)
                | StepKind::Log(_)
                | StepKind::Intend { .. }
                | StepKind::Expect { .. }
                | StepKind::At(_)
                | StepKind::Frames(_)
                | StepKind::Wait(_)
                | StepKind::Rest { .. }
                | StepKind::TextHold { .. }
                | StepKind::TextLate { .. }
                | StepKind::Jitter(_)
                | StepKind::Drop { .. }
                | StepKind::Answer { .. }
        )
    }
}

/// What follows the first word of `line`, a `"…"` or a plain one.
fn after_word(line: &str) -> &str {
    let b = line.as_bytes();
    let mut j = 1;
    if b.first() == Some(&b'"') {
        while j < b.len() && b[j] != b'"' {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        return line.get(j + 1..).unwrap_or("");
    }
    line.split_once(char::is_whitespace).map_or("", |(_, r)| r)
}

/// A line's words: whitespace-separated, `"…"` kept whole (unquoted),
/// `text("…")` kept whole (as written), a lone `#` ending the line.
pub(crate) fn words(line: &str) -> Result<Vec<Word>, String> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'#' && b.get(i + 1).is_none_or(|n| n.is_ascii_whitespace()) {
            break;
        }
        if c == b'"' {
            let start = i + 1;
            let mut j = start;
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            if j >= b.len() {
                return Err("a `\"` is not closed".into());
            }
            out.push(Word {
                text: unescape(&line[start..j]),
                quoted: true,
            });
            i = j + 1;
            continue;
        }
        let start = i;
        if line[i..].starts_with("text(\"") {
            let mut j = i + 6;
            while j < b.len() && !(b[j] == b'"' && b.get(j + 1) == Some(&b')')) {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            if j >= b.len() {
                return Err("`text(\"…\")` is not closed".into());
            }
            i = j + 2;
        } else {
            while i < b.len() && !b[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        out.push(Word {
            text: line[start..i].to_string(),
            quoted: false,
        });
    }
    Ok(out)
}

/// A word of a step line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Word {
    pub text: String,
    pub quoted: bool,
}

/// The line without its comment.
fn uncommented(line: &str) -> &str {
    let b = line.as_bytes();
    let mut quoted = false;
    // Whether the character before this one, in quotes, was a `\` that
    // takes this one with it (a `\\` is over at its second).
    let mut escaped = false;
    for (i, c) in b.iter().enumerate() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match c {
            b'\\' if quoted => escaped = true,
            b'"' if quoted || i == 0 || b[i - 1] != b'\\' => quoted = !quoted,
            b'#' if !quoted
                && (i == 0 || b[i - 1].is_ascii_whitespace())
                && b.get(i + 1).is_none_or(|n| n.is_ascii_whitespace()) =>
            {
                return line[..i].trim_end();
            }
            _ => {}
        }
    }
    line.trim_end()
}

fn point(s: &str) -> Result<Point, String> {
    let (x, y) = s
        .split_once(',')
        .ok_or_else(|| format!("`{s}` is not a point (`X,Y`)"))?;
    let num = |t: &str| {
        t.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("`{s}` is not a point (`X,Y`)"))
    };
    Ok(Point {
        x: num(x)?,
        y: num(y)?,
    })
}

fn count(s: &str, what: &str) -> Result<u32, String> {
    s.parse::<u32>()
        .map_err(|_| format!("`{s}` is not a whole number of {what}"))
}

fn button(s: Option<&str>) -> Result<Button, String> {
    Ok(match s {
        None | Some("left") => Button::Left,
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        Some(o) => return Err(format!("`{o}` is not a button (left, right or middle)")),
    })
}

fn selector(s: &str) -> Result<Selector, String> {
    Selector::parse(s)
}

/// `[on <selector>]` at `w[i..]`.
fn on(w: &[Word], i: usize) -> Result<Option<Selector>, String> {
    match &w[i.min(w.len())..] {
        [] => Ok(None),
        [o, s] if o.text == "on" => Ok(Some(selector(&s.text)?)),
        rest => Err(format!(
            "unexpected `{}` (`on <selector>` names the surface)",
            rest[0].text
        )),
    }
}

/// `[where "<substr>"] [via waker|paint]` at `w[i..]`.
fn text_rule(w: &[Word], mut i: usize, via_ok: bool) -> Result<(Option<String>, Via), String> {
    let mut filter = None;
    let mut via = Via::Paint;
    while i < w.len() {
        match (w[i].text.as_str(), w.get(i + 1)) {
            ("where", Some(s)) if filter.is_none() => filter = Some(s.text.clone()),
            ("via", Some(v)) if via_ok => {
                via = match v.text.as_str() {
                    "waker" => Via::Waker,
                    "paint" => Via::Paint,
                    o => return Err(format!("`via {o}`: `via waker` or `via paint`")),
                }
            }
            (o, _) => {
                return Err(format!(
                    "unexpected `{o}` (`where \"<text>\"`{})",
                    if via_ok { ", `via waker|paint`" } else { "" }
                ));
            }
        }
        i += 2;
    }
    Ok((filter, via))
}

/// `X,Y -> X2,Y2 over MS [on S]`.
fn path(w: &[Word]) -> Result<(Point, Point, u32, Option<Selector>), String> {
    match w {
        [_, a, arrow, b, over, ms, ..] if arrow.text == "->" && over.text == "over" => {
            let ms = ms
                .text
                .strip_suffix("ms")
                .unwrap_or(&ms.text)
                .parse::<u32>()
                .map_err(|_| format!("`{}` is not milliseconds", ms.text))?;
            Ok((point(&a.text)?, point(&b.text)?, ms, on(w, 6)?))
        }
        _ => Err(format!(
            "`{}` takes `X,Y -> X2,Y2 over MS [on <surface>]`",
            w[0].text
        )),
    }
}

fn axes(words: &[Word]) -> Result<Axes, String> {
    let mut out = Axes::NONE;
    for w in words {
        let a = Axis::parse(&w.text)
            .ok_or_else(|| format!("`{}` is not an axis (x, y, w, h, opacity, scale)", w.text))?;
        out |= a.bits();
    }
    Ok(out)
}

/// The words of a `set` or `answer` line, its value one word when it is a
/// JSON list or record: read as words, a `"` after a space in it (a title
/// that ends in one) opened a word that nothing closed.
fn words_before_json(line: &str) -> Option<Result<Vec<Word>, String>> {
    let line = line.trim();
    let (verb, mut rest) = line.split_once(char::is_whitespace)?;
    if !matches!(verb, "set" | "answer") {
        return None;
    }
    rest = rest.trim_start();
    if verb == "answer"
        && let Some(name) = rest.strip_prefix("action ")
    {
        rest = name.trim_start();
    }
    let value = after_word(rest).trim_start();
    if !value.starts_with(['[', '{']) || serde_json::from_str::<serde_json::Value>(value).is_err() {
        return None;
    }
    Some(words(&line[..line.len() - value.len()]).map(|mut w| {
        w.push(Word {
            text: value.to_string(),
            quoted: false,
        });
        w
    }))
}

/// Parses one line (its comment already dropped); `None` for a blank.
fn parse_line(text: &str) -> Result<Option<StepKind>, String> {
    let w = words_before_json(text).unwrap_or_else(|| words(text))?;
    let Some(verb) = w.first() else {
        return Ok(None);
    };
    let arg = |i: usize| w.get(i).map(|w| w.text.as_str());
    let need = |i: usize, what: &str| -> Result<&str, String> {
        arg(i).ok_or_else(|| format!("`{}` takes {what}", verb.text))
    };
    let only = |n: usize| -> Result<(), String> {
        match w.get(n) {
            Some(x) => Err(format!("unexpected `{}` after `{}`", x.text, verb.text)),
            None => Ok(()),
        }
    };
    let rest_of = |after: &str| -> String {
        // The raw text after the verb's first `n` words.
        text.trim_start()
            .strip_prefix(after)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let k = match verb.text.as_str() {
        "set" => {
            let path = need(1, "a path and a value")?.to_string();
            need(2, "a path and a value")?;
            let value = if w.len() == 3 && w[2].quoted {
                w[2].text.clone()
            } else {
                let rest = rest_of("set");
                after_word(&rest).trim().to_string()
            };
            StepKind::Set { path, value }
        }
        "toggle" => {
            only(2)?;
            StepKind::Toggle {
                path: need(1, "a path")?.to_string(),
            }
        }
        "emit" => StepKind::Emit {
            path: need(1, "`service.event` and its arguments")?.to_string(),
            args: w[2..].iter().map(|w| w.text.clone()).collect(),
        },
        "notify" => {
            let summary = need(1, "\"<summary>\" [\"<body>\"] [app=… urgency=…]")?.to_string();
            let mut body = None;
            let mut app = None;
            let mut urgency = None;
            for x in &w[2..] {
                if let Some(v) = x.text.strip_prefix("app=").filter(|_| !x.quoted) {
                    app = Some(v.to_string());
                } else if let Some(v) = x.text.strip_prefix("urgency=").filter(|_| !x.quoted) {
                    urgency = Some(v.to_string());
                } else if body.is_none() && x.quoted {
                    body = Some(x.text.clone());
                } else {
                    return Err(format!("unexpected `{}` in `notify`", x.text));
                }
            }
            StepKind::Notify {
                summary,
                body,
                app,
                urgency,
            }
        }
        "pointer" => StepKind::Pointer {
            at: point(need(1, "`X,Y [on <surface>]`")?)?,
            on: on(&w, 2)?,
        },
        "press" | "release" => {
            only(2)?;
            let b = button(arg(1))?;
            if verb.text == "press" {
                StepKind::Press { button: b }
            } else {
                StepKind::Release { button: b }
            }
        }
        "click" => {
            let at = point(need(1, "`X,Y [left|right|middle] [on <surface>]`")?)?;
            let (b, i) = match arg(2) {
                Some(b @ ("left" | "right" | "middle")) => (button(Some(b))?, 3),
                _ => (Button::Left, 2),
            };
            StepKind::Click {
                at,
                on: on(&w, i)?,
                button: b,
            }
        }
        "scroll" => {
            only(2)?;
            let dy = need(1, "a distance DY")?;
            StepKind::Scroll {
                dy: dy
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| format!("`{dy}` is not a distance"))?,
            }
        }
        "swipe" => {
            let usage = "`swipe DY over MS`";
            let (dy, ms) = match (arg(1), arg(2), arg(3)) {
                (Some(dy), Some("over"), Some(ms)) => (dy, ms),
                _ => return Err(format!("`swipe` takes {usage}")),
            };
            only(4)?;
            StepKind::Swipe {
                dy: dy
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| format!("`{dy}` is not a distance"))?,
                ms: ms
                    .strip_suffix("ms")
                    .unwrap_or(ms)
                    .parse::<u32>()
                    .ok()
                    .filter(|&m| m > 0)
                    .ok_or_else(|| format!("`{ms}` is not milliseconds"))?,
            }
        }
        "leave" => {
            only(1)?;
            StepKind::Leave
        }
        "key" => {
            let usage = "`key NAME [+ctrl|+shift|+alt|+super…] [down|up]`";
            let name = need(1, usage)?.to_string();
            if name.starts_with('+') {
                return Err(format!("`key` takes {usage}"));
            }
            let mut mods = KeyMods::default();
            let mut phase = KeyPhase::Tap;
            for (i, x) in w.iter().enumerate().skip(2) {
                match x.text.as_str() {
                    "+ctrl" => mods.ctrl = true,
                    "+shift" => mods.shift = true,
                    "+alt" => mods.alt = true,
                    "+super" | "+logo" => mods.logo = true,
                    "down" if i + 1 == w.len() => phase = KeyPhase::Down,
                    "up" if i + 1 == w.len() => phase = KeyPhase::Up,
                    o => return Err(format!("unexpected `{o}`: {usage}")),
                }
            }
            StepKind::Key { name, mods, phase }
        }
        "type" => {
            let usage = "`type N [over MS]`";
            let n = count(need(1, usage)?, "keys")?;
            let ms = match (arg(2), arg(3)) {
                (None, _) => None,
                (Some("over"), Some(ms)) => {
                    only(4)?;
                    Some(
                        ms.strip_suffix("ms")
                            .unwrap_or(ms)
                            .parse::<u32>()
                            .ok()
                            .filter(|&m| m > 0)
                            .ok_or_else(|| format!("`{ms}` is not milliseconds"))?,
                    )
                }
                _ => return Err(format!("`type` takes {usage}")),
            };
            StepKind::Type { n, ms }
        }
        "paste" => {
            only(2)?;
            StepKind::Paste {
                n: count(need(1, "a number of characters")?, "characters")?,
            }
        }
        "focus" => {
            only(2)?;
            StepKind::Focus {
                on: selector(need(1, "the surface that takes the keyboard")?)?,
            }
        }
        "unfocus" => {
            only(1)?;
            StepKind::Unfocus
        }
        "window" => {
            let usage = "`window <surface> <W|W!|_>,<H|H!|_> [maximized] [fullscreen] [tiled] \
                         [activated] [decorated] [bounds <W>,<H>]` or `window <surface> close`";
            let on = selector(need(1, usage)?)?;
            let size = need(2, usage)?;
            if size == "close" {
                only(3)?;
                StepKind::Window {
                    on,
                    configure: None,
                }
            } else {
                // A size, `W!` sized as given whatever the window asks
                // for (a replay's, as recorded), or `_`.
                let axis = |v: &str| -> Result<(Option<u32>, bool), String> {
                    if v == "_" {
                        return Ok((None, false));
                    }
                    let (n, sized) = match v.strip_suffix('!') {
                        Some(n) => (n, true),
                        None => (v, false),
                    };
                    n.parse::<u32>()
                        .ok()
                        .filter(|n| *n > 0)
                        .map(|n| (Some(n), sized))
                        .ok_or_else(|| format!("`{v}` is not a size in px or `_`: {usage}"))
                };
                fn pair<'a>(v: &'a str, usage: &str) -> Result<(&'a str, &'a str), String> {
                    v.split_once(',')
                        .ok_or_else(|| format!("`{v}` is not `W,H`: {usage}"))
                }
                let (a, b) = pair(size, usage)?;
                let ((wa, sa), (wb, sb)) = (axis(a)?, axis(b)?);
                let mut st = crate::surfaces::WindowState {
                    size: [wa, wb],
                    sized: [sa, sb],
                    activated: false,
                    decorated: Some(false),
                    ..crate::surfaces::WindowState::default()
                };
                let mut rest = w[3..].iter();
                while let Some(x) = rest.next() {
                    let flag = match x.text.as_str() {
                        "bounds" => {
                            let v = rest
                                .next()
                                .ok_or_else(|| format!("`bounds` needs `W,H`: {usage}"))?;
                            let (bw, bh) = pair(&v.text, usage)?;
                            match (axis(bw)?, axis(bh)?) {
                                ((Some(bw), false), (Some(bh), false)) => {
                                    st.bounds = Some([bw, bh]);
                                }
                                _ => {
                                    return Err(format!(
                                        "`bounds {}` is not two sizes in px: {usage}",
                                        v.text
                                    ));
                                }
                            }
                            continue;
                        }
                        "maximized" => &mut st.maximized,
                        "fullscreen" => &mut st.fullscreen,
                        "tiled" => &mut st.tiled,
                        "activated" => &mut st.activated,
                        "decorated" => {
                            st.decorated = Some(true);
                            continue;
                        }
                        o => return Err(format!("`{o}` is not a window state: {usage}")),
                    };
                    *flag = true;
                }
                StepKind::Window {
                    on,
                    configure: Some(st),
                }
            }
        }
        "end" => {
            let usage = "`end action <name> [code N] [failed \"<why>\"]`";
            if arg(1) != Some("action") || w[1].quoted {
                return Err(format!("`end` takes {usage}"));
            }
            let action = need(2, usage)?.to_string();
            let mut at = 3;
            let code = if arg(at) == Some("code") && !w[at].quoted {
                let n = need(at + 1, usage)?;
                at += 2;
                Some(
                    n.parse::<i64>()
                        .map_err(|_| format!("`{n}` is not a status: {usage}"))?,
                )
            } else {
                None
            };
            let failed = if arg(at) == Some("failed") && !w[at].quoted {
                let why = need(at + 1, usage)?.to_string();
                only(at + 2)?;
                Some(why)
            } else {
                only(at)?;
                None
            };
            StepKind::EndAction {
                action,
                failed,
                code,
            }
        }
        "line" => {
            let usage = "`line action <name> [stderr] [open] \"<text>\"`";
            if arg(1) != Some("action") || w.get(1).is_some_and(|x| x.quoted) {
                return Err(format!("`line` takes {usage}"));
            }
            let action = need(2, usage)?.to_string();
            let mut at = 3;
            let mut flag = |name: &str| {
                let is = w.get(at).is_some_and(|x| !x.quoted && x.text == name);
                at += usize::from(is);
                is
            };
            let stderr = flag("stderr");
            let open = flag("open");
            match w.get(at) {
                Some(x) if x.quoted => {}
                _ => return Err(format!("`line` takes {usage}")),
            }
            let text = w[at].text.clone();
            only(at + 1)?;
            StepKind::LineAction {
                action,
                stderr,
                open,
                text,
            }
        }
        "answer" => {
            let usage = "`answer <service.method> <JSON>`, `answer <service.method> error \
                         \"<text>\"` or `answer action <name> …`";
            // (flex review) `answer action calc "4"`: the next call of the
            // result action `calc` is answered with it.
            let action = arg(1) == Some("action") && !w[1].quoted;
            let (method, at) = if action {
                (format!("action {}", need(2, usage)?), 3)
            } else {
                (need(1, usage)?.to_string(), 2)
            };
            if !action
                && (!method.contains('.') || method.starts_with('.') || method.ends_with('.'))
            {
                return Err(format!("`{method}` is not `service.method`: {usage}"));
            }
            need(at, usage)?;
            let answer = if arg(at) == Some("error") && !w[at].quoted {
                match &w[at + 1..] {
                    [t] if t.quoted => Err(t.text.clone()),
                    _ => return Err(format!("`answer … error` takes a quoted text: {usage}")),
                }
            } else {
                let json = rest_of("answer")
                    .trim_start()
                    .strip_prefix(method.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                serde_json::from_str::<serde_json::Value>(&json)
                    .map_err(|e| format!("`{json}` is not JSON ({e}): {usage}"))?;
                Ok(json)
            };
            StepKind::Answer { method, answer }
        }
        "text" => match arg(1) {
            Some("hold") => {
                let (filter, _) = text_rule(&w, 2, false)?;
                StepKind::TextHold { filter }
            }
            Some("release") => {
                let (filter, via) = text_rule(&w, 2, true)?;
                StepKind::TextRelease { filter, via }
            }
            Some("late") => {
                let n = count(need(2, "a number of frames")?, "frames")?;
                let (filter, via) = text_rule(&w, 3, true)?;
                StepKind::TextLate { n, filter, via }
            }
            _ => return Err("`text hold`, `text release` or `text late N`".into()),
        },
        "drop" => {
            let n = count(need(1, "a number of frames")?, "frames")?;
            let usage = "`drop N [surface=<selector> [output=<screen>]]`";
            let surface = match arg(2) {
                Some(s) => Some(selector(
                    s.strip_prefix("surface=")
                        .ok_or_else(|| format!("unexpected `{s}` ({usage})"))?,
                )?),
                None => None,
            };
            let output = match arg(3) {
                Some(o) => Some(
                    o.strip_prefix("output=")
                        .filter(|n| !n.is_empty())
                        .ok_or_else(|| format!("unexpected `{o}` ({usage})"))?
                        .to_string(),
                ),
                None => None,
            };
            only(4)?;
            StepKind::Drop { n, surface, output }
        }
        "jitter" => {
            only(2)?;
            let list = need(1, "per-tick period factors (`1,1,2,1`)")?;
            let f = list
                .split(',')
                .map(|t| {
                    t.trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|v| *v > 0.0 && v.is_finite())
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| format!("`{list}`: factors are numbers above 0"))?;
            StepKind::Jitter(f)
        }
        "reduce-motion" => {
            only(2)?;
            StepKind::ReduceMotion(match need(1, "on or off")? {
                "on" => true,
                "off" => false,
                o => return Err(format!("`reduce-motion {o}`: on or off")),
            })
        }
        "scale" => {
            only(2)?;
            let s = need(1, "a scale")?;
            StepKind::Scale(
                s.parse::<f64>()
                    .ok()
                    .filter(|v| *v > 0.0 && v.is_finite())
                    .ok_or_else(|| format!("`{s}` is not a scale"))?,
            )
        }
        "hz" => {
            only(2)?;
            let n = count(need(1, "a refresh rate")?, "hertz")?;
            if n == 0 {
                return Err("`hz 0`: a refresh rate is above 0".into());
            }
            StepKind::Hz(n)
        }
        "screen" => {
            only(2)?;
            StepKind::Screen(need(1, "a screen's name")?.to_string())
        }
        "backend" => {
            only(2)?;
            StepKind::Backend(BackendMode::parse(need(1, "cpu, gpu or both")?)?)
        }
        "mark" => StepKind::Mark(need(1, "a label")?.to_string() + &tail(&w, 2)),
        "shot" => StepKind::Shot(need(1, "a label")?.to_string() + &tail(&w, 2)),
        "log" => StepKind::Log(rest_of("log")),
        "intend" => {
            let sel = selector(need(1, "`<selector> moves|enters|exits|changes [axes]`")?)?;
            let what = match need(2, "`<selector> moves|enters|exits|changes [axes]`")? {
                "moves" => Intention::Moves,
                "enters" => Intention::Enters,
                "exits" => Intention::Exits,
                "changes" => Intention::Changes,
                o => {
                    return Err(format!("`intend … {o}`: moves, enters, exits or changes"));
                }
            };
            let axes = match axes(&w[3..])? {
                Axes::NONE => Axes::ALL,
                a => a,
            };
            StepKind::Intend { sel, what, axes }
        }
        "expect" => {
            let usage = "`still|visible|hidden|moves <selector> [axis] [from +K]`";
            let what = match need(1, usage)? {
                "still" => ExpectKind::Still,
                "visible" => ExpectKind::Visible,
                "hidden" => ExpectKind::Hidden,
                "moves" => ExpectKind::Moves,
                o => return Err(format!("`expect {o}`: {usage}")),
            };
            let sel = selector(need(2, usage)?)?;
            let mut i = 3;
            let mut axis = None;
            if let Some(a) = arg(3).and_then(Axis::parse) {
                axis = Some(a);
                i = 4;
            }
            let mut from = 0;
            match (arg(i), arg(i + 1)) {
                (None, _) => {}
                (Some("from"), Some(k)) => {
                    from = k
                        .strip_prefix('+')
                        .and_then(|k| k.parse::<u32>().ok())
                        .ok_or_else(|| format!("`from {k}`: write `from +K`, K frames"))?;
                    i += 2;
                }
                (Some(o), _) => return Err(format!("unexpected `{o}`: {usage}")),
            }
            only(i)?;
            if axis.is_some() && matches!(what, ExpectKind::Visible | ExpectKind::Hidden) {
                return Err(format!("`expect {}` takes no axis", need(1, usage)?));
            }
            StepKind::Expect {
                what,
                sel,
                axis,
                from,
            }
        }
        "at" => {
            only(2)?;
            let s = need(1, "seconds")?;
            let secs = s
                .strip_suffix('s')
                .and_then(|n| n.parse::<f64>().ok())
                .filter(|n| *n >= 0.0 && n.is_finite())
                .ok_or_else(|| format!("`at {s}`: seconds from tick 0, as `at 3.217408s`"))?;
            StepKind::At(Duration::from_secs_f64(secs))
        }
        "frames" => {
            only(2)?;
            StepKind::Frames(count(need(1, "a number of frames")?, "frames")?)
        }
        "wait" => {
            only(2)?;
            let ms = need(1, "milliseconds")?;
            StepKind::Wait(count(ms.strip_suffix("ms").unwrap_or(ms), "milliseconds")?)
        }
        "rest" => match (arg(1), arg(2)) {
            (None, _) => StepKind::Rest { max: REST_MAX },
            (Some("max"), Some(n)) => {
                only(3)?;
                StepKind::Rest {
                    max: count(n, "frames")?,
                }
            }
            _ => return Err("`rest [max N]`".into()),
        },
        "glide" => {
            let (from, to, ms, on) = path(&w)?;
            StepKind::Glide { from, to, ms, on }
        }
        "drag" => {
            let (from, to, ms, on) = path(&w)?;
            StepKind::Drag { from, to, ms, on }
        }
        o => return Err(format!("`{o}` is not a step")),
    };
    Ok(Some(k))
}

/// The words from `i` on, each after a space.
fn tail(w: &[Word], i: usize) -> String {
    w.get(i..)
        .unwrap_or_default()
        .iter()
        .map(|w| format!(" {}", w.text))
        .collect()
}

/// A step that did not parse: its line (in the scenario file) and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepError {
    pub line: u32,
    pub msg: String,
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.line, self.msg)
    }
}

/// Parses the steps section `text`, whose first line is line `first` of
/// the file.
pub fn parse(text: &str, first: u32) -> Result<Vec<Step>, StepError> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = first + i as u32;
        let t = uncommented(raw).trim();
        let kind = parse_line(t).map_err(|msg| StepError { line, msg })?;
        if let Some(kind) = kind {
            out.push(Step {
                line,
                text: t.to_string(),
                kind,
            });
        }
    }
    Ok(out)
}
