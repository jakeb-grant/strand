# Strand's design

How Strand behaves, its syntax and its budgets. Where the code and this document disagree, this document is right, or is changed in the same commit with a reason. A note such as (decisions.md lock-int) names the entry in [internal/decisions.md](internal/decisions.md) that gives the reason for a rule.

## Summary

Strand is a Rust shell toolkit where you write bars, launchers, OSDs and notification stacks in one small typed declarative language. Everything animates by default, nothing runs when nothing changes, and saving any file is a state change, not a restart.

**Mental model.** A shell is a tree of nodes. Every property is a live expression over state, services and tokens. Every change, including a file save, a theme switch or a plugged-in monitor, flows through one reactive graph and reaches the screen through springs.

**Headline decisions**

1. **One language, no seam.** No markup-plus-script split, no string-keyed bridge. Bindings compile to bytecode that Rust evaluates; handlers are cancellable coroutines.
2. **Defaults remove ceremony.** A `bar` appears on every monitor, every visual prop is a spring, service items carry their own keys, files auto-load. There are no imports and no entry file.
3. **Few concepts, learned in layers.** One conditional-style form (`when`), source order wins like CSS, one loop form (`for`), one two-way binding (`<->`). A hello bar uses 6 concepts.
4. **Design tokens are runtime signals.** `$accent`, `$space.2` and friends live in the graph. A theme swap springs the palette in OKLab; nothing rebuilds.
5. **Hot reload is a reconcile, with real-time change detection.** Config directories, symlink targets, wallpapers, TOML settings, portal dark-mode and monitor hotplug all flow in live. State is kept by identity; a broken save keeps the last good tree.
6. **CPU-first rendering with exact damage.** vello\_cpu draws into shared memory, a clock tick repaints at most 2,000 px², and the GPU draws only what animates heavily. Surfaces start on the CPU and move up once, one way: a surface that reached the GPU stays there. A two-monitor bar's own memory is about 41 MB with the GPU cold, meaning no GPU device has been made; the device `strand run` keeps ready where there is a GPU adds 21 to 23 MB on Intel graphics. CI's budgets catch growth past that without capping a shell.
7. **Blur is declared, never captured.** The compositor blurs through `ext-background-effect-v1` where supported, with a clear fallback ladder.

**The whole hello bar**

```
bar Top {
  edge: top; height: 32
  split { pad: 0, 12
    start  { text windows.focused?.title ?? "" }
    center { text clock.format("%H:%M") }
    end    { text pct(battery.percent) }
  }
}
```

That file is already on every monitor, reactive, themed and animated. It wakes only when something it shows changes: the minute, the focused window's title, the battery.

## Lessons from prior art

Prior toolkits break at seams: between two languages, between window and scene graph, and between config file and running process. Strand removes each seam by construction.

| Project | Copy | Avoid |
| --- | --- | --- |
| [pleamar](https://github.com/k4ditano/pleamar) | A spring on every prop; render thread never waits on logic; true idle; no-code services; did-you-mean errors; last good scene on a broken save | Luau seam keyed by strings; `max N` capacities; colours fixed at compile time; silent redeclare; VM-restart reload; 250 ms polling; full-surface repaint; screen-capture blur |
| [Quickshell](https://github.com/quickshell-mirror/quickshell) | Bindings plus real layout; per-monitor `Variants`; `IpcHandler`; window reuse on reload | `modelData` ceremony; opt-in `Behavior on` animation; a GL context per popup; real configs at 0.5–1.26 GB |
| [AGS / Astal](https://github.com/Aylur/ags), [eww](https://github.com/elkowar/eww), Ignis | Fine-grained accessors; keyed `<For>`; `:run-while` polling only when visible | No reload, or a full reset and re-exec; shell scripts as the data layer |
| [ironbar](https://github.com/JakeStanger/ironbar), [ashell](https://github.com/MalpenZibo/ashell) | Per-field reload policy; keep the old config on error; directory inotify | File-only watches; a typo resets everything to defaults |
| Slint, React, Flutter | One front end for runtime and LSP; identity plus signature; derived values recompute on reload | Assignment silently kills bindings; new defaults ignored on reload; identity by position |
| SwiftUI, Material 3, W3C design tokens | Inherited environment values; runtime tokens; reference → system → component token tiers; separate springs for movement and effects | Order-sensitive modifier chains; tokens resolved at build time |

The heavy ones are heavy because a full runtime sits under every surface. The fragile ones reload by restarting, which forgets state and ignores new defaults. The verbose ones make you wire the same value twice: a property plus an `onChange`, or a fact plus a string key.

## Good vs bad vs ugly

The test for every API choice: does it remove a concept, or add one? Good design deletes wiring. Bad design adds friction you can learn around. Ugly design fails silently, and that is what makes shells feel fragile.

### Good: keep and build on

| Pattern | Elsewhere | Strand |
| --- | --- | --- |
| Defaults do the obvious thing | `Variants { model: Quickshell.screens; PanelWindow { required property var modelData …` | `bar Top { edge: top }` is on every monitor |
| Animation on by default | `Behavior on color { ColorAnimation { duration: 150 } }` | `bg: $accent` already springs |
| Services are typed live values | `Process { command: ["date"] }` plus a `Timer` | `clock.format("%H:%M")`, which wakes once a minute |
| One two-way binding | `value={v} onChange={…}`, then `open: x; on dismiss { x = false }` | `value: <-> audio.sink.volume`, `open: <-> open` |
| Time as vocabulary | `clearTimeout` / `setTimeout` bookkeeping | `after 6s while !hover { n.expire() }` |
| Inherited style plus tokens | `font.family` on every `Text` | `col { font: $font.ui; color: $fg … }` covers all children |
| Errors at load | `undefined` at runtime | `critcal` → "did you mean `critical`?" with file, line and caret |

### Bad: friction to design out

| Pattern | Problem | Fix adopted |
| --- | --- | --- |
| Several syntaxes for one idea | `:hover {}`, `when hover {}` and `self.hover` all mean the same | Only `when hover {}`; `hover` is a plain boolean of the enclosing node |
| Precedence tables | An 8-level variant ranking that nobody remembers | Source order wins, as in CSS |
| Mixed naming | `max-width` beside `time_left`, and `-` is also minus | snake\_case everywhere, matching Rust and service schemas |
| Mini-languages inside strings | `"{x, pct}{? · {y, dur}}"` | Plain functions that pass null through: `join(" · ", pct(x), dur(y))` |
| Whitespace changes meaning | `a -1` vs `a - 1` inside `margin: a b` shorthand | Commas in shorthands: `margin: 8, 8, 0` |
| Two loop forms | `for x in xs` and `list xs { item x }` | Only `for`; virtualisation is a container prop: `list { for h in hits {…} }` |
| Absolute positioning first | `at: 10 + desks.width + 14`; hit boxes restate sizes | Flex layout first; the hit area is the node's own shape |
| Guessing what a program's line means | A regex per program to pick out its errors; a pty to keep its colours | Strand never classifies a program's lines and has no regex and no pty: the exit status says a run failed, stderr says why, and the program's own field or prefix says what a line is (`l.text.starts_with("error:")`) (decisions.md proc-out) |

### Ugly: never ship

| Pattern | Seen in | Why it is ugly |
| --- | --- | --- |
| String-keyed bridge between languages | `fact["ws." .. i .. ".there"]`, `on("press:hti")` | A typo never fires and never errors |
| Fixed capacities | `model mon max 4`, `repeat i in 1..10` (really 1–9) | The fifth monitor silently gets nothing |
| Tokens fixed at compile time | Colour `let`s resolved on load | Theme swap means a reload; derived tokens go stale |
| Restart as reload | Fresh script VM on every save | State lost; one-off events never replayed |
| Silent override | A later file redeclares `accent` without a word | A misspelt override creates a new name instead |
| Assignment that kills a binding | QML `width = 30` inside a handler | Breaks reactivity with no warning; Strand makes it a compile error |
| A runtime under every surface | A GL context per popup; a VM on the render path | Hundreds of MB and dropped frames |

Every "ugly" row is removed by construction: one typed language, dynamic keyed lists, runtime tokens, reload as reconcile, and loud errors for redeclaration and bound-prop assignment.

## The API

Shells are written in `.strand` files: a QML/KDL-like tree with TypeScript-like expressions. The four examples below come to 169 lines, with no imports, no entry file and no second language.

### Why a custom language, not TSX or Luau

The alternatives, TSX among them, are scored in [internal/design-review.md](internal/design-review.md). TSX's problems are semantic, not syntactic:

- Closures either put a JS VM on the render path or force two evaluators.
- Hook identity is positional, so hot reload loses state.
- Destructuring silently drops reactivity.

A markup-plus-Luau split needs a bridge keyed by strings between the two languages, where a typo never fires and never errors. A restricted language is what makes true idle, exact dependency tracking and state-preserving reload possible. The cost is building the LSP ourselves; one compiler crate serves the runtime, `strand check` and the LSP.

### The rules

- **One call shape.** `kind [positional] { props; children }` for elements and components alike: `Dot ws`, `Toast n { dense: true }`. Declare with `component Toast(n: Notification, dense: bool = false)`; children render at `slot`.
- **Props.** `name: expr`, ended by `;` or a newline. snake\_case everywhere. Shorthands take commas: `margin: 8, 8, 0`.
- **Conditional style.** `when cond { props }`. `hover`, `pressed`, `focused`, `selected` are booleans of the enclosing node. Another node's: give it `id:` and read `vol.hover`. Later `when` wins.
- **The pointer as a value.** `self.pointer` is where the pointer is in the node's box (`x`, `y`), null when it is not over it, and held in the frame a press began in while the press lasts. Knobs (`atan2` of it), resize grips, region selectors, colour pickers and a dock that swells with the pointer's distance read it; there are no press, drag or release events beside it.
- **Structure.** `if`/`else`, `match`, `for x in xs [key e]`. Service items and keyed collections bring their own keys; plain data without a key is a compile error.
- **Poses.** `enter {}` is where a node animates in from; `exit {}` mirrors it unless given. Opening cascades, closing is one unit: every node that mounts plays its own `enter`, but when a subtree is removed only its root's `exit` plays, carrying everything inside it; a node's own `exit` plays only when it is itself the node removed (decisions.md owner-2026-10-21).
- **State.** `state x = 0`; add `persist` to keep it across restarts. `state prefs from "prefs.toml" { … }` is a typed, two-way settings file. `let` is derived and read-only. `export` makes a value reachable as `file.name` from other files and from the CLI.
- **Events and time.** `on click`, `on scroll(dy)`, `on show`. `on change x` fires on changes, never at boot or reload; `on change x after 1.2s` debounces. Every service has `ready`, true once it has answered: a handler that names `svc.ready` too runs once the service has answered, so it also acts on the starting value (decisions.md service-ready). `after T while cond` and `every T while cond` are timers that pause when the condition is false. A closed surface's handlers wait and run once for what they missed when it opens, and a change made in the tick that opens it is seen too, so a launcher's `on change view` runs when one key sets `view` and opens it (decisions.md panel-change-closed).
- **Two-way.** `prop: <-> target` binds a widget to `state`, a writable service field or a settings field.
- **Values and plain functions.** Numbers carry their units (`4px`, `40%`, `90deg`, `200ms`, `1.5s`, `5min`, `3h`). Formatting, text and maths are plain functions, never a mini-language in a string: `pct`, `dur`, `num(x, digits: 1)`, `bytes(n)`, `number(text)`, `sin`, `cos`, `atan2`, `sqrt`, `pow`, `pi`, and text's `slice` and `index_of` by character, and `plain(html)` and `links(html)` for what a `markup:` level shows (decisions.md doc-formats); lists join with `+` and fold with `reduce`. docs/reference/functions.md lists them all.
- **Errors, not surprises.** Assigning to a bound prop, an unknown name, and declaring a surface, service, action, token set or `keyframes` name twice in the config are all load errors with a fix. A component, type, enum or `fn` may share its name with another file's; using it from a third file without saying which one (`menu.Row`) is a load error too.

### Learning ladder

Nothing at level N+1 appears in a level-N example.

| Level | You learn | Also taught there | You can build |
| --- | --- | --- | --- |
| 1 | Surfaces, nodes, props, services as live values | `split`, comma shorthands, expressions (`?.`, `??`, operators, calls) | The hello bar in the summary |
| 2 | `$tokens`, `component`, `for`, `when`, `on click` | `on secondary`, `hit:`, `hover` and `pressed` | Workspace dots, tray |
| 3 | `state`, `<->`, `if`, `popup`, `enter` | `=` and `+=`-style assignment, `else`, `exit`, `on scroll(dy)` | Clock with calendar, volume slider |
| 4 | `on change … after`, `after … while`, `persist`, `export`, `list`, `Async` | `let`, `enum`, `match`, `every … while`, `on show`, `id:`, `@reset`, lambdas, `await`, `lock`, `window` | OSD, notifications, launcher, lock screen, password dialog, settings window |
| 5 | `tokens`, spring overrides `~`, `service from dbus`, `pages`, drag and drop, shaders, `file` | `set { }`, `keyframes`/`play`, `canvas`, `type` and `key`, dictionaries `[K: V]`, `slot`, `fn`, a node's `box` and `pointer`, settings files, SVG `#name { }` selectors, `service from file \| dir \| listen \| poll`, `permit exec`, `action` | Control centre, dock, custom services |

"Also taught there" places every construct "You learn" does not name, each at the first level whose build needs it (decisions.md, m5-docs).

### (a) Bar on every monitor, with calendar popup: 83 lines

```
// bar.strand: one instance per monitor; `screen` is in scope
bar Top {
  edge: top; height: 36; margin: $space.2, $space.2, 0
  bg: $surface.alpha(0.72); blur: 24; radius: $radius.lg; shadow: $elevation.md
  font: $font.ui; color: $fg                      // inherited by every child
  split { pad: 0, $space.3                         // centre is truly centred
    start { gap: $space.3
      row { gap: $space.1
        for ws in workspaces.on(screen) { Dot ws } // keyed by ws.id, no max
      }
      text windows.focused?.title ?? "" { color: $fg.muted; max_width: 40%; ellipsis: end }
    }
    center { Clock }
    end { gap: $space.3
      Volume
      if battery.present { Battery }
      for item in tray.items {
        image item.icon { size: 16
          on click     { item.activate() }
          on secondary { item.menu.open() }
        }
      }
    }
  }
}

component Dot(ws: Workspace) {
  box { size: 8; radius: full; bg: $fg.alpha(0.25); hit: grow(6)
    when ws.occupied { bg: $fg.muted }
    when ws.focused  { width: 24; bg: $accent }    // later `when` wins, like CSS
    when ws.urgent   { bg: $error }
    when hover       { bg: $accent.hover }
    when pressed     { scale: 0.9 }
    enter { width: 0; opacity: 0 }                 // exit mirrors enter
    on click { ws.focus() }
  }
}

component Volume {
  row { gap: $space.1
    on scroll(dy) { audio.sink.volume -= dy * 0.05 }
    icon audio.sink.icon { on click { audio.sink.muted = !audio.sink.muted } }
    if hover {                                     // the row's hover, latched while dragging
      slider { width: 90; value: <-> audio.sink.volume
               enter { width: 0; opacity: 0 } }
    }
  }
}

component Battery {
  row { gap: $space.1
    icon battery.icon
    text join(" · ", pct(battery.percent), dur(battery.time_left))
    when battery.percent < 0.15 && !battery.charging { color: $error }
  }
}

component Clock {
  state open = false                               // one per monitor
  text clock.format("%a %d  %H:%M") {              // wakes once a minute
    on click { open = !open }
    popup { open: <-> open; Calendar }             // anchored here; Esc or click-away closes
  }
}

component Calendar {
  state month = clock.today.month_start()
  col { pad: $space.3; gap: $space.2; bg: $surface; radius: $radius.lg; shadow: $elevation.lg
    row { align: center
      button "‹" { on click { month = month.add(months: -1) } }
      text month.format("%B %Y") { grow: 1; align: center }
      button "›" { on click { month = month.add(months: 1) } }
    }
    grid { columns: 7; gap: $space.1
      for d in calendar.days(month) {
        text d.date.format("%e") { width: 28; height: 28; align: center
          when !d.in_month { color: $fg.faint }
          when d.date == clock.today { bg: $accent; color: $on_accent; radius: full }
        }
      }
    }
  }
}
```

### (b) Fuzzy app launcher: 30 lines

```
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

### (c) Notification stack: 37 lines

```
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

### (d) Volume and brightness OSD: 19 lines

```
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

Because `on change` never fires at boot, on a sink switch or on reload, the OSD never pops up when you log in or save a file.

### Escape hatches for complex work

- **Shaders:** `shader "aurora.wgsl" { u_speed: 0.4; u_tint: $accent }`, checked with naga, hot-reloaded. Given children, it draws them: they are the texture the file reads, so a shader can bend, tear or recolour part of a shell.
- **Canvas:** `canvas { draw: (c) => … }` for charts and visualisers, with the same paint API the renderer uses: shapes (`c.rect`, `c.circle`, `c.line`), paths drawn point by point (`c.move`, `c.to`, `c.arc`, `c.close`), text, and fills (non-zero or `evenodd: true`) and strokes. `draw` runs when what it reads changes, never per frame, so time signals are refused in it: the canvas node's own props or a shader animate it.
- **Custom services:** `service ppd from dbus system "net.hadess.PowerProfiles" { profile: text rw = ActiveProfile }`, checked against introspection. Or a Rust crate with `#[service]`.
- **IPC and CLI:** `strand get | set | toggle | watch | call` over a socket and D-Bus (bus name `io.github.jakeb_grant.Strand`, which may change before 1.0). `strand export` asks the running shell over the socket.

## Reactivity and state model

A fine-grained push-pull signal graph (the Leptos/Solid model, glitch-free) runs on a logic thread. When nothing writes, nothing is dirty and no frame callbacks are requested: true idle.

- **Graph.** Clean/check/dirty colouring with equality cut-off, so a change that produces the same value stops there. Nodes are generational ids in a `slotmap`; a stale read returns an error value, never a panic.
- **Three kinds of value.** `state` is writable. `let` and props are lazy derived values. Service fields are writable only where the service marks them `rw`. Assigning to a `let` or a bound prop is a compile error.
- **Keyed collections, no capacities.** `type Pin { app: AppId; label: text }` with `state pins: [Pin] key app = []`. Handlers use `push`, `insert`, `remove_key`, `move`, `update`, and `pins.get(app)` reads one item by its key (`T?`; `pins[i]` stays a position). Services publish diffs (`VecDiff`), and `.filter`, `.map`, `.take`, `.sort_by` update incrementally and keep keys. One value per key is a dictionary, `state last_win: [int: text] = [] persist`: `last_win[ws.id]` reads a `text?`, a handler writes `last_win[ws.id] = id` or `last_win.remove(ws.id)`, and `for e in last_win.entries` walks its entries (`Entry<K, V>`, keyed by `key`) in key order. Neither has a capacity: a config bounds a dictionary by filtering out what has gone (`m = m.filter(e => …)`) and a recency list by `take(n)`, at write time.
- **Async without ceremony.** `apps.search(q)` and `material(image:)` return `Async<T>`: it keeps its previous value, and exposes `.pending` and `.error`. `x ?? fallback` covers both. Using `Async<T>` where `T` is expected is a type error, so you can't forget the loading state.
- **One tick, one diff.** Writes batch into a single prop diff per tick. The render thread owns all springs and never waits on logic.
- **State vs events.** State is latest-value and coalesced per frame. Events such as `on notifications.received(n)` are lossless queues.
- **Handlers** are coroutines that return errors as values. On unmount they are cancelled at their next `await`. `fn`s are pure.
- **Feedback loops.** A static cycle is a load error that names the path. Writes to a service carry a generation tag, so a service echoing your own pending write back is ignored. More than 30 writes per second to one cell from one handler warns and throttles.
- **Persistence and settings.** `persist` stores the value with a hash of its default, so a changed default can be noticed. Settings files are covered under live reload.
- **Who wins.** `strand set` on a `state` or a settings field is an ordinary write; a settings field's lands in its file. For tokens the order is runtime overlay > file > default; a settings field's overlay holds only the writes its read-only file could not take, and wins over the file the same way. When a save is shadowed by an overlay, the reload overlay says so: `accent: file changed but runtime overlay wins [clear]`. Overlays reach `file` outputs and `strand export` too, since they read the same token table.

## Styling, tokens and theming

Tokens are live values in the reactive graph, not constants. Swapping a theme, a wallpaper or a single token springs the colours in OKLab in under 5 ms of work, with no tree rebuild and no reload.

### Token model: three tiers

| Tier | What it holds | Example |
| --- | --- | --- |
| Palette | A typed schema of colour roles: Material 3's system roles 1:1, plus 13 hue roles; its source's own colours ride along (`$palette.mauve`) | `$surface`, `$fg`, `$accent`, `$on_accent`, `$error`, `$outline`, `$green`, `$bright_blue`; in templates `$palette.mauve` |
| Base tokens | Scales and derived roles, written as expressions over the palette | `$space.2`, `$radius.lg`, `$font.ui`, `$motion.spatial`, `$surface.hi: $surface.mix($fg, 8%)` |
| Component tokens | Knobs a component exposes for overriding | `component Toast(n) tokens { radius: $radius.lg }` exposes `$Toast.radius` |

- **Derived tokens stay derived.** `$fg.muted: $fg.alpha(0.65)` re-evaluates when `$fg` changes. Derived tokens form a graph; a cycle is a load error. Results are gamut-mapped.
- **Methods are calls.** A `$` path segment followed by `(` is a method (`alpha`, `mix`, `lighten`, `darken`), so adding methods later never breaks token names. Templates and a `file`'s `text:` also have `.light()` and `.dark()` (the token in that mode), `.red()`, `.green()` and `.blue()` (0–255) and `.opacity()` (0–1); in a prop these are a load error. The format functions `hex()` and `argb()` work in templates and anywhere else.
- **Importers** for Material seed or image, base16/base24, Catppuccin, matugen output and W3C design-token JSON must fill the whole palette schema. One table derives any role they lack.
- **Hue roles.** `$red`, `$orange`, `$yellow`, `$green`, `$cyan`, `$blue`, `$magenta` and `$bright_red`, `$bright_yellow`, `$bright_green`, `$bright_cyan`, `$bright_blue`, `$bright_magenta` are palette roles for what has to stay recognisably coloured (terminal colours, success and warning). A source with hues fills them as given (base16 `08`–`0E`, base24 `12`–`17`, Catppuccin's own red, peach, yellow, green, teal, blue and pink); a source without them (a seed or a wallpaper) gets each canonical hue harmonised toward the accent (at most 15°), at Material tone 80 in dark and 40 in light, brights a step lighter in dark and darker in light. They are fills, not text/background pairs. Their names are palette roots, so a user token named `red` needs `override` like any role.
- **Nothing is lost.** An importer also keeps every colour of its source, under the source's own name and in its order (`$palette.mauve`, `$palette.base0d`), with the palette's name, source and dark flag (`$palette.name`). They are read in templates and `file` text and (decisions.md m6-w2-language) in props, bindings and handlers too: `bg: $palette.mantle ?? $surface` springs with a swap as a role does, and an extra the palette lacks gives `??`'s fallback.
- **Loud overrides.** Redefining a token needs `override`. A misspelt override is an unknown-name error, not a new token. A raw hex colour in a prop is a lint; defaults in settings are exempt.

### Theme file

```
// theme.strand
enum Look { auto, light, dark, wallpaper, mocha }
export state look = auto persist
state prefs from "~/.config/strand/prefs.toml" {
  accent: color = #7aa2f7; wallpaper: path = "~/Pictures/wall.jpg"; compact: bool = false
}
let dark = match look { auto => system.dark, light => false, _ => true }
let scheme: Palette = match look {
  wallpaper => material(image: prefs.wallpaper, variant: tonal_spot, dark: dark)
               ?? material(seed: prefs.accent, dark: dark),   // while quantising, or if missing
  mocha     => import("catppuccin:mocha"),
  _         => material(seed: system.accent ?? prefs.accent, dark: dark, contrast: system.contrast),
}
tokens base {
  space  { 1: 4px; 2: 8px; 3: 12px; 4: 16px }
  radius { sm: 6px; md: 10px; lg: 14px; xl: 20px; full: 999px }
  font   { ui: "Inter" 13px 500; title: "Inter" 18px 600; caption: "Inter" 11px; mono: "JetBrains Mono" 12px }
  motion { spatial: spring(3000, 0.75); effects: spring(1600, 1); bouncy: spring(380, 0.75) }
  elevation {
    md: 0 2px 8px $shadow.alpha(0.25)
    lg: 0 8px 24px $shadow.alpha(0.3), 0 1px 2px $shadow.alpha(0.2)
    xl: 0 16px 48px $shadow.alpha(0.4)
  }
  surface.hi:       $surface.mix($fg, 8%)
  fg.muted:         $fg.alpha(0.65)
  fg.faint:         $fg.alpha(0.35)
  accent.hover:     $accent.mix($on_accent, 8%)
  accent.container: $accent.alpha(0.22)
  border:           oklch(from $surface, l: l + 0.12)
}
tokens compact extends base { override space { 1: 2px; 2: 4px; 3: 8px; 4: 12px } }
use tokens prefs.compact ? compact : base, palette scheme
file "~/.cache/strand/accent.txt" { text: $accent }   // kept in step with every switch
```

**A palette from your own colours.** `palette(from: …, accent: …, surface: …, dark: …)` takes any of the palette's roles as colours or nulls, from anywhere: a literal, a `state`, a `from file`, `dbus` or `poll` service. A role left out or null comes from `from`; without `from`, the one table derives it, as for an import, and with no colours at all the result is null, for `??`. A given role takes the roles it derives with it, so a new `accent` brings a readable `on_accent`, and the contrast guard applies as to any palette. When its colours change it is a swap like any other. It has no format and knows no names: where a source's names meet the roles is a line of the config. An unknown role is a check error, and custom colours belong in `tokens` (decisions.md palette-value). A file of colours is `service colors from file "~/.config/colors.json" { background: color? }` and `palette(from: material(seed: #7aa2f7, dark: true), surface: colors.background)`.

A theme switcher anywhere in your shell is one line: `segmented { options: Look; value: <-> theme.look }`. From a terminal or keybind: `strand set theme.look mocha`.

### How a swap animates

Writing `look`, a portal dark-mode change, a new wallpaper, `strand set` and saving `theme.strand` all take the same path.

1. Dependent tokens re-resolve on the logic thread.
2. Only the palette roots spring, in OKLab. Each frame the render thread re-evaluates the small token graph (about 100 operations), so every derived token stays exact mid-animation. A colour the same change also picks (`bg: dark ? $a : $b`) springs from what was on screen to the moving token, and so do the solid paints of a `canvas` (decisions.md theme-colours): a corner drawn in a bar's colour stays the bar's colour.
3. **Contrast guard.** Text lightness is solved to keep declared text/background pairs at 3:1 or better throughout. Where a light↔dark swap makes that impossible, the surface snapshots its old frame once and crossfades.
4. **What can't interpolate** snaps: fonts snap, shadow lists are padded to equal length, layout lengths snap while paint offsets spring. `reduced_motion` snaps everything.
5. **`file` outputs** re-render from the new targets on the logic thread after the tick's diff is sent, and a writer thread of their own writes them; they never see a spring's in-between values.

### Wallpaper palettes

- `material(image:)` quantises a 128 px downscale off-thread with the [`material-colors`](https://github.com/Aiving/material-colors) crate, cached by content hash.
- Both the wallpaper path and its symlink target are watched, so `swww` or a script replacing the file re-themes live.
- The old palette holds until the new one is ready. The last palette is persisted, so boot never flashes default colours.
- The rest of the desktop gets the same palette through generic outputs; Strand ships no per-app themes or templates. `strand export json` writes the palette as data (name, source, dark, the 62 roles, every resolved token, the source's colours). `strand export base24` writes a base24 scheme, so the community's base16/base24 templates work with no Strand-side upkeep. `strand export --template <file>` fills a text file of any format whose holes are Strand expressions over the theme: `--accent: {{ $accent }};`, `--glow: {{ hex($accent.alpha(0.4), alpha: true) }};`, the light value from a dark theme with `{{ $surface.light() }}`. A literal `{{` is `{{ "{{" }}`; an error carries the template's file, line and caret, and nothing is written. Each writes to stdout, or atomically to `-o <file>`. The CLI reads the running shell over its socket (overlays included), else solves the theme offline, else says "run strand once, or fix the theme".
- A config keeps files in step with every theme switch with the `file` element, allowed at the top level as well as in trees, as the theme file's last line shows: `file "~/.cache/strand/colors.css" { template: "colors.css.tmpl"; run: ["reload-colors"] }` fills a template file beside the config (the command needs `permit exec`), and `text:` takes one expression in place of `template:`: a template expression when it reads only the theme (`text: $accent`, `$surface.light()`), else an ordinary expression in the enclosing scope, like the path and `run:`, so a file can follow a settings slider, a service or `outputs.all` (`file "~/.config/kitty/strand.conf" { text: "font_size " + num(prefs.font) + "\n" }`), and `text: null` leaves the file alone. A file is re-rendered when its text would change, written atomically and only then, at most once per 500 ms, and caught up at boot; it waits while a service it reads has not answered (`ready`), so defaults are never written over a good file; `run` follows 200 ms after the last write, and a `run` that rewrites its own input is held after three rounds. Generated code another program runs escapes outside text with a `fn`. Strand never writes into another program's config directory unless asked, and never overwrites a file it did not write.

### Overrides

Inherited props (`font`, `weight`, `color`) work on any container. To override tokens for a subtree, `set { $surface: $surface.alpha(0.5) }`; on the right-hand side `$surface` means the inherited value, so this is not a cycle. The inspector shows provenance: `bg ← surface.hi ← base ← palette:wallpaper`.

## Layout, animation and input

Flex layout is the default and absolute placement is opt-in; every visual prop springs, and paint-only changes never trigger relayout.

**Layout**

- **Containers** on [taffy](https://github.com/DioxusLabs/taffy) 0.14: `row`, `col`, `stack`, `grid`, `scroll`, `list` (virtualised; `axis: horizontal` a strip, `columns: n` a grid, with one selection and arrows that follow), `split` (start/centre/end with a truly centred middle), `spacer`. Flex props plus `min_*`/`max_*`. `place: absolute` when you really want coordinates.
- **Shrinking.** In a full row or column, children give way by `shrink` (a flex factor, default 1 as in CSS). An `image` or `icon` sized in absolute lengths (`size`, `width` or `height` in px or `ch`, none of them a percentage) defaults to `shrink: 0` instead, as a CSS replaced element keeps its automatic minimum size: a 32 px icon stays 32 px beside a long label that is cut. A percentage size is relative to the container, so that image gives way as any box does; an explicit `shrink:` overrides either default.
- **Container queries.** `when self.width < 300 { … }`, with 4 px hysteresis so it can't flicker, and at most one extra pass per frame.
- **Wrapping.** `wrap: true` on a `row` or `col` runs its children on in another line when one is full (tags, chips, an icon grid that reflows), `gap` between lines too.
- **Scrolling.** `scroll { axis: horizontal }` scrolls sideways (a plain wheel does it), `axis: both` both ways; `snap: true` on a `scroll` or `list` settles a wheel notch, a touchpad's lift and a fling on a child's start, a virtualised list's rows included.
- **Hit testing** uses the rounded shape. `hit: grow(6)` enlarges it for tiny targets. Shadows enlarge the buffer but not the input region. A panel's or OSD's buffer keeps, from its first frame, room on each side for the farthest any shadow, glow or `attach` fillet on it reaches, counting every shadow a node may take (its `when`s', a hover's) and taking a box whose size or place may spring (a `~` on it, a pose, or a size bound or set in a `when`) at any edge of it; that room only grows, until a reload, so a shadow showing or a box springing never resizes the surface. Only a value no `when` names (one branch of `shadow: a ? b : c`, a shadow read from a service) grows it the first time it reaches further, once per config. A bar instead takes the room a shadow lifting past it needs while it shows and gives it back once it settles, so a hover's shadow reaching past a bar resizes it twice (its zone side and its layer follow that room); keep a bar's lifted shadows inside it (decisions.md shadow-buffer). A lock's buffer is its output, whatever it holds: it keeps no room and is never sized by its content, so a shadow inside it is cut at its edge as at any output's edge (decisions.md lock-polish). A window the compositor tiles, maximises or makes fullscreen keeps no room either: its buffer is its box, its compositor's border and gaps are at that edge, and a shadow reaching past it is cut there; floating, it takes the room a popup does (decisions.md window-edge).
- **Cursors.** `cursor: pointer`, `grab`, `grabbing`, `text`, `crosshair`, `ew_resize`, … (the CSS names) on any node; the innermost one under the pointer decides, and a held press keeps its node's. An `input` shows `text` by itself.
- **Focus.** Inputs, lists, buttons, sliders, segmented controls and anything with a `focus:` are focusable: Tab and Shift+Tab move between them, `focus:` is reactive, and `node.focus()` moves focus from a handler. Return or space on a focused node runs its `on activate`, else its `on click`, but space pages a focused `scroll` or `list` as the Page keys do and clicks nothing; a slider's and a segmented's arrows change them. `arrows: focus` on a container moves focus with the arrows by the laid-out boxes. A `scroll` moves from code (`s.scroll_to(y)`, `s.scroll_by(dy)`, `node.reveal()`) and reads back (`s.scroll_y`).
- **Keys.** `on key "ctrl+n", "down" { … }` claims those keys: its handler runs, from the focused node out, the innermost first, and the key's default and every other handler do not; in a `when`, it claims only while that holds. `on key(k)` only observes.
- **Surfaces per monitor and the space they keep.** A bar is on every monitor with `screen` in scope; a `panel` or `osd` is too once its `screens:` is `all` or names monitors (`panel Dock { screens: all; width: screen.width / 2 }`), and a lock is on every monitor by default, as a bar is, each with its own `screen` (`screens: focused` for one; decisions.md lockmon). `exclusive:` on a bar or panel keeps that much space from windows along its edge: `true` its thickness (a bar's default), a length exactly that, `false` none (a panel's default). A panel is placed in what the bars leave of its monitor. One with `width: 100%; height: 100%` covers the whole monitor instead, under the bars or over them by its `layer:`, whatever its `anchor:` says: a wallpaper (`layer: background`), an overview (`layer: overlay`). A percentage is its size in no other form; `strand check` warns and names the length in terms of `screen`.

**Animation**

- **Springs everywhere.** `$motion.spatial` for movement and size, `$motion.effects` for colour and opacity. Override per prop with `~`: `width: 24 ~ $motion.bouncy`, `~ 200ms`, `~ instant`. Retargeting mid-flight keeps velocity, so interrupted animations never jolt. A timed one (`~ 200ms`) whose target is itself moving, such as a theme's colour mid-swap, closes on it and still ends on time.
- **Growth springs.** A panel or OSD anchored to one edge and sized by its content along that edge is anchored to both ends of that edge's axis and lets the compositor size it there: its first configure gives it its output's length (less its margins on that axis, each taken as their mean, so its box stays centred on the output whatever they are), it never asks for one, and it never resizes on that axis, so the compositor never re-centres it, its output known or not (decisions.md centred-surface). Content wider than that length is laid out at it, its texts wrapped, and the height asked for is the wrapped one (decisions.md overlay-narrow). One sized by its content with a `~` on its size also keeps, on the axes its content sizes, the largest size it has had, across sessions under the same config (`$STATE/panel-sizes.json`; a reload that changes the config starts again), so it never resizes to open or close: a compositor may animate every resize (decisions.md kept-size). So does one that a box inside it with such a `~` sizes, however deep: every box down to it is sized by its content too. No surface in view is resized to a guess of texts not shaped yet: it waits for them (decisions.md example-shells). `exclusive: true` and `~ instant` do not keep, and a size written out with a `~` (`height: open ? 200 : 28 ~ 100ms`) still resizes at each change: for a panel that must not, let its content size it and write `size: auto` with a curve (`size: auto ~ $motion.spatial`). A panel, OSD, popup or window sized by its content springs its box from the size it was drawn at to its new one when that content steps (a text grows, a row mounts or leaves with no pose that springs its size), on `$motion.spatial`. What it holds is laid out at the size in flight: the boxes that fill it follow it and clip what they hold, which keeps its layout at rest (a page's rows in its `pages`, a scroll's rows across it), and the edge the surface is anchored to stays put at every scale (a bottom OSD grows up, a centred panel or popup from its centre). Those clips, and the clip any box sets while its own size springs, cut what spills past the box but not the shadow of a box that lies inside it. That shadow is drawn whole at rest, where there is no such clip, so it stays whole while the size springs (a launcher's card keeps its shadow as its list narrows). A box that spills past is cut, its shadow with it. While its box is short of its buffer, the box alone takes the pointer: the margin it has not reached passes it to what is behind. A frame drawn before the compositor's configure at the larger size shows the old box with what it holds kept and cut, and the box springs from there. Growing and shrinking are the same spring, and a step mid-flight retargets it with its velocity. The surface's own `width: auto ~ …`, `height: auto ~ …` or `size: auto ~ …` gives its growth its own curve per axis (`size: auto ~ $motion.bouncy`, `height: auto ~ 200ms`), `~ instant` snaps it and what it holds with it, and reduced motion makes it immediate. A popup open on what grows is anchored to its element where it rests. A window the compositor sizes (tiled, maximised, fullscreen, or given another size than it asked) has no growth spring on that axis: it is laid out at the size it is given.
- **Paint-only props** (`x`, `y`, `scale`, `rotate`, `opacity`) never relayout.
- **Size springs** relayout only the subtree under the nearest size-stable ancestor, on the render thread beside the springs. Reordering uses FLIP, so list items glide to their new slots.
- **Poses.** `enter`/`exit` apply to surfaces, `if` branches, list items and pages. A removed subtree plays `exit`, then unmounts and stops its service subscriptions. The `exit` that plays is the removed root's: what is inside it rides in that pose, drawn as it was, and the `exit` poses of nodes nested in it do not play (a card's chips leave with the card). A nested node's `exit` plays when it is itself removed, its own `if` turning false or its own copy dropped (spec.md 6.4; decisions.md owner-2026-10-21). A surface that closes leaves the same way: by its own `exit`, else by those of the nodes it shows, a notification stack's last card among them, and then it closes (spec.md 6.6; decisions.md panel-exit).

**Input and structure**

- **Events** go to the innermost handler; `propagate()` passes one on. `keyboard: none | on_demand | exclusive` sets focus. `nav: results` routes arrow keys from an input to a list, and `results.next()`, `.prev()`, `.first()`, `.last()`, `.select(i)` and `.activate()` do the same from any handler; `results.selected_index` reads it back, and `selected_index: n` on the list is the row its selection starts on (a picker opening on the theme in use), waited for until its rows reach it. A selected row that leaves leaves the selection at its place, on the row that takes it (decisions.md list-selection). An `input` copies, cuts and pastes through the compositor's clipboard with the usual keys (Ctrl+C, Ctrl+X, Ctrl+V and their Insert and Delete forms, matched on the Latin layout's keys under a non-Latin one); a password copies nothing, and the lock neither copies nor pastes.
- **Drag and drop.** `drag: pin` on the source; `on drop(p: Pin, at: int) { pins.move(p.app, at) }` on the target. Reordering springs by key. Files, apps and text from other programs arrive as typed `Drop` values.
- **Pages.** `pages current: page { page wifi {…}; page bluetooth {…} }` gives directional transitions. Hidden pages unmount, so a Wi-Fi scan stops when you leave that page.
- **Popups** are anchored xdg\_popups that nest, which is how tray menus work. `tooltip: expr` adds a tooltip. `anchor: pointer` opens one where the press that opened it went down: a context menu at the click.
- **Windows** (decisions.md window). `window Settings { open: <-> shown; title: "Settings"; width: 480 … }` is an app's window on `xdg_toplevel`, for what a layer surface is wrong for: a settings window, a picker, anything the user tiles, moves, minimises and finds in a task bar. It is one surface wherever the monitors are, so `screen` is not in scope, and the props that place a layer surface (`screens`, `layer`, `anchor`, `margin`, `attach`, `scrim`, `keyboard`) are load errors on it: the compositor places, stacks and focuses it. Its `title` is its name and its `app_id` `strand-<Name>` while unset, so window rules match it as they match a panel's namespace. The compositor decides its size: `width` and `height` (its content's while unset, with a growth spring) are what it asks for, `min_*`/`max_*` the sizes it takes, and a tiling or maximised configure lays it out at the size given, never asking for another. `decorations: server` (the default) asks for the compositor's title bar and borders through `xdg-decoration`; `none`, or a compositor that will not draw them, leaves the config to draw its own, which `w.decorated` tells (`id: w` on it names it). `w.focused`, `w.maximized`, `w.fullscreen` and `w.tiled` follow the compositor; `w.move()` and `w.resize(edge)` from the press still held start an interactive move or resize, and `w.minimize()`, `w.maximize()`, `w.fullscreen()` and `w.close()` ask the rest, named as a `windows` service window's actions are. The compositor's close writes its two-way `open` false (Escape and focus loss leave a window open; `strand check` warns on a window whose `open` is one-way or unset, whose close would do nothing), a popup in it nests in the window, and a reload keeps it open with what the compositor said of it. What the compositor says of it (its size, tiled, maximised, fullscreen, focused, decorated) is kept for a glitch report and replayed, and `strand report` lists it; the guide's level 4 builds a settings window and says when a panel fits better.
- **Lock screen** on `ext-session-lock`. Authentication runs in a small forked PAM helper using the `strand` PAM service, or `login` with a one-time warning when `/etc/pam.d/strand` is missing. While the lock is shown PAM's conversation runs, and its texts and prompts reach the lock as PAM says them (`auth.message`, `auth.prompt`), so a fingerprint module ahead of the password works: "Place your finger" shows, a finger unlocks, and a typed password waits for PAM to ask for it. Once the reader gives up and PAM asks for the password, waking the lock (a key or the pointer on it) has the reader listen again. The lock shows on every monitor, a monitor plugged in while locked included, each with its own `screen`; its `state` is one for all of them, so there is one password field however many monitors show it: keys go to whichever monitor's lock the compositor gives them, and moving the pointer or the keys to another monitor carries on the same password, in the field they were typing into (decisions.md oi-lock). `screens: focused` keeps the lock on the focused monitor only, with a plain background in the lock's colour on the others (decisions.md lockmon). The lock is exempt from reload and fails closed: if anything faults, a built-in password field appears; a fault in one monitor's lock alone shows that plain background there while the others carry on, and never the desktop. Each monitor's lock waits at most a tenth of a second for its text before its first frame, however long the other monitors take to draw, since a compositor may show its own dead-lock screen on a monitor that has no lock surface a second after the lock was asked for (Hyprland does); text that comes later shows a frame later (decisions.md lock-4k). A lock that animates a large area is drawn on the GPU like any surface, after its first frame, which the CPU always draws, and never waits for the GPU. A GPU that fails under it, or the built-in field appearing, moves that monitor's lock back to the CPU until the unlock. A GPU that stalls (two seconds without an answer) moves every monitor's, and no lock goes to it again until it answers. It is given two seconds because moving a monitor's lock leaves it a moment with no lock surface, which costs more than waiting for a GPU that is only slow (decisions.md lock-4k). Each move keeps the session locked, the keyboard and what was typed (decisions.md lock-gpu), but keys typed while the monitor has no lock surface, until its new one's first frame, are lost (decisions.md lock-int). Moving to the GPU holds the lock's animation, so it goes on from its last CPU frame rather than jumping over the time the hand-off took, up to those two seconds. A lock's still of the desktop (`thumbnail screen`) is the desktop at rest: before it is taken, Strand's own surfaces settle, so a panel that was leaving (a launcher whose Lock folds it away as it asks for the lock) has gone, and a fade, spring or pose on the others is at its end, while clocks, loops and a caret's blink are where they were, the lock's own surfaces are never touched, and windows are as the compositor drew them. It waits only until those frames are drawn and committed (presented, for one the GPU draws) and the compositor has them, not for the next refresh, up to 25 ms (`LOCK_SETTLE_CAP`), and not at all when nothing of Strand's is moving; a lock whose `open` turns false again meanwhile is asked for all the same, as one is once it opens, and only the password ends it (decisions.md lock-int). The lock plays its way out before the session unlocks (decisions.md lock-polish): once its password is accepted, it closes as a popup does, its content leaving with its `exit` poses on the lock's surfaces. The lock's own `exit { }` carries all of it. Without one, each node at the top of its content plays its own (a blurred copy of the desktop's still fading off it), and under a node that has none the first nodes down that have one play theirs, as their `enter` played (an island in the full-screen column that places it, shrinking back up into the bar). What has no `exit` stays drawn as it was (the still itself, the column), so the last frame can be the desktop as it is. The session unlocks when the exits have played: once each monitor's lock has drawn the exit's end (what has an `exit` gone, what has none as it was) in a frame of its own and the compositor has shown it, waiting for a slower monitor, up to a second in all, so the next thing on screen is the desktop. From the exit's end until the unlock the lock draws nothing new: anything that makes it draw again (a new size, a renewed surface, a redraw in full) draws that end again, never its own background alone (decisions.md lock-int). The lock's `open`, and the state it is bound to, turns false as the password is accepted, when the exit starts, not when the session unlocks up to a second later; nothing else closes a lock (Escape, click-away and focus loss, which close a panel bound two-way, leave it and its state alone), and the unlock writes it false again, so a request for the lock lost as it played out never stops the next one from locking (decisions.md lock-int). The unlock waits at most a second from the password (`LOCK_EXIT_CAP`, held by the code that sends it), so a stalled frame, a pose that never settles or a last frame the compositor never shows cannot keep anyone out; meanwhile the session stays locked and keys and clicks on it go nowhere, never to `auth` and never shown. A GPU renewal while it plays out (a failed frame, a lost device, the GPU thread ending, or a stall whose two seconds began more than a second before the exit; one that begins in the exit outlasts the exit's one) ends that monitor's exit there (its new surface has nothing left to play), so the unlock can come at the renewal, sooner than the exit would have, though never before it and never with the desktop shown first (decisions.md lock-int, lock-4k). A lock with nothing to play unlocks at once, as does the built-in field and a lock whose `open` is one-way (nothing closes it). Asked for again while it plays out, the lock stays locked and asks for the password again; a monitor plugged in meanwhile shows the lock's colour; a reload waits for the unlock; the compositor ending the lock meanwhile is answered as at any other time, with a new lock that asks for the password again (the built-in field), since the compositor may keep the session locked (decisions.md lock-int). Each lock mounts its content anew, so its `enter` poses play every time it locks.
- **Admin passwords and the login screen** (decisions.md services-round). The same language writes the two other places a password is typed. `polkit` is Strand's own polkit authentication agent: while a config reads it, Strand registers with polkit as its session's agent, and a program asking for something that needs a password (`pkexec`, a settings page) becomes `polkit.request` (what it is for, whose password, the prompt as PAM says it), answered by `polkit.respond(pw)`, dismissed by `polkit.cancel()`, another administrator picked by `polkit.choose(user)`; requests that arrive together wait their turn. The password goes to polkit's own `polkit-agent-helper-1`, which runs PAM and answers polkit itself, so Strand never checks it and holds no privilege. A session another agent already serves (a desktop's own) is left to it: `polkit.available` is false and `polkit.error` says so, and Strand registers when polkit says its agents changed. An answer goes only to the request whose question the user saw (one typed for a request that went meanwhile is dropped), the dialog shows the command a request would run (`polkit.request.command`), and Strand uses only a helper root owns (a setuid program, or polkit's socket for it), so it never registers to fail every request. `greetd` is a greeter: run by greetd, `greetd.login(user)`, `greetd.submit(answer)` and `greetd.start(["sway"])` log a user in, greetd's questions arriving as `greetd.prompt`, and Strand exits once greetd takes the session; it answers only a greetd socket served by root (or by its own user, who could read its memory anyway), and no program it starts inherits `GREETD_SOCK`. An answer typed before a question goes only to a secret one. The service's own copy of each answer is wiped once sent (the field it was typed into holds it as text until the config clears it), and like the lock's `auth` they are never recorded, reported or sent over `strand call`; while the dialog or the login screen shows, nothing of the shell is recorded and a glitch report is refused, as under a lock. The config is trusted code and sees what is typed into it: pass a password only to `auth.submit`, `polkit.respond`, `greetd.submit`, a Wi-Fi network's `connect_with`, `network.join`'s `password` or a Bluetooth pairing request's `respond` (decisions.md oi-lock, wifi-forget, bt-agent), never into a declared action's arguments, which every user can read in the process list. `strand check` warns where a typed password flows into anything that shows, keeps or sends it (a text, an exported or persisted state, a settings file, a command, another service's action), through `let`s, states, components and `fn`s; its length and whether it is empty are free to show (`check::secret_flow`, decisions.md oi-lock).

## Motion and visual effects

The effects below are built-in props and nodes. Almost all of them run on the CPU within the memory budget, and a shell that uses none pays nothing, because nothing runs unless you write it. Seven heavy effects ship as bundled GPU shaders that start only when used.

This catalogue comes from a survey of popular Quickshell shells (end-4, caelestia, DankMaterialShell, noctalia), Hyprland and KWin decorations, pleamar, Material 3 Expressive and Apple's Liquid Glass. Costs are from a vello\_cpu 0.3 microbenchmark: "trivial" is under 0.1 ms per frame for a 300×40 px region, "ok" is under 0.5 ms.

### Shape and geometry

| Primitive | Syntax | Cost |
| --- | --- | --- |
| Per-corner radii, squircle corners | `radius: 14, 14, 0, 0; corners: squircle` | Trivial |
| Concave fillets, so a panel grows out of the bar or screen edge | `attach: top` on a popup or panel | Trivial |
| Shape library with morphing: `rect`, `circle`, `pill`, Material 3's `cookie`, `clover`, `burst`, `flower`, `sunny`, `gem` and `heart`, and the polygons `triangle`, `pentagon`, `hexagon` (none draws another exactly; `rect`, `circle` and `pill` let a morph start or end at a plain box) | `shape: cookie` → `when loading { shape: burst }`; morphs by spring | Trivial |
| Stroke styles: dash, trim, caps, wavy | `stroke: 3, $accent { trim: 0, progress; wave: 2, 18px; cap: round }` | Trivial |
| Arc and ring gauges | `arc { value: cpu.usage; sweep: 270deg; stroke: 4, $accent }` | Trivial |
| Goo merge (metaballs): children melt together | `merge 10 { … }` around siblings | Ok, via marching squares |

### Paint and light

| Primitive | Syntax | Cost |
| --- | --- | --- |
| Linear, radial and conic gradients; banding removed by automatic dithering | `bg: linear(45deg, $accent, $tertiary)`, `conic(from: 90deg, …)` | Trivial |
| Gradient borders with animated angle; multiple outlines | `border: 2, conic(from: t * 60deg, $accent, $secondary, $accent)` | Trivial; only the ring repaints |
| Glow on boxes, text and icons | `glow: 12, $accent.alpha(0.6)` | Ok; cached as 9-slice or pixmap |
| Inner shadow and rim light (lit top edge) | `inner_shadow: 0 2px 6px $shadow; rim: top, $fg.alpha(0.15)` | Ok; cached |
| Grain, over the node's own pixels, clipped to its shape: its background and the pixels that fill its box (a raster source of its own, as a thumbnail's or a graph's, a shader's pass, a canvas's drawing, an image, an icon); its border, stroke, rim, a widget's parts (a meter's fill, an arc's ring), its text and its children lie over it. Under a `filter:`, which draws the node and its subtree as one, it lies over what the filter draws, so a blur never blurs it away | `grain: 0.04` | Moves at 12 fps, static only under `reduced_motion`: on a large node a repaint of its area 12 times a second, and a pixmap of its size beside its own; a blur under it is not drawn again for it |
| Text effects: outline, gradient fill, per-letter animation | `text_stroke: 1, $bg; fill: linear(…)`; `text "hi" { letters { y: 2 * wave(1s, phase: index * 0.1) } }` | Trivial–ok |
| Scrim and dim behind popups | `scrim: $shadow.alpha(0.3)` on a popup or panel | Single-pixel buffer, free |

### Filters and compositing

| Primitive | Syntax | Cost |
| --- | --- | --- |
| Colour filters on any subtree or image | `filter: grayscale(1)`, `saturate(1.3)`, `hue(30deg)`, `brightness(0.9)`, `tint($accent)` | Trivial–ok; Strand implements these itself, since vello's versions are unimplemented |
| Blend modes | `blend: screen \| add \| multiply \| overlay \| difference` | Ok |
| Masks: edge fades, radial reveals, shape masks | `mask: fade(bottom, 24)`, `mask: radial(…)`, `mask: shape(cookie)` | Trivial–ok |
| Blur over your own content | `backdrop: blur(16)` inside a surface | Ok; drawn once at quarter scale and kept while what is behind it stays; on a surface the GPU draws, drawn in its frame at the same scale, so it looks the same on either |
| Blur behind the surface | `blur: 24` | Free; the compositor does it. A box fading out gives its blur up as the fade starts |

Tuning the compositor's blur (saturation, noise, vibrancy) belongs to the compositor; `strand compositor-rules` prints matching Hyprland rules.

**A blur is drawn once, at reduced scale.** A `filter: blur(r)` blurs the node's own pixels, so `r` is in the node's own logical pixels and grows and shrinks with its `scale` and its ancestors' (a filter is drawn before a transform, as in CSS): an image drawn at an eighth under `blur(4)` and `scale: 8` is as blurred as one drawn whole under `blur(32)`. A `backdrop: blur(r)` blurs what is behind the node, which the node's transform does not scale, so its `r` is the surface's logical pixels. A filter blur of 8 device pixels or more is drawn at half size, from 32 at a quarter and from 64 at an eighth, blurred there and scaled back up, its colour functions in either order (`blur(36), brightness(0.7)` as `brightness(0.7), blur(36)`); it stays at full size, its first frame costing what a full-size blur does, under a `mosaic` and when what follows the blur changes its alpha, as a `glow:` and a `text_stroke:` do, because the scaling up would soften the cells or the edge that reshaping makes. A backdrop blur is drawn at a quarter (half or full under 8 or 2 device pixels, an eighth from 64), with what is behind it going on past the surface's edge. What a filter blur holds goes on past the surface's edge too: the part the edge cuts off is unseen, not absent, so a full-screen still under `blur(36)` stays blurred out to the screen's edges rather than fading to what is under it (decisions.md lock-int). Either is drawn in the frame that first shows it, so no frame shows unblurred what asks for a blur, and kept at its reduction while what it blurs is unchanged, scaled up where it is drawn, so later frames build nothing and a large blur takes a sixteenth of its full size's memory or less: a full-screen still under `blur(36), brightness(0.6)` costs a laptop's CPU about 4 ms at 1920 × 1200 and 12 ms at 3840 × 2160 at scale 1.5, once, where it took 1.7 s at full size, a large blur's and colour function's rows split among the raster's helper threads (decisions.md blur-ready). The GPU draws a backdrop blur in its frames at the CPU's scale and a filter blur from the CPU's pixels, uploaded at their reduction and scaled up as the CPU does, so a surface promoted mid-animation keeps its look. A box that draws only its plain rounded background in one colour under `filter: blur` and nothing else, a soft shadow drawn as a blurred box, is drawn as the blurred rounded rect a `shadow:` is, at any size its springs give it (decisions.md lock-blur).

### Motion and time

| Primitive | Syntax | Cost |
| --- | --- | --- |
| Springs, poses, FLIP | `width: 24 ~ $motion.bouncy`, `enter { … }`, `exit { … }`; FLIP needs none | — |
| Named curves and cubic béziers | `~ ease(out_back, 300ms)`, `~ bezier(0.05, 0.9, 0.1, 1.05)` | — |
| Pose presets | `enter: popin(0.8) \| slide(top) \| slidefade \| fade` | — |
| Time signals | `wave(1.6s)`, `t`, `noise(x)` | Only that node repaints, only while visible |
| Keyframes | `keyframes shake { … }` + `play shake` | — |
| Stagger | `stagger: 30ms` on a container | — |
| Shared-element morph across surfaces, so the bar's media pill becomes the media panel | `morph: "media"` on both nodes | Ok |
| Rolling numbers | `text pct(level) { roll: true }` | Trivial |
| Jelly and squash while dragging (vector content) | `jelly: 0.4` | Trivial |
| Pointer parallax and tilt | `parallax: 6px`; `tilt: 8deg` | Parallax trivial; true 3D tilt is GPU |

`stagger` delays each child's `enter` this much after the one before, and it numbers only the children that have an `enter` (a pose block that sets something, or a preset), in child order, among those that start entering together: mounted into a surface already shown, or coming on screen with their surface's first frame. A child with no `enter` plays nothing, so it is drawn at rest at once and takes no turn: under `stagger: 30ms`, a plain header followed by three tiles with `enter: popin(0.8)` shows the header at once and starts the tiles at 0, 30 and 60 ms.

### Generative, data-driven and media

| Primitive | Syntax | Cost |
| --- | --- | --- |
| Built-in effects | `effect lightning \| sparks \| shimmer \| ripple \| aurora { … }` with a few named knobs | Trivial–ok on CPU; aurora is GPU |
| Particles | `particles { rate: 20; life: 1.2s; sprite: dot(3); glow: 6 }` | Under 1,000: CPU sprite blits; above: GPU |
| Transition masks | `transition: wipe(left) \| disc \| dissolve \| pixelate` on `if`, `pages` and image swaps | Ok |
| Audio spectrum | `spectrum audio.sink { bars: 48; smooth: 0.6; style: mirror }` (FFT on the audio thread) | Ok; stops when audio is silent |
| Graphs and sparklines with built-in history | `graph cpu.usage { history: 60s; fill: linear(180deg, $accent.alpha(0.4), $accent.alpha(0)) }`; `graph [cpu.usage, memory.usage] { style: steps; color: $accent, $tertiary }`; `graph memory.used { range: 0, auto; style: bars }` | Trivial; only the new column repaints (a fill whose colours change across the width redraws the graph whole each column); its history outlives the graph |
| Wavy media progress that flattens when paused | `meter media.position { wave: media.playing ? 3 : 0 }` | Trivial |
| Animated GIF, APNG, WebP | `image "spin.gif"` | Frames streamed, not cached whole |
| Lottie | `lottie "loader.json" { speed: 1 }` via the velato crate | Varies by file |
| SVG with bindable layers | `svg "icon.svg" { #needle { rotate: level * 270deg } }` | Trivial |
| Blurred album art backdrop | `image media.art { fit: cover; filter: blur(30) }` | Ok; drawn once at reduced scale and cached |
| Live window thumbnails | `thumbnail w` via ext-image-copy-capture | Ok |
| Screen stills | `thumbnail screen`: one frame of a monitor each time it is shown (ext-image-copy-capture's output source, else wlr-screencopy), taken before the surface showing it appears; inside a `lock`, the still from just before the lock, Strand's own surfaces at rest | Ok; nothing after the frame. A thumbnail shown in a surface already on screen is taken then, and a monitor plugged in while locked has no still: its thumbnail draws nothing over the lock's own background and reads `blank`, so a config can style that monitor its own way (decisions.md lockmon, oi-lock). A still is taken at 1280×720 at most and let go 2 s after; a lock's is taken at its screen's own size, so a lock that plays its way out to its still ends on the desktop as it was, pixel for pixel, and is let go when the lock ends (decisions.md lock-int); a lock's shows the desktop as it was to whoever is at the locked machine, and the lock request waits up to 500 ms for it (decisions.md lockmon review); the lock's first frame already shows it, so a lock can open on the desktop exactly as it was and change from there, and waits no longer for it (decisions.md lock-polish) |

**A graph's history outlives the graph.** `graph X { history: D }` shows the last D of X as soon as it mounts, so a graph in a popup, a panel or an `if` that only shows when an island opens does not start over each time it does. The history lives with the data, not the graph: when X exists at file scope (a service field, a builtin's or the config's own, or an expression over service fields, file-level `let`s, `state`s and settings, and constants), the running shell keeps it once per expression, however many graphs show it, for the longest `history` any graph of the loaded config asks of it (60 s when unset), in memory only. While no visible reader holds a service such a graph reads, what the service does depends on how it gets its values. One that samples on a clock (`cpu`, `memory`, `disk`, `network`'s byte rates `rx` and `tx`, a `from poll` service) keeps sampling at a coarser period, a twentieth of that history and at least 2 s, and never faster than it samples while shown; the graph draws each such sample as a line from the one before across the period it could have changed in, since all that is known is that it changed somewhere in there. One that reports its changes as they happen (`battery`, `audio`, a `from file` or `from dbus` service, and most others) just keeps running, and each change is drawn as a step at the moment it came; `network`, which samples its rates on a clock, is drawn as a clock-sampled one throughout while kept (decisions.md services-round). A stream that runs only while watched (a Wi-Fi scan, audio levels) and a value that changes only while shown (`system.uptime`, `media.position`, the keyboard's lights) record nothing while hidden, and the graph holds the last value it had. Shown, a service samples at its own rate again, one value per column, `smooth` as before, and only new columns repaint. Time the machine was asleep is a gap in the graph, not a line across it. A config with no such graph keeps nothing and wakes nothing while hidden, and a reload that removes the last graph of a value frees its store and lets its services go (decisions.md history). A value tied to a list item, a component's parameter or `let`, an element's state or the animation clock (`wave`, `noise`) exists only while mounted, so its graph shows what came since it mounted, as does a graph whose `history` is not a constant (a literal, or a file-level `let` of one).

**One `range` for every gauge, and a graph's styles and series.** A `slider`, `meter`, `arc` and `graph` read their value against one `range`, its two ends: `range: 0, 100` draws 0 empty (a graph's bottom) and 100 full, a value past an end is drawn at that end, and a slider dragged writes values between them, so with `state percent = 50`, `slider { value: <-> percent; range: 0, 100 }` needs no arithmetic either way. Unset it is 0 to 1. A `slider` or `meter` laid out taller than wide runs upward, its value growing from the bottom, with no orientation prop; a slider's `step: 5` moves a drag in whole steps of its range's units. A slider's shape is three props, where a meter's is its box: `track_width: 8` is its track's thickness, `knob: 20` its knob's size (`knob: 0` draws none, the filled part then reaching the track's ends) and `radius:` its track's ends, a pill's unless written, so `slider { value: <-> v; track_width: 8; radius: 2; knob: 0 }` is a square-cornered bar; its `width` and `height` are its box, what the pointer takes hold of. An `arc`'s line is its `stroke:` (`arc { value: cpu.usage; sweep: 270deg; stroke: 4, $accent }`), and its `width` is its box's, as every node's. An end that is not a number yet (a field not known) leaves the range as it last was, and a slider dragged then writes nothing. A `meter`, `arc` or `graph` may follow what it shows instead: `range: auto` reaches from 0 past every value shown, `range: 0, auto` keeps its bottom and `range: auto, 100` its top. The distance from an auto end to the other end (to 0 when both are auto) is a step on the 1, 2, 5 ladder (…, 50, 100, 200, 500, …). The auto end grows at once when a value passes it, and narrows only once the values shown fit four fifths of a smaller step, so it does not jitter column by column. It goes back to its default once no value shown reaches past the other end. What a graph shows is its columns; what a meter or an arc shows is the values it was set to in the last minute (not a spring's places on the way, whose overshoot would widen it). A graph's `style` is `line` (the default), `steps` (each value flat across its column, on whole pixels, with square risers) or `bars` (one bar per column, `line_width` wide, 2 px unset, and `gap` apart, 1 px unset, painted with `fill` if it has one and with the line's colour otherwise). `line_width` is a line's width (1.5 px unset). Its `fill` is any paint, painted over the graph's box and shown under the line: `fill: linear(180deg, $accent.alpha(0.4), $accent.alpha(0))` fades from the box's top to nothing at its bottom. A list value is several series in one graph, `graph cpu.cores` or `graph [cpu.usage, memory.usage]`, each sampled, eased and kept on its own, drawn over one another against one range, the first at the back; `color` and `fill` take a list too, one per series in turn, and one colour serves them all. Each item is kept by its place in the list, as a store of its own (so a list of 32 keeps up to 32 stores); an item a shorter list dropped is a gap from then, freed once that gap is a `history` old. A stacked graph is the sums written out: for two values `a` and `b`, `graph [a + b, a]`. A graph's columns are whole periods of the boot clock (its `history` over its columns), not counted from the frame that first drew it, each the value at its period's start: a kept value's as kept, timed when it changed, and any other's as the frames that painted it saw it. So two shells drawing the same values at different moments, the live one and a glitch report's replay, put each value in the same column (a value no history keeps can land a column apart only when it changed within a frame before a column's start). Its value does not spring, since `smooth` already eases it and a column is its value at its tick. Every style keeps "only the new column repaints"; a fill whose colours change across the box (a gradient at an angle, a radial or conic one) cannot move with the columns, so that graph is drawn whole each column, and between columns, as any graph, it draws only its newest (decisions.md graph-follow).

### Bundled GPU effects

These 7 use the GPU only while visible (the device itself is kept for the session when one exists, see Paint below): bloom, liquid-glass refraction (dispersion, fresnel rim, pointer specular), particles above 1,000, true 3D perspective, raster wobble, CRT and chromatic aberration, and aurora and noise fields. A large backdrop blur is not one of them: it is drawn at the CPU's scale by whichever backend draws its surface, so the two look the same (decisions.md lock-blur). Your own `.wgsl` shaders use the same path, and a noise field is one of them, spelled like the aurora as a `shader` node: `shader "noise.wgsl" { … }`. Five, which have no node or prop of their own, are spelled as values of existing props: `filter: bloom(r)`, `filter: crt()`, `filter: chromatic(px)`, `filter: wobble(amp)` and `backdrop: glass()`. Without a usable GPU each falls back to a CPU version (particles cap at 1,000, tilt stays 2D, bloom becomes glow, glass becomes blur and tint) or, for the shader-only ones, draws the node unfiltered.

**Left out of v1:** video wallpapers (use mpvpaper or the compositor), Rive, wallpaper subject separation (depth masks) and mesh-warp minimise effects.

### What a rice looks like

```
component Now {
  row { radius: full; corners: squircle; bg: $surface.alpha(0.7); blur: 24
        border: 1.5, conic(from: t * 40deg, $accent, $tertiary, $accent)
        morph: "media"                                  // grows into the media panel
    image media.art { size: 28; shape: cookie; rotate: media.playing ? t * 20deg : 0 }
    spectrum audio.sink { bars: 24; width: 72; color: $accent; style: mirror }
    when media.playing { glow: 10 * wave(2s), $accent.alpha(0.4) }
  }
}
```

Nine lines give a squircle pill with a slowly rotating gradient border, a spinning cookie-shaped album cover, a live spectrum and a breathing glow. Only the pill's own pixels repaint; when the music stops, the cover, spectrum and glow go still, and only the turning border's ring repaints.

### Runtime changes these need

All seven are built.

1. **Effect layers in the scene IR.** A tagged group (filter, blend, mask, colour matrix, shader) whose dirty area grows by the effect's reach. Each backend lowers it its own way, so the GPU path is never asked for masks it can't do.
2. **Cached offscreen groups.** Text glows, filtered subtrees and glass sources render once and redraw only when children change; about 32 MB, freed when idle (unused for 30 s, so a launcher or popup opened again draws its first frame from what it cached).
3. **CPU raster nodes** for particle sprites, goo fields, grain and dithering, avoiding the per-path overhead that dominates large particle counts.
4. **Per-node clocks with frame caps.** GIFs at their own rate, grain at 12 fps, shimmer at 30, a focused input's caret once per 600 ms blink for 10 s after its last key, everything else at refresh. The frame loop stops when every clock is idle.
5. **Rectangle clips for damage** (`push_clip_rect`), which cut a 600×500 blur from 8.2 ms to 0.31 ms under a clock-sized damage rect.
6. **Single-threaded vello\_cpu contexts**, because its filters panic when rendering multi-threaded. A large paint spreads its cells over a few threads instead, each with contexts of its own, started for the paint and joined before it returns (decisions.md perf-cpu-raster).
7. **`reduced_motion`** turns off loops, time signals and effects; springs snap, and a caret does not blink.

## Rendering, performance and memory budget

Render still surfaces on the CPU into shared memory with exact damage, and draw whatever animates a large area on the GPU whenever a device exists. A two-monitor bar's own memory is about 41 MB with the GPU cold, a clock tick repaints at most 2,000 px², and an idle shell does zero work.

![Runtime architecture: every change flows through one graph; the renderer never waits](images/architecture.png)

File saves and system changes enter at the top and become writes into the reactive core. The render thread receives one diff per tick and owns every spring, so a slow handler never drops a frame.

**Stack**

- **Wayland:** [smithay-client-toolkit](https://github.com/Smithay/client-toolkit) 0.21 plus `wayland-protocols` 0.32 for fractional scale, viewporter, single-pixel buffers, alpha modifier and background effect.
- **Text:** parley 0.11 shapes on a worker thread; swash rasterises into LRU glyph atlases, one per output scale. Mixed-DPI setups stay sharp. An emoji keeps the colours its font gives it, whether as bitmaps (CBDT, sbix) or as layers (COLR, versions 0 and 1): `color:` and `fill:` do not tint it, and it fades with its text and with the alpha of its `color:` (decisions.md emoji-color).
- **Paint:** our own scene IR feeds two backends. [vello\_cpu](https://github.com/linebender/vello) into `wl_shm` is the default. vello\_gpu on wgpu 30 handles shaders and any surface animating a large area: when a device exists, a surface switches to the GPU at the first large frame (0.2 Mpx) of an animation, springs included (a morph, a panel opening, a scroll, a theme crossfade), or at the third in a row of a clock, so that frame follows a still one and the backends' antialiasing difference is lost in the motion. It stays on the GPU for the rest of its life, and a promoted surface that draws nothing takes no wakeup and no frame, as quiet as a CPU one. Only a failure takes it back: a frame that cannot be drawn, or a lost device. Going back on purpose would destroy a live swapchain, and on Hyprland that can freeze the surface for good (decisions.md gpu-stay). A bar that never animates a large area never leaves the CPU, so its clock stays cheap. The device is created as the shell starts, off the frame path, with its pipelines built, and kept for the session, so an animation never waits for it; one that fails for a reason that may pass is started again once, 30 s later. A presented surface whose size changes waits for the compositor's configure at the new size, as a CPU one does, so a frame is never drawn into the old size. It is asked for only where one can exist: a DRM render node (`/dev/dri/renderD*`), or a software adapter accepted for tests. A machine with neither, or whose only adapter is refused (none found, or only a software one), never builds a Vulkan instance or asks again, and its memory and wakeups are as without the GPU backend. The Vulkan loader is kept from loading drivers that cannot drive a GPU here (lavapipe, and hardware drivers of vendors with no render node), and the low-power adapter is preferred, so a hybrid laptop's discrete GPU is not held awake for the session (decisions.md gpu-first). A promoted surface presents through the WSI; it is read back into `wl_shm` only where the compositor cannot take the GPU's buffers. A lock surface is promoted as any surface is, after its first frame, which the CPU always draws so the session locks as fast as without a GPU, and is never read back: where it cannot be presented it stays on the CPU, since a lock gains nothing from frames copied back. Its frames never wait on the GPU: a GPU thread that answers nothing for two seconds while a lock waits on it (decisions.md lock-4k) moves every monitor's lock to new surfaces drawn on the CPU, and no lock goes to it until it answers; a frame that fails or a lost device moves that monitor's, and the GPU thread ending moves every lock it held, each for the rest of that lock, with the session locked throughout (decisions.md lock-gpu). The GPU backend is in every build; when no device starts (no Vulkan driver, a lost device), Strand stays on the CPU, bundled GPU effects use their CPU versions, and a `shader` node draws nothing while the inspector and `strand report` say why. After 3 lost devices (a hang, a reset or a panic) in one process the GPU stays off until Strand restarts: no device is created and nothing is promoted, the CPU draws everything it can, `shader` nodes draw nothing, and one warning and `strand watch` notice say so.
- **Images** decode at drawn size into a 32 MB LRU. An `image` that replaces another waits for its decode, up to a second, while the old one stays: one whose source changes under `transition:`, or one that enters over an `image` leaving beside it in the same parent (`for f in [file] key f { image f { enter { opacity: 0 }; exit { opacity: 0 } } }`). One that replaces nothing waits for nothing (decisions.md example-shells). mimalloc as allocator. GPU crates stay cold unless used; LSP and tree-sitter live in a separate `strand-dev` binary.

**Compositor-animated poses.** Surface-level fades and scales cost no repaint: opacity via `wp_alpha_modifier_v1`, scale via viewporter, small moves via layer-shell margins, except on Hyprland, which animates every margin change of a layer surface itself: there a surface's moves (and scales) are painted, with room kept in its buffer from its first frame for its own moves (its `enter` and `exit` poses, a `slide` by its size and a percentage of it, and every `x` and `y` it has or a `when` may give it), and only its fades go to the compositor (decisions.md m4-surface-w2). So it is on a surface the GPU draws, on every compositor: its moves and scales are in its frames, its fade is the compositor's (decisions.md example-shells). Without those protocols, Strand repaints instead. The animation a compositor plays as a layer surface appears and goes (Hyprland's layer fades) no client can turn off: `strand compositor-rules` prints the Hyprland rule that does, for every `strand-` surface, first among its rules, and Strand keeps no surface mapped to avoid it (decisions.md compositor-motion).

**Damage and pacing**

- Up to 8 dirty rectangles per frame, a 2–3 buffer shm pool with buffer age, `damage_buffer` and `set_opaque_region`.
- GPU frames send full damage until wgpu's [`present_with_damage` PR #10152](https://github.com/gfx-rs/wgpu/pull/10152) lands. That's acceptable because only a surface that animated a large area runs on the GPU; such a surface's later small frames cost the compositor a full recomposite, the price of staying there (decisions.md gpu-stay).
- Frame callbacks are requested only while something is dirty or a spring is unsettled. Timing comes from `wp_presentation` feedback, so frames lock to the real refresh rate, not a free-running clock. Where only size springs move, `strand run` also skips the frames they cannot show: the next is the first where a spring has moved a quarter of a logical pixel or settles, at most 250 ms on, so a small element that never stops moving costs what it changes, and a spring that moves that far each frame keeps its refresh (decisions.md wave-cost). Eval's builds draw every frame, for its checks to read.
- An animated frame's work targets well under a 120 Hz frame (8.3 ms, at p95 and at worst) at scale 1 and 1.5; caches and memory may grow for it, bounded, and an idle shell still does zero work. `strand-render`'s animation bench (`tests/anim_bench.rs`, docs/internal/benchmarks.md "Animation frame cost") measures it on the CPU, on lavapipe and on a real GPU; it is a measurement, not a gate (decisions.md perf-bench); CI's `timing` job gates the CPU cost of five scenes with `animated_cpu_frames_hold_their_gates` in the same file: a masked cover, a shared morph's and a staggered grid's transformed gradients, a list scrolled and a palette spring, each run's median frame within a 120 Hz frame and its p95 within a 60 Hz one, and the masked and gradient scenes' encoding within 1 ms a frame (decisions.md perf-gates). What the CPU raster keeps for speed is bounded and freed when idle, at a paint or wake that comes anyway: gradient colour tables at most 4 MB, freed 30 s after the last is asked for; the contexts and scratch of the threads a large paint draws on, about 1 MB for a two-monitor bar's first paint, freed 1 s after the last paint that drew on them (decisions.md perf-cpu-raster).

**Memory budget** (PSS in MB). The table below is the design's early estimate of where the memory goes, never gated; docs/internal/benchmarks.md has what is measured, which is higher. What CI holds is a tripwire for growth: with the GPU cold it warns above 42 MB for the two-monitor bar and 76 MB for the full shell, and fails only above a ceiling, 52 MB and 128 MiB (re-based from 38 and 70 MB for the speed-first release profile, then for headroom and runner variance: decisions.md m5-speed, m5-open-budgets, seam-snap, cold-ceiling and lock-int), so runner variance and real icon themes do not flip the build while growth past the target stays visible. Those figures are the shell's own, GPU cold. They are still gated: CI measures the bar and the full shell cold too, with no render node and no software adapter accepted, so no device is asked for. Since speed matters more than size (decisions.md gpu-first), `strand run` keeps a warm GPU device wherever one can exist, so CI also measures the shell with its software device (lavapipe, which maps LLVM): the bar warns above 242 MiB and fails above 252 MiB, the full shell warns above 296 MiB and fails above 324 MiB. Those are the warm measurement plus the cold gates' absolute headroom, not a share of LLVM, so a regression in the shell itself trips them as it trips the cold gates; the bar's were re-based from 232 / 242 MiB when the warm start began building the pipelines an animation's shadows, backdrops and crossfade use (lavapipe's compiled code, about 8 MB there and 1.6 MB on an Intel GPU; decisions.md perf, warm bar). On an Intel GPU (Mesa's ANV driver) the warm device adds about 21 MB at idle.

The budgets are targets for Strand's own benchmarks and tests, never limits on a user's shell: nothing refuses, truncates or degrades what a config shows to stay under them. Bounds against hostile or broken input (one file or client that would crash, hang or grow memory without end) and fixed-size caches that evict and redo work stay.

| Item | Bar only, 2×1440p | Full shell, launcher open |
| --- | --- | --- |
| Code and libraries touched, GPU cold | 10–14 | 12–16 |
| Fonts, text caches, atlases | 7 | 9 |
| Bar shm buffers, 3 per monitor | 3.2 | 3.2 |
| Launcher buffers at 2×, freed on close | — | 14 |
| Logic, scene IR, services | 7 | 11 |
| Images, notification history | 1 | 8 |
| Replay buffer for glitch reports (fixed; `system.replay`, on by default) | 0.25 | 0.25 |
| Allocator overhead | 1–2 | 2–3 |
| **Total, as estimated** | **29–34** | **59–64** |
| GPU device, kept warm where a render node exists (gpu-first) | +21 to +23 measured on Intel ANV; about +190 on lavapipe; 0 with no render node | +22 to +38 measured on Intel ANV with the launcher drawn on the GPU, kept for the session |
| That device's own memory, which PSS does not see (fdinfo's `drm-total-gtt`; real RAM on an integrated GPU; decisions.md gpu-memory) | 126 on Intel ANV, whatever the outputs: a 64 image atlas, 32 of allocator blocks, 30 the driver's; 0 with no render node | The same, plus what surfaces drawn on the GPU hold: +10 measured with a bar animating |

For comparison, real Quickshell configs reach 0.5–1.26 GB, driven by a GL context per popup and full-resolution image decodes. Scrims and lock backgrounds use single-pixel buffers; a 4K triple buffer would cost about 99 MB. A lock's content is a surface on each monitor it shows on, with its buffers: in the lock VM the second 1280×720 monitor's adds 7 MB (a lock VM tripwire at 10 MiB); `screens: focused` keeps it to one, the others the single pixel. A lock's `thumbnail screen` holds one still per monitor it shows, taken at that monitor's own size (9 MiB for 1920×1200, 32 MiB for 4K), for as long as the lock lasts (decisions.md lock-int); the thumbnails fed one still's pixels at one size (a lock's sharp still and the blurred copy over it, fed the still at its own size) draw it into one pixmap between them; a still a thumbnail's `max` scales down is scaled for each thumbnail, which then draws its own (decisions.md blur-ready).

**Blur ladder.** You write `blur: 24` and optionally `blur_fallback: tint | none`.

1. **`ext-background-effect-v1`**, merged into wayland-protocols staging in May 2025 and derived from KDE's blur. The region follows the rounded shape and is re-sent only when the shape changes.
2. **Hyprland layer rules.** Each layer surface gets a stable `strand-<Name>` namespace, and `strand compositor-rules` prints the rules to paste; a `window` is blurred by the compositor's own window rules, matched on its `app_id` (`strand-<Name>` while unset), which it does not print.
3. **Tint**, the default fallback: alpha rises by 0.15 so text stays readable, and the inspector says why.

Blur over your own content inside a surface is rendered by Strand at quarter scale on the CPU, because vello\_cpu 0.3 filters are experimental and cannot blur what lies behind a layer; on a surface the GPU draws, it draws the blur in the surface's frame at the CPU's scale, whatever its size, so a blur looks the same whichever draws the surface. Strand never captures the screen to blur it.

## Live reload and real-time config changes

Saving any file is a state change, not a restart. Design targets at p95: a token edit shows within 35 ms of save, a markup edit within 50 ms, and portal or monitor changes on the next frame.

### Change sources

Every source ends up as a write into the same reactive graph.

| Source | How it's detected | What it becomes |
| --- | --- | --- |
| `.strand`, `.wgsl` files | inotify on config directories, depth 3 | Reload pipeline |
| Symlinked files | The link's directory plus the target's directory | Reload; a link swap counts as an edit |
| Settings TOML, wallpaper | Same watcher | Per-field writes; palette re-quantised |
| Template files (`file { template: }`) | Same watcher | That `file` re-rendered |
| Colour scheme, accent, contrast | Portal `SettingChanged(namespace, key, value)`; `ReadOne` at boot | `system.dark`, `system.accent`, `system.contrast` |
| Monitors | `wl_registry` global add/remove; `wl_output` v4 `done` with xdg-output's logical size and position; layer-surface `closed` | `screens`: each `Screen` with its logical size and place (`x`, `y`), `screens.all` in layout order, left to right then top to bottom (decisions.md screen-position) |
| Compositor reload | Hyprland socket2 `configreloaded`; niri `ConfigLoaded { failed }` | `wm.config_reloaded` |
| Apps, icons, fonts | `applications/`, `index.theme`, fontconfig dirs | Cache invalidation |
| CLI and IPC | Unix socket and D-Bus | State writes and overlays |

### Watch directories, not files

inotify watches inodes. Many editors save by writing a new file and renaming it over the old one, so a file watch follows the old inode and goes silent.

- **Vim**'s default `backupcopy=auto` renames the original then writes anew; its help warns this breaks inotify watchers.
- **Helix**'s `atomic-save` is on by default and its docs say it "may confuse" file watchers.
- **VS Code** truncates and rewrites user files in place, so a `MODIFY` event can see a half-written file.
- **JetBrains** safe-write creates sibling backup and temp files.

So Strand watches directories and reads a file only after a completed write: `CLOSE_WRITE` or `MOVED_TO`, or a creation no `CLOSE_WRITE` follows (a symlink, a hard link). Removals are acted on too. `MODIFY` (config directories, and for a while a directory whose watched file is rewritten without pause) never triggers a read; it only marks a write in progress, so a half-written file is not read (`docs/internal/decisions.md`, wave2-watch). Editor scratch names (`4913`, `*.swp`, `*~`, `*___jb_*___`) are filtered. A queue overflow triggers a full rescan.

**Symlinked dotfiles.** GNU stow can make `~/.config/strand` itself a link into `~/dotfiles`, so Strand canonicalises each loaded file and also watches the target's directory. home-manager links into the read-only `/nix/store`; `home-manager switch` swaps the link, which the link-directory watch sees. NFS emits no events and falls back to polling with content comparison.

Crate: raw inotify through [`rustix`](https://docs.rs/rustix/latest/rustix/fs/inotify/) (`fs::inotify`, polled with `poll(2)` next to an eventfd), not [`notify`](https://docs.rs/notify/latest/notify/) 8.2: `notify` adds `IN_OPEN` and `IN_ATTRIB` to every watch, so every file any process opens in a watched directory (fonts, icons, `~/.config`) would wake an idle shell, and it silently drops the watches below a moved directory. The watch mask is `CLOSE_WRITE`, `MOVED_TO`, `MOVED_FROM`, `CREATE`, `DELETE`, `DELETE_SELF` and `MOVE_SELF`. Only the config directories add `MODIFY`, which marks a write in progress (that file is not read until its `CLOSE_WRITE`); it is queued once per `write(2)`, so the directories other programs write to (a wallpaper's, `~` holding a link, app, icon and font trees) never get it, and a new file there is held until its `CLOSE_WRITE` instead. The config directory's parent and other name-only directories get no `MODIFY` or `CLOSE_WRITE`. No debouncer: [`notify-debouncer-full`](https://docs.rs/notify-debouncer-full/latest/notify_debouncer_full/) debounces each file on its own timer, but "save all" needs one quiet period across all files, and Strand never follows renames (it re-checks each named path by `lstat` and hash when the quiet period ends), so its rename stitching is not needed (`docs/internal/decisions.md`, wave2-watch). A missing watched directory is waited for from its nearest existing ancestor, and the config directory's parent is watched, so a directory that is deleted and recreated is not lost. A mount makes no inotify event, so the watcher also polls `/proc/self/mountinfo`: when the mount table changes, a waiting directory a mount brought and a watched one a mount covered or uncovered are looked at again (`docs/internal/decisions.md`, audit-mount-watch). Ancestors of a watched directory hold a light watch (they or their children moved or deleted, nothing else), so moving a directory higher up is seen too, but only up to a boundary: under `$HOME`, ancestors strictly below it (`~/.config` yes, `~` and above no), because atomic saves in `~` (a shell writing its history file and renaming it into place) woke the watcher's thread on every save, and nobody moves `$HOME` in a session; outside `$HOME`, up to and including the root of the mount that holds the directory (`docs/internal/decisions.md`, laptop-decisions). `~` is still watched when it is itself needed: a link living there, or a config root whose parent it is.


### The pipeline

1. **Coalesce.** Wait 15 ms after the last completed write, so "save all" is one batch. When the latest event removed a watched file the wait is 50 ms, so delete-then-create is one edit; a file is never read as deleted within those 50 ms of its removal, whichever batch finds it gone, one cut early or one that finds it gone before it has heard the removal (a save landing as an earlier batch is cut), in a directory watched with inotify (a polled one, on NFS, has no queue to show the removal: its listing decides; `docs/internal/decisions.md`, save-blank); a batch never stays open more than 500 ms.
2. **Skip no-ops.** Hash each file with BLAKE3. Unchanged content stops here, including Strand's own writes, whose hashes are pre-registered.
3. **Compile off-thread.** A worker parses, type-checks and lowers only changed modules and their dependents. Rendering continues.
4. **Commit atomically.** Commit the largest changed set that type-checks with everything that references it, and hold back the rest. One tick, no blank frame, no teardown.
5. **Keep the last good tree.** On error, the live shell stays. Compiled output is cached by source hash, compiler version and schema hash, so even a broken config still boots from its last good version.

### What each edit does

| Edit | What happens | State kept? |
| --- | --- | --- |
| Token value | Token table swapped; colours spring | Yes |
| Prop or binding | Patched in place; animates from its current value | Yes |
| Node added or removed | `enter` / `exit` play; siblings glide | Yes, elsewhere |
| `state` default | Adopted only if the value was never changed | Yes, if you changed it |
| `state` name or type | That one cell resets, with a warning | No, that cell only |
| Handler code | Restarted; an in-flight `await` is cancelled and reported | Yes |
| Timer duration | Remaining time rescaled | Yes |
| Surface layer, namespace or kind | Only that surface is recreated | Yes |
| Custom service declaration | Only that service restarts; built-ins never do | Yes |
| Anything inside `lock` | Deferred until unlock | Yes |

### Identity and state, in plain words

- A node keeps its identity while its source text maps to it, so editing a node's own props never resets it. Next, `key` or `id` decides, then position among siblings of the same kind. Real ambiguity resets with a warning; Strand never guesses.
- State lives on components, surfaces and list items, never on leaf elements, so the node you're editing can't take your popup state with it.
- A state cell takes a new default only if it still holds the old one. Otherwise the overlay says `launcher.query: kept "fir" (default changed) [reset]`.
- A cell is renamed only when its own file or component gains another in the same save (a file renamed in that save is still its own); a cell simply removed goes without a warning, unless its whole file went while it held a value you set. Every row the overlay lists after a reload is one of the notices `strand watch` reports for it; those notices may also carry the watcher's own, which the overlay does not show (`docs/internal/decisions.md`, removed-state-notice).
- Monitors match on make, model and description, and their state survives a 30-second unplug.
- Escape hatches: `@reset` on a declaration, "reset subtree" in the inspector, `strand reload --hard`.

### Settings files

`state prefs from "prefs.toml" { accent: color = #7aa2f7; compact: bool = false }` declares typed, two-way settings that non-programmers can edit.

- Each field is checked on its own. A bad value keeps that field's last good value with a diagnostic; other fields still apply.
- A TOML syntax error keeps every last good value. A deleted key springs back to its default.
- UI writes and `strand set prefs.compact true` go through `toml_edit`, which keeps comments, spacing and order.
- A dictionary field (`wallpapers: [text: path] = []`) is a TOML table, read key by key and written back key by key into the table the file has; `strand set prefs.wallpapers.DP-1 ~/walls/a.jpg` writes one entry.
- A record can be a `[section]` and a list of records `[[name]]`, wherever the type puts them; a write keeps that form, and merges a list by value, so each element that stays keeps its comments, a changed one too, and the file's other comments stay where they are. A key a record does not have is a bad value, never silently ignored.
- Writes follow symlinks and replace via temp file plus rename. Read-only targets such as `/nix/store` go to an overlay in `$XDG_STATE_HOME`, with a notice.
- `strand check` reads each settings file it finds, as the shell resolves and decodes it, and reports what would not load at its line in the TOML file: a file that is not TOML or cannot be read is an error (the shell takes nothing from it), a value that does not read as its type or a key no field has is a warning (the shell keeps that field's last good value, or ignores the key), and a missing file is fine (decisions.md check-settings).

### Errors

- Errors that survive 250 ms of quiet open a dismissible overlay listing every diagnostic, with labels, did-you-mean fixes and click-to-open in `$EDITOR`. Format-on-save and delete-then-create saves never flash it.
- A runtime fault freezes only its own component, outlined in red, until the value that failed can be computed again or a reload fixes it. A handler's error (a failed `await` included) is a value that ends that run only and freezes nothing (decisions.md handler-fault).

### CLI

- `strand watch [--json]` streams reload events: files, edit class, kept and reset cells, timing and diagnostics.
- `strand reload` rescans now; `strand reload --hard` drops non-persisted state and recreates every surface.

### What you see

1. **Tweak `accent` in `theme.strand`.** Helix renames the file into place; Strand sees `MOVED_TO` and takes the token path. Colours glide over 150 ms. The open launcher keeps its query.
2. **Rename a prop `expanded` to `open` in `Calendar`, with the popup open.** An LSP rename saves both files, which commit together. The popup stays open, because its state lives in the parent. Had you saved only `calendar.strand`, it would be held back with `bar.strand:12: unknown prop "expanded"; did you mean "open"?`.
3. **Save a broken file, then fix it.** A missing `}` fails on the worker and the bar keeps ticking. After 250 ms an overlay points at the line. The fix commits and the overlay vanishes.

### Developer experience

- `strand new` scaffolds a working shell. `strand-dev lsp` gives completion after `$`, `.` and `<->`, hovers generated from service schemas, rename, and quick-fixes for "extract component" and missing keys.
- The inspector picks elements across surfaces and shows identity, layout, token provenance, kept-state badges and repaint flashing. The shell draws only the pick outline and the repaint flash; `strand-dev inspect` is the inspector's terminal client, so its panel never weighs on the shell. It writes edits back only if the file hasn't changed underneath, and refuses a read-only target (a Nix store file) with the reason and an offer to open it in `$EDITOR`.

### How reload is tested

A CI edit fuzzer generates random edits: tokens, renames, moves, syntax errors and partial multi-file saves.

- Each edit is replayed through five save styles: in place, rename, backup-then-rename, delete-and-create and symlink swap.
- It asserts no panic, blank frame or leaked surface, and state kept exactly as the table says.
- After any sequence, the screen must match a cold boot of the final files, apart from kept state.
- A benchmark fails the build when p95 latency misses its target.

## System services and third-party crates

Services are typed Rust structs that start lazily when a shell first references them, stop 5 s after their last reader leaves, and speak standard protocols first with compositor IPC as a fallback. zbus 5 is the backbone.

**The service contract**

- A service is `#[service(name = "battery")] #[derive(Store)]` with an async `run(cx)` that patches state and emits events, plus typed actions. Its schema drives type checking, LSP hovers and docs.
- **Lifecycle.** The compiler collects which service paths a shell uses. A service starts on first subscription, is reference-counted, and stops 5 s after its last reader leaves or goes invisible. Streams such as a Wi-Fi scan run only while visible. The one exception is a value a `graph` keeps history of: its service keeps running with no visible reader for as long as the loaded config has such a graph, a clock-sampled one at the coarser hidden period (see "A graph's history outlives the graph").
- **Threads.** Services share one tokio current-thread runtime. PipeWire (audio and video), the Wayland toplevel protocols, output management, the clipboard and idle notifications each get their own thread, since pipewire-rs is `!Send` and each Wayland client sleeps in its own `poll(2)`; a screen still is taken on a short-lived thread of its own.
- **No-code services.** `service ppd from dbus system "net.hadess.PowerProfiles" { profile: text rw = ActiveProfile }` is checked against D-Bus introspection. `from file`, `from dir`, `from listen` and `from poll` sources are checked against the schema you declare; `from dir "~/Pictures/walls" { files: [File] }` lists a directory's files and follows it without polling (decisions.md services-round). A `from listen` service's fields merge lines that come faster than a frame; its one event, `on svc.line(doc)`, hears every line, `doc` that line's fields alone. A document is JSON, XML (elements as records, attributes and child elements as fields, the declared type deciding a list or one value and text or a record), `key=value` lines or text, so a feed, a CLI's `-x` output or a web API's JSON fetched with `curl` reads straight into declared `type`s; Strand has no HTTP client of its own. A `Date` field reads the date text documents write (RFC 3339, RFC 2822 as RSS writes it, Unix time by its count of digits), in the local zone to the minute (decisions.md doc-formats). A structured document holding none of the declared fields' keys is read as written by a required `text` field, so `{ line: text }` never loses a log line such as `error: …` or pacman.log's `[…] [ALPM] …` to a key no field names; a command's output is framed as a terminal shows it (colour codes removed, a redrawn bar one line), its stdout read as data and its stderr kept for why it failed (decisions.md proc-format, proc-lines). Running commands needs an explicit `permit exec`.
- **Idle** (decisions.md services-round). `idle.after(300s)` is true once the seat has had no input for five minutes and false at the next input, from `ext-idle-notify-v1` (one notification per distinct timeout a config reads, let go a second after nothing reads it), so a screensaver or a dimming panel is `panel Saver { open: idle.after(300s) }` with no idle daemon. Any surface takes `inhibit_idle: bool`: while it is shown and true, a `zwp_idle_inhibitor_v1` keeps the compositor awake (a caffeine toggle on the bar), and `idle.after` stays false with it.
- **What senders and desktop entries say** (decisions.md services-round). A notification carries what its sender's hints say: how far along it is (`n.progress`, 0 to 1), its `category` and the `desktop_entry` that sent it, whether it has a default action (`n.can_activate`, which `n.activate()` invokes: without one a click can only close it), and whether it takes a typed reply (`n.can_reply`, answered by `n.reply(text)`; the server advertises `inline-reply` only while the config names either, so a sender keeps its own Reply button otherwise, and a reply, like every signal about a notification, goes to its sender alone; a replacement sent by another peer, as `notify-send -r` from a new process, takes the id and closes the first sender's notification, which is told so, decisions.md audit-notify-sender). An app lists the extra actions its desktop entry offers (`app.actions`: a new window, a private one), each started by `a.launch()`, so a launcher hit or a dock icon can offer them. What one sender can make the shell hold is bounded as it arrives (decisions.md audit-notify-bounds): a body is cut to the 64 KiB the text engine shapes, a summary, app name, icon and text hint to 1 KiB, an action's label to 256 bytes (an action whose key is longer is left out: its key is what the sender hears back), the buttons to 16; the kept and remembered history stay under 16 MiB of text beside their 1000 notifications.
- **Every player, saved connections and the battery's past** (decisions.md services-round). `media.players` lists every MPRIS player with the fields and actions `media` has for the active one, and `p.select()` makes `media.*` follow it until it leaves or another player starts playing, so a switcher or a card per player needs no `playerctl`. `network.connections` lists the connections saved in NetworkManager (Wi-Fi networks joined before, wired profiles, VPN and WireGuard tunnels), each brought `up()` or `down()`, a failure being `network.failed`, and `network.kind` names the kind carrying the traffic, so a bar picks the wired, Wi-Fi or VPN icon; over iwd, which knows only Wi-Fi, the list is empty and the actions say so. `battery.history(span)` asks UPower for the charge it recorded, so a chart shows the hours before the shell started. The lists are read only while shown, the history only when called.
- **Pairing a device that asks for a code** (decisions.md bt-agent). A pairing dialog is an ordinary panel, `panel Pair { open: bluetooth.request != null; keyboard: exclusive … }`. While a config reads `bluetooth.request`, Strand is BlueZ's pairing agent, its default one, able to show and type codes, so a device that asks something while it pairs asks it there, whether `d.pair()` or the device (a phone, a keyboard) started the pairing. The request says which device asks (`bluetooth.request?.device?.name`) and what: a PIN or a passkey to type (`pin`, `passkey`), answered by `r.respond(typed)` from a `type: password` input; a code to type on the device (`display`, with the digits typed so far); whether to pair, comparing the code the device shows (`confirm`); or whether a paired device may use a service (`service`, named where Strand knows it). `r.accept()` allows a `confirm` or `service`, `r.reject()` refuses any. An answer goes only to the request it was called on, so a `confirm` never accepts a code the user did not see, and a PIN that does not fit is `bluetooth.failed`. BlueZ asks one thing at a time, so a newer request replaces the shown one, and a request goes when BlueZ cancels it, after a minute, or when the config stops reading it. Strand registers only while a config reads `request` (read it in the panel's `open`, which is read while the panel is closed): a shell with no dialog takes no requests it cannot show, and the system's agent (blueman's, a desktop's) keeps them, getting the default back when Strand lets go.
- **Programs' sound and video** (decisions.md services-round). `audio.streams` lists what each program plays or records, with its own `volume` and `muted` to write, so a per-app mixer is a `for` and a microphone light is `audio.streams.any(s => s.direction == input)` (a program recording what a speaker plays, a visualiser or desktop-audio capture, is `monitor`, not `input`); `video.streams` lists the programs taking video, a camera or a screen cast. `audio.levels(dev, bars)` gives a device's sound now as bars for a `canvas` visualiser. Each is followed only while shown. A stream names the device it plays to or records from (`st.device`, an id of `audio.sinks` or `audio.sources`, from its links), and `st.move_to(dev)` moves it there through the session manager, where it stays when the default changes; moving it onto the device that is the default now lets it follow the default again, as `pactl move-sink-input` does. A device lists its card's profiles (`dev.profiles`: `name`, `description`, `available`, `active`), best first and without the card's `off`, and `p.select()` switches the card, a headset between its call and high-fidelity modes, which the session manager keeps (decisions.md audio-routing).
- **Removable drives** (decisions.md drives). `drives.all` lists the removable drives with their medium in, from UDisks2, each with its filesystems (`d.volumes`: label, size, whether and where mounted), so a drive menu mounts one with `v.mount()`, unmounts it with `v.unmount()`, and makes the drive safe to pull with `d.eject()` (every filesystem unmounted, then the medium ejected or the drive powered off); a refusal is `drives.failed`, and a password polkit asks for is the session agent's. How full a mounted one is stays `disk`'s (`disk.all` by its `path`). Nothing is polled: UDisks2 says what changed.
- **Power profiles, the keyboard's light and the player's modes** (decisions.md power-media-kbd). `power.profile` is power-profiles-daemon's active profile (`power_saver`, `balanced`, `performance`), written to switch it, beside the `profiles` the machine offers and why `performance` is `degraded`; the daemon is followed, never started, so a machine running another power manager keeps it stopped and reads `power.available` false. A daemon that settles on another profile within two seconds of a write it took, as power-profiles-daemon does for `power_saver` on firmware with no low-power profile, is asked once more and then followed, so a key or tool switching in those two seconds is undone once, while a hold another program takes then is followed (decisions.md power-reask). `brightness.keyboard` is the keyboard's backlight, 0 to 1, read, watched and set as the screen's is (`keyboard_present` says there is one). `media.shuffle`, `media.loop` (`none`, `track`, `playlist`) and `media.volume`, and each player's own, are the player's settings, each with a `can_` field saying the player takes it; the player's volume is apart from the system's `audio.sink.volume`. There is no field for a profile hold: a config that wants holds declares `HoldProfile` as an action in the `ppd` service declared above.
- **Raising a player, skipping by a time and its app** (decisions.md player-raise-seek). `p.raise()` and `media.raise()` bring the player's window forward (MPRIS `Raise`, so a Media page takes you to the browser tab that plays), with `can_raise` saying it can; `p.seek(by: 15s)` and `media.seek(by: -15s)` seek by an offset from where the player is (MPRIS `Seek`), so a skip button works on a stream whose length is unknown, where writing `position` cannot, with `can_seek_by` saying it can (`can_seek` still says a `position` write can, which needs the length); and `p.icon` and `p.app` (and `media.icon`, `media.app`) are the player's app as its MPRIS `DesktopEntry` names it, found as a window's app is, so a row shows the app's icon beside the art (`icon` is the name itself when no entry matches, as a window's is its app id, so `image p.icon` shows the theme's icon for that name or nothing, and `image p.app?.icon ?? "audio-x-generic"` always shows one, the generic one whenever no entry matches).
- **Declared actions** (decisions.md m6-w2-language). For what no service does (a custom app, a compositor's dispatch, a tool with only a command line), a config declares the command at the top level and handlers call it like a function: `action dispatch(ws: int) ["hyprctl", "dispatch", "workspace", ws]`, then `on click { dispatch(3) }`. The command is a list of texts and the action's parameters; the program is written out and allowed by `permit exec`, and each parameter is exactly one argument, never split, with no shell between strand and the program (a shell's `-c` would run it as a script, which `strand check` warns about). A `path` parameter's `~/…` reaches the program in the home folder, as every path Strand takes does (`action rec(file: path) ["wf-recorder", "-f", file]` called with `"~/Videos/a.mp4"`); a bare `~` stays as written, as it does in those other places, and a `text` parameter is passed as written (decisions.md path-tilde). `strand check` and the LSP list every action's command. It runs detached in its own process group, never blocking logic; a failure to start or an exit status its `ok` does not list is logged and becomes a `strand watch` notice. A `from dbus` service declares its object's methods the same way, `action hold(profile: text, reason: text, app: text) = HoldProfile`, checked against introspection as its properties are and called as `ppd.hold(…)`. An action may give its command's output as its value (decisions.md flex): `action calc(q: text) -> text ["qalc", "-t", q]` makes `calc(query)` an `Async<text>`, read as a `from poll` field reads a command (text as printed, else JSON, XML or `key=value` lines into the declared type, and a list from plain text a line an item, decisions.md lines-list). In a binding it is a load like `apps.search(q)`, run again when its arguments change, the call in flight superseded and its command ended, with `.pending` and `.error` (a non-zero exit); a handler `await`s it. So a calculator, a dictionary or a CLI's JSON is one line, not a service. An action's name also reads as its run (decisions.md lockmon): `rec.running` while its command runs, `rec.started` when it began, `rec.error` when its last command could not start or exited non-zero (decisions.md action-error), and `rec.stop()` from a handler, which sends the command's process group SIGINT (a terminal's Ctrl-C), then SIGTERM and SIGKILL if it will not end. An action's run has its output (decisions.md proc-run): its lines as a terminal shows them (`rec.lines`, each tagged with the stream it came on), the status it ended with (`rec.code`), why it failed (`rec.error` names the status, then the end of what it printed on stderr), and with a block its stdout lines as data, as a `from listen` service reads them (`action backup(dirs: [path]) ["restic", "backup", "--json", "--", dirs] { percent_done: float? }`, then `backup.percent_done` and `on backup.line(doc)`); its pipes are held past strand's exit, so a long job never dies with the shell (decisions.md proc-keeper). `ok 0, 2` names the statuses that are no failure (checkupdates' 2, "no updates"; decisions.md proc-ok), and a list parameter is one argument per item (`["pacman", "-S", "--", pkgs]`; decisions.md proc-list). A screen recorder's button is `on click { if rec.running { rec.stop() } else { rec(file) } }`, with no service or pid file. A `from dbus` service's action reads as its run the same way (decisions.md dbus-action-run): `bolt.enroll.running` while a call waits for its answer, and `bolt.enroll.error` the daemon's error name and message when it refuses one, so a page can say why; a method call cannot be taken back, so that run has no `stop()`.
- **Compositor-agnostic first.** Workspaces come from `ext-workspace-v1`, windows from `ext-foreign-toplevel-list`, thumbnails from `ext-image-copy-capture`, and the monitors' configuration (`outputs`: every monitor on or off, its modes, place, scale and rotation, changed together by `outputs.apply` and checked by `outputs.test`, a refusal being `outputs.failed`) from `wlr-output-management`, which sway, Hyprland, niri and labwc implement (decisions.md m6-owner-fixes, gap 18). The clipboard (`clipboard`: the selection's text, `clipboard.copy(value)` from a handler, and a history of what was copied, texts and images, kept across restarts and never holding a password manager's secret) comes from `ext-data-control-v1`, else `wlr-data-control` (decisions.md m6-service-gaps, gap 30). Hyprland, niri and sway IPC are adapters for what the standard protocols don't yet cover. The keyboard's lock keys and layout (`keyboard`) come from the focused surface's own `wl_keyboard` while one of ours has the keys (the lock screen) and from the kernel's keyboard lights otherwise, with the Hyprland, sway and niri adapters giving the layout (decisions.md m6-service-gaps, gap 31), the layouts it switches between (`keyboard.layouts`), switched by `keyboard.next_layout()` and `keyboard.set_layout(i)`. The modifiers held (`keyboard.alt`, `ctrl`, `shift`, `logo`) are known only while one of ours has the keys, since no compositor tells another client: an alt-tab switcher with the keys commits when `keyboard.alt` turns false. The compositor's binding mode (a Hyprland submap, a sway mode) is `wm.mode`, null in the default one (decisions.md services-round). Where no adapter runs (labwc, wayfire, river), `wlr-foreign-toplevel-management` supplies the focused window, window state and the window actions; with only `ext-foreign-toplevel-list` (COSMIC), windows are listed without focus and their actions answer `Unsupported`. A window's actions are `win.focus()`, `close()`, `minimize()`, `maximize()` and `fullscreen()`; `maximize()` and `fullscreen()` are toggles beside the `win.maximized` and `win.fullscreen` fields: they restore a window already in that state, so one button both enters and leaves it. On the compositors' IPC (Hyprland, sway, niri) a window also moves to another workspace without the focus following it, `win.move_to(ws)` (`Unsupported` on the standard protocols), and gives its place on its screen, `win.rect` (null on the standard protocols, which do not tell, for a tiled niri window scrolled out of view, and for every tiled one before niri 26.12). A workspace moves to another screen with its windows, `ws.move_to(screen)`, the focus staying on the workspace that had it and a workspace on that screen already left alone, so a placement can run again (the same IPC; `Unsupported` on the standard protocols; decisions.md ws-move). A compositor without the feature answers `Unsupported` (sway has no maximize). An adapter that connects but cannot understand its compositor (a release changed the IPC: replies of another shape, a stream of no events, the actions every version has refused in every dialect) is treated as absent until it understands it again: the standard protocols serve, a service diagnostic names the compositor, its version and what was not understood, and the adapter is retried on its reconnect backoff without flipping back before it understands it, so an upgrade recovers without a restart. An event it does not know is ignored, and a later action an older compositor cannot parse fails alone.

| Crate | Purpose | Notes |
| --- | --- | --- |
| [zbus](https://crates.io/crates/zbus) 5.19, zbus\_xmlgen | D-Bus for UPower, logind, MPRIS, portal, power profiles, notifications, UDisks2 | Generate our own typed proxies; `upower_dbus` and `mpris` are stale or libdbus-based |
| tokio 1.53 | Services runtime | zbus (and the services built on it) assume it |
| smithay-client-toolkit 0.21, wayland-protocols 0.32 | Surfaces and protocols | Staging includes ext-workspace, foreign-toplevel-list, image-copy-capture, background-effect |
| pipewire 0.10 | Audio, levels, default sink, stream moves, card profiles | No usable WirePlumber binding; read and write PipeWire's `default` metadata and the cards' `Profile` param |
| logind-zbus 5.3 | The screen's and keyboard's backlights via `SetBrightness` | No root or udev rules needed |
| Own zbus clients | NetworkManager | nmrs 3.5 was the first choice; it only connects to the machine's system bus, so it cannot run on the buses the services are given or a private test bus (decisions.md, wave4-a2) |
| Own zbus clients | Bluetooth | bluer uses libdbus (decisions.md, wave4-a2) |
| Own zbus clients | StatusNotifierItem host plus DBusMenu | system-tray 0.8.9 was the first choice; it only connects to the machine's session bus and leaves detached tasks running after its client is dropped (decisions.md, wave4-a2) |
| Own zbus `#[interface]` | Notification server | notify-rust's server is experimental; fail clearly if dunst or mako owns the name |
| freedesktop-desktop-entry 0.8; own icon theme lookup | Launcher data and icons | Watched live; freedesktop-icons 0.4 was the first choice, but its theme and lookup caches are process statics nothing can refresh, so it cannot follow a theme change (decisions.md, wave4-a3) |
| nucleo-matcher 0.3 (nucleo 0.5's matcher) | Fuzzy matching with match ranges, for `apps.search` and `xs.fuzzy` | Releases stalled since 2024; wrap it (`strand-fuzzy`), fork if needed. The matcher alone, since the compiler links it and builds for wasm and nucleo's worker pool is not used (decisions.md keyboard, piece 3) |
| swayipc-types 2.0; own Hyprland, niri and sway IPC | Compositor adapters | swayipc-types has sway's message types only, without swayipc-async's async-io stack; `hyprland` and `niri-ipc` crates are GPL-3.0; their IPC is simple JSON over a socket |
| rustix inotify, blake3 | Live reload | Directory watches without `IN_OPEN`; see live reload |
| taffy 0.14, parley 0.11, swash, skrifa 0.44 | Layout and text | taffy runs on the render thread; skrifa, the font parser parley and swash use, reads colour glyphs |
| vello\_cpu, vello\_gpu 0.3, wgpu 30, naga | Rendering and shaders | Behind our own scene IR |
| material-colors 0.5 | Palettes and importers | Material spec version pinned; the OKLab and OKLCH maths is in `strand-scene` |
| toml\_edit, miette, lsp-server, tree-sitter | Settings, diagnostics, LSP | LSP ships in `strand-dev` only |
| roxmltree 0.21 | `keyboard.layout_code`, looked up in xkeyboard-config's list | The version resvg already links |
| xkbcommon 0.8 (no default features), zeroize 1.9 | Hyprland's layout names (`keyboard.layouts`) and dead keys and Compose; wiping polkit's and greetd's answers and a held key's text | xkbcommon wraps the libxkbcommon strand-surface already links |

## Risks and settled questions

**Risks**

| Risk | Mitigation |
| --- | --- |
| A custom language means building the LSP, docs and formatter, and LLMs won't know it | One compiler crate for runtime and LSP; completion generated from schemas; a grammar small enough to fit in one prompt |
| Vello churn (vello\_gpu was renamed from vello\_hybrid in 0.3) | Our own scene IR; a wgpu SDF backend as fallback |
| Blur coverage: sway, labwc and COSMIC have none; Hyprland's support of the new protocol is unverified | The fallback ladder; tint by default |
| Reload semantics and lock-screen security | A written spec, the edit fuzzer, VM-only lock testing, and a small, separately reviewable PAM helper |
| The notification bus name can collide with dunst or mako; nucleo releases have stalled; niri's IPC changes in patch versions | Clear error on name conflict; wrap nucleo; reimplement niri IPC behind a feature flag |
| Memory figures are estimates | CI measures them and fails above the ceiling (52 MB bar, 128 MiB full shell, GPU cold; with the warm device 252 / 324 MiB on CI's lavapipe tier, decisions.md gpu-first and perf), and anything over the target is reported |

**Settled questions**

- [x] Should pure helper functions get an optional embedded JS (QuickJS) escape hatch, or stay in-language only? **In-language only**: a JS runtime adds a second language and a concept, and the code budget cannot hold it (decisions.md m5-owner, Q1).
- [x] Is a WASM tier for third-party plugins worth it, or are `from dbus` services and Rust crates enough? **They are enough**: no WASM tier; `from dbus | file | listen | poll` services and Rust plugin crates built through `strand`'s library builder cover it (decisions.md m5-owner, Q2, Q18).
- [x] How deep should AccessKit accessibility go in v1? **None in v1, recorded**: inferred AT-SPI roles and names, and an accessible-name prop, can arrive in 1.x as schema additions under the compatibility policy (decisions.md m5-owner, Q3).
- [x] Do we keep `.strand` as a new language, or use KDL syntax with Strand semantics to borrow its existing tooling? **Keep `.strand`**: the parser, checker, LSP, formatter and fuzzer are built on it, and KDL has no expression grammar (decisions.md m5-owner, Q4).

## Testing

Everything is tested on one developer machine plus free CI, with no extra hardware. CPU-first rendering is what makes this work: almost no test needs a GPU or a real display.

| Tier | Where it runs | What it covers | When |
| --- | --- | --- | --- |
| Unit and property tests | `cargo test`, no display | Parser, type checker, reactive graph, reconciler, state merge, token graph; snapshot tests for diagnostics | Every push |
| Offline render tests | `cargo test`, no display | Scenes drawn by vello\_cpu to PNG and compared with reference images within a colour tolerance; springs sampled at fixed timestamps; theme swaps | Every push |
| Wayland integration | One container: sway headless with software rendering, optionally weston | Layer-shell, popups, damage, input regions; hotplug and mixed DPI faked with `swaymsg create_output` and per-output scales | Every push |
| Services | Same container, private D-Bus via `dbus-run-session` | python-dbusmock for UPower, NetworkManager, BlueZ, logind and notifications; PipeWire with null sinks and WirePlumber (stream moves; card profiles unit-tested, for want of a sound card); small zbus mocks for the portal, the tray, iwd and UDisks2 | Every push |
| Reload fuzzer | Same container, tmpfs | Random edits replayed through five editor save styles; no panic, blank frame or lost state | Every push, longer runs nightly |
| Budgets | Same container | Memory (PSS) and idle wakeups; GPU cold, the two-monitor bar warns above 42 MB and fails above 52 MB and the full shell warns above 76 MB and fails above 128 MiB; with the warm GPU device on lavapipe, 242 / 252 MiB and 296 / 324 MiB | Every push |
| Animation evaluation | `eval/` in the same container ([eval.md](eval.md)) | Scenario scripts on a virtual clock; per-node trace invariants (nothing laid out in place is drawn elsewhere, no jumps, blinks or stuck offsets); a pairwise matrix of effects at 60 and 144 Hz; the CPU and GPU (lavapipe) legs compared; an HTML viewer of every frame | Curated and regression scenarios every push; the matrix and the mutants nightly and on demand |
| Lock screen | A QEMU VM, on a developer's machine and in CI | PAM, fail-closed behaviour under injected faults; the polkit agent against polkitd and its helper (polkit 124's setuid helper and polkit 127's socket-activated one), the greeter against greetd (decisions.md services-round, lockmon); never tested on your real session | Every push that touches what it runs, and before releases |
| Daily driving | Your own compositor, nested in a window, then as your real shell | Real-world bugs no lab finds | Always |

**Built-in testability**

- **Injectable frame clock.** Fake presentation timestamps (60 Hz, 144 Hz, jittery) test frame scheduling deterministically, standing in for monitors you don't own.
- **Deterministic springs.** Given a timestamp, a spring's position is exact, so animation frames are testable as images.
- **Animation traces.** Behind a test-only feature, the renderer reports each frame's nodes: where layout put them, where they were drawn, and which motion moved them. The evaluation sandbox checks those traces against invariants any correct animation keeps, so a few-frame glitch like a bar dipping out of its row fails a scenario instead of waiting to be seen.
- **Machine-readable state.** `strand watch --json` and inspector dumps let tests assert on structure instead of screenshots.
- **`strand report`.** Dumps compositor, protocols, scale factors, memory and frame statistics. Reports from people with other GPUs, compositors and monitors cover what is not tested in-house. Given a few words, it saves a glitch report instead (below).

**Reporting a glitch**

When something on screen looks wrong, type one command in a terminal, with a few words about what you saw: `strand report the clock jumped when the launcher opened`. Strand saves a report and prints where it went, plus one line to paste to your coding agent. `strand replay` shows you the replay; finding the frame that went wrong and fixing it is the agent's job.

- **What Strand keeps.** While it runs, Strand keeps the last minute or so of what drove the shell in memory: pointer moves (one per frame at most), clicks, scrolls, keys, each service's changes (a new window title, the volume, a notification), the exits of declared actions, what an action with a result (`-> T`) answered and the results of D-Bus calls the config reads, the `strand set` and `strand toggle` commands it was sent (a keybinding that opens the launcher, say) and the cells the reload overlay's `[reset]` put back to their defaults, reloads, and surfaces and monitors appearing, changing and going away (a window's tiling, maximising and size as the compositor gives them included). Each is stamped with the time. The buffer is a fixed 256 KB and forgets the oldest first, so it never grows. It has no timer and never wakes the shell: each entry is written by work that is already happening. Nothing goes to disk until you report.
- **What it never keeps.** What you type: a key that types a character is counted, never kept, and the replay types placeholder `x`s instead. In a password field it is not even counted, and the state the field writes is not kept, not even its length. A surface with a password field on it, or showing what one holds, is not pictured, since the field draws a bullet for each character, and the characters themselves while a "show password" switch is on. Pasted text and clipboard contents, except where a surface that is open shows them: the report's pictures are of what was drawn, a clipboard panel's history included. A text your config's state holds that is not written out in its files (an input's text, say, or what it passes to a call) is kept only as its length. Nothing at all while the screen is locked or an admin password dialog or a login screen shows (`polkit.request`, a greeter), and nothing of the lock, the dialog or the login screen themselves: their services' values are never kept, and a report asked for while one shows is refused.
- **The report.** A folder under `~/.local/state/strand/reports/` named by the local date and time, readable only by you. It holds the recording, every service's state at that moment, a picture of each surface as Strand last drew it (Strand's own frames, not a screenshot), a copy of your config's files and the small local files they use, the Strand version, what plain `strand report` prints, and your words. The newest 20 reports are kept; older ones are deleted.
- **Turning it off.** `strand set system.replay false` (or a toggle bound to `system.replay`). The buffer is emptied at once and stays off across restarts; `strand report` with words then saves everything but the recording.
- **Seeing it replayed.** `strand replay` replays the newest report (or the folder you name) in the evaluation sandbox (`eval/`, [eval.md](eval.md)), on its virtual clock and with your fonts, as a plain program on your desktop: it draws on the CPU into a stand-in compositor of its own and never touches your session's display. It writes the replay's frames, a text trace by node, position and time, and what its checks found into the report's folder (`replay/`), prints in one plain line how faithful the replay was and where `replay.txt` and the viewer are, and opens the viewer, a page where you can scrub through it (`--no-open` leaves it closed). These files stay small, each frame and each node's record kept as what changed from the one before (a busy minute is about 15 MB, not hundreds), and the viewer opens in about a second with every frame drawn as it was painted. The replay covers the whole recorded window, up to two minutes before the report, not only its last seconds (`--traced SECONDS` keeps only the last ones), and the viewer's scrubber is that window's real time: where nothing changed, it says so ("nothing changed: no repaint for 12.4 s") and keeps the last frame on screen, and it marks your input, the service and state changes, surfaces opening and closing and the moment you reported, with the pointer drawn where it was. `replay.txt` lists the same timeline. It works wherever it is run and writes its scenario under `~/.cache/strand-eval/`, or in the strand checkout `STRAND_EVAL_CHECKOUT` names (the repository's own scripts name it): never beside the report, since what lies there came with it. The sandbox is not part of the shell: `strand replay` runs the `strand-eval` installed next to `strand` (else the one on `PATH`) and says plainly when there is none. The replay says what it could not reproduce: what you typed, services it has no stand-in for, other programs' windows, a reload or a lock in the middle, values the recorder lost, and files that changed since the report. Every monitor is replayed, each with its own name, scale, size and place, and your input on the monitor it was on; the viewer and a clip show any of them, the busiest first. What it cannot replay of them it says: a node shown on several monitors at once by a strand before 2026-10-24 (a panel or OSD with `screens: all`, since mounted once per monitor) is drawn on one, and a monitor plugged in or unplugged during the window is there for all of it. Its one line says whether the frame at the report matched your live shell (VERIFIED or DRIFTED) and, when the replay parted from your shell before the report, how many times and where first, so a matching last frame is never read as a faithful replay. The replay's page is kept simple: the frame large, the timeline under it, large buttons, and two overlays (where each thing comes to rest, and the onion skin of the frames before); the dense views (the checks, costs, the node tree, curves) sit behind a Details toggle (decisions.md replay-clip). To hand the agent exactly what looks wrong, make a clip: drag across the timeline (or press `[` and `]`; pressed on two frames, the clip runs from the one to the other exactly) for when, click the elements on the frame (or drag a rectangle over them) for what, add a note if you like, and press Copy for agent; Save clip gives the same as one `.zip` with the frames cropped around them. The clip says, frame by frame, where each element was drawn and where it rests, and how far the replay was checked against your live shell for those frames: only the frame the verdict compared can be VERIFIED, every other frame is the replay's own. `strand replay clip --from -3.2s --to -2.4s --node '#card'` gives the same text from a terminal, and the page shows that command for what you selected.
- **Whether the replay is faithful.** When you report, Strand also writes down where its last frame drew each of its own nodes on each surface, and how opaque, worked out then from what it already holds (nothing is kept frame by frame for it). The replay holds its own frame at that moment (its last before the report) to those boxes, node by node, and its pixels to the picture Strand kept: VERIFIED when both drew the same nodes on the same surfaces, each within a pixel and 0.02 opacity of the other, and the same pixels; DRIFTED otherwise, naming each node that differs (its source location, where each drew it, how many pixels apart), each node or surface only one of them drew, and where the pixels differ. Something moving at that moment (a spinner, a sliding panel) is held to where it is within two frames of its own motion and left out of the pixel comparison; one further off is named as moving out of step, not counted as a difference. The verdict comes first: in the line `strand replay` prints, in `replay.txt` and at the top of the viewer. What the checks found comes after it and the timeline, labelled "hints (the checks may be wrong on a real shell)"; a finding never makes `strand replay` fail, only a replay that cannot run does.
- **What the agent does.** It reads the same files in the report's folder. When you have not replayed it, `scripts/report-view.sh` runs the same replay in the checkout's container (the paste line says so) and writes them there.
- **What it guarantees, and what is a hint.** Two things are guaranteed: the trace, the renderer's own record of where it drew each of Strand's nodes, frame by frame; and the replay's fidelity to the live shell, which the replay checks and states. Only Strand's own surfaces are recorded and replayed, never other programs' windows. What the sandbox's checks find in a replay is a hint for the agent, not a verdict: the checks are tuned on Strand's own scenarios and may be wrong on a real shell, and they are never changed to suit one shell or one report (decisions.md owner-2026-10-21).
- **Its cost.** The 256 KB count against the memory budget above, and the idle-wakeup budget is unchanged. Without words, `strand report` prints the diagnostics as before.

**Deliberately not tested in-house**

- Real 144 Hz pacing and GPU vendors (Intel, AMD, NVIDIA). The GPU path is built in and falls back to the CPU when no device starts. These rely on `strand report` from opt-in users. The compositors are tested: CI runs each build on sway, Hyprland, niri and labwc.

## Toward 1.0

This document describes `main`, which can be ahead of the newest release: the changelog lists what has landed since under Unreleased, and the `edge` channel installs it. Before 1.0 the language may still change where daily use shows it should, and each change that breaks a config is listed in the changelog. At 1.0 the compatibility policy ([spec.md](spec.md), section 14) takes effect. No date is set for it.

## Sources

Pages this design draws on, as of October 2026. Crate versions come from the crates.io API.

- [pleamar repository](https://github.com/k4ditano/pleamar)
- [Quickshell](https://github.com/quickshell-mirror/quickshell), [PR #1049 on startup](https://github.com/quickshell-mirror/quickshell/pull/1049), [DankMaterialShell](https://github.com/AvengeMedia/DankMaterialShell), [caelestia shell](https://github.com/caelestia-dots/shell)
- [AGS](https://github.com/Aylur/ags), [Astal](https://github.com/Aylur/astal), [eww](https://github.com/elkowar/eww), [ironbar](https://github.com/JakeStanger/ironbar), [ashell](https://github.com/MalpenZibo/ashell)
- [Slint reactivity](https://docs.slint.dev/latest/docs/slint/guide/language/concepts/reactivity/), [Slint live preview](https://docs.slint.dev/latest/docs/slint/guide/tooling/live-preview/), [QML property binding](https://doc.qt.io/qt-6/qtqml-syntax-propertybinding.html), [Flutter hot reload](https://docs.flutter.dev/tools/hot-reload), [Dioxus 0.7](https://dioxuslabs.com/blog/release-070/), [reactive\_graph](https://docs.rs/reactive_graph/latest/reactive_graph/)
- [Vello](https://github.com/linebender/vello), [smithay-client-toolkit](https://github.com/Smithay/client-toolkit), [wgpu PR #10152](https://github.com/gfx-rs/wgpu/pull/10152), [ext-background-effect-v1](https://wayland.app/protocols/ext-background-effect-v1), [Hyprland 0.56 release](https://github.com/hyprwm/Hyprland/releases/tag/v0.56.0), [niri window effects](https://niri-wm.github.io/niri/Window-Effects.html)
- [material-colors](https://github.com/Aiving/material-colors), [matugen](https://github.com/InioX/matugen), [palette](https://github.com/Ogeon/palette), [tinted-theming styling](https://github.com/tinted-theming/home/blob/main/styling.md), [CSS relative colors](https://developer.mozilla.org/en-US/docs/Web/CSS/CSS_colors/Relative_colors)
- [notify](https://docs.rs/notify/latest/notify/), [notify-debouncer-full](https://docs.rs/notify-debouncer-full/latest/notify_debouncer_full/), [inotify(7)](https://man7.org/linux/man-pages/man7/inotify.7.html), [Vim options](https://raw.githubusercontent.com/vim/vim/master/runtime/doc/options.txt), [Helix editor config](https://docs.helix-editor.com/master/editor.html), [GNU stow manual](https://www.gnu.org/software/stow/manual/stow.html)
- [Portal Settings interface](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Settings.html), [wl\_output](https://wayland.app/protocols/wayland#wl_output), [niri-ipc events](https://docs.rs/niri-ipc/latest/niri_ipc/enum.Event.html), [toml\_edit](https://docs.rs/toml_edit/latest/toml_edit/)

Effects survey and benchmark:

- [end-4 dots-hyprland](https://github.com/end-4/dots-hyprland), [noctalia wallpaper docs](https://docs.noctalia.dev/noctalia/desktop/wallpaper/), [Hyprland decorations summary](https://deepwiki.com/hyprwm/hyprland-wiki/3.10-decorations-and-animations), [hyprglass](https://github.com/hyprnux/hyprglass), [KDE Rounded Corners](https://github.com/matinlotfali/KDE-Rounded-Corners), [better-blur-dx](https://github.com/xarblu/kwin-effects-better-blur-dx), [eww widgets](https://elkowar.github.io/eww/widgets.html), [Waybar issue #2837](https://github.com/Alexays/Waybar/issues/2837)
- [Material 3 Expressive loading indicator](https://9to5google.com/2025/05/16/material-3-expressive-loading-indicator/), [Liquid Glass reference](https://www.conor.fyi/writing/liquid-glass-reference)
- [velato](https://github.com/linebender/velato), [resvg unsupported features](https://github.com/linebender/resvg/blob/main/docs/unsupported.md); vello\_cpu 0.3 costs from a local microbenchmark at vello commit f3000c8
