//! Seats: pointer and keyboard input, key repeat and the events sent to
//! the host.

use super::catcher::wants_catcher;
use super::compose::{self, KeyText};
use super::*;
use zeroize::Zeroizing;

impl<H: SurfaceHost + 'static> State<H> {
    // ---- events ----------------------------------------------------------

    pub(super) fn surface_for(&self, wl: &wl_surface::WlSurface) -> Option<SurfaceId> {
        self.by_wl.get(&wl.id()).copied()
    }

    /// The Latin keysym's name shortcuts match for `event` on `keyboard`
    /// ([`LatinKeys::shortcut`]).
    fn latin(&self, keyboard: &wl_keyboard::WlKeyboard, event: &KeyEvent) -> Option<String> {
        self.latin_keys
            .get(&keyboard.id())?
            .shortcut(event.raw_code, event.keysym)
            .map(key_name)
    }

    /// What a press of `event` on `keyboard` types, composed if a compose
    /// table loaded ([`KeyText`]). It takes SCTK's copy out of `event`,
    /// so that what repeats the key holds only the wiped one returned.
    /// `None`: the press is spent ([`KeyText::press`]).
    fn press_text(
        &mut self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: &mut KeyEvent,
    ) -> Option<Zeroizing<String>> {
        let sctk = Zeroizing::new(event.utf8.take().unwrap_or_default());
        let Some(surface) = self.grab_focus.or(self.keyboard_focus) else {
            return Some(sctk);
        };
        // Alt is Mod1: AltGr, which types, is not it.
        let m = self.modifiers;
        let chord = m.ctrl || m.alt || m.logo;
        match self.key_texts.get_mut(&keyboard.id()) {
            Some(k) => k.press(surface, event.raw_code, event.keysym, chord, sctk),
            None => Some(sctk),
        }
    }

    /// Forgets every keyboard's sequence under way.
    pub(super) fn reset_compose(&mut self) {
        for k in self.key_texts.values_mut() {
            k.reset();
        }
    }

    /// True while a keyboard is inside a sequence (tests).
    pub fn compose_pending(&self) -> bool {
        self.key_texts.values().any(KeyText::pending)
    }

    /// A key event on the surface with keyboard focus (`text`: what it
    /// types; `latin`: the Latin keysym's name shortcuts match,
    /// [`LatinKeys`]).
    pub(super) fn key(
        &mut self,
        event: &KeyEvent,
        text: &str,
        latin: Option<String>,
        state: ButtonState,
        repeat: bool,
    ) {
        // During a popup grab, the topmost grabbing popup takes the keys.
        let Some(surface) = self.grab_focus.or(self.keyboard_focus) else {
            return;
        };
        let name = key_name(event.keysym);
        let text = if text.chars().any(char::is_control) {
            String::new()
        } else {
            text.to_string()
        };
        self.send_input(InputEvent::Key {
            surface,
            key: KeyInput {
                name,
                text,
                state,
                repeat,
                modifiers: self.modifiers,
                time: event.time,
                latin,
            },
        });
    }

    /// Repeats `event` (just pressed on `keyboard`) at the keyboard's
    /// rate after its delay, from a calloop timer of ours; modifiers do
    /// not repeat. Replaces any key repeating before. A repeat types what
    /// the press typed (`text`), composed or nothing, and is no key of a
    /// sequence: a held dead key stays one dead key.
    pub(super) fn start_repeat(
        &mut self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: KeyEvent,
        text: Zeroizing<String>,
    ) {
        self.stop_repeat();
        let Some(RepeatInfo::Repeat { rate, delay }) = self.repeat_info.get(&keyboard.id()) else {
            return;
        };
        if event.keysym.is_modifier_key() {
            return;
        }
        let interval = repeat_interval(rate.get());
        let raw = event.raw_code;
        let latin = self.latin(keyboard, &event);
        let token = self.handle.insert_source(
            Timer::from_duration(Duration::from_millis(u64::from(*delay))),
            move |_, _, state: &mut State<H>| {
                // Nothing focused (its surface went without a leave): the
                // release will go elsewhere, so stop rather than wake at
                // the repeat rate forever.
                if state.grab_focus.or(state.keyboard_focus).is_none() {
                    state.key_repeat = None;
                    return TimeoutAction::Drop;
                }
                state.key(&event, &text, latin.clone(), ButtonState::Pressed, true);
                TimeoutAction::ToDuration(interval)
            },
        );
        match token {
            Ok(t) => self.key_repeat = Some((keyboard.id(), raw, t)),
            Err(e) => log::warn!("cannot repeat a key: {}", e.error),
        }
    }

    /// Stops the key repeating, if any (from event handlers only, never a
    /// `Drop`).
    pub(super) fn stop_repeat(&mut self) {
        if let Some((_, _, token)) = self.key_repeat.take() {
            self.handle.remove(token);
        }
    }

    /// True while a key repeats (tests).
    pub fn key_repeating(&self) -> bool {
        self.key_repeat.is_some()
    }

    /// The surface with keyboard focus, if it is one of ours.
    pub fn keyboard_focus(&self) -> Option<SurfaceId> {
        self.keyboard_focus
    }

    /// (gap 31) Tells the host the focused surface's keyboard state when
    /// it changed: the lock keys and layout of the keyboard that entered
    /// it, or `None` once none of the surfaces has the keyboard (or before
    /// its keyboard reported modifiers).
    pub(super) fn report_keyboard(&mut self) {
        let focused = self.keyboard_focus.or(self.grab_focus).is_some();
        let state = self
            .focus_keyboard
            .as_ref()
            .filter(|_| focused)
            .and_then(|k| {
                let (caps_lock, num_lock, layout, modifiers) = *self.lock_keys.get(k)?;
                let layouts = self.layout_names.get(k).cloned().unwrap_or_default();
                let layout = layouts
                    .get(layout as usize)
                    .filter(|n| !n.is_empty())
                    .cloned();
                Some(KeyboardState {
                    caps_lock,
                    num_lock,
                    layout,
                    layouts,
                    modifiers,
                })
            });
        if state != self.keyboard_reported {
            self.keyboard_reported.clone_from(&state);
            self.host.keyboard_state(state.as_ref());
        }
    }

    /// True while layer surface `id` is `exclusive` because a grabbing
    /// popup of its is open (see `sync_popup_keyboard`).
    pub fn holds_keyboard_for_popup(&self, id: SurfaceId) -> bool {
        self.grab_keyboard.contains_key(&id)
    }

    /// Hands `event` to the host and the input channel, its position
    /// mapped back from the coordinates of its surface's pose scale to
    /// the content at rest (`pose.rs`).
    pub(super) fn send_input(&mut self, mut event: InputEvent) {
        // (lock-polish) While the lock plays its way out, what is typed
        // or clicked on it goes nowhere: not to the host, so never to
        // `auth` and never shown. Focus and the pointer's coming and
        // going still pass, so they stay true.
        if self.lock_leaving()
            && !matches!(
                event,
                InputEvent::KeyboardEnter { .. }
                    | InputEvent::KeyboardLeave { .. }
                    | InputEvent::PointerEnter { .. }
                    | InputEvent::PointerLeave { .. }
            )
        {
            return;
        }
        let factor = self
            .surfaces
            .get(&event.surface())
            .map_or((1.0, 1.0), |s| s.pose_factor());
        if factor != (1.0, 1.0) {
            unpose(&mut event, factor);
        }
        self.host.input(&event);
        self.dnd_input(&event);
        self.clipboard_asks();
        if let Some(tx) = &self.input
            && tx.send(event).is_err()
        {
            // Nobody listens any more: stop queueing.
            self.input = None;
        }
    }
}

/// Maps `event`'s position from a posed surface's coordinates (scaled
/// by `(fx, fy)`, [`Surface::pose_factor`]) back to its content's.
fn unpose(event: &mut InputEvent, (fx, fy): (f64, f64)) {
    let p = match event {
        InputEvent::PointerEnter { position, .. }
        | InputEvent::PointerMotion { position, .. }
        | InputEvent::PointerButton { position, .. }
        | InputEvent::PointerAxis { position, .. } => position,
        InputEvent::DragEnter { at, .. }
        | InputEvent::DragMotion { at, .. }
        | InputEvent::DragDrop { at, .. } => at,
        InputEvent::PointerLeave { .. }
        | InputEvent::KeyboardEnter { .. }
        | InputEvent::KeyboardLeave { .. }
        | InputEvent::Key { .. }
        | InputEvent::ClickAway { .. }
        | InputEvent::DragLeave { .. }
        | InputEvent::Paste { .. } => return,
    };
    p.x = (f64::from(p.x) / fx) as f32;
    p.y = (f64::from(p.y) / fy) as f32;
}

/// A keysym's xkb name without its `XK_` prefix (`Escape`, `Return`,
/// `Down`, `a`), or its code in hex for one without a name.
pub(super) fn key_name(sym: Keysym) -> String {
    match sym.name() {
        Some(n) => n.strip_prefix("XK_").unwrap_or(n).to_string(),
        None => format!("0x{:x}", sym.raw()),
    }
}

/// (M6, review r1) The Latin keysym of each key of a keymap with several
/// layouts: the first layout's (in the keymap's order) whose first level
/// gives the key a printable ASCII keysym. A shortcut matches it when the
/// active layout gives the key a non-ASCII character, as GTK and Qt match
/// theirs: with `us,ru` and `ru` active, Ctrl+V is `Cyrillic_em`, and
/// matches as `v`.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct LatinKeys(HashMap<u32, Keysym>);

/// A keymap in xkb's text format, compiled once for both what is read
/// from it ([`LatinKeys::of`], [`layout_names_of`]); `None` when it holds
/// a NUL or does not compile. A `wl_keyboard` keymap is complete, so no
/// include path or environment is consulted.
pub(super) fn compile_keymap(text: &str) -> Option<xkbcommon::xkb::Keymap> {
    use xkbcommon::xkb;
    if text.contains('\0') {
        return None;
    }
    let context =
        xkb::Context::new(xkb::CONTEXT_NO_DEFAULT_INCLUDES | xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
    xkb::Keymap::new_from_string(
        &context,
        text.to_string(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
}

impl LatinKeys {
    /// From a keymap in xkb's text format (`None`: it does not compile).
    /// A keymap with one layout has none: its keys are what they are.
    #[cfg(test)]
    pub(super) fn from_text(text: &str) -> Option<LatinKeys> {
        compile_keymap(text).map(|keymap| LatinKeys::of(&keymap))
    }

    /// From a compiled keymap.
    pub(super) fn of(keymap: &xkbcommon::xkb::Keymap) -> LatinKeys {
        let mut keys = HashMap::new();
        if keymap.num_layouts() < 2 {
            return LatinKeys(keys);
        }
        keymap.key_for_each(|keymap, code| {
            let latin = (0..keymap.num_layouts_for_key(code)).find_map(|layout| {
                match keymap.key_get_syms_by_level(code, layout, 0) {
                    [sym] if (0x21..=0x7e).contains(&sym.raw()) => Some(*sym),
                    _ => None,
                }
            });
            // xkb's keycodes are the evdev codes `wl_keyboard` sends, plus 8.
            if let (Some(sym), Some(raw)) = (latin, code.raw().checked_sub(8)) {
                keys.insert(raw, sym);
            }
        });
        LatinKeys(keys)
    }

    /// The Latin keysym a shortcut matches for key `raw` typed as `sym`:
    /// `None` unless `sym` is a non-ASCII character and the key has one.
    pub(super) fn shortcut(&self, raw: u32, sym: Keysym) -> Option<Keysym> {
        if sym.key_char().is_none_or(|c| c.is_ascii()) {
            return None;
        }
        self.0.get(&raw).copied()
    }
}

/// (gap 31) The layout names of a keymap's text, by layout index (`""`
/// for one it does not name). A keymap that does not compile names none.
#[cfg(test)]
pub(super) fn layout_names(text: &str) -> Vec<String> {
    compile_keymap(text)
        .map(|keymap| layout_names_of(&keymap))
        .unwrap_or_default()
}

/// (gap 31) The layout names of a compiled keymap, by layout index.
pub(super) fn layout_names_of(keymap: &xkbcommon::xkb::Keymap) -> Vec<String> {
    (0..keymap.num_layouts())
        .map(|i| keymap.layout_get_name(i).to_string())
        .collect()
}

/// The time between repeats at `rate` keys a second, at least 1 ms: the
/// rate is the compositor's (SCTK casts a negative one to a huge `u32`),
/// and a zero interval would fire on every loop iteration.
pub(super) fn repeat_interval(rate: u32) -> Duration {
    Duration::from_micros((1_000_000 / u64::from(rate.max(1))).max(1_000))
}

impl<H: SurfaceHost + 'static> SeatHandler for State<H> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        // (M6) A keyboard's seat gets one too: an `input` copies and
        // pastes through its selection.
        if capability == Capability::Pointer || capability == Capability::Keyboard {
            self.dnd_seat(&seat);
        }
        if capability == Capability::Pointer && !self.pointers.iter().any(|p| p.seat == seat) {
            // A themed pointer sets the cursor through wp_cursor_shape_v1
            // when the compositor has it, else from the cursor theme.
            let cursor_surface = self.compositor.create_surface(qh);
            match self.seat_state.get_pointer_with_theme::<_, ()>(
                qh,
                &seat,
                self.shm.wl_shm(),
                cursor_surface,
                ThemeSpec::default(),
            ) {
                Ok(pointer) => self.pointers.push(SeatPointer {
                    seat: seat.clone(),
                    pointer,
                    button_serial: None,
                    down: None,
                    enter_serial: None,
                    moved_under: (0.0, 0.0),
                    on: None,
                    shape: None,
                }),
                Err(e) => log::warn!("cannot get the pointer: {e}"),
            }
        }
        if capability == Capability::Keyboard && !self.keyboards.iter().any(|(s, _)| *s == seat) {
            match self.seat_state.get_keyboard(qh, &seat, None) {
                Ok(k) => self.keyboards.push((seat, k)),
                Err(e) => log::warn!("cannot get the keyboard: {e}"),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            // (review) The compositor owes no leave for a pointer that is
            // gone: what it was over would stay hovered.
            let on: Vec<_> = self
                .pointers
                .iter()
                .filter(|p| p.seat == seat)
                .filter_map(|p| p.on)
                .collect();
            // Dropping a themed pointer releases it.
            self.pointers.retain(|p| p.seat != seat);
            for surface in on {
                self.send_input(InputEvent::PointerLeave { surface });
            }
        }
        if capability == Capability::Keyboard {
            let gone: Vec<ObjectId> = self
                .keyboards
                .iter()
                .filter(|(s, _)| *s == seat)
                .map(|(_, k)| k.id())
                .collect();
            if self
                .key_repeat
                .as_ref()
                .is_some_and(|(k, _, _)| gone.contains(k))
            {
                self.stop_repeat();
            }
            for k in &gone {
                self.repeat_info.remove(k);
                self.raw_modifiers.remove(k);
                self.latin_keys.remove(k);
                self.key_texts.remove(k);
                self.layout_names.remove(k);
                self.lock_keys.remove(k);
            }
            // (final-review) No leave comes for a keyboard that is gone,
            // and the next one's enter may be another program's.
            if gone.iter().any(|k| self.focus_keyboard.as_ref() == Some(k)) {
                self.focus_keyboard = None;
                self.drop_held_leave();
                // The surface below a menu with it: `keyboard_left` tells
                // the menu too.
                if let Some(on) = self.keyboard_focus.or(self.grab_focus) {
                    self.keyboard_left(on);
                }
            }
            self.keyboards.retain(|(s, k)| {
                let keep = *s != seat;
                if !keep && k.version() >= 3 {
                    k.release();
                }
                keep
            });
            self.report_keyboard();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.dnd_seat_gone(&seat);
    }
}

pub(super) fn axis_delta(a: &smithay_client_toolkit::seat::pointer::AxisScroll) -> AxisDelta {
    AxisDelta {
        pixels: a.absolute,
        value120: if a.value120 != 0 {
            a.value120
        } else {
            a.discrete.saturating_mul(120)
        },
        stop: a.stop,
    }
}

impl<H: SurfaceHost + 'static> PointerHandler for State<H> {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        _: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let seat = self
            .pointers
            .iter()
            .position(|p| p.pointer.pointer() == pointer);
        for e in events {
            if let Some(surface) = self.catcher_for(&e.surface) {
                // Only a press means anything on a catcher: a click
                // outside the surface it serves.
                match &e.kind {
                    PointerEventKind::Enter { .. } => {
                        if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i)) {
                            let _ = p.pointer.set_cursor(conn, CursorIcon::Default);
                            p.on = None;
                            p.shape = None;
                        }
                    }
                    PointerEventKind::Press { serial, .. } => {
                        let on = self.root_layer(surface);
                        if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i)) {
                            p.button_serial = Some(*serial);
                            let seat = p.seat.clone();
                            self.note_press(&seat, *serial);
                            self.last_action = Some(UserAction {
                                seat,
                                serial: *serial,
                                at: Instant::now(),
                                on,
                            });
                        }
                        self.send_input(InputEvent::ClickAway { surface });
                    }
                    _ => {}
                }
                continue;
            }
            let Some(surface) = self.surface_for(&e.surface) else {
                continue;
            };
            let mut position = LogicalPoint::new(e.position.0 as f32, e.position.1 as f32);
            // (still-pointer) Told afresh, or the last it told us, moved by
            // what the surface has moved under it since.
            if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i)) {
                if matches!(
                    e.kind,
                    PointerEventKind::Enter { .. }
                        | PointerEventKind::Leave { .. }
                        | PointerEventKind::Motion { .. }
                ) {
                    p.moved_under = (0.0, 0.0);
                }
                position.x += p.moved_under.0;
                position.y += p.moved_under.1;
            }
            let event = match &e.kind {
                PointerEventKind::Enter { serial } => {
                    // The cursor is set once the host has routed the
                    // enter (`sync_cursors`, below): a new surface shows
                    // none until a client sets one.
                    if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i)) {
                        p.enter_serial = Some(*serial);
                        p.on = Some(surface);
                        p.shape = None;
                    }
                    InputEvent::PointerEnter { surface, position }
                }
                PointerEventKind::Leave { .. } => {
                    if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i))
                        && p.on == Some(surface)
                    {
                        (p.on, p.down) = (None, None);
                    }
                    InputEvent::PointerLeave { surface }
                }
                PointerEventKind::Motion { time } => InputEvent::PointerMotion {
                    surface,
                    position,
                    time: *time,
                },
                PointerEventKind::Press {
                    time,
                    button,
                    serial,
                } => {
                    let on = self.root_layer(surface);
                    if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i)) {
                        p.button_serial = Some(*serial);
                        p.down = Some((*button, Instant::now()));
                        let seat = p.seat.clone();
                        self.note_press(&seat, *serial);
                        self.last_action = Some(UserAction {
                            seat,
                            serial: *serial,
                            at: Instant::now(),
                            on,
                        });
                    }
                    self.last_pressed = Some(surface);
                    // A press may focus another `input`, which the seat
                    // does not see: a sequence under way ends here.
                    self.reset_compose();
                    InputEvent::PointerButton {
                        surface,
                        position,
                        button: *button,
                        state: ButtonState::Pressed,
                        time: *time,
                    }
                }
                PointerEventKind::Release { time, button, .. } => {
                    if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i))
                        && p.down.is_some_and(|(down, _)| down == *button)
                    {
                        // A leave that waited for this waits for what the
                        // click does too.
                        let held = self.held_leave.as_ref().map(|(left, _)| *left);
                        let waited = held.filter(|left| self.pressed_elsewhere(*left));
                        if let Some(p) = seat.and_then(|i| self.pointers.get_mut(i)) {
                            p.down = None;
                        }
                        if let Some(left) = waited {
                            self.hold_leave(left);
                        }
                    }
                    InputEvent::PointerButton {
                        surface,
                        position,
                        button: *button,
                        state: ButtonState::Released,
                        time: *time,
                    }
                }
                PointerEventKind::Axis {
                    time,
                    horizontal,
                    vertical,
                    source,
                } => InputEvent::PointerAxis {
                    surface,
                    position,
                    horizontal: axis_delta(horizontal),
                    vertical: axis_delta(vertical),
                    source: source.map(|s| match s {
                        wl_pointer::AxisSource::Finger => AxisSource::Finger,
                        wl_pointer::AxisSource::Continuous => AxisSource::Continuous,
                        wl_pointer::AxisSource::WheelTilt => AxisSource::WheelTilt,
                        _ => AxisSource::Wheel,
                    }),
                    time: *time,
                },
            };
            // `STRAND_LOG=debug`: what the compositor told of the pointer,
            // its moves left out (the compositor matrix reads it).
            if !matches!(event, InputEvent::PointerMotion { .. }) {
                log::debug!("pointer: {event:?}");
            }
            self.send_input(event);
        }
        self.sync_cursors();
    }
}

impl<H: SurfaceHost + 'static> State<H> {
    /// (flex) Sets on each seat's pointer the shape the host asks for on
    /// the surface it is on, when it changed: `wp_cursor_shape_v1` where
    /// the compositor has it, else the cursor theme (`ThemedPointer`).
    pub(super) fn sync_cursors(&mut self) {
        for i in 0..self.pointers.len() {
            let Some(surface) = self.pointers[i].on else {
                continue;
            };
            let want = self.host.cursor(surface);
            if self.pointers[i].shape == Some(want) {
                continue;
            }
            // Not asked again for this shape whether or not it took: a
            // theme without it would fail on every frame.
            self.pointers[i].shape = Some(want);
            match self.pointers[i]
                .pointer
                .set_cursor(&self.conn, cursor_icon(want))
            {
                Ok(()) => {
                    self.stats.cursor_sets += 1;
                    if let Some(s) = self.surfaces.get_mut(&surface) {
                        s.stats.cursor_sets += 1;
                    }
                }
                Err(e) => log::debug!("cannot set the cursor {want}: {e}"),
            }
        }
    }

    /// Forgets a held leave ([`State::held_leave`]) and its timer.
    pub(super) fn drop_held_leave(&mut self) -> Option<SurfaceId> {
        let (left, timer) = self.held_leave.take()?;
        self.handle.remove(timer);
        Some(left)
    }

    /// `spec` as it is shown: where the compositor takes the keyboard back
    /// from an `on_demand` surface ([`Config::takes_keyboard_back`]), a panel
    /// that closes as it loses the keyboard is `exclusive`, with the catchers
    /// that make a click elsewhere one away.
    pub(super) fn shown(&self, mut spec: SurfaceSpec) -> SurfaceSpec {
        if self.takes_keyboard_back
            && spec.layer.is_some()
            && spec.kind != NodeKind::Bar
            && spec.open_two_way
            && spec.keyboard == Keyboard::OnDemand
        {
            spec.keyboard = Keyboard::Exclusive;
        }
        spec
    }

    /// Panel `node` opened and takes the keyboard ([`State::shown`]): the panel
    /// that has it now closes, as it would losing it. sway 1.9 leaves the
    /// keyboard with the older of two `exclusive` surfaces, so a launcher
    /// opened over a panel took no keys.
    pub(super) fn close_the_one_before(&mut self, node: NodeId) {
        let spec = |n: &NodeId| self.specs.get(n);
        let takes =
            |s: &SurfaceSpec| s.open && s.layer.is_some() && s.keyboard == Keyboard::Exclusive;
        if !self.takes_keyboard_back || !spec(&node).is_some_and(takes) {
            return;
        }
        let Some(surface) = self.keyboard_focus.and_then(|f| self.root_layer(f)) else {
            return;
        };
        let had = self.surfaces.get(&surface).map(|s| s.node);
        if had.is_some_and(|n| n != node && spec(&n).is_some_and(wants_catcher)) {
            self.send_input(InputEvent::ClickAway { surface });
        }
    }

    /// Whether a button is down on another of the shell's surfaces than
    /// panel `left`, or a popup of it, which the keyboard is leaving. What
    /// the click does is known at the release: it may be the button that
    /// closes the panel, and opened it again when niri had taken the keyboard
    /// at the press and the panel had closed by then.
    fn pressed_elsewhere(&self, left: SurfaceId) -> bool {
        let panel = self.root_layer(left);
        panel.is_some_and(|p| self.topmost_grab(p).is_none())
            && self.pointers.iter().any(|p| {
                let on = p.down.filter(|(_, at)| at.elapsed() < CLICK).and(p.on);
                let on = on.and_then(|on| self.root_layer(on));
                on.is_some() && on != panel
            })
    }

    /// Holds the leave of surface `id` ([`State::held_leave`]); until it
    /// is settled the surface counts as focused.
    fn hold_leave(&mut self, id: SurfaceId) {
        self.drop_held_leave();
        let timer = self.handle.insert_source(
            Timer::from_duration(HELD_LEAVE),
            |_, _, state: &mut State<H>| {
                let left = state.held_leave.as_ref().map(|(left, _)| *left);
                if left.is_some_and(|left| state.pressed_elsewhere(left)) {
                    return TimeoutAction::ToDuration(HELD_LEAVE);
                }
                // The timer goes with this return: not removed twice.
                if let Some((left, _)) = state.held_leave.take() {
                    log::trace!("keyboard leave {left:?} held, not stale");
                    state.keyboard_left(left);
                }
                TimeoutAction::Drop
            },
        );
        match timer {
            Ok(t) => self.held_leave = Some((id, t)),
            Err(e) => {
                log::warn!("cannot wait for the keyboard: {}", e.error);
                self.keyboard_left(id);
            }
        }
    }

    /// The keyboard left surface `left` for no surface of its tree: it is
    /// told, and with it the popups with a grab above it and the surfaces
    /// it is a popup of, the topmost first (focus loss closes a two-way
    /// `open`, and each of them was left).
    fn keyboard_left(&mut self, left: SurfaceId) {
        if self.keyboard_focus == Some(left) {
            self.keyboard_focus = None;
        }
        let top = self
            .grab_focus
            .take()
            .or_else(|| self.root_layer(left).and_then(|r| self.topmost_grab(r)));
        let mut told = Vec::new();
        let mut at = top;
        while let Some(id) = at.filter(|id| !told.contains(id)) {
            told.push(id);
            at = self.surfaces.get(&id).and_then(|s| s.role.popup_parent());
        }
        if !told.contains(&left) {
            told.push(left);
        }
        for id in told {
            if self.surfaces.contains_key(&id) {
                self.send_input(InputEvent::KeyboardLeave { surface: id });
            }
        }
        // (gap 31) No Strand surface has the keys now.
        self.report_keyboard();
    }
}

impl<H: SurfaceHost + 'static> KeyboardHandler for State<H> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        if let Some(id) = self.keyboard_target(surface) {
            self.focus_keyboard = Some(keyboard.id());
            (self.turned_back, self.returning) = (None, None);
            log::trace!("keyboard enter {id:?} (grab focus {:?})", self.grab_focus);
            // The keyboard went to a surface of another tree: the one it
            // left hears so first. Of the same tree, it never left.
            if let Some(left) = self.drop_held_leave()
                && self.root_layer(left) != self.root_layer(id)
            {
                self.keyboard_left(left);
            }
            // (gap 31) The lock keys this keyboard reported are from the
            // last time Strand had it (wl_keyboard.modifiers goes only to
            // the focused client): stale, so they are dropped, and the
            // modifiers the compositor must send after an enter report
            // its state. Until then what was reported stands: none, or
            // this same keyboard's still current state when the enter
            // ends a leave held or sent in the same dispatch.
            self.lock_keys.remove(&keyboard.id());
            // Only a keyboard that reaches a surface pays for a compose
            // table, read once.
            let table = self.compose_table.get_or_insert_with(compose::locale_table);
            if let Some(k) = self.key_texts.get_mut(&keyboard.id()) {
                if let Some(table) = table {
                    k.set_table(table);
                }
                k.reset();
            }
            self.keyboard_focus = Some(id);
            // A popup keys were already sent to was told as they began to.
            if self.grab_focus != Some(id) {
                self.send_input(InputEvent::KeyboardEnter { surface: id });
            }
            self.sync_popup_keyboard();
            self.open_waiting(Some(id));
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.stop_repeat();
        if let Some(k) = self.key_texts.get_mut(&keyboard.id()) {
            k.reset();
        }
        // (lockmon) A solid lock surface's keys went to the content
        // focused then, which the focused output no longer names.
        // (lock-int review) Only a solid's: a `wl_surface` that is no
        // longer ours (a renewed lock content's, kept for the GPU thread,
        // whose leave comes after the keys moved to the new one) left
        // nothing of ours, and taking it for the focused surface's would
        // close that one (focus loss closes a two-way `open`).
        let id = match self.surface_for(surface) {
            Some(id) => Some(id),
            None if self.is_lock_solid(surface) => self.keyboard_focus,
            None => {
                log::trace!("keyboard leave of a surface no longer ours");
                return;
            }
        };
        log::trace!("keyboard leave {id:?} (grab focus {:?})", self.grab_focus);
        let Some(id) = id else {
            self.report_keyboard();
            return;
        };
        // A lock's keys, and a window's with no menu open, go at once:
        // nothing closes with them.
        let hold = self.root_layer(id).is_some_and(|r| {
            self.surfaces
                .get(&r)
                .is_some_and(|s| matches!(s.role, Role::Layer(_)))
                || self.topmost_grab(r).is_some()
        });
        if hold {
            self.hold_leave(id);
        } else {
            self.keyboard_left(id);
        }
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        mut event: KeyEvent,
    ) {
        if let Some((seat, _)) = self.keyboards.iter().find(|(_, k)| k == keyboard) {
            let seat = seat.clone();
            // (M5) Key serials are tracked beside the pointer's, for
            // xdg-activation tokens (`activation.rs`).
            self.note_press(&seat, serial);
            let on = self
                .grab_focus
                .or(self.keyboard_focus)
                .and_then(|f| self.root_layer(f));
            self.last_action = Some(UserAction {
                seat,
                serial,
                at: Instant::now(),
                on,
            });
        }
        let latin = self.latin(keyboard, &event);
        let Some(text) = self.press_text(keyboard, &mut event) else {
            self.stop_repeat();
            return;
        };
        self.key(&event, &text, latin, ButtonState::Pressed, false);
        self.start_repeat(keyboard, event, text);
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let latin = self.latin(keyboard, &event);
        let text = event.utf8.clone().unwrap_or_default();
        self.key(&event, &text, latin, ButtonState::Pressed, true);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if self
            .key_repeat
            .as_ref()
            .is_some_and(|(k, raw, _)| *k == keyboard.id() && *raw == event.raw_code)
        {
            self.stop_repeat();
        }
        if self
            .key_texts
            .get_mut(&keyboard.id())
            .is_some_and(|k| k.take_consumed_release(event.raw_code))
        {
            return;
        }
        let latin = self.latin(keyboard, &event);
        self.key(&event, "", latin, ButtonState::Released, false);
    }

    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        keymap: Keymap<'_>,
    ) {
        // SCTK hands the keymap only for the call: it is compiled again
        // from its text, once, for the Latin keys and the layout names.
        let compiled = compile_keymap(&keymap.as_string());
        // A sequence does not outlive its keymap. With no keymap compiled
        // SCTK's own text stands, as with no compose table.
        match &compiled {
            Some(keymap) => {
                let table = self.compose_table.as_ref().and_then(|t| t.as_ref());
                self.key_texts
                    .insert(keyboard.id(), KeyText::new(keymap, table));
            }
            None => {
                self.key_texts.remove(&keyboard.id());
            }
        }
        let (latin, names) = match compiled {
            Some(keymap) => (LatinKeys::of(&keymap), layout_names_of(&keymap)),
            None => {
                log::warn!(
                    "cannot read the keymap's layouts: shortcuts match the active layout's keys"
                );
                (LatinKeys::default(), Vec::new())
            }
        };
        self.latin_keys.insert(keyboard.id(), latin);
        self.layout_names.insert(keyboard.id(), names);
        self.report_keyboard();
    }

    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        info: RepeatInfo,
    ) {
        self.repeat_info.insert(keyboard.id(), info);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        _: u32,
        m: XkbModifiers,
        raw: RawModifiers,
        layout: u32,
    ) {
        if let Some(k) = self.key_texts.get_mut(&keyboard.id()) {
            k.update_modifiers(raw.depressed, raw.latched, raw.locked, layout);
        }
        let raw = (raw.depressed, raw.latched, raw.locked, layout);
        let id = keyboard.id();
        let changed = self.raw_modifiers.insert(id.clone(), raw) != Some(raw);
        if changed && self.key_repeat.as_ref().is_some_and(|(k, _, _)| *k == id) {
            // The repeating key's text was computed under its keyboard's
            // old modifiers; repeating it under the new ones would send
            // e.g. "a" with Shift held. Another seat's keyboard leaves it.
            self.stop_repeat();
        }
        self.modifiers = Modifiers {
            ctrl: m.ctrl,
            alt: m.alt,
            shift: m.shift,
            logo: m.logo,
        };
        self.lock_keys
            .insert(id, (m.caps_lock, m.num_lock, layout, self.modifiers));
        self.report_keyboard();
    }
}

/// (flex) A [`strand_scene::CursorShape`] as the cursor-icon name both
/// `wp_cursor_shape_v1` and cursor themes know.
fn cursor_icon(shape: strand_scene::CursorShape) -> CursorIcon {
    use strand_scene::CursorShape as S;
    match shape {
        S::Default => CursorIcon::Default,
        S::Pointer => CursorIcon::Pointer,
        S::Text => CursorIcon::Text,
        S::Crosshair => CursorIcon::Crosshair,
        S::Grab => CursorIcon::Grab,
        S::Grabbing => CursorIcon::Grabbing,
        S::Move => CursorIcon::Move,
        S::NotAllowed => CursorIcon::NotAllowed,
        S::Wait => CursorIcon::Wait,
        S::Progress => CursorIcon::Progress,
        S::Help => CursorIcon::Help,
        S::ContextMenu => CursorIcon::ContextMenu,
        S::Cell => CursorIcon::Cell,
        S::Copy => CursorIcon::Copy,
        S::Alias => CursorIcon::Alias,
        S::NoDrop => CursorIcon::NoDrop,
        S::AllScroll => CursorIcon::AllScroll,
        S::ZoomIn => CursorIcon::ZoomIn,
        S::ZoomOut => CursorIcon::ZoomOut,
        S::ColResize => CursorIcon::ColResize,
        S::RowResize => CursorIcon::RowResize,
        S::EwResize => CursorIcon::EwResize,
        S::NsResize => CursorIcon::NsResize,
        S::NeswResize => CursorIcon::NeswResize,
        S::NwseResize => CursorIcon::NwseResize,
        S::NResize => CursorIcon::NResize,
        S::EResize => CursorIcon::EResize,
        S::SResize => CursorIcon::SResize,
        S::WResize => CursorIcon::WResize,
        S::NeResize => CursorIcon::NeResize,
        S::NwResize => CursorIcon::NwResize,
        S::SeResize => CursorIcon::SeResize,
        S::SwResize => CursorIcon::SwResize,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keymap with `groups` (each a list of `(key, keycode, keysym)`
    /// on one level).
    fn keymap(groups: &[&[(&str, u32, &str)]]) -> String {
        let mut codes = Vec::new();
        let mut keys: Vec<(String, Vec<String>)> = Vec::new();
        for (g, group) in groups.iter().enumerate() {
            for (name, code, sym) in *group {
                if !codes.iter().any(|(n, _)| n == name) {
                    codes.push((name.to_string(), *code));
                    keys.push((name.to_string(), Vec::new()));
                }
                let k = keys.iter_mut().find(|(n, _)| n == name).unwrap();
                k.1.push(format!("symbols[Group{}] = [ {sym} ]", g + 1));
            }
        }
        let codes: String = codes
            .iter()
            .map(|(n, c)| format!("<{n}> = {c}; "))
            .collect();
        let keys: String = keys
            .iter()
            .map(|(n, s)| format!("key <{n}> {{ {} }};\n", s.join(", ")))
            .collect();
        format!(
            "xkb_keymap {{\n\
             xkb_keycodes \"t\" {{ minimum = 8; maximum = 255; {codes}}};\n\
             xkb_types \"t\" {{ type \"ONE_LEVEL\" {{ modifiers = none; level_name[Level1] = \"Any\"; }}; }};\n\
             xkb_compatibility \"t\" {{ }};\n\
             xkb_symbols \"t\" {{\n{keys}}};\n}};\n"
        )
    }

    const C: u32 = 46;
    const V: u32 = 47;
    const ONE: u32 = 2;

    fn sym(name: &str) -> Keysym {
        let s = xkbcommon::xkb::keysym_from_name(name, xkbcommon::xkb::KEYSYM_NO_FLAGS);
        assert_ne!(s.raw(), 0, "{name}");
        s
    }

    #[test]
    fn a_non_latin_layouts_keys_match_shortcuts_as_their_latin_keysyms() {
        // `us,ru`: the second layout's keys stand for the first's.
        let us_ru = LatinKeys::from_text(&keymap(&[
            &[
                ("AB03", C + 8, "c"),
                ("AB04", V + 8, "v"),
                ("AE01", ONE + 8, "1"),
            ],
            &[
                ("AB03", C + 8, "Cyrillic_es"),
                ("AB04", V + 8, "Cyrillic_em"),
                ("AE01", ONE + 8, "1"),
            ],
        ]))
        .unwrap();
        assert_eq!(us_ru.shortcut(V, sym("Cyrillic_em")), Some(sym("v")));
        assert_eq!(us_ru.shortcut(C, sym("Cyrillic_es")), Some(sym("c")));
        assert_eq!(
            key_name(us_ru.shortcut(V, sym("Cyrillic_em")).unwrap()),
            "v"
        );
        // A Latin or non-character keysym is itself.
        assert_eq!(us_ru.shortcut(V, sym("v")), None);
        assert_eq!(us_ru.shortcut(ONE, sym("1")), None);
        assert_eq!(us_ru.shortcut(V, sym("Return")), None);
        // A key no layout gives a Latin keysym has none.
        assert_eq!(us_ru.shortcut(99, sym("Cyrillic_em")), None);
        // `ru,us`: the first layout that has one, wherever it is.
        let ru_us = LatinKeys::from_text(&keymap(&[
            &[("AB04", V + 8, "Cyrillic_em")],
            &[("AB04", V + 8, "v")],
        ]))
        .unwrap();
        assert_eq!(ru_us.shortcut(V, sym("Cyrillic_em")), Some(sym("v")));
        // One layout: nothing stands in.
        let ru = LatinKeys::from_text(&keymap(&[&[("AB04", V + 8, "Cyrillic_em")]])).unwrap();
        assert_eq!(ru, LatinKeys::default());
        // A keymap that does not compile, or holds a NUL, is none.
        assert_eq!(LatinKeys::from_text("not a keymap"), None);
        assert_eq!(LatinKeys::from_text("xkb_keymap {\0"), None);
    }

    /// (gap 31) A keymap's layouts by index, named or not; text that is
    /// no keymap names none.
    #[test]
    fn a_keymaps_layouts_are_named_by_index() {
        let keymap = "xkb_keymap {\n\
            xkb_keycodes \"t\" { minimum = 8; maximum = 255; <ESC> = 9; };\n\
            xkb_types \"t\" { type \"ONE_LEVEL\" { modifiers = none; level_name[Level1] = \"Any\"; }; };\n\
            xkb_compatibility \"t\" { };\n\
            xkb_symbols \"t\" { name[Group1] = \"English (US)\"; name[Group2] = \"German\";\n\
              key <ESC> { symbols[Group1] = [ Escape ], symbols[Group2] = [ Escape ] }; };\n\
            };\n";
        assert_eq!(layout_names(keymap), ["English (US)", "German"]);
        let unnamed = keymap
            .replace("name[Group1] = \"English (US)\"; ", "")
            .replace("name[Group2] = \"German\";", "");
        assert_eq!(layout_names(&unnamed), ["", ""]);
        assert!(layout_names("not a keymap").is_empty());
        assert!(layout_names("xkb_keymap {\0").is_empty());
    }

    #[test]
    fn the_repeat_interval_never_busy_loops() {
        assert_eq!(repeat_interval(25), Duration::from_millis(40));
        assert_eq!(repeat_interval(1_000), Duration::from_millis(1));
        assert_eq!(repeat_interval(2_000_000), Duration::from_millis(1));
        assert_eq!(repeat_interval(u32::MAX), Duration::from_millis(1));
        assert_eq!(repeat_interval(0), Duration::from_secs(1));
    }

    #[test]
    fn a_posed_surface_hands_back_content_positions() {
        let surface = SurfaceId(3);
        let mut press = InputEvent::PointerButton {
            surface,
            position: LogicalPoint::new(80.0, 40.0),
            button: 0x110,
            state: ButtonState::Pressed,
            time: 0,
        };
        // At 0.8 the content under destination (80, 40) is at (100, 50).
        unpose(&mut press, (0.8, 0.8));
        let InputEvent::PointerButton { position, .. } = press else {
            unreachable!()
        };
        assert!((position.x - 100.0).abs() < 1e-3 && (position.y - 50.0).abs() < 1e-3);
        let mut key = InputEvent::KeyboardLeave { surface };
        unpose(&mut key, (0.5, 0.5));
        assert_eq!(key, InputEvent::KeyboardLeave { surface });
    }
}
