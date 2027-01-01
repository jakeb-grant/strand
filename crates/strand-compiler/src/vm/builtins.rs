//! Builtin functions, methods, operators and field access.

use std::cmp::Ordering;
use std::rc::Rc;
use std::time::Duration;

use strand_core::{Error, Runtime};
use strand_scene::{BinOp, Color, Oklch, TokenExpr, TokenMethod};

use super::Vm;
use super::exec::{Args, EventCtx};
use super::value::{
    AsyncValue, CallValue, Dict, NodeState, Num, PendingOp, Value, ValueKey, dict_key, item_key,
    key_cmp, time_in_logic,
};
use crate::hir::{BinaryOp, UnaryOp};
use crate::ty::{Prim, RecordId, Ty, TypeTable};

fn fail(msg: impl Into<String>) -> Error {
    Error::failed(msg.into())
}

/// A builtin value: `t` (seconds since the node appeared), a time-bound
/// value the render thread evaluates per node per frame (M4): it stays
/// symbolic here ([`Value::Time`]).
pub(crate) fn value(name: &str) -> Value {
    match name {
        "t" => Value::Time(Rc::new(TokenExpr::Time)),
        "pi" => Value::float(std::f64::consts::PI),
        _ => Value::Null,
    }
}

/// (M4) The value of a name `kind` brings into scope, when render gives
/// it per node (per letter): a `letters` block's `index` and `count` are
/// time leaves ([`Value::Time`]), since every letter of the one node
/// reads its own. `None`: the name is a logic value (a bar's `screen`).
pub(crate) fn scope_value(kind: strand_scene::NodeKind, name: &str) -> Option<Value> {
    let leaf = match (kind, name) {
        (strand_scene::NodeKind::Letters, "index") => TokenExpr::Index,
        (strand_scene::NodeKind::Letters, "count") => TokenExpr::Count,
        _ => return None,
    };
    Some(Value::Time(Rc::new(leaf)))
}

/// The default value of a type: what an unset service field or a missing
/// record argument holds.
pub fn default_of(types: &TypeTable, ty: &Ty) -> Value {
    default_depth(types, ty, 0)
}

fn default_depth(types: &TypeTable, ty: &Ty, depth: u32) -> Value {
    match ty {
        Ty::Optional(_) | Ty::Null | Ty::Error | Ty::Any | Ty::Unit => Value::Null,
        Ty::Prim(p) => match p {
            Prim::Bool => Value::Bool(false),
            Prim::Int => Value::int(0),
            Prim::Float => Value::float(0.0),
            Prim::Length => Value::Num(0.0, Num::Px),
            Prim::Percent => Value::Num(0.0, Num::Percent),
            Prim::Angle => Value::Num(0.0, Num::Deg),
            Prim::Duration => Value::Num(0.0, Num::Ms),
            Prim::Color | Prim::Paint => Value::Color(Color::TRANSPARENT),
            Prim::Text | Prim::Path => Value::text(""),
            _ => Value::Null,
        },
        Ty::Enum(e) => Value::Enum(*e, 0),
        Ty::List(..) => Value::list(Vec::new()),
        Ty::Dict(..) => Value::Dict(Rc::default()),
        Ty::Async(inner) => Value::Async(Rc::new(AsyncValue {
            value: Some(default_depth(types, inner, depth + 1)),
            pending: false,
            error: None,
            op: None,
        })),
        // (build-ready) The schema's `Date` defaults to 1970-01-01 with
        // no time of day, a date its methods work on: a record of zeros
        // is no date, so `format` on a field no source has filled yet
        // faulted and froze its component until a reload.
        Ty::Record(r) if super::clock::is_date(types, *r) => {
            super::clock::date_record(*r, chrono::NaiveDate::default())
        }
        Ty::Record(r) if depth < 8 => {
            let def = types.record(*r);
            let fields = def
                .fields
                .iter()
                .map(|f| default_depth(types, &f.ty, depth + 1))
                .collect();
            Value::record(*r, fields)
        }
        _ => Value::Null,
    }
}

// ---------------------------------------------------------------------------
// Layout queries

/// What a `when` condition read while [`layout_query`] ran it.
#[derive(Copy, Clone, Debug, Default)]
struct QueryState {
    /// The offset added to every laid-out size it reads.
    bias: f64,
    /// It read a laid-out size.
    read: bool,
    /// One of them was a boot value: its node not laid out yet.
    boot_value: bool,
    /// A condition is being evaluated at all.
    active: bool,
}

thread_local! {
    static QUERY: std::cell::Cell<QueryState> = const {
        std::cell::Cell::new(QueryState {
            bias: 0.0,
            read: false,
            boot_value: false,
            active: false,
        })
    };
}

/// What a `when` condition read of laid-out sizes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueryRead {
    /// It read one: it is a container query.
    pub read: bool,
    /// One it read is still its boot value (no layout fact yet).
    pub boot_value: bool,
}

/// Runs `f` with every `width`/`height` of a node it reads moved by
/// `bias` logical pixels; returns its result and what it read. This is
/// how container queries get their hysteresis.
pub(crate) fn layout_query<R>(bias: f64, f: impl FnOnce() -> R) -> (R, QueryRead) {
    let outer = QUERY.with(|q| {
        q.replace(QueryState {
            bias,
            active: true,
            ..QueryState::default()
        })
    });
    let r = f();
    let st = QUERY.with(|q| q.replace(outer));
    (
        r,
        QueryRead {
            read: st.read,
            boot_value: st.boot_value,
        },
    )
}

fn laid_out(vm: &Vm, n: &Rc<NodeState>, v: Value) -> Value {
    let (bias, in_query) = QUERY.with(|q| {
        let mut st = q.get();
        st.read = true;
        st.boot_value |= !n.laid_out.get();
        q.set(st);
        (st.bias, st.active)
    });
    vm.watch(
        n,
        if in_query {
            NodeState::WATCH_QUERY
        } else {
            NodeState::WATCH_SIZE
        },
    );
    match v.as_f64() {
        Some(x) if bias != 0.0 => Value::float(x + bias),
        _ => v,
    }
}

thread_local! {
    /// (M6) A `box` read while [`reads_boot_box`] ran saw a node not laid
    /// out yet.
    static BOOT_BOX: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// (M6) Runs `f`; returns its result and whether it read the `box` of a
/// node render has not reported yet (all zeros): the value it gives
/// once the box is known snaps there instead of springing from zero.
pub(crate) fn reads_boot_box<R>(f: impl FnOnce() -> R) -> (R, bool) {
    let outer = BOOT_BOX.with(|b| b.replace(false));
    let r = f();
    let boot = BOOT_BOX.with(|b| b.replace(outer));
    BOOT_BOX.with(|b| b.set(outer || boot));
    (r, boot)
}

/// (uniform-moves) Runs `f`; returns its result and whether it read the
/// `box` or a size of a node render has not reported yet.
pub(crate) fn reads_unlaid<R>(f: impl FnOnce() -> R) -> (R, bool) {
    let set = |unlaid: bool| {
        QUERY.with(|q| {
            let mut st = q.get();
            let was = std::mem::replace(&mut st.boot_value, unlaid);
            q.set(st);
            was
        })
    };
    let outer = set(false);
    let r = f();
    let unlaid = set(outer);
    set(outer || unlaid);
    (r, unlaid)
}

/// (M6) `id.box`: the node's laid-out box as a `Rect` (zeros until
/// render reports it), noting the read so render reports its place.
fn laid_out_box(vm: &Vm, n: &Rc<NodeState>, v: Value) -> Value {
    QUERY.with(|q| {
        let mut st = q.get();
        st.read = true;
        st.boot_value |= !n.laid_out.get();
        q.set(st);
    });
    if !n.laid_out.get() {
        BOOT_BOX.with(|b| b.set(true));
    }
    vm.watch(n, NodeState::WATCH_BOX);
    match v {
        Value::Null => match vm.types().find_schema_record("Rect") {
            Some(ty) => Value::record(ty, vec![Value::float(0.0); 4]),
            None => Value::Null,
        },
        v => v,
    }
}

// ---------------------------------------------------------------------------
// Fields

/// A record whose type this program does not have (a value of another
/// program's table): a fault, not an out-of-bounds index.
pub(crate) fn unknown_record(member: &str) -> Error {
    fail(format!(
        "`{member}` of a record of a type this program does not have"
    ))
}

pub(crate) fn field(vm: &Rc<Vm>, rt: &Runtime, base: &Value, name: &str) -> Result<Value, Error> {
    Ok(match base {
        Value::Null => Value::Null,
        Value::Record(r) => {
            let def = vm
                .types()
                .get_record(r.ty)
                .ok_or_else(|| unknown_record(name))?;
            match def.fields.iter().position(|f| f.name == name) {
                Some(i) => r.fields.get(i).cloned().unwrap_or(Value::Null),
                None => return Err(fail(format!("`{}` has no field `{name}`", def.name))),
            }
        }
        Value::Service(s) => vm.read_field(rt, s, name)?,
        Value::Node(n) => match name {
            "hover" => Value::Bool(n.hover.get(rt)?),
            "pressed" => Value::Bool(n.pressed.get(rt)?),
            "focused" => Value::Bool(n.focused.get(rt)?),
            "selected" => Value::Bool(n.selected.get(rt)?),
            "open" => Value::Bool(n.open.get(rt)?),
            "width" => laid_out(vm, n, n.width.get(rt)?),
            "height" => laid_out(vm, n, n.height.get(rt)?),
            "box" => laid_out_box(vm, n, n.rect(rt).get(rt)?),
            "pointer" => {
                vm.watch(n, NodeState::WATCH_POINTER);
                n.pointer(rt).get(rt)?
            }
            // (window) False on anything but a window's root, which the
            // compositor's configure tells.
            "maximized" => Value::Bool(n.window(rt).maximized.get(rt)?),
            "fullscreen" => Value::Bool(n.window(rt).fullscreen.get(rt)?),
            "tiled" => Value::Bool(n.window(rt).tiled.get(rt)?),
            "decorated" => Value::Bool(n.window(rt).decorated.get(rt)?),
            // (oi-lock) False on anything but a thumbnail told so.
            "blank" => Value::Bool(n.blank(rt).get(rt)?),
            // (keyboard) Null on anything but a list told it has one.
            "selected_index" => n.selected_index(rt).get(rt)?,
            // (keyboard) Render reports it only for a node this is read of.
            "scroll_x" | "scroll_y" => {
                vm.watch(n, NodeState::WATCH_SCROLL);
                let s = if name == "scroll_x" {
                    n.scroll_x(rt)
                } else {
                    n.scroll_y(rt)
                };
                match s.get(rt)? {
                    Value::Null => Value::float(0.0),
                    v => v,
                }
            }
            _ => Value::Null,
        },
        Value::List(items) => list_field(items, name),
        Value::Dict(d) => dict_field(d, name),
        Value::Text(t) if name == "len" => Value::int(t.chars().count() as i64),
        Value::Async(a) => match name {
            "pending" => Value::Bool(a.pending),
            "error" => a
                .error
                .as_ref()
                .map_or(Value::Null, |e| Value::text(e.clone())),
            "value" => a.value.clone().unwrap_or(Value::Null),
            _ => match &a.value {
                Some(Value::List(items)) => list_field(items, name),
                _ => list_field(&[], name),
            },
        },
        _ => Value::Null,
    })
}

fn list_field(items: &[Value], name: &str) -> Value {
    match name {
        "len" => Value::int(items.len() as i64),
        "first" => items.first().cloned().unwrap_or(Value::Null),
        "last" => items.last().cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// (dictionary) `m.len`, `m.keys`, `m.values` (`m.entries` is
/// [`entries`]).
fn dict_field(d: &Dict, name: &str) -> Value {
    match name {
        "len" => Value::int(d.len() as i64),
        "keys" => Value::list(d.entries().iter().map(|(k, _)| k.clone()).collect()),
        "values" => Value::list(d.entries().iter().map(|(_, v)| v.clone()).collect()),
        _ => Value::Null,
    }
}

/// (dictionary) `m.entries`: an `Entry<K, V>` record (`entry`) per entry,
/// in key order.
pub(crate) fn entries(m: &Value, entry: RecordId) -> Value {
    match m {
        Value::Dict(d) => Value::list(
            d.entries()
                .iter()
                .map(|(k, v)| entry_of(entry, k, v))
                .collect(),
        ),
        _ => Value::Null,
    }
}

/// One `Entry<K, V>`: its `key` and `value` fields in the schema's order.
fn entry_of(entry: RecordId, k: &Value, v: &Value) -> Value {
    Value::record(entry, vec![k.clone(), v.clone()])
}

/// (dictionary) `xs.get(k)`: the item of `items` known by `key`, or
/// null. An item is known by its field at `path` (the text `a.b` lowering
/// gives for a `state`'s `key`), else by its own identity (a keyed
/// record's `key`); keys compare as identities (`ValueKey`: `3` and `3.0`
/// one key, `2px` and `2ch` two).
pub(crate) fn get_by_key<'a>(
    types: &TypeTable,
    items: impl IntoIterator<Item = &'a Value>,
    key: &Value,
    path: &Value,
) -> Value {
    let path: Option<Vec<String>> = path
        .as_text()
        .map(|p| p.split('.').map(str::to_string).collect());
    let key = ValueKey(key.clone());
    items
        .into_iter()
        .find(|v| ValueKey(item_key(v, types, path.as_deref())) == key)
        .cloned()
        .unwrap_or(Value::Null)
}

/// `base[index]`: a list's item at a position, a dictionary's value for a
/// key; null when there is none.
pub(crate) fn index(base: &Value, index: &Value) -> Value {
    if let Value::Dict(d) = base {
        return d
            .get(&dict_key(index.clone()))
            .cloned()
            .unwrap_or(Value::Null);
    }
    let Some(items) = base.as_list() else {
        return Value::Null;
    };
    match index.as_f64() {
        Some(i) if i >= 0.0 => items.get(i as usize).cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

// ---------------------------------------------------------------------------
// Operators

/// `-e` of a symbolic value, time-bound if `e` was.
fn negate(e: &TokenExpr, time: bool) -> Value {
    Value::symbolic_from(
        TokenExpr::Binary {
            op: BinOp::Sub,
            lhs: Box::new(TokenExpr::value(strand_scene::PropValue::Number(0.0))),
            rhs: Box::new(e.clone()),
        },
        time,
    )
}

pub(crate) fn unary(op: UnaryOp, v: Value) -> Result<Value, Error> {
    Ok(match (op, v) {
        (UnaryOp::Not, v) if v.has_time() => return Err(time_in_logic("in a condition")),
        (UnaryOp::Not, v) => Value::Bool(!v.truthy()),
        (UnaryOp::Neg, Value::Num(n, u)) => Value::Num(-n, u),
        (UnaryOp::Neg, Value::Token(t)) => negate(&t, false),
        (UnaryOp::Neg, Value::Time(t)) => negate(&t, true),
        (UnaryOp::Neg, Value::Null) => Value::Null,
        (UnaryOp::Neg, _) => return Err(fail("`-` needs a number")),
        (UnaryOp::Await, v) => v,
    })
}

/// Structural equality; numbers compare by value whatever their unit
/// (`1 == 1.0`).
pub fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x, _), Value::Num(y, _)) => x == y,
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| equal(a, b))
        }
        (Value::Record(x), Value::Record(y)) => {
            x.ty == y.ty
                && x.fields.len() == y.fields.len()
                && x.fields.iter().zip(&y.fields).all(|(a, b)| equal(a, b))
        }
        (Value::Color(x), Value::Color(y)) => x.to_rgba8() == y.to_rgba8(),
        // (dictionary) The same keys, each with an equal value: both are
        // in key order, so pairwise.
        (Value::Dict(x), Value::Dict(y)) => {
            x.len() == y.len()
                && x.entries()
                    .iter()
                    .zip(y.entries())
                    .all(|((a, v), (b, w))| key_cmp(a, b) == Ordering::Equal && equal(v, w))
        }
        _ => a == b,
    }
}

fn token_of(v: &Value) -> Option<TokenExpr> {
    match v {
        Value::Token(t) | Value::Time(t) => Some((**t).clone()),
        Value::Num(n, Num::Percent) => Some(TokenExpr::value(strand_scene::PropValue::Number(
            (*n / 100.0) as f32,
        ))),
        Value::Num(n, _) => Some(TokenExpr::value(strand_scene::PropValue::Number(*n as f32))),
        Value::Color(c) => Some(TokenExpr::value(strand_scene::PropValue::Color(*c))),
        _ => None,
    }
}

pub(crate) fn binary(op: BinaryOp, a: &Value, b: &Value) -> Result<Value, Error> {
    use BinaryOp::*;
    // A time-bound value only does arithmetic (which stays symbolic):
    // comparing it, or using it as a condition, needs its value now.
    if !matches!(op, Add | Sub | Mul | Div | Rem) && (a.has_time() || b.has_time()) {
        return Err(time_in_logic(&format!("with `{}`", op.as_str())));
    }
    Ok(match op {
        Eq => Value::Bool(equal(a, b)),
        Ne => Value::Bool(!equal(a, b)),
        Lt | Le | Gt | Ge => {
            let ord = compare(a, b);
            Value::Bool(match (op, ord) {
                (_, None) => false,
                (Lt, Some(o)) => o == Ordering::Less,
                (Le, Some(o)) => o != Ordering::Greater,
                (Gt, Some(o)) => o == Ordering::Greater,
                (_, Some(o)) => o != Ordering::Less,
            })
        }
        And => Value::Bool(a.truthy() && b.truthy()),
        Or => Value::Bool(a.truthy() || b.truthy()),
        Coalesce => match a {
            Value::Null => b.clone(),
            Value::Async(x) => x.usable().cloned().unwrap_or_else(|| b.clone()),
            v => v.clone(),
        },
        // `a + b` on texts joins them (decisions.md m6-w2-language, Gaps 11).
        Add if matches!((a, b), (Value::Text(_), Value::Text(_))) => {
            let (Value::Text(x), Value::Text(y)) = (a, b) else {
                return Ok(Value::Null);
            };
            Value::text(format!("{x}{y}"))
        }
        // (flex) And on lists, the items of `a` then those of `b`.
        Add if matches!((a, b), (Value::List(_), Value::List(_))) => {
            let (Value::List(x), Value::List(y)) = (a, b) else {
                return Ok(Value::Null);
            };
            Value::list(x.iter().chain(y.iter()).cloned().collect())
        }
        Add | Sub | Mul | Div | Rem => {
            let symbolic = |v: &Value| matches!(v, Value::Token(_) | Value::Time(_));
            if symbolic(a) || symbolic(b) {
                let (Some(l), Some(r)) = (token_of(a), token_of(b)) else {
                    return Err(fail(if a.has_time() || b.has_time() {
                        "arithmetic on a time-bound value needs numbers"
                    } else {
                        "arithmetic on a token needs numbers"
                    }));
                };
                let op = match op {
                    Add => BinOp::Add,
                    Sub => BinOp::Sub,
                    Mul => BinOp::Mul,
                    Div => BinOp::Div,
                    _ => BinOp::Rem,
                };
                return Ok(Value::symbolic_from(
                    TokenExpr::Binary {
                        op,
                        lhs: Box::new(l),
                        rhs: Box::new(r),
                    },
                    a.has_time() || b.has_time(),
                ));
            }
            let (Value::Num(x, u), Value::Num(y, v)) = (a, b) else {
                if a.is_null() || b.is_null() {
                    return Ok(Value::Null);
                }
                return Err(fail(format!("`{}` needs numbers", op.as_str())));
            };
            let scalar = |u: &Num| matches!(u, Num::Int | Num::Float);
            let unit = match op {
                Div => match (u, v) {
                    (a, b) if scalar(a) && scalar(b) => Num::Float,
                    (d, s) if scalar(s) => *d,
                    _ => Num::Float,
                },
                _ => match (u, v) {
                    (Num::Int, Num::Int) => Num::Int,
                    (a, b) if scalar(a) && scalar(b) => Num::Float,
                    (s, d) if scalar(s) => *d,
                    (d, _) => *d,
                },
            };
            let r = match op {
                Add => x + y,
                Sub => x - y,
                Mul => x * y,
                Div => x / y,
                _ => x % y,
            };
            if !r.is_finite() {
                return Err(fail(format!(
                    "`{} {} {}` has no value",
                    super::value::number(*x),
                    op.as_str(),
                    super::value::number(*y)
                )));
            }
            Value::Num(r, unit)
        }
    })
}

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Num(x, _), Value::Num(y, _)) => x.partial_cmp(y),
        (Value::Text(x), Value::Text(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Enum(_, x), Value::Enum(_, y)) => Some(x.cmp(y)),
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        (Value::Null, _) => Some(Ordering::Less),
        (_, Value::Null) => Some(Ordering::Greater),
        (Value::Record(x), Value::Record(y)) => {
            for (a, b) in x.fields.iter().zip(&y.fields) {
                match compare(a, b) {
                    Some(Ordering::Equal) => {}
                    o => return o,
                }
            }
            Some(Ordering::Equal)
        }
        _ => None,
    }
}

/// A total order over values for `sort_by`: numbers by `total_cmp`
/// (NaN after every other number), values of different kinds by kind,
/// records field by field.
pub(crate) fn total_compare(a: &Value, b: &Value) -> Ordering {
    fn kind(v: &Value) -> u8 {
        match v {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Num(..) => 2,
            Value::Text(_) => 3,
            Value::Enum(..) => 4,
            Value::Record(_) => 5,
            _ => 6,
        }
    }
    match (a, b) {
        (Value::Num(x, _), Value::Num(y, _)) => {
            // -0 and 0 are one key; every NaN is one key, after the rest.
            let n = |f: f64| if f.is_nan() { f64::NAN.abs() } else { f + 0.0 };
            n(*x).total_cmp(&n(*y))
        }
        (Value::Text(x), Value::Text(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Enum(_, x), Value::Enum(_, y)) => x.cmp(y),
        (Value::Record(x), Value::Record(y)) => {
            for (a, b) in x.fields.iter().zip(&y.fields) {
                match total_compare(a, b) {
                    Ordering::Equal => {}
                    o => return o,
                }
            }
            x.fields.len().cmp(&y.fields.len())
        }
        _ => kind(a).cmp(&kind(b)),
    }
}

// ---------------------------------------------------------------------------
// Builtin functions

/// True for a builtin function that computes with its arguments now (so
/// a time-bound argument is an error there), false for the ones whose
/// result stays symbolic or becomes a call-shaped value render reads.
pub(crate) fn computes(name: &str) -> bool {
    matches!(
        name,
        "pct"
            | "dur"
            | "num"
            | "bytes"
            | "number"
            | "numbers"
            | "json"
            | "join"
            | "material"
            | "palette"
            | "import"
            | "rgb"
            | "hex"
            | "argb"
            | "sleep"
            | "propagate"
    )
}

fn call_value(name: &str, args: Vec<Value>) -> Value {
    Value::Call(Rc::new(CallValue {
        name: name.to_string(),
        args,
    }))
}

/// `pct(0.42)` is `42%`.
pub fn pct(f: f64) -> String {
    format!("{}%", (f * 100.0).round() as i64)
}

/// `dur(…)`: `45 s`, `12 min`, `2 h 5 min`.
pub fn dur(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else {
        let (h, m) = (s / 3600, (s % 3600) / 60);
        if m == 0 {
            format!("{h} h")
        } else {
            format!("{h} h {m} min")
        }
    }
}

/// (flex) `num(x, digits, pad)`: `x` with `digits` decimals (rounded half
/// away from zero, as `format!` does not), its whole part padded with
/// zeros to `pad` digits; never `-0`.
pub fn num(x: f64, digits: i64, pad: i64) -> String {
    let digits = digits.clamp(0, 12) as usize;
    let pad = pad.clamp(0, 40) as usize;
    let body = if x.is_finite() {
        round_decimal(&format!("{}", x.abs()), digits)
    } else {
        format!("{:.digits$}", x.abs())
    };
    let whole = body.find('.').unwrap_or(body.len());
    let zeros = "0".repeat(pad.saturating_sub(whole));
    let negative = x < 0.0 && body.chars().any(|c| c.is_ascii_digit() && c != '0');
    format!("{}{zeros}{body}", if negative { "-" } else { "" })
}

/// A non-negative number written in decimals (`1.005`, Rust's shortest
/// form of an `f64`, so what the program wrote) rounded half away from
/// zero to `digits` places on those decimals: `1.005` to two places is
/// `1.01`, where rounding the binary `f64` (just below 1.005) gives
/// `1.00`.
fn round_decimal(s: &str, digits: usize) -> String {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let mut ds: Vec<u8> = whole
        .bytes()
        .chain(frac.bytes().chain(std::iter::repeat(b'0')).take(digits))
        .collect();
    if frac.as_bytes().get(digits).is_some_and(|d| *d >= b'5') {
        let mut i = ds.len();
        loop {
            if i == 0 {
                ds.insert(0, b'1');
                break;
            }
            i -= 1;
            if ds[i] == b'9' {
                ds[i] = b'0';
            } else {
                ds[i] += 1;
                break;
            }
        }
    }
    let cut = ds.len() - digits;
    let (w, f) = ds.split_at(cut);
    let w = String::from_utf8_lossy(w);
    if digits == 0 {
        w.into_owned()
    } else {
        format!("{w}.{}", String::from_utf8_lossy(f))
    }
}

/// (flex) `bytes(n)`: `512 B`, `1.5 KiB`, `19.4 GiB`, `512 MiB`; one
/// decimal below 100 (a trailing `.0` dropped), none from 100. The unit
/// is chosen after rounding, so `1023.6` is `1 KiB`, not `1024 B`.
pub fn bytes(n: f64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let sign = if n < 0.0 { "-" } else { "" };
    let mut v = n.abs();
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    // What it shows at unit `u`.
    let rounded = |v: f64, u: usize| {
        if u == 0 || (v * 10.0).round() / 10.0 >= 100.0 {
            v.round()
        } else {
            (v * 10.0).round() / 10.0
        }
    };
    if rounded(v, u) >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    let r = rounded(v, u);
    let shown = if u > 0 && r < 100.0 {
        let s = format!("{r:.1}");
        s.strip_suffix(".0").map_or(s.clone(), str::to_string)
    } else {
        format!("{r}")
    };
    format!("{sign}{shown} {}", UNITS[u])
}

/// (flex) `number(t)`: the number `t` spells, white space around it
/// ignored; `None` for anything else (`inf` and `NaN` included).
pub fn number(t: &str) -> Option<f64> {
    let t = t.trim();
    // Rust also reads `inf`, `infinity` and `nan`: not numbers here.
    if !t.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// (proc-reason) `numbers(t)`: every run of ASCII digits in `t`, with a
/// `.` and more digits after it read as its fraction, in order. No sign,
/// exponent or grouping: `5-6` is `[5, 6]`, `1,234` is `[1, 234]`, and a
/// `.` with no digit after it ends the number (`3.` is 3).
pub fn numbers(t: &str) -> Vec<f64> {
    let b = t.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        // Digits and one `.` are ASCII, so the slice is on char bounds.
        if let Some(n) = t.get(start..i).and_then(|s| s.parse::<f64>().ok())
            && n.is_finite()
        {
            out.push(n);
        }
    }
    out
}

/// `dur(…, clock: true)`: `0:05`, `3:45`, `1:02:03` (decisions.md
/// m6-w2-language, Gaps 14). Seconds are whole, rounded down, as a
/// player's clock counts them.
pub fn clock_dur(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// (live-files) A value as `join` writes it: a token (`$fg`,
/// `$fg.alpha(0.5)`) as its current value over the token table
/// (`VmHooks::token`), written as a template writes it; anything else by
/// [`Value::show`]. Without the token's value it is an error, never the
/// token's inner form.
fn joined(vm: &Rc<Vm>, rt: &Runtime, v: &Value) -> Result<String, Error> {
    match v {
        Value::Token(t) => match vm.hooks().and_then(|h| h.token(rt, t)) {
            Some(pv) => crate::template::write_value(&pv, crate::syntax::Span::default())
                .map_err(|d| fail(format!("`join`: {}", d.message))),
            None => Err(fail("`join`: the token has no value")),
        },
        v => Ok(v.show(vm.types())),
    }
}

pub(crate) fn call(
    vm: &Rc<Vm>,
    rt: &Runtime,
    name: &str,
    overload: usize,
    args: Args,
    ctx: Option<&Rc<EventCtx>>,
) -> Result<Value, Error> {
    let types = vm.types();
    let num = |i: usize| args.num(i);
    // A time-bound argument stays symbolic only where render can take
    // it: `wave`, `noise`, `oklch(from …)` channels and call-shaped
    // values (gradients, filters, curves); a function that computes
    // with its arguments now would need its value now.
    let timed = args
        .params
        .iter()
        .flatten()
        .chain(&args.rest)
        .any(Value::has_time);
    if timed && computes(name) {
        return Err(time_in_logic(&format!("in `{name}(…)`")));
    }
    // (flex) A maths builtin over a value render evaluates (a time
    // signal or a token) stays symbolic: render computes it per frame,
    // so `x: 20 * sin(t * 90deg)` bobs.
    if let Some(f) = strand_scene::MathFn::from_name(name) {
        let all: Vec<&Value> = args.params.iter().flatten().chain(&args.rest).collect();
        if all
            .iter()
            .any(|v| matches!(v, Value::Time(_) | Value::Token(_)))
        {
            let parts: Option<Vec<TokenExpr>> = all.iter().map(|v| token_of(v)).collect();
            return Ok(match parts {
                Some(parts) => Value::symbolic_from(TokenExpr::Math { f, args: parts }, timed),
                None => Value::Null,
            });
        }
    }
    Ok(match name {
        "pct" => match args.get(0) {
            Some(Value::Num(f, _)) => Value::text(pct(*f)),
            _ => Value::Null,
        },
        "dur" => match args.get(0).and_then(Value::as_duration) {
            Some(d) if args.get(1).is_some_and(Value::truthy) => Value::text(clock_dur(d)),
            Some(d) => Value::text(dur(d)),
            None => Value::Null,
        },
        "join" => {
            let sep = match args.get(0) {
                Some(v) => joined(vm, rt, v)?,
                None => String::new(),
            };
            let parts = args
                .rest
                .iter()
                .filter(|v| !v.is_null())
                .map(|v| joined(vm, rt, v))
                .collect::<Result<Vec<String>, Error>>()?;
            Value::text(parts.join(&sep))
        }
        "material" => {
            let dark = args.get(2).is_some_and(Value::truthy);
            let contrast = num(3).unwrap_or(0.0);
            let variant = args.get(1).map(|v| v.show(types)).unwrap_or_default();
            let opts = strand_theme::Options {
                variant: super::theme::variant(&variant),
                dark,
                contrast,
            };
            if overload == 0 {
                let seed = match args.get(0) {
                    Some(Value::Color(c)) => *c,
                    _ => return Ok(Value::Null),
                };
                Value::Palette(Rc::new(strand_theme::from_seed(seed, opts)))
            } else {
                // `material(image:)`: quantised off-thread; while that
                // runs the last image palette holds (`??` takes a kept
                // value), and with none yet the fallback after `??`.
                use super::theme::ImagePalette;
                let Some(path) = args
                    .get(0)
                    .and_then(Value::as_text)
                    .filter(|p| !p.is_empty())
                else {
                    return Ok(Value::Async(Rc::new(AsyncValue::failed("no image path"))));
                };
                let Some(theme) = vm.theme() else {
                    return Ok(Value::Async(Rc::new(AsyncValue::failed(
                        "wallpaper palettes need a running instance",
                    ))));
                };
                let palette = |p: strand_theme::Palette| Value::Palette(Rc::new(p));
                let a = match theme.material_image(rt, path, opts)? {
                    ImagePalette::Ready(p) => AsyncValue::ready(palette(p)),
                    ImagePalette::Pending(last) => AsyncValue {
                        value: last.map(palette),
                        pending: true,
                        error: None,
                        op: None,
                    },
                    // A missing wallpaper is not held on to: `??` takes
                    // the fallback ("or if missing").
                    ImagePalette::Failed(e, _) => AsyncValue {
                        value: None,
                        pending: false,
                        error: Some(e.into()),
                        op: None,
                    },
                };
                Value::Async(Rc::new(a))
            }
        }
        "import" => {
            let src = args.get(0).and_then(Value::as_text).unwrap_or_default();
            let result = match vm.theme() {
                Some(theme) => theme.import(rt, src),
                None => strand_theme::import(src, None).map_err(|e| e.to_string()),
            };
            match result {
                Ok(p) => Value::Palette(Rc::new(p)),
                Err(e) => return Err(fail(e)),
            }
        }
        "palette" => {
            // The first overload has `from` before the rest.
            let (from, first) = match (overload, args.get(0)) {
                (0, Some(Value::Palette(p))) => (Some(p.clone()), 1),
                (0, _) => return Ok(Value::Null),
                _ => (None, 0),
            };
            let dark = match args.get(first) {
                Some(Value::Bool(b)) => Some(*b),
                _ => None,
            };
            let mut given = std::collections::BTreeMap::new();
            for (i, role) in strand_theme::Role::ALL.iter().enumerate() {
                match args.get(first + 1 + i) {
                    Some(Value::Color(c)) => {
                        given.insert(*role, *c);
                    }
                    None | Some(Value::Null) => {}
                    // A token is worked out from a palette, so it cannot make one.
                    Some(_) => return Err(fail(format!("`palette`'s `{role}` needs a colour"))),
                }
            }
            match from {
                Some(from) => Value::Palette(Rc::new(from.with_roles(given, dark))),
                None if given.is_empty() => Value::Null,
                None => Value::Palette(Rc::new(
                    strand_theme::Partial {
                        roles: given,
                        dark,
                        ..Default::default()
                    }
                    .fill(),
                )),
            }
        }
        "oklch" => {
            if overload == 0 {
                let from = args.get(0).cloned().unwrap_or(Value::Null);
                let channel = |i: usize| args.get(i).and_then(token_of).map(Box::new);
                let symbolic =
                    from.has_tokens() || (1..5).any(|i| args.get(i).is_some_and(Value::has_tokens));
                if symbolic || matches!(from, Value::Color(_)) {
                    let Some(base) = token_of(&from) else {
                        return Ok(Value::Null);
                    };
                    let e = TokenExpr::OklchFrom {
                        base: Box::new(base),
                        l: channel(1),
                        c: channel(2),
                        h: channel(3),
                        alpha: channel(4),
                    };
                    // A literal colour with literal channels folds now.
                    if !symbolic {
                        let t = strand_scene::TokenTable::default();
                        if let Some(strand_scene::PropValue::Color(c)) = t.eval(&e) {
                            return Ok(Value::Color(c));
                        }
                    }
                    Value::symbolic_from(e, timed)
                } else {
                    Value::Null
                }
            } else if timed {
                return Err(time_in_logic("in `oklch(l, c, h)`; use `oklch(from …)`"));
            } else {
                let c = Color::from_oklch(Oklch {
                    l: num(0).unwrap_or(0.0),
                    c: num(1).unwrap_or(0.0),
                    h: num(2).unwrap_or(0.0),
                    alpha: num(3).unwrap_or(1.0),
                });
                Value::Color(c.clamped())
            }
        }
        "rgb" => {
            let ch = |i: usize, d: f64| num(i).unwrap_or(d) as f32;
            let scale = |v: f32| if v > 1.0 { v / 255.0 } else { v };
            Value::Color(Color::new(
                scale(ch(0, 0.0)),
                scale(ch(1, 0.0)),
                scale(ch(2, 0.0)),
                ch(3, 1.0),
            ))
        }
        // (live-files) The template's format functions, as ordinary
        // builtins: a colour, or a token resolved against the current
        // token table (`VmHooks::token`).
        "hex" | "argb" => {
            let c = match args.get(0) {
                None | Some(Value::Null) => return Ok(Value::Null),
                Some(Value::Color(c)) => *c,
                Some(Value::Token(t)) => match vm.hooks().and_then(|h| h.token(rt, t)) {
                    Some(strand_scene::PropValue::Color(c)) => c,
                    Some(_) => return Err(fail(format!("`{name}` needs a colour"))),
                    None => {
                        return Err(fail(format!("`{name}`: the token has no value")));
                    }
                },
                Some(_) => return Err(fail(format!("`{name}` needs a colour"))),
            };
            if name == "argb" {
                return Ok(Value::text(crate::template::argb(c)));
            }
            let flag = |i: usize, d: bool| match args.get(i) {
                Some(Value::Bool(b)) => *b,
                _ => d,
            };
            let (alpha, hash) = (flag(1, false), flag(2, true));
            if !alpha && crate::template::translucent(c) {
                return Err(fail(
                    "`hex`: this colour is translucent; write `hex(c, alpha: true)` for \
                     `#rrggbbaa`, or `argb(c)`",
                ));
            }
            Value::text(crate::template::hex(c, alpha, hash))
        }
        "num" => match args.get(0).and_then(Value::as_f64) {
            Some(x) => Value::text(self::num(
                x,
                num(1).unwrap_or(0.0) as i64,
                num(2).unwrap_or(0.0) as i64,
            )),
            None => Value::Null,
        },
        "bytes" => match args.get(0).and_then(Value::as_f64) {
            Some(n) => Value::text(self::bytes(n)),
            None => Value::Null,
        },
        "number" => match args.get(0).and_then(Value::as_text) {
            Some(t) => self::number(t).map_or(Value::Null, Value::float),
            None => Value::Null,
        },
        // (proc-reason) Null in, `[]` out.
        "numbers" => Value::list(
            args.get(0)
                .and_then(Value::as_text)
                .map(self::numbers)
                .unwrap_or_default()
                .into_iter()
                .map(Value::float)
                .collect(),
        ),
        // (json-fn) Compact JSON of any plain-data value.
        "json" => {
            let mut out = String::new();
            // (json-fn, review round 3) A token (`$fg`, a record field
            // holding one) is its current value, as `join` and `hex`
            // read it.
            let token = |t: &strand_scene::TokenExpr| vm.hooks().and_then(|h| h.token(rt, t));
            json(types, args.get(0).unwrap_or(&Value::Null), &mut out, &token)
                .map_err(|e| fail(format!("`json`: {e}")))?;
            Value::text(out)
        }
        // (flex) Angles are degrees (a plain number where an angle is
        // expected is one), 0deg pointing right, clockwise with y down.
        "sin" | "cos" | "tan" | "sqrt" | "exp" | "ln" => {
            let x = num(0).unwrap_or(0.0);
            let r = match name {
                "sin" => x.to_radians().sin(),
                "cos" => x.to_radians().cos(),
                "tan" => x.to_radians().tan(),
                "sqrt" if x >= 0.0 => x.sqrt(),
                "exp" => x.exp(),
                "ln" if x > 0.0 => x.ln(),
                _ => f64::NAN,
            };
            math(name, &[x], r)?
        }
        "pow" => {
            let (x, y) = (num(0).unwrap_or(0.0), num(1).unwrap_or(0.0));
            math(name, &[x, y], x.powf(y))?
        }
        "atan2" => {
            let (y, x) = (num(0).unwrap_or(0.0), num(1).unwrap_or(0.0));
            Value::Num(y.atan2(x).to_degrees(), Num::Deg)
        }
        "min" => Value::float(num(0).unwrap_or(0.0).min(num(1).unwrap_or(0.0))),
        "max" => Value::float(num(0).unwrap_or(0.0).max(num(1).unwrap_or(0.0))),
        "clamp" => {
            let (x, lo, hi) = (
                num(0).unwrap_or(0.0),
                num(1).unwrap_or(0.0),
                num(2).unwrap_or(0.0),
            );
            Value::float(x.max(lo).min(hi.max(lo)))
        }
        // Time signals, evaluated by the render thread per node per frame
        // (M4): `wave(period, phase: 0)` always reads time; `noise(x)`
        // only when `x` does, and is computed now otherwise (the same
        // gradient noise render evaluates).
        "wave" => {
            let Some(period) = args.get(0).and_then(Value::as_duration) else {
                return Err(fail("`wave` needs a duration"));
            };
            let phase = match args.get(1) {
                None | Some(Value::Null) => TokenExpr::value(strand_scene::PropValue::Number(0.0)),
                Some(v) => token_of(v).ok_or_else(|| fail("`wave`'s phase is a number"))?,
            };
            Value::Time(Rc::new(TokenExpr::Wave {
                period,
                phase: Box::new(phase),
            }))
        }
        "noise" => match args.get(0) {
            Some(x @ (Value::Time(_) | Value::Token(_))) => match token_of(x) {
                Some(e) => Value::symbolic_from(TokenExpr::Noise(Box::new(e)), x.has_time()),
                None => Value::Null,
            },
            _ => Value::float(strand_scene::tokens::noise(num(0).unwrap_or(0.0) as f32) as f64),
        },
        "sleep" => {
            let Some(d) = args.get(0).and_then(Value::as_duration) else {
                return Err(Error::failed(format!(
                    "`sleep` needs a duration from 0 to {} s",
                    Duration::MAX.as_secs()
                )));
            };
            let sleep = rt.sleep(d);
            Value::Async(Rc::new(AsyncValue {
                value: None,
                pending: true,
                error: None,
                op: Some(Rc::new(PendingOp::new(Box::pin(async move {
                    sleep.await;
                    Ok(Value::Unit)
                })))),
            }))
        }
        "propagate" => {
            if let (Some(hooks), Some(ctx)) = (vm.hooks(), ctx) {
                hooks.propagate(rt, ctx);
            }
            Value::Unit
        }
        // Call-shaped values the emitter lowers by name: gradients,
        // springs and curves, filters, masks, poses, hit areas, sprites.
        _ => {
            let mut all: Vec<Value> = args
                .params
                .into_iter()
                .map(|v| v.unwrap_or(Value::Null))
                .collect();
            all.extend(args.rest);
            call_value(name, all)
        }
    })
}

/// (flex) A math function's result, or the error value naming the call
/// when it has none (`sqrt(-1)`, `ln(0)`, an overflow), as arithmetic's
/// `1 / 0` is.
fn math(name: &str, args: &[f64], r: f64) -> Result<Value, Error> {
    if r.is_finite() {
        return Ok(Value::float(r));
    }
    let shown: Vec<String> = args.iter().map(|a| super::value::number(*a)).collect();
    Err(fail(format!("`{name}({})` has no value", shown.join(", "))))
}

// ---------------------------------------------------------------------------
// Methods

pub(crate) fn method(
    vm: &Rc<Vm>,
    rt: &Runtime,
    recv: &Value,
    name: &str,
    args: Args,
) -> Result<Value, Error> {
    let timed = args
        .params
        .iter()
        .flatten()
        .chain(&args.rest)
        .any(Value::has_time);
    match recv {
        Value::Null => Ok(Value::Null),
        Value::Service(_) if timed => Err(time_in_logic(&format!("as an argument of `{name}`"))),
        Value::Service(s) => vm.host.call(rt, s, name, &args.into_vec()),
        Value::Token(_) | Value::Time(_) | Value::Color(_)
            if TokenMethod::from_name(name).is_some() =>
        {
            color_method(recv, name, &args)
        }
        Value::Time(_) => Err(time_in_logic(&format!("with `.{name}`"))),
        _ if timed => Err(time_in_logic(&format!("as an argument of `.{name}`"))),
        // (doc-formats) `t.plain(html)`, `t.links(basic)`: what the
        // `markup:` level shows, read by strand-scene's one converter.
        Value::Text(t) if name == "plain" || name == "links" => {
            let level = match args.params.first().and_then(Option::as_ref) {
                Some(Value::Enum(e, v)) => vm
                    .types()
                    .enum_(*e)
                    .variants
                    .get(*v as usize)
                    .map(String::as_str),
                _ => None,
            };
            let level = match level {
                Some("basic") => Some(strand_scene::markup::Level::Basic),
                Some("html") => Some(strand_scene::markup::Level::Html),
                _ => None,
            };
            Ok(match (name, level) {
                ("plain", None) => Value::Text(t.clone()),
                (_, None) => Value::list(Vec::new()),
                (_, Some(level)) => {
                    let m = strand_scene::markup::parse(t, level, None);
                    if name == "plain" {
                        Value::text(m.text)
                    } else {
                        Value::list(m.links.into_iter().map(Value::text).collect())
                    }
                }
            })
        }
        Value::Text(t) => text_method(t, name, &args),
        Value::Num(n, u) => num_method(*n, *u, name, &args),
        Value::List(items) => list_method(vm, rt, items, name, args),
        Value::Dict(d) => dict_method(vm, rt, d, name, args),
        Value::Async(a) => {
            let again = a.op.as_ref().map(|_| Args {
                params: args.params.clone(),
                rest: args.rest.clone(),
            });
            let out = match &a.value {
                Some(Value::List(items)) => list_method(vm, rt, items, name, args)?,
                _ => list_method(vm, rt, &[], name, args)?,
            };
            // A transform of a loading list is still loading (the
            // checker types it `Async<[U]>`): `.pending` and `.error`
            // carry over, so `?? fallback` still covers them, and `await`
            // on it waits for the source, then applies the transform.
            Ok(if matches!(out, Value::List(_)) {
                let op = again.map(|args| derived_op(vm, rt, a, name, args));
                Value::Async(Rc::new(AsyncValue {
                    value: a.value.as_ref().map(|_| out),
                    pending: a.pending,
                    error: a.error.clone(),
                    op,
                }))
            } else {
                out
            })
        }
        Value::Record(r) => {
            let def = vm
                .types()
                .get_record(r.ty)
                .ok_or_else(|| unknown_record(name))?;
            if def.name == "Date" {
                return super::clock::date_method(vm.types(), recv, name, &args.into_vec());
            }
            if def.name == "Canvas" {
                // (M4) Recorded while a `draw:` runs (`Vm::record_canvas`).
                if let Some(op) = canvas_op(vm.types(), name, &args.into_vec()) {
                    vm.canvas_op(op);
                }
                return Ok(Value::Unit);
            }
            // Other render-side methods do nothing on the logic thread.
            Ok(Value::Unit)
        }
        // (window) `w.maximize()`, `w.resize(top_left)` …: asked of the
        // compositor; on anything but a window's root, nothing.
        Value::Node(n) => {
            let edge = match args.params.first().and_then(Option::as_ref) {
                Some(Value::Enum(e, v)) => vm
                    .types()
                    .enum_(*e)
                    .variants
                    .get(*v as usize)
                    .map(String::as_str),
                _ => None,
            };
            if let Some(ask) = strand_scene::WindowAsk::from_action(name, edge)
                && let Some(h) = vm.hooks()
            {
                h.window(rt, n, ask);
                return Ok(Value::Unit);
            }
            // (keyboard) `results.next()`, `node.focus()`, `s.scroll_to(y)`
            // …: done by the router, which holds the selection and focus.
            let number = |i: usize| {
                args.params
                    .get(i)
                    .and_then(Option::as_ref)
                    .and_then(Value::as_f64)
            };
            if let Some(ask) = strand_scene::NodeAsk::from_action(name, number(0), number(1))
                && let Some(h) = vm.hooks()
            {
                h.ask(rt, n, ask);
                return Ok(Value::Unit);
            }
            Ok(Value::Null)
        }
        _ => Ok(Value::Null),
    }
}

/// (M4) The op a `Canvas` method call records (`None`: arguments that
/// do not fit, which draw nothing).
fn canvas_op(
    types: &crate::ty::TypeTable,
    name: &str,
    a: &[Value],
) -> Option<strand_scene::canvas::DrawOp> {
    use strand_scene::canvas::DrawOp;
    let n = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32);
    Some(match name {
        "line" => DrawOp::Line {
            x1: n(0)?,
            y1: n(1)?,
            x2: n(2)?,
            y2: n(3)?,
        },
        "rect" => DrawOp::Rect {
            x: n(0)?,
            y: n(1)?,
            w: n(2)?,
            h: n(3)?,
        },
        "circle" => DrawOp::Circle {
            x: n(0)?,
            y: n(1)?,
            r: n(2)?,
        },
        "fill" => {
            let evenodd = matches!(a.get(1), Some(Value::Bool(true)));
            match (
                crate::instantiate::canvas_paint(types, a.first()?)?,
                evenodd,
            ) {
                (Ok(p), false) => DrawOp::Fill(p),
                (Err(themed), false) => DrawOp::FillThemed(themed),
                (Ok(p), true) => DrawOp::FillEvenOdd(p),
                (Err(themed), true) => DrawOp::FillThemedEvenOdd(themed),
            }
        }
        "move" => DrawOp::MoveTo { x: n(0)?, y: n(1)? },
        "to" => DrawOp::LineTo { x: n(0)?, y: n(1)? },
        // Angles are degrees, as an `angle` value holds them.
        "arc" => DrawOp::Arc {
            x: n(0)?,
            y: n(1)?,
            r: n(2)?,
            from: n(3)?,
            to: n(4)?,
        },
        "close" => DrawOp::Close,
        "stroke" => {
            let width = n(1).unwrap_or(1.0);
            match crate::instantiate::canvas_paint(types, a.first()?)? {
                Ok(paint) => DrawOp::Stroke { paint, width },
                Err(paint) => DrawOp::StrokeThemed { paint, width },
            }
        }
        "text" => DrawOp::Text {
            text: a.first()?.as_text()?.to_string(),
            x: n(1)?,
            y: n(2)?,
        },
        _ => return None,
    })
}

/// What `await` waits on for `source.name(args)` (`hits.take(2)`): the
/// source's load, then the transform of its result. Weak handles, so a
/// value kept in state does not keep the VM or the runtime alive.
fn derived_op(
    vm: &Rc<Vm>,
    rt: &Runtime,
    source: &Rc<AsyncValue>,
    name: &str,
    args: Args,
) -> Rc<PendingOp> {
    let (vm, rt) = (Rc::downgrade(vm), rt.downgrade());
    let (source, name) = (Value::Async(source.clone()), name.to_string());
    Rc::new(PendingOp::new(Box::pin(async move {
        let settled = super::exec::await_value(source)
            .await
            .map_err(|e| e.to_string())?;
        let (Some(vm), Some(rt)) = (vm.upgrade(), rt.upgrade()) else {
            return Err("the program was unloaded".to_string());
        };
        let items = match &settled {
            Value::List(items) => items.as_slice(),
            _ => &[],
        };
        list_method(&vm, &rt, items, &name, args).map_err(|e| e.to_string())
    })))
}

fn color_method(recv: &Value, name: &str, args: &Args) -> Result<Value, Error> {
    let Some(method) = TokenMethod::from_name(name) else {
        return Ok(Value::Null);
    };
    let symbolic = matches!(recv, Value::Token(_) | Value::Time(_))
        || args.params.iter().flatten().any(Value::has_tokens);
    if symbolic {
        let receiver = token_of(recv).ok_or_else(|| fail("not a colour"))?;
        let targs = args
            .params
            .iter()
            .flatten()
            .map(|a| token_of(a).ok_or_else(|| fail(format!("`{name}` needs colours and numbers"))))
            .collect::<Result<Vec<_>, _>>()?;
        let time = recv.has_time() || args.params.iter().flatten().any(Value::has_time);
        return Ok(Value::symbolic_from(receiver.call(method, targs), time));
    }
    let Value::Color(c) = recv else {
        return Ok(Value::Null);
    };
    let frac = |v: Option<&Value>| match v {
        Some(Value::Num(n, Num::Percent)) => *n / 100.0,
        Some(Value::Num(n, _)) => *n,
        _ => 0.0,
    };
    let out = match method {
        TokenMethod::Alpha => c.with_alpha(frac(args.get(0)) as f32),
        TokenMethod::Mix => match args.get(0) {
            Some(Value::Color(o)) => {
                c.lerp_oklab(*o, frac(args.get(1).or(Some(&Value::float(0.5)))) as f32)
            }
            _ => *c,
        },
        TokenMethod::Lighten | TokenMethod::Darken => {
            let mut lch = c.to_oklch();
            let d = frac(args.get(0));
            lch.l += if method == TokenMethod::Lighten {
                d
            } else {
                -d
            };
            Color::from_oklch(lch)
        }
    };
    Ok(Value::Color(out.clamped()))
}

fn text_method(t: &str, name: &str, args: &Args) -> Result<Value, Error> {
    let s = |i: usize| {
        args.get(i)
            .and_then(Value::as_text)
            .unwrap_or("")
            .to_string()
    };
    Ok(match name {
        "upper" => Value::text(t.to_uppercase()),
        "lower" => Value::text(t.to_lowercase()),
        "trim" => Value::text(t.trim()),
        "contains" => Value::Bool(t.contains(&s(0))),
        "starts_with" => Value::Bool(t.starts_with(&s(0))),
        "ends_with" => Value::Bool(t.ends_with(&s(0))),
        "split" => Value::list(t.split(&s(0)).map(Value::text).collect()),
        "replace" => Value::text(t.replace(&s(0), &s(1))),
        // (flex) Character-indexed, as `len` counts.
        "slice" => {
            let len = t.chars().count() as i64;
            let at = |v: Option<f64>, or: i64| {
                let i = v.map_or(or, |x| x as i64);
                if i < 0 { (len + i).max(0) } else { i.min(len) }
            };
            let from = at(args.num(0), 0);
            let to = at(args.num(1), len);
            Value::text(
                t.chars()
                    .skip(from as usize)
                    .take(to.saturating_sub(from).max(0) as usize)
                    .collect::<String>(),
            )
        }
        "index_of" => match t.find(&s(0)) {
            Some(b) => Value::int(t[..b].chars().count() as i64),
            None => Value::Null,
        },
        _ => return Err(fail(format!("text has no method `{name}`"))),
    })
}

fn num_method(n: f64, u: Num, name: &str, args: &Args) -> Result<Value, Error> {
    let a = |i: usize| args.num(i).unwrap_or(0.0);
    let keep = |v: f64| Value::Num(v, if u == Num::Int { Num::Float } else { u });
    Ok(match name {
        "abs" => Value::Num(n.abs(), u),
        "round" => Value::int(n.round() as i64),
        "floor" => Value::int(n.floor() as i64),
        "ceil" => Value::int(n.ceil() as i64),
        "min" => keep(n.min(a(0))),
        "max" => keep(n.max(a(0))),
        "clamp" => keep(n.max(a(0)).min(a(1).max(a(0)))),
        _ => return Err(fail(format!("numbers have no method `{name}`"))),
    })
}

/// One query of `xs.fuzzy` and the records it makes, so a whole list and a
/// chain's per-item step ([`crate::instantiate`]) make the same `Match<T>`.
pub(crate) struct FuzzySearch {
    fuzzy: strand_fuzzy::Fuzzy,
    record: RecordId,
    range: Option<RecordId>,
}

impl FuzzySearch {
    pub(crate) fn new(types: &TypeTable, record: RecordId, query: &str) -> Self {
        Self {
            // As `apps.search`.
            fuzzy: strand_fuzzy::Fuzzy::new(query.trim()),
            record,
            range: types.find_schema_record("Range"),
        }
    }

    /// `item`'s `Match<T>` for the `text` its selector gave; `None` when it
    /// does not match. In the order of the schema's `Match`.
    pub(crate) fn of(&mut self, item: &Value, text: &Value) -> Option<Value> {
        let (score, ranges) = self.fuzzy.matches(text.as_text().unwrap_or(""))?;
        let ranges = match self.range {
            Some(range) => ranges
                .into_iter()
                .map(|r| {
                    Value::record(
                        range,
                        vec![Value::int(i64::from(r.start)), Value::int(i64::from(r.end))],
                    )
                })
                .collect(),
            None => Vec::new(),
        };
        Some(Value::record(
            self.record,
            vec![
                item.clone(),
                Value::Num(f64::from(score), Num::Float),
                Value::list(ranges),
            ],
        ))
    }
}

/// A `Match<T>`'s score (its second field).
fn score_of(m: &Value) -> f64 {
    m.as_record()
        .and_then(|r| r.fields.get(1))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

/// Which of two `Match<T>`s goes first: the higher score. Equal for ties,
/// which a stable sort leaves in list order.
pub(crate) fn better_match(a: &Value, b: &Value) -> std::cmp::Ordering {
    score_of(b).total_cmp(&score_of(a))
}

/// (dictionary) `m.filter(e => …)`: the entries whose `Entry<K, V>` (the
/// lowering's last argument) the test keeps, as a dictionary.
fn dict_method(
    vm: &Rc<Vm>,
    rt: &Runtime,
    d: &Dict,
    name: &str,
    args: Args,
) -> Result<Value, Error> {
    match name {
        "filter" => {
            let f = args.get(0).cloned().unwrap_or(Value::Null);
            let entry = RecordId(args.num(1).unwrap_or(0.0) as u32);
            let mut out = d.clone();
            let mut keep = Vec::with_capacity(d.len());
            for (k, v) in d.entries() {
                keep.push(vm.call(rt, &f, vec![entry_of(entry, k, v)])?.truthy());
            }
            let mut at = keep.into_iter();
            out.retain(|_| at.next().unwrap_or(false));
            Ok(Value::Dict(Rc::new(out)))
        }
        _ => Err(fail(format!("dictionaries have no method `{name}` here"))),
    }
}

fn list_method(
    vm: &Rc<Vm>,
    rt: &Runtime,
    items: &[Value],
    name: &str,
    args: Args,
) -> Result<Value, Error> {
    let types = vm.types();
    let f = args.get(0).cloned().unwrap_or(Value::Null);
    let test =
        |v: &Value| -> Result<bool, Error> { Ok(vm.call(rt, &f, vec![v.clone()])?.truthy()) };
    Ok(match name {
        "filter" => {
            let mut out = Vec::new();
            for v in items {
                if test(v)? {
                    out.push(v.clone());
                }
            }
            Value::list(out)
        }
        "map" => Value::list(
            items
                .iter()
                .map(|v| vm.call(rt, &f, vec![v.clone()]))
                .collect::<Result<_, _>>()?,
        ),
        "sort_by" => {
            let mut keyed: Vec<(Value, Value)> = items
                .iter()
                .map(|v| Ok((vm.call(rt, &f, vec![v.clone()])?, v.clone())))
                .collect::<Result<_, Error>>()?;
            // A total order (NaN and mixed kinds included): the
            // standard sort may panic on one that is not.
            keyed.sort_by(|a, b| total_compare(&a.0, &b.0));
            Value::list(keyed.into_iter().map(|(_, v)| v).collect())
        }
        "fuzzy" => {
            // The lowering's last argument: the `Match<T>` to make.
            let by = args.get(1).cloned().unwrap_or(Value::Null);
            let record = RecordId(args.num(2).unwrap_or(0.0) as u32);
            let query = args.get(0).and_then(Value::as_text).unwrap_or("");
            let mut search = FuzzySearch::new(types, record, query);
            let mut out = Vec::new();
            for v in items {
                let text = vm.call(rt, &by, vec![v.clone()])?;
                out.extend(search.of(v, &text));
            }
            // Stable: ties keep the list's order.
            out.sort_by(better_match);
            Value::list(out)
        }
        "take" => {
            let n = args.num(0).unwrap_or(0.0).max(0.0) as usize;
            Value::list(items.iter().take(n).cloned().collect())
        }
        "skip" => {
            let n = args.num(0).unwrap_or(0.0).max(0.0) as usize;
            Value::list(items.iter().skip(n).cloned().collect())
        }
        "reverse" => Value::list(items.iter().rev().cloned().collect()),
        "distinct" => {
            let mut out: Vec<Value> = Vec::new();
            for v in items {
                if !out.iter().any(|o| equal(o, v)) {
                    out.push(v.clone());
                }
            }
            Value::list(out)
        }
        "sum" => {
            let mut total = Value::int(0);
            for v in items {
                let v = if f.is_null() {
                    v.clone()
                } else {
                    vm.call(rt, &f, vec![v.clone()])?
                };
                if !v.is_null() {
                    total = binary(BinaryOp::Add, &total, &v)?;
                }
            }
            total
        }
        "join" => {
            let sep = f.as_text().unwrap_or("").to_string();
            Value::text(
                items
                    .iter()
                    .map(|v| v.show(types))
                    .collect::<Vec<_>>()
                    .join(&sep),
            )
        }
        "contains" => Value::Bool(items.iter().any(|v| super::exec::equal_now(vm, rt, v, &f))),
        // (dictionary) Lowering passes the key path after the key.
        "get" => get_by_key(
            types,
            items,
            &f,
            &args.get(1).cloned().unwrap_or(Value::Null),
        ),
        "any" => {
            for v in items {
                if test(v)? {
                    return Ok(Value::Bool(true));
                }
            }
            Value::Bool(false)
        }
        "all" => {
            for v in items {
                if !test(v)? {
                    return Ok(Value::Bool(false));
                }
            }
            Value::Bool(true)
        }
        "count" => {
            let mut n = 0;
            for v in items {
                if test(v)? {
                    n += 1;
                }
            }
            Value::int(n)
        }
        "find" => {
            for v in items {
                if test(v)? {
                    return Ok(v.clone());
                }
            }
            Value::Null
        }
        // (flex) `xs.reduce(init, (acc, x) => …)`: `init` folded through
        // every item in order.
        "reduce" => {
            let f = args.get(1).cloned().unwrap_or(Value::Null);
            let mut acc = args.get(0).cloned().unwrap_or(Value::Null);
            for v in items {
                acc = vm.call(rt, &f, vec![acc, v.clone()])?;
            }
            acc
        }
        // (M6, owner-testing gap 23) `find`'s position: what `xs[i]`
        // reads back.
        "index_of" => {
            for (i, v) in items.iter().enumerate() {
                if test(v)? {
                    return Ok(Value::int(i as i64));
                }
            }
            Value::Null
        }
        _ => return Err(fail(format!("lists have no method `{name}` here"))),
    })
}

/// (json-fn) `json(value)`: `value` as compact JSON. A record is an
/// object of its fields in declaration order, a list an array, a
/// dictionary an object of its keys' texts, null `null`, an enum its
/// variant's name, a colour its `hex`, a duration its milliseconds, a
/// whole number whole and any other in its shortest form (a non-finite
/// one `null`). Texts are escaped as JSON requires and keep
/// their other characters. A token is its value over the current table
/// (`token`; review round 3): a colour as a colour is, a number, length
/// or angle as a number, a duration in milliseconds, a text or keyword
/// as text, and one with no value, or none JSON writes, an error. What
/// is not data (a function, an element) is `null`.
pub(crate) fn json(
    types: &TypeTable,
    v: &Value,
    out: &mut String,
    token: &dyn Fn(&strand_scene::TokenExpr) -> Option<strand_scene::PropValue>,
) -> Result<(), String> {
    use std::fmt::Write as _;
    let text = |out: &mut String, t: &str| {
        out.push_str(&serde_json::Value::String(t.to_string()).to_string());
    };
    match v {
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        // A whole number is written whole (`2`, not `2.0`): JSON has
        // one kind of number.
        Value::Num(n, _) if n.fract() == 0.0 && n.abs() < 9.0e15 => {
            let _ = write!(out, "{}", *n as i64);
        }
        Value::Num(n, _) => match serde_json::Number::from_f64(*n) {
            Some(n) => {
                let _ = write!(out, "{n}");
            }
            None => out.push_str("null"),
        },
        Value::Text(t) => text(out, t),
        Value::Color(c) => text(out, &super::value::hex(*c)),
        Value::Token(t) => {
            use strand_scene::{Length, PropValue};
            let v = match token(t).ok_or("the token has no value")? {
                PropValue::Color(c) => Value::Color(c),
                PropValue::Number(n) | PropValue::Angle(n) | PropValue::Length(Length::Px(n)) => {
                    // Its shortest form (`0.65`, not `0.6499999761581543`).
                    Value::float(n.to_string().parse().unwrap_or(f64::from(n)))
                }
                PropValue::Duration(d) => Value::float(d.as_secs_f64() * 1000.0),
                PropValue::Bool(b) => Value::Bool(b),
                pv => Value::text(
                    crate::template::write_value(&pv, crate::syntax::Span::default())
                        .map_err(|d| d.message)?,
                ),
            };
            return json(types, &v, out, token);
        }
        Value::Enum(e, i) => match types.enum_(*e).variants.get(*i as usize) {
            Some(name) => text(out, name),
            None => out.push_str("null"),
        },
        Value::Record(r) => {
            out.push('{');
            let def = types.record(r.ty);
            for (i, (f, x)) in def.fields.iter().zip(&r.fields).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                text(out, &f.name);
                out.push(':');
                json(types, x, out, token)?;
            }
            out.push('}');
        }
        Value::List(items) => {
            out.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json(types, x, out, token)?;
            }
            out.push(']');
        }
        Value::Dict(d) => {
            out.push('{');
            for (i, (k, x)) in d.entries().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let mut key = String::new();
                json(types, k, &mut key, token)?;
                match serde_json::from_str::<serde_json::Value>(&key) {
                    Ok(serde_json::Value::String(s)) => text(out, &s),
                    _ => text(out, &key),
                }
                out.push(':');
                json(types, x, out, token)?;
            }
            out.push('}');
        }
        _ => out.push_str("null"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_follow_the_checker() {
        let r = binary(
            BinaryOp::Mul,
            &Value::float(2.0),
            &Value::Num(3.0, Num::Deg),
        )
        .unwrap();
        assert_eq!(r, Value::Num(6.0, Num::Deg));
        let r = binary(BinaryOp::Add, &Value::int(2), &Value::int(3)).unwrap();
        assert_eq!(r, Value::int(5));
        let r = binary(BinaryOp::Div, &Value::int(3), &Value::int(2)).unwrap();
        assert_eq!(r, Value::float(1.5));
        let r = binary(BinaryOp::Div, &Value::int(2), &Value::float(4.0)).unwrap();
        assert!(matches!(r, Value::Num(x, Num::Float) if x == 0.5));
        let r = binary(BinaryOp::Div, &Value::float(1.0), &Value::int(4)).unwrap();
        assert!(matches!(r, Value::Num(x, Num::Float) if x == 0.25));
        let r = binary(BinaryOp::Div, &Value::Num(90.0, Num::Deg), &Value::int(2)).unwrap();
        assert!(matches!(r, Value::Num(x, Num::Deg) if x == 45.0));
        assert!(binary(BinaryOp::Div, &Value::int(1), &Value::int(0)).is_err());
        assert_eq!(
            binary(BinaryOp::Eq, &Value::int(1), &Value::float(1.0)).unwrap(),
            Value::Bool(true)
        );
    }

    #[test]
    fn sort_keys_are_totally_ordered() {
        // NaN keys mixed with numbers, text and null: the comparator must
        // be a total order or the standard sort may panic.
        let mut keys: Vec<Value> = (0..200)
            .map(|i| match i % 5 {
                0 => Value::float(f64::NAN),
                1 => Value::float(-(i as f64)),
                2 => Value::Null,
                3 => Value::text(format!("{i}")),
                _ => Value::float(i as f64 * 0.5),
            })
            .collect();
        keys.sort_by(total_compare);
        assert!(keys[0].is_null());
        let nums: Vec<f64> = keys.iter().filter_map(Value::as_f64).collect();
        let firstnan = nums.iter().position(|n| n.is_nan()).unwrap();
        assert!(nums[firstnan..].iter().all(|n| n.is_nan()));
        assert!(nums[..firstnan].windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(
            total_compare(&Value::float(-0.0), &Value::float(0.0)),
            Ordering::Equal
        );
    }

    #[test]
    fn text_helpers() {
        assert_eq!(pct(0.424), "42%");
        assert_eq!(dur(Duration::from_secs(45)), "45 s");
        assert_eq!(dur(Duration::from_secs(7500)), "2 h 5 min");
        assert_eq!(dur(Duration::from_secs(7200)), "2 h");
    }

    #[test]
    fn token_arithmetic_stays_symbolic() {
        let l = Value::token(TokenExpr::Channel(strand_scene::Channel::L));
        let r = binary(BinaryOp::Add, &l, &Value::float(0.12)).unwrap();
        assert!(matches!(r, Value::Token(_)));
    }
}
