//! The bytecode interpreter.
//!
//! A [`Machine`] runs one chunk: an operand stack, a frame of locals and
//! a program counter. It returns at the end of the chunk or at an
//! `await`, keeping its state, so a handler coroutine resumes with the
//! awaited value pushed. Nested calls (`fn`s, lambdas) run their own
//! machine synchronously: they are pure and never await.

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use strand_core::{Error, Runtime};
use strand_scene::{Channel, Color, TokenExpr};

use super::builtins;
use super::value::{
    Closure, Dict, NodeState, Num, PendingOp, Value, ValueKey, dict_key, time_in_logic,
};
use super::{Env, Vm};
use crate::hir::{AssignOp, BinaryOp, LocalId};
use crate::lower::{
    ArgMap, ChunkId, Const, KeyedQuery, KeyedRoot, Op, Pattern, Place, PlaceRoot, PlaceSeg,
};

/// Locals bound while a chunk runs (handler `let`s, event parameters,
/// lambda parameters, `for` statement bindings).
pub type Frame = Vec<(LocalId, Value)>;

/// The event a handler runs for: the element it is on, the event name and
/// its arguments (`propagate()` passes it on, `play` targets the node).
#[derive(Debug)]
pub struct EventCtx {
    pub node: Option<Rc<NodeState>>,
    pub scene: Option<strand_scene::NodeId>,
    pub event: String,
    pub args: Vec<Value>,
    /// `propagate()` already passed this event on (a second call, or a
    /// second handler of the same event on the element, does nothing).
    pub propagated: std::cell::Cell<bool>,
    /// (M5) The press that caused the event (`Instance::event_with`):
    /// the handler's actions get it until its first `await`
    /// ([`super::action_ctx`]).
    pub input: Option<super::InputCtx>,
    /// (keyboard) The key of a claim (`on key "…"`): `propagate()` passes
    /// it to the next claim of it, not to observers.
    pub claim: Option<Rc<strand_scene::KeyInput>>,
}

impl EventCtx {
    pub fn new(
        node: Option<Rc<NodeState>>,
        scene: Option<strand_scene::NodeId>,
        event: impl Into<String>,
        args: Vec<Value>,
    ) -> Self {
        Self {
            node,
            scene,
            event: event.into(),
            args,
            propagated: std::cell::Cell::new(false),
            input: None,
            claim: None,
        }
    }
}

pub(crate) enum Exit {
    Done(Value),
    Await(Value),
}

pub(crate) struct Machine {
    chunk: ChunkId,
    pc: usize,
    /// Stop before this op (the call of an async service `let`).
    stop: Option<usize>,
    stack: Vec<Value>,
    frame: Frame,
    /// The frame's length at each open block scope ([`Op::ScopeEnter`]).
    marks: Vec<usize>,
    closure: Option<Rc<Closure>>,
    env: Rc<Env>,
    ctx: Option<Rc<EventCtx>>,
}

/// Arguments in parameter order.
pub(crate) struct Args {
    pub params: Vec<Option<Value>>,
    /// The variadic parameter's arguments.
    pub rest: Vec<Value>,
}

impl Args {
    pub fn get(&self, i: usize) -> Option<&Value> {
        self.params.get(i).and_then(Option::as_ref)
    }

    pub fn num(&self, i: usize) -> Option<f64> {
        self.get(i).and_then(Value::as_f64)
    }

    pub fn into_vec(self) -> Vec<Value> {
        self.params
            .into_iter()
            .map(|v| v.unwrap_or(Value::Null))
            .chain(self.rest)
            .collect()
    }
}

fn fail(msg: impl Into<String>) -> Error {
    Error::failed(msg.into())
}

impl Machine {
    pub(crate) fn new(
        chunk: ChunkId,
        env: Rc<Env>,
        frame: Frame,
        closure: Option<Rc<Closure>>,
        ctx: Option<Rc<EventCtx>>,
    ) -> Self {
        Self {
            chunk,
            pc: 0,
            stop: None,
            stack: Vec::new(),
            frame,
            marks: Vec::new(),
            closure,
            env,
            ctx,
        }
    }

    pub(crate) fn push(&mut self, v: Value) {
        self.stack.push(v);
    }

    fn pop(&mut self) -> Value {
        self.stack.pop().unwrap_or(Value::Null)
    }

    fn pop_args(&mut self, map: &ArgMap) -> Args {
        let n = map.params.len();
        let at = self.stack.len().saturating_sub(n);
        let pushed: Vec<Value> = self.stack.drain(at..).collect();
        let mut params = vec![None; map.arity as usize];
        let mut rest = Vec::new();
        for (v, &p) in pushed.into_iter().zip(&map.params) {
            if Some(p) == map.variadic {
                rest.push(v);
            } else if let Some(slot) = params.get_mut(p as usize) {
                *slot = Some(v);
            }
        }
        Args { params, rest }
    }

    fn local(&self, vm: &Rc<Vm>, rt: &Runtime, id: LocalId) -> Result<Value, Error> {
        if let Some((_, v)) = self.frame.iter().rev().find(|(l, _)| *l == id) {
            return Ok(v.clone());
        }
        if let Some(c) = &self.closure
            && let Some((_, v)) = c.captured.iter().rev().find(|(l, _)| *l == id)
        {
            return Ok(v.clone());
        }
        match self.env.local(id) {
            Some(slot) => slot.get(rt),
            None => {
                let name = &vm.prog.local(id).name;
                Err(fail(format!("`{name}` has no value here")))
            }
        }
    }

    /// Run until the chunk ends or an `await`. A failure is noted with
    /// the failing op's source span ([`Vm::fault_of`]), unless an inner
    /// chunk (a `let` it read, a `fn` it called) already noted it.
    pub(crate) fn run(&mut self, vm: &Rc<Vm>, rt: &Runtime) -> Result<Exit, Error> {
        let r = self.run_ops(vm, rt);
        if let Err(e) = &r {
            let chunk = vm.prog.chunk(self.chunk);
            let at = self.pc.saturating_sub(1);
            if let Some(span) = chunk.spans.get(at).or(chunk.spans.last()) {
                vm.note_fault(e, chunk.file, *span);
            }
        }
        r
    }

    fn run_ops(&mut self, vm: &Rc<Vm>, rt: &Runtime) -> Result<Exit, Error> {
        let prog = vm.prog.clone();
        let chunk = prog.chunk(self.chunk);
        while let Some(op) = chunk.ops.get(self.pc) {
            if self.stop == Some(self.pc) {
                break;
            }
            self.pc += 1;
            match op {
                Op::Const(k) => {
                    let v = match &chunk.consts[*k as usize] {
                        Const::Num(n, u) => Value::Num(*n, *u),
                        Const::Text(t) => Value::text(t.as_str()),
                        Const::Color([r, g, b, a]) => {
                            Value::Color(Color::from_rgba8(*r, *g, *b, *a))
                        }
                        Const::Channel(c) => Value::token(TokenExpr::Channel(match c.as_str() {
                            "l" => Channel::L,
                            "c" => Channel::C,
                            "h" => Channel::H,
                            _ => Channel::Alpha,
                        })),
                    };
                    self.stack.push(v);
                }
                Op::Null => self.stack.push(Value::Null),
                Op::Unit => self.stack.push(Value::Unit),
                Op::Bool(b) => self.stack.push(Value::Bool(*b)),
                Op::Local(id) => {
                    let v = self.local(vm, rt, *id)?;
                    self.stack.push(v);
                }
                Op::Def(d) => {
                    // `prefs.accent` reads that settings field's signal
                    // only, not the whole record.
                    if let Some(Op::Field(n)) = chunk.ops.get(self.pc)
                        && let Some(fields) = self.env.settings(*d)
                        && let Some(sig) = fields.field(&chunk.names[*n as usize])
                    {
                        self.pc += 1;
                        let v = sig.get(rt)?;
                        self.stack.push(v);
                        continue;
                    }
                    let v = vm.read_def(rt, *d, &self.env)?;
                    self.stack.push(v);
                }
                Op::Service(n) => self
                    .stack
                    .push(Value::Service(chunk.names[*n as usize].as_str().into())),
                Op::Value(n) => {
                    let v = builtins::value(&chunk.names[*n as usize]);
                    self.stack.push(v);
                }
                Op::Node(idx) => {
                    let n = self.env.node_state(rt, *idx);
                    self.stack.push(Value::Node(n));
                }
                Op::NodeAlias(idx) => {
                    let a = self.env.node_state(rt, *idx);
                    let v = match a.alias(rt).get(rt)? {
                        v @ Value::Node(_) => v,
                        _ => Value::Node(a),
                    };
                    self.stack.push(v);
                }
                Op::Token(n) => self.stack.push(Value::token(TokenExpr::path(
                    chunk.names[*n as usize].as_str(),
                ))),
                Op::Palette { name, soft } => {
                    let name = chunk.names[*name as usize].as_str();
                    let found = match vm.hooks() {
                        Some(h) => h.palette(rt, name)?,
                        None => None,
                    };
                    let v = match found {
                        Some(strand_scene::PropValue::Text(t)) => Value::text(t),
                        Some(strand_scene::PropValue::Bool(b)) => Value::Bool(b),
                        // An extra: the token the table holds for it, so
                        // a swap springs it.
                        Some(_) => Value::token(TokenExpr::path(format!("palette.{name}"))),
                        None if *soft => Value::Null,
                        None => {
                            return Err(Error::failed(format!(
                                "this palette has no `$palette.{name}`; extras depend on the \
                                 palette, and `??` gives a fallback: `$palette.{name} ?? $accent`"
                            )));
                        }
                    };
                    self.stack.push(v);
                }
                Op::Variant(e, v) => self.stack.push(Value::Enum(*e, *v)),
                Op::EnumType(e) => self.stack.push(Value::EnumType(*e)),
                Op::Field(n) => {
                    let base = self.pop();
                    let v = builtins::field(vm, rt, &base, &chunk.names[*n as usize])?;
                    self.stack.push(v);
                }
                Op::Index => {
                    let index = self.pop();
                    let base = self.pop();
                    if index.has_time() {
                        return Err(time_in_logic("as an index"));
                    }
                    self.stack.push(builtins::index(&base, &index));
                }
                Op::Unary(op) => {
                    let v = self.pop();
                    self.stack.push(builtins::unary(*op, v)?);
                }
                Op::Binary(op) => {
                    let b = self.pop();
                    let a = self.pop();
                    let v = match op.compares() && (a.has_token() || b.has_token()) {
                        true => compare_now(vm, rt, *op, &a, &b)?,
                        false => builtins::binary(*op, &a, &b)?,
                    };
                    self.stack.push(v);
                }
                Op::Jump(t) => self.pc = *t as usize,
                Op::JumpIfFalse(t) => {
                    let v = self.pop();
                    if v.has_time() {
                        return Err(time_in_logic("as a condition"));
                    }
                    if !v.truthy() {
                        self.pc = *t as usize;
                    }
                }
                Op::AndJump(_) | Op::OrJump(_)
                    if self.stack.last().is_some_and(Value::has_time) =>
                {
                    return Err(time_in_logic("as a condition"));
                }
                Op::AndJump(t) => {
                    if self.stack.last().is_some_and(|v| !v.truthy()) {
                        self.pc = *t as usize;
                    } else {
                        self.pop();
                    }
                }
                Op::OrJump(t) => {
                    if self.stack.last().is_some_and(Value::truthy) {
                        self.pc = *t as usize;
                    } else {
                        self.pop();
                    }
                }
                Op::CoalesceJump(t) => {
                    let v = self.pop();
                    let usable = match &v {
                        Value::Null => None,
                        Value::Async(a) => a.usable().cloned(),
                        v => Some(v.clone()),
                    };
                    if let Some(u) = usable.filter(|u| !u.is_null()) {
                        self.stack.push(u);
                        self.pc = *t as usize;
                    }
                }
                Op::NullJump(t) => {
                    if self.stack.last().is_some_and(Value::is_null) {
                        self.pc = *t as usize;
                    }
                }
                Op::Pop => {
                    self.pop();
                }
                Op::Dup => {
                    let v = self.stack.last().cloned().unwrap_or(Value::Null);
                    self.stack.push(v);
                }
                Op::CallBuiltin {
                    name,
                    overload,
                    args,
                } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    let v = builtins::call(
                        vm,
                        rt,
                        &chunk.names[*name as usize],
                        *overload as usize,
                        a,
                        self.ctx.as_ref(),
                    )?;
                    self.stack.push(v);
                }
                Op::CallMethod { name, args, action } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    let recv = self.pop();
                    let name = &chunk.names[*name as usize];
                    let v = if *action && matches!(recv, Value::Node(_)) {
                        // (window) An element's actions (`w.maximize()`)
                        // are the instance's, not a service's.
                        builtins::method(vm, rt, &recv, name, a)?;
                        Value::Unit
                    } else if *action {
                        if a.params
                            .iter()
                            .flatten()
                            .chain(&a.rest)
                            .any(Value::has_time)
                        {
                            return Err(time_in_logic("as an action's argument"));
                        }
                        let target = match &recv {
                            Value::Service(s) => super::ActionTarget::Service(s),
                            v => super::ActionTarget::Item(v),
                        };
                        // (M5) The running handler's invocation and input.
                        vm.host
                            .action(rt, target, name, &a.into_vec(), super::action_ctx())?;
                        Value::Unit
                    } else {
                        builtins::method(vm, rt, &recv, name, a)?
                    };
                    self.stack.push(v);
                }
                Op::CallFn { def, args } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    let v = vm.call_fn(rt, *def, a.into_vec())?;
                    self.stack.push(v);
                }
                Op::CallValue { args } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    let f = self.pop();
                    let v = vm.call(rt, &f, a.into_vec())?;
                    self.stack.push(v);
                }
                Op::Exec { def, args } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    if vm.exec_has_result(*def) {
                        // (flex) In a handler, `fn` or lambda: a pending
                        // `Async` its `await` waits on.
                        let wait = vm.exec_result(*def, &a.into_vec())?;
                        let op = PendingOp::new(Box::pin(wait));
                        self.stack
                            .push(Value::Async(Rc::new(super::value::AsyncValue {
                                value: None,
                                pending: true,
                                error: None,
                                op: Some(Rc::new(op)),
                            })));
                    } else {
                        vm.exec(*def, &a.into_vec())?;
                        self.stack.push(Value::Unit);
                    }
                }
                Op::ActionRun(def) => {
                    let v = vm.action_run(rt, *def)?;
                    self.stack.push(v);
                }
                Op::StopAction(def) => {
                    vm.stop_action(*def)?;
                    self.stack.push(Value::Unit);
                }
                Op::MakeRecord { ty, args } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    let def = vm.types().record(*ty);
                    let fields = def
                        .fields
                        .iter()
                        .enumerate()
                        .map(|(i, f)| {
                            a.get(i)
                                .cloned()
                                .unwrap_or_else(|| builtins::default_of(vm.types(), &f.ty))
                        })
                        .collect();
                    self.stack.push(Value::record(*ty, fields));
                }
                Op::Mutate {
                    place,
                    method,
                    args,
                    dict,
                } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    if a.params
                        .iter()
                        .flatten()
                        .chain(&a.rest)
                        .any(Value::has_time)
                    {
                        return Err(time_in_logic("in a handler: it cannot be stored"));
                    }
                    let place = &chunk.places[*place as usize];
                    let indices = self.pop_indices(place);
                    mutate(
                        vm,
                        rt,
                        place,
                        indices,
                        &self.env,
                        &chunk.names[*method as usize],
                        *dict,
                        a,
                    )?;
                    self.stack.push(Value::Unit);
                }
                Op::List(n) => {
                    let items = self.pop_n(*n);
                    self.stack.push(Value::list(items));
                }
                Op::Dict(n) => {
                    let flat = self.pop_n(n * 2);
                    let mut it = flat.into_iter();
                    let mut d = Dict::default();
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        d.insert(k, v);
                    }
                    self.stack.push(Value::Dict(Rc::new(d)));
                }
                Op::Entries(r) => {
                    let v = self.pop();
                    self.stack.push(builtins::entries(&v, *r));
                }
                Op::Commas(n) => {
                    let items = self.pop_n(*n);
                    self.stack.push(Value::Commas(Rc::new(items)));
                }
                Op::Spaced(n) => {
                    let items = self.pop_n(*n);
                    self.stack.push(Value::Spaced(Rc::new(items)));
                }
                Op::Closure(i) => {
                    let l = &chunk.lambdas[*i as usize];
                    // Only the locals the body reads: a lambda made in a
                    // loop costs what it uses, not the whole frame.
                    // Inside a call the frame already starts with the
                    // closure's own captures (`Vm::call`), so the frame
                    // alone is searched, latest binding first, each local
                    // once: nesting lambdas does not multiply captures.
                    let mut captured: Frame = Vec::with_capacity(l.free.len());
                    for (id, v) in self.frame.iter().rev() {
                        if l.free.binary_search(id).is_ok()
                            && !captured.iter().any(|(c, _)| c == id)
                        {
                            captured.push((*id, v.clone()));
                        }
                    }
                    captured.reverse();
                    vm.note_frame(captured.len());
                    self.stack.push(Value::Fn(Rc::new(Closure {
                        params: l.params.clone(),
                        chunk: l.chunk,
                        captured,
                        env: self.env.clone(),
                    })));
                }
                Op::Match(p) => {
                    let v = self.pop();
                    if v.has_time() {
                        return Err(time_in_logic("in `match`"));
                    }
                    let m = matches(&chunk.patterns[*p as usize], &chunk.consts, &v);
                    self.stack.push(Value::Bool(m));
                }
                Op::SetLocal(id) => {
                    let v = self.pop();
                    self.frame.push((*id, v));
                    vm.note_frame(self.frame.len());
                }
                Op::ScopeEnter => self.marks.push(self.frame.len()),
                Op::ScopeExit => {
                    if let Some(m) = self.marks.pop() {
                        self.frame.truncate(m);
                    }
                }
                Op::Store { place, op } => {
                    let value = self.pop();
                    if value.has_time() {
                        return Err(time_in_logic("in a handler: it cannot be stored"));
                    }
                    let place = &chunk.places[*place as usize];
                    let indices = self.pop_indices(place);
                    store(vm, rt, place, indices, &self.env, *op, value)?;
                }
                Op::IterNext { binding, end } => {
                    if let Some(&m) = self.marks.last() {
                        self.frame.truncate(m);
                    }
                    let i = self.stack.last().and_then(Value::as_f64).unwrap_or(0.0) as usize;
                    let len = self.stack.len();
                    let item = len
                        .checked_sub(2)
                        .and_then(|l| self.stack[l].as_list().and_then(|xs| xs.get(i)).cloned());
                    match item {
                        Some(item) => {
                            self.frame.push((*binding, item));
                            vm.note_frame(self.frame.len());
                            if let Some(top) = self.stack.last_mut() {
                                *top = Value::int(i as i64 + 1);
                            }
                        }
                        None => {
                            self.pop();
                            self.pop();
                            self.pc = *end as usize;
                        }
                    }
                }
                Op::Await => {
                    let v = self.pop();
                    return Ok(Exit::Await(v));
                }
                Op::AsyncSite(site) => {
                    let v = vm.async_site(rt, *site, &self.env)?;
                    self.stack.push(v);
                }
                Op::FetchMethod { name, args } => {
                    let a = self.pop_args(&chunk.args[*args as usize]);
                    let Value::Service(s) = self.pop() else {
                        return Err(fail("not a service call"));
                    };
                    let name = &chunk.names[*name as usize];
                    let fut = vm.host.fetch(rt, &s, name, a.into_vec());
                    let op =
                        PendingOp::new(Box::pin(
                            async move { fut.await.map_err(|e| e.to_string()) },
                        ));
                    self.stack
                        .push(Value::Async(Rc::new(super::value::AsyncValue {
                            value: None,
                            pending: true,
                            error: None,
                            op: Some(Rc::new(op)),
                        })));
                }
                Op::Play => {
                    let v = self.pop();
                    if let (Some(hooks), Some(ctx)) = (vm.hooks(), &self.ctx)
                        && let Some(node) = &ctx.node
                        && let Value::Keyframes(d) = v
                    {
                        hooks.play(rt, node, d);
                    }
                }
                Op::Fail(n) => return Err(fail(chunk.names[*n as usize].clone())),
                Op::Keyed { root, query } => {
                    // `get`'s key path is above its key.
                    let path = (*query == KeyedQuery::Get).then(|| self.pop());
                    let arg = matches!(
                        query,
                        KeyedQuery::Index | KeyedQuery::Contains | KeyedQuery::Get
                    )
                    .then(|| self.pop());
                    let v = self.keyed(vm, rt, chunk, root, *query, arg, path)?;
                    self.stack.push(v);
                }
            }
        }
        if self.stop.is_some_and(|s| s == self.pc) {
            // Stopped before the call: the stack holds its operands.
            return Ok(Exit::Done(Value::Unit));
        }
        Ok(Exit::Done(self.stack.pop().unwrap_or(Value::Unit)))
    }

    /// Run up to the chunk's last op, a method call, and return its
    /// receiver and arguments instead of calling it. (flex) A declared
    /// action's call (`Op::Exec`) has no receiver: `Value::Unit`.
    pub(crate) fn call_args(
        &mut self,
        vm: &Rc<Vm>,
        rt: &Runtime,
    ) -> Result<(Value, Vec<Value>), Error> {
        let prog = vm.prog.clone();
        let chunk = prog.chunk(self.chunk);
        let (args, receiver) = match chunk.ops.last() {
            Some(Op::CallMethod { args, .. }) => (args, true),
            Some(Op::Exec { args, .. }) => (args, false),
            _ => return Err(fail("not a method call")),
        };
        self.stop = Some(chunk.ops.len() - 1);
        if let Exit::Await(_) = self.run(vm, rt)? {
            return Err(fail("`await` outside a handler"));
        }
        let a = self.pop_args(&chunk.args[*args as usize]);
        let recv = if receiver { self.pop() } else { Value::Unit };
        Ok((recv, a.into_vec()))
    }

    /// [`Op::Keyed`]: a keyed collection answered through core's
    /// accessors (tracked on the collection, no copy of the list); any
    /// other list value is read and queried as usual. `path` is `get`'s
    /// key path (see [`KeyedQuery::Get`]).
    #[allow(clippy::too_many_arguments)]
    fn keyed(
        &self,
        vm: &Rc<Vm>,
        rt: &Runtime,
        chunk: &crate::lower::Chunk,
        root: &KeyedRoot,
        query: KeyedQuery,
        arg: Option<Value>,
        path: Option<Value>,
    ) -> Result<Value, Error> {
        let path = path.unwrap_or(Value::Null);
        let cell = match root {
            KeyedRoot::Def(d) => match self.env.def(*d) {
                Some(super::Slot::Keyed(k, _)) => Some(k),
                Some(super::Slot::View(v, _)) => {
                    return view_query(rt, vm.types(), v, query, arg, &path);
                }
                _ => None,
            },
            KeyedRoot::Service { service, field } => vm.host.read_keyed(
                rt,
                &chunk.names[*service as usize],
                &chunk.names[*field as usize],
            ),
        };
        let arg = arg.unwrap_or(Value::Null);
        let Some(k) = cell else {
            let base = match root {
                KeyedRoot::Def(d) => vm.read_def(rt, *d, &self.env)?,
                KeyedRoot::Service { service, field } => vm.host.read(
                    rt,
                    &chunk.names[*service as usize],
                    &chunk.names[*field as usize],
                )?,
            };
            return match query {
                KeyedQuery::Len => builtins::field(vm, rt, &base, "len"),
                KeyedQuery::First => builtins::field(vm, rt, &base, "first"),
                KeyedQuery::Last => builtins::field(vm, rt, &base, "last"),
                KeyedQuery::Index => Ok(builtins::index(&base, &arg)),
                KeyedQuery::Contains => builtins::method(
                    vm,
                    rt,
                    &base,
                    "contains",
                    Args {
                        params: vec![Some(arg)],
                        rest: Vec::new(),
                    },
                ),
                // (dictionary) A persisted keyed `state` is a plain cell:
                // found by its `key` in the list read (tracked) above.
                KeyedQuery::Get => Ok(base.as_list().map_or(Value::Null, |xs| {
                    builtins::get_by_key(vm.types(), xs, &arg, &path)
                })),
            };
        };
        let item = |v: Option<&(ValueKey, Value)>| v.map_or(Value::Null, |(_, x)| x.clone());
        match query {
            KeyedQuery::Len => k.with(rt, |v| Value::int(v.len() as i64)),
            KeyedQuery::First => k.with(rt, |v| item(v.items().first())),
            KeyedQuery::Last => k.with(rt, |v| item(v.items().last())),
            KeyedQuery::Index => {
                let i = arg.as_f64().filter(|i| *i >= 0.0);
                k.with(rt, |v| item(i.and_then(|i| v.items().get(i as usize))))
            }
            // Read through `with`, so a binding over `xs.contains(x)`
            // follows the collection (core's `get_key` is untracked).
            KeyedQuery::Contains => k.with(rt, |v| {
                let key = (v.key_fn())(&arg);
                Value::Bool(v.get(&key).is_some_and(|x| builtins::equal(x, &arg)))
            }),
            // (dictionary) One lookup by key, read through `with` so a
            // binding over `xs.get(k)` follows the collection. The
            // collection's own key is the one `get` finds by (a `state`'s
            // `key`, a service item's identity), so the key is looked up
            // as it is.
            KeyedQuery::Get => k.with(rt, |v| {
                v.get(&ValueKey(arg.clone()))
                    .cloned()
                    .unwrap_or(Value::Null)
            }),
        }
    }

    fn pop_n(&mut self, n: u32) -> Vec<Value> {
        let at = self.stack.len().saturating_sub(n as usize);
        self.stack.drain(at..).collect()
    }

    /// The place's index values (its item first for an item place).
    fn pop_indices(&mut self, place: &Place) -> Vec<Value> {
        let n = place
            .segs
            .iter()
            .filter(|s| matches!(s, PlaceSeg::Index))
            .count()
            + usize::from(place.root == PlaceRoot::Item);
        self.pop_n(n as u32)
    }
}

/// `shown.len`, `.first`, `.last`, `[i]`, `.contains(x)`, `.get(k)` on a
/// view `let`, through the view's items (no list copy). `get` scans them
/// by `path`: a view keeps its source's keys, and a mapped view's items
/// are found by their own.
fn view_query(
    rt: &Runtime,
    types: &crate::ty::TypeTable,
    v: strand_core::KeyedMemo<ValueKey, Value>,
    query: KeyedQuery,
    arg: Option<Value>,
    path: &Value,
) -> Result<Value, Error> {
    let item = |v: Option<&(ValueKey, Value)>| v.map_or(Value::Null, |(_, x)| x.clone());
    let arg = arg.unwrap_or(Value::Null);
    match query {
        KeyedQuery::Len => v.with(rt, |xs| Value::int(xs.len() as i64)),
        KeyedQuery::First => v.with(rt, |xs| item(xs.first())),
        KeyedQuery::Last => v.with(rt, |xs| item(xs.last())),
        KeyedQuery::Index => {
            let i = arg.as_f64().filter(|i| *i >= 0.0);
            v.with(rt, |xs| item(i.and_then(|i| xs.get(i as usize))))
        }
        KeyedQuery::Contains => v.with(rt, |xs| {
            Value::Bool(xs.iter().any(|(_, x)| builtins::equal(x, &arg)))
        }),
        KeyedQuery::Get => v.with(rt, |xs| {
            builtins::get_by_key(types, xs.iter().map(|(_, x)| x), &arg, path)
        }),
    }
}

fn matches(p: &Pattern, consts: &[Const], v: &Value) -> bool {
    match p {
        Pattern::Wildcard => true,
        Pattern::Variant(e, i) => matches!(v, Value::Enum(e2, i2) if e2 == e && i2 == i),
        Pattern::Literal(k) => {
            let lit = match &consts[*k as usize] {
                Const::Num(n, u) => Value::Num(*n, *u),
                Const::Text(t) => Value::text(t.as_str()),
                Const::Color([r, g, b, a]) => Value::Color(Color::from_rgba8(*r, *g, *b, *a)),
                Const::Channel(_) => return false,
            };
            builtins::equal(&lit, v)
        }
        Pattern::Null => v.is_null(),
        Pattern::Bool(b) => *v == Value::Bool(*b),
        Pattern::Error => false,
    }
}

/// The key path items of the collection at `place` are identified by: the
/// state's `key`, else the item record's own key.
fn key_path(vm: &Vm, place: &Place, list: &[Value]) -> Option<Vec<String>> {
    if let PlaceRoot::Def(d) = &place.root
        && place.segs.is_empty()
        && let Some(k) = vm.prog.state_keys.get(d)
    {
        return Some(k.clone());
    }
    list.iter().find_map(|v| match v {
        Value::Record(r) => vm.types().record(r.ty).key.clone(),
        _ => None,
    })
}

fn key_of(vm: &Vm, item: &Value, path: Option<&[String]>) -> Value {
    match path {
        Some(p) => item.key_path(vm.types(), p).cloned().unwrap_or(Value::Null),
        None => item.clone(),
    }
}

/// `xs.push(x)`, `xs.remove_key(k)`, `xs.move(k, i)`, … on a writable
/// list, or `m.remove(k)`, `m.clear()` on a dictionary (`dict`, from the
/// receiver's declared type). A keyed `state` is a core keyed
/// collection: each call is one keyed operation (one `VecDiff`), never a
/// copy of the list.
#[allow(clippy::too_many_arguments)]
fn mutate(
    vm: &Rc<Vm>,
    rt: &Runtime,
    place: &Place,
    indices: Vec<Value>,
    env: &Rc<Env>,
    method: &str,
    dict: bool,
    args: Args,
) -> Result<(), Error> {
    if let PlaceRoot::Def(d) = &place.root
        && place.segs.is_empty()
        && let Some(super::Slot::Keyed(k, _)) = env.def(*d)
    {
        return mutate_keyed(vm, rt, k, method, args);
    }
    let (current, absent) = rt.untrack(|rt| read_place_at(vm, rt, place, &indices, env))?;
    if dict {
        // (dictionary) `m.remove(k)`, `m.clear()`. Forgetting a key the
        // dictionary does not hold does nothing, and writes nothing
        // (decisions.md dictionary). A null `[K: V]?` (`m?.clear()`, or
        // `s?.m.clear()` under a null record) holds no key either: nothing
        // is written, and the cell never becomes a list.
        let d = match &current {
            Value::Dict(d) => d,
            Value::Null => return Ok(()),
            _ => return Err(fail(format!("`{method}`: not a dictionary"))),
        };
        let new = match method {
            "remove" => {
                let key = dict_key(args.get(0).cloned().unwrap_or(Value::Null));
                if !d.contains(&key) {
                    return Ok(());
                }
                let mut d = (**d).clone();
                d.remove(&key);
                d
            }
            "clear" if d.is_empty() => return Ok(()),
            "clear" => Dict::default(),
            _ => return Err(fail(format!("dictionaries have no method `{method}`"))),
        };
        let value = Value::Dict(Rc::new(new));
        return store(vm, rt, place, indices, env, AssignOp::Set, value);
    }
    if absent {
        // (dictionary) `m[k]?.push(x)` on an entry the dictionary does not
        // hold: `?.` skips the null, and nothing below an entry creates it
        // (decisions.md dictionary).
        return Ok(());
    }
    let mut list: Vec<Value> = current.as_list().map(<[Value]>::to_vec).unwrap_or_default();
    let path = key_path(vm, place, &list);
    let find = |list: &[Value], k: &Value| {
        list.iter()
            .position(|v| builtins::equal(&key_of(vm, v, path.as_deref()), k))
    };
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
    let index = |v: &Value, len: usize| v.as_f64().map(|n| (n.max(0.0) as usize).min(len));
    match method {
        "push" => {
            let item = arg(0);
            if path.is_some() && find(&list, &key_of(vm, &item, path.as_deref())).is_some() {
                return Err(fail("`push`: an item with this key is already in the list"));
            }
            list.push(item);
        }
        "insert" => {
            let at = index(&arg(0), list.len()).unwrap_or(list.len());
            let item = arg(1);
            if path.is_some() && find(&list, &key_of(vm, &item, path.as_deref())).is_some() {
                return Err(fail(
                    "`insert`: an item with this key is already in the list",
                ));
            }
            list.insert(at, item);
        }
        "remove" => {
            let at = arg(0).as_f64().unwrap_or(-1.0);
            if at < 0.0 || at as usize >= list.len() {
                return Err(fail(format!("`remove`: no item at {at}")));
            }
            list.remove(at as usize);
        }
        "clear" => list.clear(),
        // Forgetting a key the list does not hold does nothing, and
        // writes nothing (decisions.md dictionary).
        "remove_key" => match find(&list, &arg(0)) {
            Some(i) => {
                list.remove(i);
            }
            None => return Ok(()),
        },
        "move" => match find(&list, &arg(0)) {
            Some(i) => {
                let item = list.remove(i);
                let to = index(&arg(1), list.len()).unwrap_or(list.len());
                list.insert(to, item);
            }
            None => return Err(fail("`move`: no item with this key")),
        },
        "update" => match find(&list, &arg(0)) {
            Some(i) => {
                let new = vm.call(rt, &arg(1), vec![list[i].clone()])?;
                let old_key = key_of(vm, &list[i], path.as_deref());
                if path.is_some() && !builtins::equal(&key_of(vm, &new, path.as_deref()), &old_key)
                {
                    return Err(fail("`update` changed the item's key"));
                }
                list[i] = new;
            }
            None => return Err(fail("`update`: no item with this key")),
        },
        _ => return Err(fail(format!("lists have no method `{method}`"))),
    }
    store(
        vm,
        rt,
        place,
        indices,
        env,
        AssignOp::Set,
        Value::list(list),
    )
}

/// A list mutation on a keyed `state`, as core keyed operations.
fn mutate_keyed(
    vm: &Rc<Vm>,
    rt: &Runtime,
    k: strand_core::KeyedSignal<ValueKey, Value>,
    method: &str,
    args: Args,
) -> Result<(), Error> {
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
    let len = k.with_untracked(rt, |v| v.len())?;
    let index = |v: &Value| v.as_f64().map(|n| (n.max(0.0) as usize).min(len));
    let key_of_item = |item: &Value| k.with_untracked(rt, |v| (v.key_fn())(item));
    let has = |key: &ValueKey| k.with_untracked(rt, |v| v.contains_key(key));
    match method {
        "push" | "insert" => {
            let (at, item) = if method == "push" {
                (len, arg(0))
            } else {
                (index(&arg(0)).unwrap_or(len), arg(1))
            };
            if has(&key_of_item(&item)?)? {
                return Err(fail(format!(
                    "`{method}`: an item with this key is already in the list"
                )));
            }
            k.insert(rt, at, item)
        }
        "remove" => {
            let at = arg(0).as_f64().unwrap_or(-1.0);
            let key = k.with_untracked(rt, |v| {
                (at >= 0.0)
                    .then(|| v.items().get(at as usize).map(|(key, _)| key.clone()))
                    .flatten()
            })?;
            match key {
                Some(key) => k.remove_key(rt, &key),
                None => Err(fail(format!("`remove`: no item at {at}"))),
            }
        }
        "clear" => k.replace_all(rt, Vec::new()),
        "remove_key" | "move" | "update" => {
            let key = ValueKey(arg(0));
            if !has(&key)? {
                // `remove_key` of a missing key does nothing; `move` and
                // `update` of one are errors (decisions.md dictionary).
                if method == "remove_key" {
                    return Ok(());
                }
                return Err(fail(format!("`{method}`: no item with this key")));
            }
            match method {
                "remove_key" => k.remove_key(rt, &key),
                "move" => {
                    let to = index(&arg(1)).unwrap_or(len).min(len.saturating_sub(1));
                    k.move_key(rt, &key, to)
                }
                _ => {
                    let Some(old) = k.get_key(rt, &key)? else {
                        return Err(fail("`update`: no item with this key"));
                    };
                    // The new item is computed before the collection is
                    // touched (no read inside its own update).
                    let new = vm.call(rt, &arg(1), vec![old])?;
                    if key_of_item(&new)? != key {
                        return Err(fail("`update` changed the item's key"));
                    }
                    k.update(rt, &key, move |v| *v = new)
                }
            }
        }
        _ => Err(fail(format!("lists have no method `{method}`"))),
    }
}

/// The current value of a place.
fn read_place(
    vm: &Rc<Vm>,
    rt: &Runtime,
    place: &Place,
    indices: &[Value],
    env: &Rc<Env>,
) -> Result<Value, Error> {
    read_place_at(vm, rt, place, indices, env).map(|(v, _)| v)
}

/// The current value of a place, and whether the way to it went through
/// a dictionary entry that is absent (the value is then null).
fn read_place_at(
    vm: &Rc<Vm>,
    rt: &Runtime,
    place: &Place,
    indices: &[Value],
    env: &Rc<Env>,
) -> Result<(Value, bool), Error> {
    let mut absent = false;
    let mut idx = indices.iter();
    let (mut v, segs) = match &place.root {
        PlaceRoot::Def(d) => (vm.read_def(rt, *d, env)?, &place.segs[..]),
        PlaceRoot::Service(s) => match place.segs.first() {
            Some(PlaceSeg::Field(f)) => (vm.host.read(rt, s, f)?, &place.segs[1..]),
            _ => (Value::Service(s.as_str().into()), &place.segs[..]),
        },
        PlaceRoot::Item => (idx.next().cloned().unwrap_or(Value::Null), &place.segs[..]),
    };
    for seg in segs {
        v = match seg {
            PlaceSeg::Field(f) => builtins::field(vm, rt, &v, f)?,
            PlaceSeg::Index => {
                let at = builtins::index(&v, idx.next().unwrap_or(&Value::Null));
                absent |= matches!(v, Value::Dict(_)) && at.is_null();
                at
            }
        };
    }
    Ok((v, absent))
}

/// A plain number written where the declared type is `int` or `float`
/// takes that type's tag, whatever arithmetic produced it: a whole
/// number becomes an `int`, an `int` widened into a `float` becomes a
/// `float`. The tag is part of `Value` equality, so without this a
/// write of the same number could count as a change (`on change` would
/// fire, bindings would recompute). Applied to the written leaf at any
/// path depth (`r.count = …`, `xs[i] = …`), not to a whole record or
/// list written at once.
fn conform(ty: Option<&crate::ty::Ty>, v: Value) -> Value {
    use crate::ty::{Prim, Ty};
    let mut ty = ty;
    while let Some(Ty::Optional(t)) = ty {
        ty = Some(t);
    }
    match (ty, v) {
        (Some(Ty::Prim(Prim::Int)), Value::Num(n, Num::Float))
            if n.is_finite() && n.fract() == 0.0 =>
        {
            Value::Num(n, Num::Int)
        }
        (Some(Ty::Prim(Prim::Float)), Value::Num(n, Num::Int)) => Value::Num(n, Num::Float),
        (_, v) => v,
    }
}

/// `v` with every token in it, at any depth of a list, a record or a
/// dictionary, as the value it has now, read as the declared type `ty`
/// (`$space.2` in a `length` is `8px`). A token with no value a program
/// can hold (an easing, a font) stays as it is. The read of the token
/// table is tracked: a write wraps it in `untrack`.
pub(crate) fn settled(vm: &Vm, rt: &Runtime, ty: Option<&crate::ty::Ty>, v: &Value) -> Value {
    if !v.has_token() {
        return v.clone();
    }
    match v {
        Value::Token(t) => vm
            .hooks()
            .and_then(|h| h.token(rt, t))
            .and_then(|pv| token_value(ty, &pv))
            .unwrap_or_else(|| v.clone()),
        Value::List(items) => Value::list(
            items
                .iter()
                .map(|i| settled(vm, rt, item_ty(ty), i))
                .collect(),
        ),
        Value::Record(r) => {
            let def = vm.types().get_record(r.ty);
            let fields = r.fields.iter().enumerate().map(|(i, f)| {
                let ty = def.and_then(|d| d.fields.get(i)).map(|f| &f.ty);
                settled(vm, rt, ty, f)
            });
            Value::record(r.ty, fields.collect())
        }
        Value::Dict(d) => Value::Dict(Rc::new(Dict::from_entries(
            d.entries()
                .iter()
                .map(|(k, v)| (k.clone(), settled(vm, rt, item_ty(ty), v))),
        ))),
        v => v.clone(),
    }
}

/// A token's value as a program's value of type `ty`; `None` for one no
/// type of a `state` holds.
fn token_value(ty: Option<&crate::ty::Ty>, v: &strand_scene::PropValue) -> Option<Value> {
    use super::value::f32_to_f64;
    use crate::ty::{Prim, Ty};
    use strand_scene::{Length, PropValue};
    let mut ty = ty;
    while let Some(Ty::Optional(t)) = ty {
        ty = Some(t);
    }
    let unit = match ty {
        Some(Ty::Prim(Prim::Length)) => Num::Px,
        Some(Ty::Prim(Prim::Percent)) => Num::Percent,
        Some(Ty::Prim(Prim::Angle)) => Num::Deg,
        _ => Num::Float,
    };
    Some(match v {
        PropValue::Color(c) => Value::Color(*c),
        PropValue::Number(n) => conform(ty, Value::Num(f32_to_f64(*n), unit)),
        PropValue::Length(Length::Px(n)) => Value::Num(f32_to_f64(*n), Num::Px),
        PropValue::Length(Length::Percent(n)) => Value::Num(f32_to_f64(*n), Num::Percent),
        PropValue::Length(Length::Ch(n)) => Value::Num(f32_to_f64(*n), Num::Ch),
        PropValue::Angle(n) => Value::Num(f32_to_f64(*n), Num::Deg),
        PropValue::Duration(d) => Value::from(*d),
        PropValue::Bool(b) => Value::Bool(*b),
        PropValue::Text(t) => Value::text(t.as_str()),
        _ => return None,
    })
}

/// What a write of `new` over `cur` leaves in a place that outlives the
/// shell (a settings field, a `persist` state): the values its tokens
/// have now, since a file holds colours and numbers, not expressions. A
/// write that changes nothing is left alone, so a default that is a token
/// goes on following the theme.
fn saved(vm: &Vm, rt: &Runtime, ty: Option<&crate::ty::Ty>, cur: &Value, new: Value) -> Value {
    if new == *cur {
        return new;
    }
    rt.untrack(|rt| settled(vm, rt, ty, &new))
}

/// `a op b` for a comparison, on the values its tokens have now
/// (`gap > 8` after `gap = $space.2`).
fn compare_now(vm: &Vm, rt: &Runtime, op: BinaryOp, a: &Value, b: &Value) -> Result<Value, Error> {
    match op {
        _ if a.has_time() || b.has_time() => builtins::binary(op, a, b),
        BinaryOp::Eq => Ok(Value::Bool(equal_now(vm, rt, a, b))),
        BinaryOp::Ne => Ok(Value::Bool(!equal_now(vm, rt, a, b))),
        _ => builtins::binary(op, &settled(vm, rt, None, a), &settled(vm, rt, None, b)),
    }
}

/// `a == b`, a token being equal to the value it has now: a settings file
/// holds the colour `$blue` had, and `prefs.accent == $blue` still marks
/// the swatch. Two values equal as they are written are equal without
/// reading the token table.
pub(crate) fn equal_now(vm: &Vm, rt: &Runtime, a: &Value, b: &Value) -> bool {
    builtins::equal(a, b)
        || (a.has_token() || b.has_token())
            && builtins::equal(&settled(vm, rt, None, a), &settled(vm, rt, None, b))
}

/// The declared type of field `name` of a value of type `ty`.
fn field_ty<'a>(
    vm: &'a Vm,
    ty: Option<&'a crate::ty::Ty>,
    name: &str,
) -> Option<&'a crate::ty::Ty> {
    use crate::ty::Ty;
    match ty? {
        Ty::Optional(t) => field_ty(vm, Some(t), name),
        Ty::Record(id) => vm
            .types()
            .record(*id)
            .fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| &f.ty),
        _ => None,
    }
}

/// The declared type of the items of a list of type `ty`, or of the
/// values of a dictionary.
fn item_ty(ty: Option<&crate::ty::Ty>) -> Option<&crate::ty::Ty> {
    use crate::ty::Ty;
    match ty? {
        Ty::Optional(t) => item_ty(Some(t)),
        Ty::List(t, _) | Ty::Dict(_, t) => Some(t),
        _ => None,
    }
}

/// (dictionary) The declared key type of a dictionary of type `ty`.
fn key_ty(ty: Option<&crate::ty::Ty>) -> Option<&crate::ty::Ty> {
    use crate::ty::Ty;
    match ty? {
        Ty::Optional(t) => key_ty(Some(t)),
        Ty::Dict(k, _) => Some(k),
        _ => None,
    }
}

/// Write `value` (combined with `op`) at `place`.
pub(crate) fn store(
    vm: &Rc<Vm>,
    rt: &Runtime,
    place: &Place,
    indices: Vec<Value>,
    env: &Rc<Env>,
    op: AssignOp,
    value: Value,
) -> Result<(), Error> {
    match &place.root {
        PlaceRoot::Def(d) if env.settings(*d).is_some() => {
            let Some(fields) = env.settings(*d) else {
                return Err(fail("no settings file"));
            };
            match place.segs.split_first() {
                // `prefs.compact = true`: that field's signal only.
                Some((PlaceSeg::Field(name), rest)) => {
                    let Some(sig) = fields.field(name) else {
                        return Err(fail(format!("settings have no field `{name}`")));
                    };
                    let ty = field_ty(vm, Some(&vm.prog.def(*d).ty), name);
                    let cur = sig.get_untracked(rt)?;
                    let new = set_in(vm, rt, &cur, ty, rest, &indices, op, value)?;
                    sig.set(rt, saved(vm, rt, ty, &cur, new))
                }
                // A whole record: each field.
                _ => {
                    let Value::Record(r) = &value else {
                        return Err(fail("settings take a record"));
                    };
                    let def = vm.types().record(r.ty);
                    for (f, v) in def.fields.iter().zip(&r.fields) {
                        if let Some(sig) = fields.field(&f.name) {
                            let cur = sig.get_untracked(rt)?;
                            let new = conform(Some(&f.ty), v.clone());
                            sig.set(rt, saved(vm, rt, Some(&f.ty), &cur, new))?;
                        }
                    }
                    Ok(())
                }
            }
        }
        PlaceRoot::Def(d) => {
            let Some(slot) = env.def(*d) else {
                return Err(fail(format!(
                    "`{}` cannot be written here",
                    vm.prog.def(*d).name
                )));
            };
            if let super::Slot::Keyed(k, _) = slot {
                // `xs = [...]` replaces by key; `xs[i].done = true` updates
                // the item at `i` by its key.
                let cur = rt.untrack(|rt| slot.get(rt))?;
                let ty = Some(&vm.prog.def(*d).ty);
                let new = set_in(vm, rt, &cur, ty, &place.segs, &indices, op, value)?;
                let items = new.as_list().map(<[Value]>::to_vec).unwrap_or_default();
                return k.replace_all(rt, items);
            }
            let super::Slot::Signal(sig) = slot else {
                return Err(fail(format!("`{}` is not state", vm.prog.def(*d).name)));
            };
            let ty = Some(&vm.prog.def(*d).ty);
            let persists = vm.prog.persisted.contains(d);
            let mut result = Ok(());
            sig.update(rt, |cur| {
                match set_in(vm, rt, cur, ty, &place.segs, &indices, op, value) {
                    Ok(new) if persists => *cur = saved(vm, rt, ty, cur, new),
                    Ok(new) => *cur = new,
                    Err(e) => result = Err(e),
                }
            })?;
            result
        }
        PlaceRoot::Service(s) => {
            let Some(PlaceSeg::Field(f)) = place.segs.first() else {
                return Err(fail(format!("`{s}` cannot be written")));
            };
            // The leaf's path, indices resolved: the host writes only what
            // changed.
            let mut path = vec![super::host::PathSeg::Field(f.clone())];
            let mut idx = indices.iter();
            service_path(&mut path, &place.segs[1..], &mut idx)?;
            let value = match op.binary() {
                None => value,
                Some(b) => {
                    let cur = rt.untrack(|rt| read_place(vm, rt, place, &indices, env))?;
                    builtins::binary(b, &cur, &value)?
                }
            };
            let value = rt.untrack(|rt| settled(vm, rt, None, &value));
            vm.host.write(rt, s, &path, value)
        }
        PlaceRoot::Item => {
            // `s.volume = 0.5` for `s` in `audio.sinks`: the service finds
            // the item by its key.
            let mut idx = indices.iter();
            let item = idx.next().cloned().unwrap_or(Value::Null);
            if item.is_null() {
                return Err(fail("no item to write (it is null)"));
            }
            let mut path = Vec::new();
            service_path(&mut path, &place.segs, &mut idx)?;
            let value = match op.binary() {
                None => value,
                Some(b) => {
                    let cur = rt.untrack(|rt| read_place(vm, rt, place, &indices, env))?;
                    builtins::binary(b, &cur, &value)?
                }
            };
            let value = rt.untrack(|rt| settled(vm, rt, None, &value));
            vm.host.write_item(rt, &item, &path, value)
        }
    }
}

/// `segs` as a host path, their indices resolved from `idx`.
fn service_path<'a>(
    path: &mut Vec<super::host::PathSeg>,
    segs: &[PlaceSeg],
    idx: &mut impl Iterator<Item = &'a Value>,
) -> Result<(), Error> {
    for seg in segs {
        path.push(match seg {
            PlaceSeg::Field(n) => super::host::PathSeg::Field(n.clone()),
            PlaceSeg::Index => {
                let i = idx.next().and_then(Value::as_f64).unwrap_or(-1.0);
                if i < 0.0 {
                    return Err(fail(format!("index {i} out of range")));
                }
                super::host::PathSeg::Index(i as usize)
            }
        });
    }
    Ok(())
}

/// `cur` with `value` (combined with `op`) written at `segs`; `ty` is
/// `cur`'s declared type, when known, which the written leaf conforms to.
#[allow(clippy::too_many_arguments)]
fn set_in(
    vm: &Vm,
    rt: &Runtime,
    cur: &Value,
    ty: Option<&crate::ty::Ty>,
    segs: &[PlaceSeg],
    indices: &[Value],
    op: AssignOp,
    value: Value,
) -> Result<Value, Error> {
    let Some((seg, rest)) = segs.split_first() else {
        let new = match op.binary() {
            None => value,
            // `gap += 1` on a token writes the number it comes to now: a
            // chain of writes kept as an expression would grow by one
            // level each until render no longer reads it.
            Some(b) => rt.untrack(|rt| {
                let now = |v: &Value| match v {
                    Value::Token(_) => settled(vm, rt, ty, v),
                    v => v.clone(),
                };
                builtins::binary(b, &now(cur), &now(&value))
            })?,
        };
        return Ok(conform(ty, new));
    };
    match seg {
        PlaceSeg::Field(name) => {
            let Value::Record(r) = cur else {
                return Err(fail(format!("cannot set `{name}` of a missing value")));
            };
            let def = vm
                .types()
                .get_record(r.ty)
                .ok_or_else(|| builtins::unknown_record(name))?;
            let Some(i) = def.fields.iter().position(|f| f.name == *name) else {
                return Err(fail(format!("`{}` has no field `{name}`", def.name)));
            };
            let mut fields = r.fields.clone();
            let fty = Some(&def.fields[i].ty);
            fields[i] = set_in(vm, rt, &fields[i], fty, rest, indices, op, value)?;
            Ok(Value::record(r.ty, fields))
        }
        PlaceSeg::Index => {
            let (i, more) = indices.split_first().ok_or_else(|| fail("missing index"))?;
            if let Value::Dict(d) = cur {
                // (dictionary) `m[k] = v` inserts or replaces; below it
                // (`m[k].f = x`, `m[k] += 1`) the entry must be there.
                let key = dict_key(conform(key_ty(ty), i.clone()));
                let old = match d.get(&key) {
                    Some(old) => old,
                    None if rest.is_empty() && op.binary().is_none() => &Value::Null,
                    None => return Err(fail("no entry for this key")),
                };
                let new = set_in(vm, rt, old, item_ty(ty), rest, more, op, value)?;
                let mut d = (**d).clone();
                d.insert(key, new);
                return Ok(Value::Dict(Rc::new(d)));
            }
            let Some(list) = cur.as_list() else {
                return Err(fail("cannot index a missing list"));
            };
            let at = i.as_f64().unwrap_or(-1.0);
            if at < 0.0 || at as usize >= list.len() {
                return Err(fail(format!("index {at} out of range for {}", list.len())));
            }
            let mut items = list.to_vec();
            let at = at as usize;
            items[at] = set_in(vm, rt, &items[at], item_ty(ty), rest, more, op, value)?;
            Ok(Value::list(items))
        }
    }
}

/// Wait for an awaited value: the future of a pending `Async` (a `sleep`,
/// a load), or the value itself.
pub(crate) fn await_value(v: Value) -> impl Future<Output = Result<Value, Error>> {
    AwaitValue { v: Some(v) }
}

struct AwaitValue {
    v: Option<Value>,
}

impl Future for AwaitValue {
    type Output = Result<Value, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Some(v) = self.v.clone() else {
            return Poll::Ready(Ok(Value::Null));
        };
        let Value::Async(a) = &v else {
            self.v = None;
            return Poll::Ready(Ok(v));
        };
        if let Some(op) = &a.op {
            match poll_op(op, cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(r) => {
                    self.v = None;
                    return Poll::Ready(r.map_err(Error::failed));
                }
            }
        }
        self.v = None;
        Poll::Ready(match (&a.error, &a.value) {
            (Some(e), _) => Err(Error::failed(e.to_string())),
            // Pending with nothing to wait on: never a silent null or a
            // stale value.
            _ if a.pending => Err(Error::failed(
                "nothing to await: the value is still pending",
            )),
            (None, Some(v)) => Ok(v.clone()),
            (None, None) => Ok(Value::Null),
        })
    }
}

/// Poll a shared pending operation: the first awaiter to see it finish
/// keeps the result for the others and wakes them.
fn poll_op(op: &PendingOp, cx: &mut Context<'_>) -> Poll<Result<Value, String>> {
    if let Some(r) = op.result.borrow().as_ref() {
        return Poll::Ready(r.clone());
    }
    let polled = {
        let Ok(mut slot) = op.fut.try_borrow_mut() else {
            // Another awaiter is polling it right now (re-entrant): wait
            // for its wake.
            op.waiters.borrow_mut().push(cx.waker().clone());
            return Poll::Pending;
        };
        match slot.as_mut() {
            None => return Poll::Ready(Err("this value was already awaited".into())),
            Some(f) => match f.as_mut().poll(cx) {
                Poll::Pending => None,
                Poll::Ready(r) => {
                    *slot = None;
                    Some(r)
                }
            },
        }
    };
    match polled {
        None => {
            // The future keeps only the latest waker: every other awaiter
            // waits on the list.
            let mut w = op.waiters.borrow_mut();
            if !w.iter().any(|x| x.will_wake(cx.waker())) {
                w.push(cx.waker().clone());
            }
            Poll::Pending
        }
        Some(r) => {
            *op.result.borrow_mut() = Some(r.clone());
            for w in op.waiters.borrow_mut().drain(..) {
                w.wake();
            }
            Poll::Ready(r)
        }
    }
}
