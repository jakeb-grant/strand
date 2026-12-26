# Level 4: surfaces that come and go

You learn: `on change … after`, `after … while`, `persist`, `export`,
`list`, `Async`; also `let`, `enum`, `match`, `every … while`,
`on show`, `id:`, `@reset`, lambdas (`n => …`), `await` and the `lock`
and `window` surfaces.
You build: an on-screen display for volume and brightness, a
notification stack, an app launcher, a lock screen, the dialog that asks
for your password when a program needs it, and a settings window. There
is an optional login screen too.

Your bar is always there. Everything on this page appears when
something happens (a key, a notification, a locked session) and goes
away again, except the settings window, which stays until you close it.
Each build is a file of its own beside the five from
level 3; none of them changes the bar.

## An OSD for volume and brightness

Make `osd.strand`:

```strand level=4 file=osd.strand
// osd.strand. Media keys stay in the compositor: strand set audio.sink.volume +5%
enum Kind { volume, brightness }
state kind = volume
state shown = false
on change audio.sink.volume, audio.sink.muted { kind = volume; shown = true }
on change brightness.level                    { kind = brightness; shown = true }
on change audio.sink.volume, audio.sink.muted, brightness.level after 1.2s { shown = false }
let level = kind == volume ? (audio.sink.muted ? 0 : audio.sink.volume) : brightness.level

osd Level {                                       // focused monitor, overlay, click-through
  anchor: bottom; margin: 0, 0, 96; open: shown
  enter { opacity: 0; scale: 0.9 }
  row { width: 260; pad: $space.3; gap: $space.3; align: center
        radius: full; bg: $surface.alpha(0.8); blur: 24; shadow: $elevation.lg
    icon kind == volume ? audio.sink.icon : "display-brightness-symbolic" { size: 20 }
    meter level { grow: 1; height: 6; color: $accent; track: $fg.alpha(0.15) }
    text pct(level) { width: 4ch; align: end; font: $font.mono }
  }
}
```

Nothing shows yet. Scroll on the bar's volume row, or drag its slider:
a pill with the level fades in near the bottom of the screen, follows
the volume while you move it, and fades out a little after you stop.

```example osd
```

**Keys stay in your compositor.** Strand does not grab keys. Bind your
volume and brightness keys to the command line instead:

```
strand set audio.sink.volume +5%
strand set audio.sink.volume -5%
strand toggle audio.sink.muted
strand set brightness.level +5%
strand set brightness.level -5%
```

Your compositor's config says which key runs which (how: [Start it
and bind keys](../../site/start/running.md#start-it-and-bind-keys)).
`strand set` writes a service field the way a
handler does. A signed number or percentage is a step from the current
value, and it never goes below 0. `strand toggle` flips a service's
`bool`.

**`osd Level { … }` is a new kind of surface.** A `bar` is on every
monitor all the time. An `osd` is on the focused monitor, above
everything, and clicks go through it to whatever is underneath. It
shows while `open:` is true. Its `enter` pose works as it does on a
node.

**`enum Kind { volume, brightness }` declares your own set of
choices.** `state kind = volume` starts as one of them. Wherever Strand
knows a `Kind` is expected, you write the bare name: `kind = brightness`,
`kind == volume`. The two `state`s here are at the top of the file, not in
a component, so there is one of each for the whole shell, not one per
monitor.

**`on change a, b { … }` runs when a value changes.** The first handler
runs when the volume or the mute switch changes, from anywhere: your
keys, the bar's slider, another program. It never runs for the first
value. When you log in, when you save a file and when the default
output switches to your headphones, the value is new to Strand but
nobody changed it, so the OSD stays hidden. That is why it does not pop
up every time the shell starts. It also means a `state` fed only by
`on change` holds its starting value until the first real change: for
something the shell must show from the start, use a `let`.

**`on change … after 1.2s` waits for quiet.** It runs once, 1.2 seconds
after the last change. Hold the volume key and the OSD stays up; let go
and it hides 1.2 seconds later.

**`let level = …` is a value you derive.** A `let` is computed from
what it reads and recomputed when any of that changes. You cannot
assign to it: `level = 0` is an error that says so. Use `state` for
what you write and `let` for what follows from it.

`… ? … : …` picks one of two values: when `kind == volume`, the volume
(or 0 while muted); otherwise the brightness. `meter level` draws it as
a filled bar, empty at 0 and full at 1; a value with other ends takes a
`range` (`meter memory.used { range: 0, memory.total }`), and
`range: auto` scales the bar from 0 to a round number (…, 0.5, 1, 2, 5,
10, …) above the largest value it showed in the last minute.
`text pct(level)` draws it as a percentage in a fixed-width font, `4ch`
wide, so the digits do not jump.

### The same with `match`

Nested `?` and `:` get hard to read past two choices. `match` names
each case. Replace `osd.strand`:

```strand level=4 file=osd.strand
// osd.strand. Media keys stay in the compositor: strand set audio.sink.volume +5%
enum Kind { volume, brightness }
state kind = volume
state shown = false
on change audio.sink.volume, audio.sink.muted { kind = volume; shown = true }
on change brightness.level                    { kind = brightness; shown = true }
on change audio.sink.volume, audio.sink.muted, brightness.level after 1.2s { shown = false }
let level = match kind {
  volume     => audio.sink.muted ? 0 : audio.sink.volume,
  brightness => brightness.level,
}

osd Level {                                       // focused monitor, overlay, click-through
  anchor: bottom; margin: 0, 0, 96; open: shown
  enter { opacity: 0; scale: 0.9 }
  row { width: 260; pad: $space.3; gap: $space.3; align: center
        radius: full; bg: $surface.alpha(0.8); blur: 24; shadow: $elevation.lg
    icon kind == volume ? audio.sink.icon : "display-brightness-symbolic" { size: 20 }
    meter level { grow: 1; height: 6; color: $accent; track: $fg.alpha(0.15) }
    text pct(level) { width: 4ch; align: end; font: $font.mono }
  }
}
```

The OSD behaves exactly as before. **`match kind { … }` picks the arm
whose pattern matches.** Each arm is `pattern => value`. A match on an
enum must cover every variant, so if you add `mic` to `Kind` later,
Strand points at this `match` until you add a `mic =>` arm. `_ =>`
matches anything that is left. In the second arm, `brightness` before
the arrow is the `Kind` variant, since a pattern on `kind` can only be
a `Kind`; `brightness.level` after the arrow is the service.

## Notifications

Strand is a notification server. Make `toasts.strand`:

```strand level=4 file=toasts.strand
// toasts.strand
export state dnd = false persist
let shown = notifications.popups.filter(n => !dnd || n.urgency == critical).take(5)

panel Toasts {
  screens: focused; layer: overlay; anchor: top_right; margin: $space.3; keyboard: none
  open: shown.len > 0
  col { width: 380; gap: $space.2
    for n in shown { Toast n }                    // keyed by n.id automatically
  }
}

component Toast(n: Notification) {
  col { pad: $space.3; gap: $space.2; radius: $radius.lg; border: 1, $border
        bg: $surface.alpha(0.88); blur: 24; shadow: $elevation.lg
    enter { x: 420; opacity: 0 }
    exit  { x: 420; opacity: 0; height: 0 }       // siblings slide up to fill the gap
    when hover { bg: $surface.hi }
    when n.urgency == critical { border: 1, $error }
    after n.timeout ?? 6s while !hover && n.urgency != critical { n.expire() }
    on click     { n.activate() }
    on secondary { n.dismiss() }
    row { gap: $space.2
      image n.image ?? n.app.icon { size: 36; radius: $radius.sm }
      col { grow: 1
        text join(" · ", n.app.name, n.summary) { weight: 600; ellipsis: end }
        text n.body { markup: basic; max_lines: 4; color: $fg.muted }
      }
      icon "window-close-symbolic" { size: 14; on click { n.dismiss() } }
    }
    if n.actions.len > 0 {
      row { gap: $space.1
        for a in n.actions { button a.label { grow: 1; on click { a.invoke() } } }
      }
    }
  }
}
```

Send yourself one from a terminal:

```
notify-send "Hello" "from Strand"
```

A card slides in at the top right of the focused monitor and slides
out six seconds later. Point at it and it stays: the six seconds pause
while you hover. Click it for its default action (usually, open what
sent it); right-click it or click the cross to dismiss it. Send several
and they stack; dismiss one and the ones below slide up.

Only one program can be the notification server. If dunst, mako or
another daemon is running, Strand says so instead of starting this one;
stop it first.

**A `panel` is a surface you place.** `screens: focused` puts it on the
focused monitor only, `layer: overlay` above windows, `anchor:
top_right` in that corner. `keyboard: none` means it never takes your
keyboard away from the window you are typing in. It is open while
there is something to show.

**`n => …` is a lambda, a small function written inline.**
`notifications.popups.filter(n => !dnd || n.urgency == critical)` keeps
each popup for which the lambda is true: all of them normally, only the
critical ones while do-not-disturb is on. `.take(5)` keeps the first
five. Both keep each notification's key, so the `for` still knows
which card is which as notifications come and go.

**`after T while cond { … }` is a one-shot timer.** It runs once per
card, after `cond` has held for `T` in total. While the pointer is on
the card, `!hover` is false and the timer pauses; it picks up where it
left off when the pointer leaves. A critical notification never counts
down at all. `T` is the sender's timeout, or six seconds when it gave
none. `n.expire()` ends the popup, as a timeout should.

After its body has run, the timer is done for as long as the card is on
screen: `cond` turning false and true again does not start it over. To
do something each time a condition ends, a little after it ends (close a
hover popup 200 ms after the pointer leaves it, unless the pointer comes
back), use `on change … after` and check the condition in the body:

```
on change card.hover after 200ms { if !card.hover { open = false } }
```

Here `card` is the `id:` of the node to watch, as `popout` was in
level 3, and `open` is a `state` of yours.

There is a repeating twin, `every T while cond { … }`, which runs every
`T` while `cond` holds. The lock screen below uses one.

**`exit { … }` is written out here.** Without it, `exit` mirrors
`enter` (level 3). This card enters sliding from the right, and leaves
the same way while also shrinking its height to 0, so the cards below
slide up as it goes rather than jumping.

**`export state dnd = false persist` does two things.**

- `persist` keeps the value across restarts. Turn do-not-disturb on,
  log out, log in: it is still on.
- `export` lets the command line reach it as `toasts.dnd` (the file's
  name, then the value's). Bind a key to `strand toggle toasts.dnd` and
  do-not-disturb is one keypress. Without `export`, a top-level `state`
  or `let` belongs to its file: no other file and no command can read
  it.

**A kept value and a changed default.** Say you later change the
default to `true`. If you never turned do-not-disturb on or off, the
new default simply applies. If you did, Strand keeps your value, and the
reload overlay says it kept it. To throw your value away and start
from the new default, put `@reset` in front of the declaration,
`@reset export state dnd = true persist`, and save: that value, and
only that value, starts over. Then take `@reset` out again: while it is
there, every save (of any file) resets the value again.

### Clear them all, one by one

Replace `toasts.strand`:

```strand level=4 file=toasts.strand
// toasts.strand
export state dnd = false persist
let shown = notifications.popups.filter(n => !dnd || n.urgency == critical).take(5)

panel Toasts {
  screens: focused; layer: overlay; anchor: top_right; margin: $space.3; keyboard: none
  open: shown.len > 0
  col { width: 380; gap: $space.2
    button "Clear all" {
      on click {
        for n in notifications.popups { n.dismiss(); await sleep(80ms) }
      }
    }
    for n in shown { Toast n }                    // keyed by n.id automatically
  }
}

component Toast(n: Notification) {
  col { pad: $space.3; gap: $space.2; radius: $radius.lg; border: 1, $border
        bg: $surface.alpha(0.88); blur: 24; shadow: $elevation.lg
    enter { x: 420; opacity: 0 }
    exit  { x: 420; opacity: 0; height: 0 }       // siblings slide up to fill the gap
    when hover { bg: $surface.hi }
    when n.urgency == critical { border: 1, $error }
    after n.timeout ?? 6s while !hover && n.urgency != critical { n.expire() }
    on click     { n.activate() }
    on secondary { n.dismiss() }
    row { gap: $space.2
      image n.image ?? n.app.icon { size: 36; radius: $radius.sm }
      col { grow: 1
        text join(" · ", n.app.name, n.summary) { weight: 600; ellipsis: end }
        text n.body { markup: basic; max_lines: 4; color: $fg.muted }
      }
      icon "window-close-symbolic" { size: 14; on click { n.dismiss() } }
    }
    if n.actions.len > 0 {
      row { gap: $space.1
        for a in n.actions { button a.label { grow: 1; on click { a.invoke() } } }
      }
    }
  }
}
```

Send three notifications and click "Clear all": the cards leave one
after another, 80 ms apart, instead of all at once.

A card can show more of what the sender says: `meter n.progress ?? 0`
for a download's progress (0 to 1), `n.category` (`email.arrived`) to
pick an icon, and, when `n.can_reply` is true (a chat app), a field to
answer in: an `input`, as in the launcher below, with `text: <-> draft`
(a `state draft = ""` in `Toast`) and `on activate { n.reply(draft) }`,
which sends the reply back to the app when you press Return. To type in
it, change the panel's `keyboard: none` to `keyboard: on_demand`, which
gives a surface the keyboard when you click it.
`n.can_activate` says whether the sender gave a default action. Without
one, `n.activate()` only closes the card, or does nothing if the sender
marked the notification resident (it stays after its actions are used).

**`await` waits inside a handler.** `sleep(80ms)` returns an `Async`
(next section) that finishes after 80 ms, and `await` pauses the
handler until it does. While it waits, the rest of the shell runs on:
other handlers, timers, animations. `for` in a handler runs its block
once for each item of the list as it was when the loop started.

A handler that is waiting is cancelled when its node goes away. That is
why the button is always in the panel rather than inside an
`if shown.len > 1`: with one card left, the `if` would remove the
button, and the loop with it, before the last card went.

## An app launcher

Make `launcher.strand`:

```strand level=4 file=launcher.strand
// launcher.strand. Bind a key to: strand toggle launcher.open
export state open = false
state query = ""
let hits = apps.search(query)          // Async<[Hit]>: fuzzy + frecency, keeps last result

panel Launcher {
  screens: focused; layer: overlay; anchor: center; keyboard: exclusive
  open: <-> open                       // Escape, click-away and focus loss write false
  enter { opacity: 0; scale: 0.96 }    // animated by the compositor, no repaint
  on show { query = "" }
  col { width: 600; pad: $space.3; gap: $space.2; radius: $radius.xl; clip: true
        bg: $surface.alpha(0.82); blur: 32; shadow: $elevation.xl
    input { text: <-> query; placeholder: "Search apps"; font: $font.title; focus: true; nav: results }
    list { id: results; max_height: 420               // virtualised; arrows move selection
      for h in hits {
        row { pad: $space.2; gap: $space.3; radius: $radius.md; align: center
          when hover    { bg: $surface.hi }
          when selected { bg: $accent.container }
          on activate { h.app.launch(); open = false }
          image h.app.icon { size: 32 }
          col { grow: 1
            text h.app.name { marks: h.ranges; mark_color: $accent; weight: 600 }
            text h.app.comment ?? "" { font: $font.caption; color: $fg.muted; ellipsis: end }
          }
        }
      }
    }
    if hits.len == 0 && query != "" && !hits.pending { text "No matches" { color: $fg.muted } }
  }
}
```

Bind a key such as Super+D to open it, as above:

```
strand toggle launcher.open
```

Press it: a search box fades in at the centre of the screen. Type a few
letters and the apps that match appear, the matched letters in the
accent colour, the apps you use most near the top. Arrow keys move the
selection, Return launches it, Escape or a click elsewhere closes the
launcher. Open it again and the box is empty.

```example guide-4-launcher
```

**`apps.search(query)` returns an `Async`.** Searching takes a moment,
so the result is not a list but an `Async<[Hit]>`, a value that is
still arriving. It keeps its last result while the next search runs,
so the list never blanks while you type. It also tells you how it is
going:

- `hits.pending` is true while a search is running;
- `hits.error` is the reason the last one failed, or `null`;
- `hits ?? []` is the result, or `[]` while there is none yet.

You cannot forget the waiting case: using an `Async` where a plain value
is expected is an error. A list is read through in the two ways the
launcher uses: `for h in hits` and `hits.len` read the last result,
empty before the first one. `!hits.pending` in the last line stops "No
matches" from flashing while a search is still running.

`.fuzzy` runs the same matcher over any list you already hold. It takes
no time to arrive, so it gives a plain list, not an `Async`:
`windows.all.fuzzy(query, w => w.title)` gives each match's `item`,
`score` and `ranges`.

An app may offer more than starting it: `h.app.actions` lists its extra
actions (a new window, a private one), each with a `name` to show and
`a.launch()` to start it, for a menu beside the hit.

**`list { … }` is a container for long lists.** It looks like a `col`,
but it only builds the rows you can see, so a thousand apps cost no
more than ten. It also has a selection: arrow keys move it, `selected`
is true on the selected row, and Return fires that row's
`on activate`. A click on a row selects it and fires it too. Only a list
does that: anywhere else a click runs `on click`, and `on activate`
answers only the keyboard, so a `button` the mouse should press needs
`on click`.

**`id: results` names a node, and `nav: results` points at it.** The
input keeps the keyboard focus so you can type, and `nav:` sends the
arrow keys and Return to the list named `results`. An `id:` also lets
you read another node's booleans, as in `when results.hover { … }`.

**`keyboard: exclusive`** takes the keyboard while the launcher is open,
so you type into it without clicking it first. While it has the keys,
`keyboard.alt`, `ctrl`, `shift` and `logo` say which modifiers you hold:
a window switcher opened on Alt+Tab can pick on Alt's release with
`on change keyboard.alt { if !keyboard.alt { … } }`. **`open: <-> open`**
works as the popup's did at level 3: the toggle opens it, and Escape, a
click away or focus moving elsewhere writes `false` back.

**Keys of your own.** `on key "ctrl+n" { results.next() }` on the panel
claims a key: that handler runs, and the key does nothing else. Tab moves
focus between what can take it, and Return or space presses a focused
button. [Keyboard shortcuts](../../site/how-to/keys.md) has the rest:
every key a focused element answers, dead keys and Compose, and that
Strand has no input method.

**`on show { query = "" }`** runs each time the surface opens. Every
surface has `on show` and `on hide`.

**`await` is the handler-side way to wait for an `Async`.** A binding
reads `.pending` and shows what there is so far; a handler that needs
the finished value waits for it with `await`, as "Clear all" waited
for `sleep`.

## A lock screen

Make `lock.strand`:

```strand level=4 file=lock.strand
// lock.strand. Bind a key, or your idle daemon, to: strand set lock.locked true
export state locked = false

lock {
  open: <-> locked
  state secret = ""
  state dots = 1
  every 400ms while auth.busy { dots = dots % 3 + 1 }
  let checking = match dots { 1 => "Checking.", 2 => "Checking..", _ => "Checking..." }
  bg: $surface
  col { width: 100%; height: 100%; align: center; justify: center; gap: $space.3
    text clock.format("%H:%M") { font: $font.title }
    input { width: 280; type: password; placeholder: "Password"; text: <-> secret; focus: true
      on activate { if secret != "" { auth.submit(secret) }; secret = "" }
    }
    if auth.busy { text checking { color: $fg.muted } }
    else if auth.failed { text "Wrong password" { color: $error } }
  }
}
```

Before you lock anything, check the file: `strand check
~/.config/strand` must report no error in `lock.strand`. Then bind a
key to:

```
strand set lock.locked true
```

Press the key: every monitor is covered, with the time and a password
field. Type your password and press Return: "Checking..." counts its dots
while the password is checked, and the session unlocks. A wrong password
says so and empties the field.

An idle daemon can run the same command. Locking before the machine
sleeps needs care: `strand set` returns as soon as `locked` is written,
and the compositor puts the lock up a moment later. If the machine
suspends in between, your unlocked desktop shows for an instant when it
wakes. With swayidle, `-w` makes it wait for the command before the
machine sleeps, and a short pause after `strand set` gives the lock
time to come up:

```
swayidle -w before-sleep 'strand set lock.locked true && sleep 1'
```

Some programs ask the system to lock the session instead, as
`loginctl lock-session` and `session.lock()` do. For your lock to answer
them, add `on session.lock_requested { locked = true }` to
`lock.strand`.

To lock after ten idle minutes without a daemon, add to `lock.strand`:
`on change idle.after(600s) { if idle.after(600s) { locked = true } }`.
Locking before the machine sleeps still needs swayidle's
`before-sleep`, as above.

**`lock { … }` is the lock screen.** It uses the compositor's session
lock (`ext-session-lock`), so while it is up nothing else on your
desktop takes input, and if Strand itself stops, the session stays
locked. A config has at most one `lock`, and it needs no name.

With Strand gone there is no password field to type into until it runs
again. So start Strand from something that starts it again when it dies,
such as a systemd user unit with `Restart=on-failure`. There is one to
copy in [Running a
shell](../../site/start/running.md#if-your-config-locks-the-screen). The
new Strand finds the session locked and shows a built-in password field.
On Hyprland, also turn on its `misc:allow_session_lock_restore` option,
which lets a new locker take over a session whose locker died.

- It is shown while `open:` is true. `strand set lock.locked true`
  locks, and a successful unlock writes `false` back through `<->`. So
  does a lock the compositor refuses, such as one asked for while
  another locker holds the session: the log says so, and the next
  `true` asks again.
- **`auth.submit(secret)` checks the password** in a small separate
  helper, through PAM: the `strand` PAM service, or `login` with a
  one-time warning when `/etc/pam.d/strand` is missing. Only a success
  unlocks. A `lock` in which nothing calls `auth.submit` is an error:
  it would have no way out.
- `auth.busy` is true while a password is being checked, and
  `auth.failed` after one was refused. The field sends nothing when it
  is empty, because an empty Return pressed to wake the screen would
  otherwise count as a failed attempt.
- `auth.message` is what PAM last told you, as it says it: "Place your
  finger on the fingerprint reader" when your PAM stack has a
  fingerprint reader, which then unlocks with no password at all. If
  your machine has one, show the message in your lock:
  `if auth.message != "" { text auth.message }`.
- It shows on every monitor, like a bar, with `screen` in scope on
  each, and on a monitor you plug in while locked too. All of them share
  the lock's `state`, so there is one password however many monitors
  show the field. What you type shows on every monitor, and you can
  carry on typing when the compositor moves the keyboard to another one.
  Because that `state` is shared, it cannot start from `screen` (`state
  w = screen.width` in a lock is an error); read `screen` in props or a
  `let` instead: `let big = screen.width > 2000`. The lock's timers and
  `on change` handlers run once, not once per monitor, so they cannot
  read `screen` either: the `every 400ms` above steps the dots one at a
  time however many monitors you have. An element's own handlers, such as
  the field's `on activate`, run on the monitor where they happen. Each
  monitor's lock is a surface of its own, about 7 MB on a 1280×720
  monitor.
  `screens: focused` puts it on the focused monitor only, with a plain
  background in the lock's colour on the others.
- A `lock` is always above everything, fills the monitor and has the
  keyboard. Setting `layer`, `anchor` or `keyboard` on one is a warning
  that says so.
- **It fails closed.** If anything in your lock faults, a built-in
  password field appears in its place, so you can always unlock. A
  fault on one monitor only leaves that monitor plain and the others
  as they were. Edits
  to the lock that you save while locked wait until you unlock.

**`every 400ms while auth.busy { … }`** is the repeating timer from the
toasts section. While a check runs it steps `dots` through 1, 2, 3,
1, … (`%` is the remainder); when the check ends it stops, and nothing
runs until the next one.

**`match dots { 1 => …, 2 => …, _ => … }`** matches numbers too. A
match on a number has no fixed list of cases, so it must end with `_`.

**`let checking`** sits inside the `lock`, next to its `state`. A `let`
can go in a surface's or component's tree as well as at the top of a
file, next to the values it reads.

## An admin password dialog

Some programs need your password before they change the system:
`pkexec`, a settings page adding a printer or a Wi-Fi network for every
user. They ask polkit, and polkit asks your session's *authentication
agent* to show a dialog. Strand can be that agent. Make `polkit.strand`:

```strand level=4 file=polkit.strand
// polkit.strand. Shown when a program asks polkit for your password
panel Polkit {
  screens: focused; layer: overlay; anchor: center; keyboard: exclusive
  open: polkit.request != null
  state answer = ""
  on show { answer = "" }
  col { width: 420; pad: $space.4; gap: $space.3; radius: $radius.xl
        bg: $surface; shadow: $elevation.xl
    text "Authentication needed" { font: $font.title }
    text polkit.request?.message ?? ""
    if polkit.request?.command != null { text polkit.request?.command ?? "" { color: $fg.muted } }
    text "Password for " + (polkit.request?.user ?? "") { color: $fg.muted }
    input { type: (polkit.request?.echo ?? false) ? text : password
      placeholder: polkit.request?.prompt ?? ""; text: <-> answer; focus: true
      on activate { if answer != "" { polkit.respond(answer) }; answer = "" }
    }
    if polkit.busy { text "Checking..." { color: $fg.muted } }
    else if polkit.failed { text "Wrong password, try again" { color: $error } }
    else if (polkit.request?.info ?? "") != "" { text polkit.request?.info ?? "" }
    row { gap: $space.2
      box { pad: $space.2; radius: $radius.md; on click { polkit.cancel() }; text "Cancel" }
      if polkit.waiting > 0 { text join(" ", polkit.waiting, "more") { color: $fg.muted } }
    }
  }
}
```

If your compositor's config starts another agent (an `exec
polkit-gnome-authentication-agent-1` or `lxpolkit` line), remove that
line and log in again first: only one agent serves a session. Then try
it from a terminal:

```
pkexec true
```

A dialog opens in the middle of the screen with what the program wants
and whose password it needs. Type it and press Return: `pkexec` goes
ahead. A wrong one says so and asks again; Cancel tells the program no.

```example guide-4-polkit
```

**Reading `polkit` makes Strand the agent.** While a config reads the
`polkit` service, Strand registers with polkit as your session's
agent, and stops five seconds after nothing reads it any more, as
every service does. Remove every read of `polkit` (this file, and the
bar line below if you add it) and Strand is no agent.

- `polkit.request` is the request waiting, or `null`. Its `message`
  says what it is for, `user` whose password it needs, and `prompt`
  what the check asks ("Password: "), as PAM says it. `echo` is true
  when PAM asks for something that is not a secret, which the input
  then shows as typed. `command` is the command it would run, with its
  arguments (`pkexec`'s), or `null`: show it, since `message` names
  only the program.
- `polkit.respond(answer)` answers. The password goes to polkit's own
  helper, `polkit-agent-helper-1`, which checks it and tells polkit;
  Strand never checks it itself, and wipes it once sent. An answer sent
  while no request shows, or before the request has asked, is dropped.
  When a request ends (answered, cancelled, or the program gave up on
  it), `polkit.request` is `null` before the next one shows, so the
  dialog closes and opens again. `on show { answer = "" }` then clears
  the field, so what you typed for one request never goes to the next.
  Pass the password to nothing else: your config sees what is typed into
  it, and the arguments of a command it runs (level 5's `action`) can be
  read by every user in the process list. `strand check` warns when a
  password reaches something that shows, keeps or sends it (a `text`, an
  exported or persisted state, a command, another service), however many
  `let`s and components it passes through; `answer.len` and
  `answer != ""` are fine to show.
- `polkit.cancel()` refuses, and the program is told so.
- `polkit.busy` is true while an answer is checked, and `polkit.failed`
  once one was refused.
- When several programs ask at once, they wait their turn:
  `polkit.waiting` counts them.
- When several administrators could answer (the action needs an
  administrator, and your machine has more than one),
  `polkit.request?.users` lists them, and `polkit.choose(name)` asks
  for another one's password instead. Clear what was typed as you
  choose, since it was for the user before: in the dialog,
  `on click { polkit.choose(u); answer = "" }`.

**Only one agent per session.** A desktop that ships its own agent
(GNOME's, KDE's, `polkit-gnome` started from your compositor's config)
keeps it. `polkit.available` is then false and `polkit.error` says
another agent serves this session (it also says why when polkit's helper
is not installed or Strand runs outside a login session); once that
agent goes, Strand takes over. A bar can say so:
`if !polkit.available { text polkit.error }`.

`strand report` with a few words after it saves a recording of what the
shell just did, for [reporting a
glitch](../../site/tools/reporting.md). While this dialog or the lock
shows, nothing is recorded and `strand report` refuses to save one.
`strand call`, which runs an action from a terminal, refuses
`polkit`'s: a password is typed into the dialog, never sent from a
terminal.

### A login screen

The same language can draw the screen you log in on. greetd, a small
login manager, runs a *greeter* and tells it how to log a user in;
Strand's `greetd` service speaks to it. The greeter is a config of its
own, outside `~/.config/strand`, so this is not a step. Save it as
`/etc/greetd/strand/greeter.strand`:

```
// /etc/greetd/strand/greeter.strand: the login screen greetd shows
state user = ""
state answer = ""

panel Login {
  layer: overlay; anchor: center; keyboard: exclusive
  open: true
  col { width: 360; pad: $space.4; gap: $space.3; radius: $radius.xl
        bg: $surface; shadow: $elevation.xl
    text clock.format("%H:%M") { font: $font.title }
    input { placeholder: "User"; text: <-> user; focus: greetd.prompt == ""
      on activate { if user != "" { greetd.login(user) } }
    }
    if greetd.prompt != "" {
      input { type: greetd.echo ? text : password; placeholder: greetd.prompt
        text: <-> answer; focus: true
        on activate { greetd.submit(answer); greetd.start(["sway"]); answer = "" }
      }
    }
    if greetd.busy { text "Logging in..." { color: $fg.muted } }
    else if greetd.failed { text greetd.error { color: $error } }
    if greetd.message != "" { text greetd.message { color: $fg.muted } }
  }
}
```

Strand draws on a compositor, so greetd runs one for it: sway here, but
any compositor with layer-shell does (cage, which shows one app
window, does not). Point greetd at it in `/etc/greetd/config.toml`,
with the user your distribution made for the greeter (`greeter` on
Arch, `_greetd` on Debian and Ubuntu):

```
[default_session]
command = "sway --config /etc/greetd/sway-config"
user = "greeter"
```

and make `/etc/greetd/sway-config` run the greeter and close sway after
it:

```
exec "strand run /etc/greetd/strand; swaymsg exit"
```

The greeter user must be able to run `strand` (installed system-wide,
on its `PATH`) and read `/etc/greetd/strand`.

Type your name and press Return: greetd asks for your password, and
the field for it appears. Return again logs you in and starts sway as
you.

- `greetd.login(user)` starts a login; greetd's questions arrive as
  `greetd.prompt` (`greetd.echo` when the answer may be shown) and
  PAM's other texts as `greetd.message`.
- `greetd.submit(answer)` answers. A wrong one sets `greetd.failed`
  and `greetd.error`, and the same user is asked again. An answer sent
  before greetd has asked goes to its first question if that asks for a
  secret, such as a password, and is dropped if not. As with the dialog,
  pass the answer to nothing else.
- `greetd.start(["sway"])` is the session to start, each text one word.
  Called right after the answer, it waits for the login to succeed;
  greetd then starts it, and `strand run` exits so it can.
- `greetd.cancel()` drops the login under way.

Run outside greetd, or on a socket neither root nor your own user
serves, `greetd.available` is false and every action sets
`greetd.error` instead. While the login screen shows, nothing is recorded for a
glitch report.

## A settings window

Everything so far floats above your windows and goes away by itself.
A settings page is different: you open it, tile it beside your editor
or move it aside, switch to something else and come back to it, and
close it when you are done. That is a window.

Make `settings.strand`:

```strand level=4 file=settings.strand
// settings.strand. Bind a key to: strand toggle settings.open
export state open = false

window Settings {
  open: <-> open                                  // its close button writes false
  title: "Settings"
  width: 360
  bg: $surface; font: $font.ui; color: $fg
  id: w
  col { pad: $space.4; gap: $space.3
    if !w.decorated {                             // no title bar from the compositor
      row { id: bar; align: center
        on change bar.pressed { if bar.pressed { w.move() } }   // drag the title bar to move it
        text "Settings" { grow: 1; font: $font.title }
        button "Close" { on click { w.close() } }
      }
    }
    text "Volume" { color: $fg.muted }
    row { gap: $space.2; align: center
      slider { grow: 1; value: <-> audio.sink.volume }
      button audio.sink.muted ? "Unmute" : "Mute" { on click { audio.sink.muted = !audio.sink.muted } }
    }
    if brightness.available {
      text "Brightness" { color: $fg.muted }
      slider { value: <-> brightness.level }
    }
  }
}
```

Bind a key to it, as the launcher's:

```
strand toggle settings.open
```

Press it: a window titled "Settings" opens, as any app's would. A
tiling compositor tiles it beside your other windows and a floating
one places it; you move, resize, maximise and close it the way you do
every window, and it shows in your task bar and Alt+Tab. Drag the
volume slider and the bar's speaker follows.

```example guide-4-settings
```

**`window Settings { … }` is an app's window**, where `panel` is a
part of the shell.

- It is shown while `open:` is true. The compositor's close (the
  title bar's button, your close-window key) and `w.close()` write
  `false` back through `<->`. Bind it two-way: with `open: open` or no
  `open:` at all, `strand check` warns that the close would do nothing.
  Escape and clicking another window leave it open.
- The compositor decides where it goes and how large it is. `width:
  360` is the width it asks for; without it, a window asks for the size
  of its content, as a panel does. `min_width` and `max_width` are the
  narrowest and widest it can be. Tiled or maximised, it is laid out at
  the size the compositor gives it. The props that place a panel
  (`screens`, `layer`, `anchor`, `margin`, `keyboard`, `attach` and
  `scrim`) are errors on a window.
- `title:` is the name your task bar and window switcher show. Its app
  id, which compositor window rules match, is `strand-Settings`
  (`app_id:` changes it).
- Some compositors draw a window's title bar and borders, and others
  leave them to the window. `w` is the name the window's `id:` gives it,
  and `w.decorated` is false when they are left to you: the `if` then
  draws a title and a Close button. `decorations: none` asks the
  compositor to leave them to you always. `w.focused`, `w.maximized`,
  `w.fullscreen` and `w.tiled` follow the compositor too.
  `w.maximize()`, `w.minimize()` and `w.fullscreen()` ask it from any
  handler. `w.move()` and `w.resize(edge)` start a drag, which the
  compositor accepts only while the button is still down. Call them from
  `on change bar.pressed`, as the title bar above does, not from `on
  click`, which runs at the release.

**Panel or window?** A panel belongs to the shell: it sits on a layer
over or under every window, where you anchor it, on the monitors you
name, and Escape or a click elsewhere puts it away (a launcher, a
control centre, a calendar). A window belongs among your windows: the
compositor places it, tiles it, lists it and focuses it, and it stays
until you close it (settings, a picker, a tool you keep open). If you
would want to tile it, move it to another workspace or find it again
in Alt+Tab, make it a window.

## What you have

Your level-3 bar, plus six surfaces that appear when they are needed.

| File | Holds | Opened by |
| --- | --- | --- |
| `osd.strand` | the `Level` OSD | a volume or brightness change |
| `toasts.strand` | the `Toasts` panel and `Toast` | a notification |
| `launcher.strand` | the `Launcher` panel | `strand toggle launcher.open` |
| `lock.strand` | the lock screen | `strand set lock.locked true` |
| `polkit.strand` | the `Polkit` password dialog | a program asking polkit |
| `settings.strand` | the `Settings` window | `strand toggle settings.open` |

Next, [level 5](level-5.md) gives the shell a theme of your own, then
builds services of your own, a control centre and a dock.
