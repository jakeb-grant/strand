# Level 5: your own theme, services and effects

You learn: `tokens`, spring overrides `~`, `service from dbus`,
`pages`, drag and drop, shaders, `file`; also `set { }`, `keyframes` and
`play`, `canvas`, `type` and `key`, dictionaries `[K: V]`, `slot`, `fn`, a node's `box` and
`pointer`, settings files,
SVG layer selectors, and `service … from file | dir | listen | poll` with
`permit exec`, and `action`.
You build: a theme file, a CSS file of your colours that other programs
can read, services of your own, a control centre and a dock.

This is the last level. After it you have met every construct in the
language; [`docs/spec.md`](../spec.md) has the full rules for each.

## 1. A theme of your own

Until now your shell has used the built-in theme. Make `theme.strand`:

```strand level=5 file=theme.strand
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

Little changes at first: these are the built-in theme's values, written
out. (If Inter or JetBrains Mono is not installed, put fonts you have in
the `font` line.) Now try:

```
strand set theme.look mocha
strand set theme.look light
strand set theme.look auto
```

Each time, every colour in every surface glides to the new palette,
and nothing reloads: the open launcher keeps its query, the calendar
its month. The value is persisted, so the look you leave it on is the
one you log in to.

**Tokens come in three tiers.**

| Tier | What it holds | Here |
| --- | --- | --- |
| Palette | The colour roles: Material 3's roles (`$surface`, `$fg`, `$accent`, `$on_accent`, `$error`, `$outline`, …) | `use … palette scheme` |
| Base tokens | Scales, and roles derived from the palette | `tokens base { … }` |
| Component tokens | Knobs a component of yours exposes | section 4 |

**A palette is a value.** `material(seed: c, dark: d)` builds the
whole set of roles from one colour, the way Android's Material You
does. `material(image: path)` builds it from a picture: your wallpaper.
`import("catppuccin:mocha")` reads a published scheme (Catppuccin,
base16 and base24, matugen output and W3C design-token files).
`palette(from: scheme, accent: c)` changes roles of a palette, and
without `from` builds one from the colours you give it, whichever service
or `state` they come from. Every source fills every role; a role a source
lacks is derived.

`material(image: …)` takes a moment, so it is an `Async` (level 4), and
`?? material(seed: …)` is the palette to use until the wallpaper is
read, or if the file is missing. The wallpaper file is watched: replace
it, or point the setting at another, and the theme follows. Until the
new palette is ready the old one stays, so the screen never flashes
default colours.

**Hue roles.** Beside the Material roles, every palette has thirteen
colours for things that must stay recognisably coloured, such as a
green "charged" or a red "recording": `$red`, `$orange`,
`$yellow`, `$green`, `$cyan`, `$blue`, `$magenta`, and `$bright_red`
through `$bright_magenta` (no bright orange). A scheme that has these
hues (base16, Catppuccin) gives its own; a seed or a wallpaper gets
each one nudged toward your accent so they sit well together.

**`tokens base { … }` declares base tokens.** A group
(`space { 1: 4px; … }`) gives `$space.1` to `$space.4`. A token can be
an expression over the palette: `fg.muted: $fg.alpha(0.65)` stays a
softer `$fg` whatever `$fg` becomes, frame by frame while a palette
glides. `oklch(from $surface, l: l + 0.12)` is `$surface` with its
lightness raised by 0.12. The `motion` group holds the springs your shell
moves with, each a stiffness and a damping ratio
([Motion](../../site/concepts/motion.md) says what they do).

**`tokens compact extends base { … }`** starts from `base` and changes
some of it. Changing a token you inherited needs the word `override`,
so a typo is an error ("unknown token") instead of a new token nobody
reads.

**`use tokens …, palette …` picks the set and the palette in force.**
Both are expressions, so the choice is live: `prefs.compact ? compact :
base` switches the spacing when the setting changes.

**`let dark = match look { … }`** turns your `Look` into light or dark:
`auto` follows the desktop (`system.dark`), `light` is light, and `_`,
every other look, is dark. `let scheme: Palette = match look { … }`
picks the palette the same way.

**`state prefs from "~/.config/strand/prefs.toml" { … }` is a settings
file.** Each field is `name: type = default`, read as `prefs.accent`.
It is a plain TOML file you, or anyone, can edit by hand:

```toml
# ~/.config/strand/prefs.toml
accent = "#e06c75"
compact = true
```

Save it and the shell follows, field by field: `compact` tightens the
spacing. `accent` shows only if your desktop sets no accent colour of its
own, since the theme asks for `system.accent ?? prefs.accent`. To always
use yours, write `seed: prefs.accent` on that line of `theme.strand`.

A field with a bad value keeps its last good value and says why; the
others still apply. A broken file keeps every last good value. A deleted
line goes back to its default.

It works the other way too. `strand set prefs.compact true` writes the
file, and so would a `<->` binding or a handler assigning
`prefs.compact = true`. Writes keep your comments, spacing and order.

**A theme switcher anywhere** is one line, which the control centre in
section 4 uses: `segmented { options: Look; value: <-> theme.look }`.

**The last line keeps a file in step with the theme.** Open
`~/.cache/strand/accent.txt`: it holds your accent colour, `#rrggbb`,
and every switch of the look rewrites it. Section 2 explains `file`.

**Trying a colour without saving it.** `strand set '$accent' '#ff5555'`
sets a token over whatever the theme says and writes nothing to your
config. It stays, restarts included, until `strand clear '$accent'`
takes it off. (Quote both: a shell reads `$accent` as a variable and `#`
as a comment.) While it is set, it wins over your files, and when a save
changes what it hides, the reload overlay says so and offers to clear it.

## 2. Your colours for other programs

Strand ships no themes for other programs. It writes your palette in
forms any program, or any of the community's base16/base24 templates,
can use.

Make the template, `colors.css.tmpl`, in your config directory. It is
not a `.strand` file: it is the text to write, with holes.

```css level=5 file=colors.css.tmpl
:root {
  --accent: {{ $accent }};
  --on-accent: {{ $on_accent }};
  --surface: {{ $surface }};
  --fg: {{ $fg }};
  --fg-muted: {{ hex($fg.muted, alpha: true) }};
  --glow: {{ hex($accent.alpha(0.4), alpha: true) }};
}
```

Then make `colors.strand`:

```strand level=5 file=colors.strand
// colors.strand: keeps ~/.cache/strand/colors.css in step with the theme
file "~/.cache/strand/colors.css" { template: "colors.css.tmpl" }
```

Open `~/.cache/strand/colors.css`: each hole is replaced by its value,
a colour written `#rrggbb`. Run `strand set theme.look mocha` and the file is
rewritten with Catppuccin's colours, once, after the switch (never with
the colours halfway through it). A stylesheet, a web dashboard or a
script can read these custom properties.

**A hole is `{{ expression }}`**, any expression over your tokens. A
colour on its own is written `#rrggbb`. `hex(c, alpha: true)` writes
`#rrggbbaa`, which `$fg.muted` needs since it is translucent; a
translucent colour without `alpha: true` is an error, never quietly
made opaque. `argb(c)` writes `0xaarrggbb`. A literal `{{` is
`{{ "{{" }}`. An error names the template's line and column, and
nothing is written until it is fixed.

Templates can read a little more than props can:

- `$surface.light()` and `$surface.dark()` are a token in the other
  mode, so one file can carry both: with `look` on `auto` and a dark
  desktop, `{{ $surface.light() }}` is the surface you would have in
  light mode. When the theme gives the same mode either way (`mocha` is
  always dark), there is no other mode, and the hole needs a fallback:
  `{{ $surface.light() ?? $surface }}`.
- `.red()`, `.green()` and `.blue()` (0 to 255) and `.opacity()` (0 to
  1) take a colour apart, for formats that want numbers.
- `$palette.name` is the scheme's name, and `$palette.mauve`,
  `$palette.base0d` and so on are the source's own colours by their own
  names. They work in props too: a config ported from a Catppuccin
  shell can say `bg: $palette.mantle ?? $surface`, the fallback for a
  palette that has no `mantle`.

**`file "path" { … }`** keeps one file in step. It may stand at the top
level of any `.strand` file, as here and in `theme.strand`, since it
draws nothing. Two `file`s may not write the same path. It writes
only when the text would change, atomically, and catches up when the
shell starts. It never overwrites a file it did not write: if
`colors.css` already exists, Strand asks first. Removing the `file`
stops the updates and leaves the file where it is; put the `file` back
and Strand writes over it again, with any edit you made. Editing
`colors.css.tmpl` rewrites it at once.

For one line, `text:` replaces the template file, as in the last line
of `theme.strand`: `file "~/.cache/strand/accent.txt" { text: $accent }`.
`text:` is an ordinary expression, so it can read more than the theme:
a settings field, a `state`, a service. Then the file follows those
too, and waits until a service it reads has answered, so a default is
never written over a good file:

```
file "~/.cache/strand/now-playing.txt" { text: media.title ?? "" }
```

A file is written at most twice a second, and `text: null` leaves it as
it is.

To tell a program its colours changed, add `run:`, a command run 200 ms
after the file is written. Running a program needs your permission,
`permit exec` (section 3):

```
permit exec "notify-send"
file "~/.cache/strand/colors.css" { template: "colors.css.tmpl"; run: ["notify-send", "Colours updated"] }
```

**`strand export`** writes the same things once, to standard output or,
atomically, to a file with `-o`:

```
strand export json                                  # the palette as data
strand export base24 -o ~/.cache/strand/base24.yaml # for base16/base24 templates
strand export --template ~/.config/strand/colors.css.tmpl  # any template of yours
```

It asks the running shell; with none running it works the theme out
from your config, and says "run strand once, or fix the theme" if it
cannot.

## 3. Services of your own

Strand's services cover the usual things; look in the
[reference](../reference/services.md) before reaching for `/proc` or
the compositor's command line:

- audio: each program's stream with its own volume (`audio.streams`).
  For a stream `st`, `st.device` is where it plays (an id of
  `audio.sinks`) and `st.move_to(dev)` sends it to another output, such
  as the headphones. A headset's modes are `for p in
  audio.sink.profiles key p.name`, each switched by `p.select()`. A
  microphone light is `audio.streams.any(s => s.direction == input)`,
  and `video.streams` lists the programs taking video, for a camera or
  screen-cast light;
- battery, with the charge UPower recorded over past hours
  (`battery.history(10800s)`) and whether the machine runs from it
  (`battery.on_battery`, true only while unplugged);
- bluetooth, with a pairing dialog for a device that asks for a PIN or
  a code: a panel with `open: bluetooth.request != null`, answered by
  `respond(typed)`, `accept()` or `reject()`;
- brightness, the screen's and the keyboard's backlights
  (`brightness.level`, and `brightness.keyboard` where
  `brightness.keyboard_present`);
- drives, the removable ones plugged in (`drives.all`), each
  filesystem mounted by `v.mount()` and the drive made safe to pull by
  `d.eject()`;
- network, with the bytes a second in and out (`network.rx`,
  `network.tx`) and your saved connections, a VPN toggle being
  `c.up()` and `c.down()` on an item of `network.connections`;
- media, with every player (`media.players`) and `p.select()` to make
  one the player `media.*` follows, and the player's own shuffle, loop
  and volume (`media.shuffle`, `media.loop = playlist`,
  `media.volume`), each with a `can_` field saying the player takes it;
- memory: in use, cached, free and swap;
- the power profile, from power-profiles-daemon (`power.profile =
  power_saver`, and the `power.profiles` it offers);
- the compositor: its binding mode (`wm.mode`), each window's place
  (`win.rect`) and `win.move_to(ws)`, the keyboard's layouts
  (`keyboard.next_layout()`);
- idle: a screensaver is `panel Saver { open: idle.after(300s) }`, and
  `inhibit_idle: caffeine` on a bar keeps the screen awake while
  `caffeine` is true, with no idle daemon or `systemd-inhibit`.

For the rest, you declare one. Make `services.strand`:

```strand level=5 file=services.strand
// services.strand: services Strand does not ship
service ppd from dbus system "net.hadess.PowerProfiles" { profile: text rw = ActiveProfile }
service host from file "/proc/sys/kernel/hostname" { name: text }
service temps from poll ["sensors", "-j", "coretemp-*"] every 5s { cpu: float = temp1_input }
permit exec "sensors"
```

Nothing shows yet; the control centre in the next section reads all
three. A service starts when something first reads it and stops a few
seconds after the last reader goes, as the built-in ones do.

**`from dbus`** reads a D-Bus object. `ppd` is the power profiles
daemon on the system bus, and its `profile` field is the daemon's
`ActiveProfile` property. Strand already has the power profile as
`power`; `ppd` is declared here only to show how a daemon is read. `rw`
marks the field writable: assigning `ppd.profile = "power-saver"` in a
handler (or binding it with `<->`) sets the property, which the control
centre below does when you click a profile. Strand checks every field
against the object's introspection, so a misspelt property is an error
with a did-you-mean. If the daemon is not running, that is a warning: your
config is not broken because a daemon is down.

A field follows its property as the daemon signals each change. A few
properties change without a signal (logind's `Docked` is one), and the
object's introspection says so: Strand warns about a field bound to one
(`check::dbus_unfollowed`), since it would keep the value it read at
start. The laptop's lid does signal, through UPower. To lock the screen
when the lid closes, also on a dock where the system ignores the lid,
declare `service upower from dbus system
"org.freedesktop.UPower" { lid_closed: bool = LidIsClosed }` in level 4's
`lock.strand` and add the handler `on change upower.lid_closed { if
upower.lid_closed { locked = true } }` there. If another program locks
your screen, write `session.lock()` in place of `locked = true`: it asks
logind to lock the session.

**`from file`** reads a file and watches it. The kernel keeps the name
your computer runs under in `/proc/sys/kernel/hostname`: one word, on
every Linux system. A file that is neither JSON nor `key=value` lines
is read whole, whatever the key: `host.name`
is that word. Files under `/proc` change without saying so, so after you
rename the machine `host.name` shows the new name once the service
starts again: when Strand restarts, or after nothing has read it for a
few seconds. A JSON file is read by key. So is a file of `key=value` (or
`key: value`) lines such as `/etc/os-release`, with blank lines and `#`
comment lines skipped and the double or single quotes around a value
removed, but only when every other line is a pair: one line that is
neither makes the whole file text again, and every field reads all of
it. A field without `= key` reads the key with its own name.

A field typed `Date` reads the date text files and APIs write, not only
a record of `year`, `month` and `day`: `"2026-11-07T19:59:32Z"` (RFC
3339), `"Sat, 07 Nov 2026 19:59:32 +0000"` (RFC 2822, as RSS writes
it), `"2026-11-07"` (a date with no time of day), and Unix time as a
number, seconds or finer (told apart by the count of digits). An instant is shown in your own time
zone. Make it `Date?` when the source may leave it out or write
something else: a date that cannot be read is then `null`, and
[`strand watch`](../../site/start/running.md#watch-what-it-does), which
prints what the running shell does, says what it held.

A file or a command's output can be XML too: an RSS feed, an nmap scan,
a GPX track. Each element is a record whose fields are its attributes
and its child elements, found by name (`creator` finds `dc:creator`),
and a field typed as a list takes every element of its name, so `type
Post { title: text?; link: text; pubDate: Date?; category: [text] }` and
`posts: [Post] = item` read a feed's items. [Data from the web and from
tools](../../site/how-to/data-from-the-web.md) has whole examples.

**`from dir`** lists a directory's files and watches it:
`service walls from dir "~/Pictures/walls" { files: [File] }` gives
`walls.files`, each file's `path`, `name`, `modified` date and `size`,
by name, and a wallpaper picker is `for f in walls.files key f.path`.
A file you add or delete shows at once, without polling; hidden files
and folders inside are left out.

**`from poll … every T`** reads again every `T`, but only while
something on screen reads it. A
[`graph`](../reference/elements.md#graph) with a `history` keeps it
reading while hidden too, but less often: every twentieth of that
`history` (60 s when you write none), and never more often than every
`T` or every 2 s. Given a file path (`"/sys/class/…"`), it reads the
file. Given a command, it runs it: `sensors -j` prints JSON, and
`= temp1_input` finds the first `temp1_input` in it, however deep.
Values are converted to the declared type.

If you have no `sensors` command, install it (`lm_sensors` on Arch and
Fedora, `lm-sensors` on Debian and Ubuntu); until then `temps.cpu` stays
`0`. `sensors` alone lists every chip it knows (the ACPI thermal zone, the
graphics card, the disks), each with its own `temp1_input`, and the
first one found is not always the CPU's. `"coretemp-*"` asks for
Intel's CPU sensor only, whose `temp1_input` is the whole package. On
an AMD processor write `"k10temp-*"` instead (its `temp1_input` is
`Tctl`). Run `sensors` in a terminal to see the chip names your
machine has. With no chip of that name, `sensors` fails every 5 s and
`temps.cpu` keeps its last value, or `0` if no read has worked yet.
`strand watch` then says why, once, with what `sensors` printed:
``service `temps`: `sensors` failed (exit status: 1): Specified
sensor(s) not found!``. It says so again only after a read has worked in
between.

**`permit exec` lists the programs your config may run.** A service
that runs a command (`from poll` of a command, or `from listen`), an
action and a `file`'s `run:` are errors without it, so the programs a
config starts are all named in one place you can read. `permit exec`
with no list allows any. The permit is written in the config itself:
it shows you what a config someone shared would run, and stops
nothing its author chose to allow. A config can also write files,
call D-Bus methods and launch apps with no permit, so read one before
running it as you would a shell script.

**`from listen`** runs a command and reads each line it prints as an
update, for programs that report changes as they happen:
`service player from listen ["playerctl", "--follow", "status"] { status: text }`,
with `permit exec "playerctl"`, has `player.status` follow your media
player as it plays and pauses. Lines that come faster than a frame are
merged, so the fields show the latest; when every line matters (a log,
a stream of events), handle `line` instead: with `state log = ""`,
`on player.line(doc) { log = log + doc.status + "\n" }` runs once a
line, with that line's fields in `doc`.

**`action` runs a command from a handler.** For what no service does
(a tool with only a command line, a script of your own), declare the command once at the top level, its
parameters in it, and call it like a function:
`action shot(file: path) ["grim", file]`,
with `permit exec "grim"`, then `on click { shot("~/Pictures/shot.png")
}` saves a screenshot. Each
parameter is exactly one argument of the program, as it is: a name
with spaces or quotes is never split, and no shell stands between
strand and the program. A `path` parameter's `~/…` is your home folder,
as everywhere strand takes a path; a `text` one is passed as written. (The program reads the argument its own way:
`["sh", "-c", cmd]` runs `cmd` as a shell script, and `strand check`
warns about that; a value starting with `-` may look like an option.) The
program must be written out and allowed by `permit exec`, so every
command your config can run is listed where it is declared: `strand
check` lists them all with their parameters. The command runs on its
own, detached; if it cannot start or exits with an error, the terminal
running `strand run` and `strand watch` say so. A `from dbus` service
can declare actions too, calling a method of its object:
`action hold(profile: text, reason: text, app: text) = HoldProfile`
in `ppd`'s block is `ppd.hold("performance", "gaming", "strand")` in a
handler, checked against the object's introspection as its fields are.

**An action can give back what its command prints.** Write the type
after the parameters: `action calc(q: text) -> text ["qalc", "-t", q]`
(with `permit exec "qalc"`). Then `calc(query)` is not something to run
from a click but a value that loads, like `apps.search(query)` in the
launcher: `text calc(query) ?? ""` shows the answer and runs the
command again each time `query` changes, ending the run before if it
has not finished. While it runs, `.pending` is true and the last answer
stays shown; if the program fails, `.error` says how. A `text` result is
what the program printed; a number, an enum, a record or a list is read
from it as a `from poll` service reads a command's output (JSON, XML or
`key=value` lines into the type's fields, and a list from plain text a
line an item). In a handler, `let r = await
calc(q)` waits for it.

**An action's name tells whether it runs, and stops it.** A screen
recorder runs until you stop it:
`action rec(file: path) ["wf-recorder", "-f", file]`, with `permit exec
"wf-recorder"`. `rec.running` is true while its command runs,
`rec.started` is when it began (a `Date`, to the minute), and
`rec.stop()` in a handler stops it the way Ctrl-C in a terminal would,
so the recorder finishes its file; one that ignores that is ended after
a few seconds. One button does both: `on click { if rec.running {
rec.stop() } else { rec("/tmp/clip.mp4") } }`, and `text rec.running ?
"Stop" : "Record"` labels it. `rec.error` says why its last command
failed, if it did: it could not start, or exited non-zero, so a button
can show that instead of doing nothing. An action with a result has
`running`, `started` and `stop()` too: `calc.running` while any of its calls runs, and `calc.stop()`
ends them, each call's `.error` saying it was stopped.

For a service none of these can describe, write it in Rust (section 7).

## 4. A control centre

Make `control.strand`:

```strand level=5 file=control.strand
// control.strand. Bind a key to: strand toggle control.open
export state open = false
enum View { main, devices }

fn degrees(c: float) -> text { join("", c.round(), "°") }

component Tile(label: text, active: bool = false) tokens { radius: $radius.lg; pad: $space.3 } {
  col { grow: 1; gap: $space.2; pad: $Tile.pad; radius: $Tile.radius; bg: $surface.hi
    when active { bg: $accent.container }
    text label { font: $font.caption; color: $fg.muted }
    slot                                           // the caller's children go here
  }
}

panel Control {
  screens: focused; layer: overlay; anchor: top_right; margin: $space.2; keyboard: on_demand
  open: <-> open
  enter { opacity: 0; x: 24 }
  state view = main
  on show { view = main }
  col { width: 360; pad: $space.3; gap: $space.3; radius: $radius.xl
        bg: $surface.alpha(0.86); blur: 32; shadow: $elevation.xl
    set { $surface: $surface.mix($accent, 4%) }    // a tinted surface for this panel
    row { align: center; gap: $space.2
      text host.name { grow: 1; weight: 600; ellipsis: end }
      text degrees(temps.cpu) { font: $font.mono; color: $fg.muted }
    }
    pages current: view {
      page main {
        col { gap: $space.2
          Tile "Appearance" { segmented { options: Look; value: <-> theme.look } }
          row { gap: $space.2
            set { $Tile.pad: $space.2 }
            Tile "Volume" { slider { value: <-> audio.sink.volume } }
            if brightness.available { Tile "Brightness" { slider { value: <-> brightness.level } } }
          }
          Tile "Power profile" {
            row { gap: $space.1
              for p in ["power-saver", "balanced", "performance"] key p {
                text p { grow: 1; font: $font.caption; color: $fg.muted
                  when ppd.profile == p { color: $accent; weight: 600 }
                  on click { ppd.profile = p }
                }
              }
            }
          }
          Tile "Bluetooth" { active: bluetooth.powered
            row { gap: $space.1
              button bluetooth.powered ? "On" : "Off" { grow: 1; on click { bluetooth.powered = !bluetooth.powered } }
              button "Devices ›" { grow: 1; on click { view = devices } }
            }
          }
        }
      }
      page devices {
        col { gap: $space.1
          row { align: center; gap: $space.2
            button "‹" { on click { view = main } }
            text "Bluetooth devices" { grow: 1; weight: 600 }
          }
          for d in bluetooth.devices {
            row { pad: $space.2; gap: $space.2; radius: $radius.md; align: center
              when hover { bg: $surface.hi }
              on click { if d.connected { d.disconnect() } else { d.connect() } }
              icon d.icon { size: 20 }
              text d.name { grow: 1; ellipsis: end }
              if d.connected { text "Connected" { font: $font.caption; color: $accent } }
            }
          }
        }
      }
    }
  }
}
```

Bind a key to `strand toggle control.open` and press it. A panel slides
in at the top right: your system's name and CPU temperature, then tiles
for the look, volume, brightness (on a laptop), the power profile in
use (click one to switch) and Bluetooth. Pick "mocha" and the panel itself changes colour as
you watch. "Devices ›" slides to a second page that lists your Bluetooth
devices; "‹" slides back. `keyboard: on_demand` gives the panel the
keyboard when you click it.

```example guide-5-control
```

**`pages current: view { page main { … }; page devices { … } }`** shows
one page at a time: the `page` whose name is `view`'s value. Changing
`view` slides from one to the other. A page that is not shown is taken
down, so what it reads stops: the device list is not followed while you
are on the main page. Page names are values of `current`'s type, here
the `View` enum's variants.

**`slot` is where a component puts the children you give it.**
`Tile "Volume" { slider { … } }` draws the tile's box and label, and the
slider where `Tile` wrote `slot`. Every tile looks the same; what is in
it is up to the caller. A component without `slot` takes no children.

**`fn degrees(c: float) -> text { … }` is a function of your own.** Its
body's last line is its value. A `fn` is pure: it computes a value
from its arguments and cannot assign, call an action or `await`, so
calling it anywhere is safe. The builtin functions it can use are listed
in [the function reference](../reference/functions.md): besides `pct`
and `dur`, `num(x, digits: 1)` writes a number with fixed decimals,
`bytes(n)` a size (`1.5 GiB`), `number(t)` reads a number from text
(`null` when it is not one), `sin`, `cos`, `atan2`, `sqrt` and `pi` do
geometry (angles in degrees, clockwise from the right, so a half turn
is `180deg`, not `pi`), and a list folds with
`xs.reduce(0, (sum, x) => sum + x)` and grows with `xs + [x]`.

A panel with many tiles can let them flow: `row { wrap: true; … }`
runs its children on in another row when one is full. A strip wider
than the panel scrolls sideways in `scroll { axis: horizontal; snap:
true; … }`, which settles each wheel step and swipe on a tile's
start.

**`component Tile(…) tokens { radius: …; pad: … }` gives the
component tokens of its own,** read inside as `$Tile.radius` and
`$Tile.pad`. They are the knobs someone using `Tile` can turn without
editing it.

**`set { … }` overrides tokens for a node and everything inside it.**

- `set { $surface: $surface.mix($accent, 4%) }` on the panel's column
  gives the whole panel a surface tinted with the accent. On the right,
  `$surface` is the value from outside, so this is not a loop. Tokens
  derived from `$surface` derive again inside: every tile's
  `$surface.hi` is a step up from the tinted surface, not the normal
  one.
- `set { $Tile.pad: $space.2 }` on the row of sliders makes the two
  tiles in it tighter. The other tiles keep `$space.3`.

**`for p in [...] key p`** loops over a list you wrote. Service items
(workspaces, devices) carry their own keys; your own data needs one,
and `key p` says each name is its own key. Strand uses keys to tell
items apart when the list changes, so leaving it out is an error.

`segmented { options: Look; value: <-> theme.look }` reads `Look`, the
enum from `theme.strand`, and `theme.look`, its exported state. An
`enum` is shared by every file; a `state` is shared only when it is
exported.

## 5. A dock

Make `dock.strand`:

```strand level=5 file=dock.strand
// dock.strand: a dock on every monitor. Drag icons to reorder; right-click to unpin
type Pin { app: AppId; label: text }
state pins: [Pin] key app = [
  Pin(app: "firefox", label: "Firefox"),
  Pin(app: "org.gnome.Nautilus", label: "Files"),
] persist

keyframes hop { 0%, 100% { y: 0 }; 40% { y: -10 }; duration: 450ms }

bar Dock {
  edge: bottom; height: 64; margin: 0, $space.2, $space.2
  bg: $surface.alpha(0.72); blur: 24; radius: $radius.xl; shadow: $elevation.md
  row { grow: 1; justify: center; align: center; gap: $space.2
    on drop(p: Pin, at: int) { pins.move(p.app, at) }
    for p in pins key p.app {
      let app = apps.all.get(p.app)   // the installed app, or null
      image app?.icon ?? "application-x-executable" { size: 44; drag: p; tooltip: p.label
        enter { scale: 0; opacity: 0 }
        when app == null { opacity: 0.4 }
        when hover { scale: 1.15 ~ $motion.bouncy }
        on click     { app?.launch(); play hop }
        on secondary { pins.remove_key(p.app) }
      }
    }
  }
}
```

A dock appears at the bottom of every monitor. Point at an icon and it
grows with a bounce; click it and it hops while the app starts. Drag an
icon along the dock and the others glide out of its way. Right-click
one to unpin it. Your order is kept across restarts.

To pin other apps, change the list in the file. Once you have dragged or
unpinned an icon, Strand keeps your list over the file's: to start again
from the file's, put `@reset` in front of `state pins`, save, and take
it out again (level 4).

```example guide-5-dock
```

An app id is its desktop file's name without `.desktop`
(`org.gnome.Nautilus`). A pin whose app is not installed shows a faded
generic icon, so you can still drag it or right-click it away.

**`type Pin { app: AppId; label: text }` declares a record**, a value
with named fields. Build one with its name and named arguments:
`Pin(app: "firefox", label: "Firefox")`.

**`state pins: [Pin] key app = […]` is a keyed list.** `[Pin]` is a
list of pins, and `key app` says each pin is known by its `app`. Change
it with `pins.push(p)`, `pins.insert(i, p)`, `pins.remove_key(k)`,
`pins.move(k, i)` and `pins.update(k, …)`; removing a key that is not
there does nothing. `pins.get(k)` reads the pin with key `k`, `null`
when there is none, while `pins[0]` is still the first. Because each
item is known by its key, an icon keeps its place, its animation and
anything it holds when the order changes, and glides to its new spot. `persist` keeps the
list across restarts.

**A dictionary remembers one value per key**, when there is no record
to keep in order. A `[int: text]` holds one `text` for each `int` key:
`state last_win: [int: text] = [] persist` holds a window id for each
workspace number. `last_win[3]` reads one, `null` when there is none,
so it is written `last_win[ws.id] ?? ""`; in a handler,
`last_win[3] = id` sets it and `last_win.remove(3)` forgets it. Walk it
with `for e in last_win.entries`, each entry a `key` and a `value`.
[Remembering things by key](../../site/how-to/remembering-by-key.md)
has the whole file, and does the same for a wallpaper for each monitor
and a short name for each app.

**Drag and drop.** `drag: p` makes the icon draggable, carrying its
pin. `on drop(p: Pin, at: int)` on the row receives it with the index
where it was dropped, and `pins.move` puts it there. Things dragged
from other programs (files, apps, text) arrive as a `Drop` value:
`on drop(d: Drop, at: int)`.

**`~` picks a node's animation for one prop.** Sizes, positions, colours
and the like spring with the theme's motion, while fonts and spacing
change at once. `scale: 1.15 ~ $motion.bouncy` uses the bouncy
spring instead, while this `when` applies. `~ 200ms` animates over a
fixed time, `~ ease(out_back, 300ms)` with an easing curve, and
`~ instant` not at all.

**`keyframes hop { … }` is a timed animation**: at 40% of its 450 ms
the icon is 10 px up, at 0% and 100% where it belongs. `play hop` in a
handler plays it once on the node the handler is on.

**`let app = apps.all.get(p.app)`** reads the installed app by its
key, the pin's id, or `null` when it is not installed: `apps.all` is a
keyed list of `App`s, each known by its `id`, as a pin is by its
`app`. You need the app itself, not its id, to call `launch()`.
`app?.icon` is `null` when `app` is, and `?? "application-x-executable"`
puts the generic icon in its place; `app?.launch()` does nothing when
`app` is `null`.

Draw one icon for every pin, also when its app is not installed. The
`at` a drop reports counts the icons in the row, and `pins.move` counts
the pins in the list, both without the one you are dragging. If a pin
drew no icon, the two counts would differ and a dragged icon would land
one place off.

With more than one monitor there is a dock on each, and you can drag
an icon from one to another. `at` leaves the dragged pin out of the
count on both, so the pin lands where you let it go on either dock.

### Icons that swell toward the pointer

A dock can grow its icons by how near the pointer is, smoothly, rather
than one icon at a time. Change the row and the icon in `dock.strand`:

```strand level=5 file=dock.strand
// dock.strand: a dock on every monitor whose icons swell toward the pointer
type Pin { app: AppId; label: text }
state pins: [Pin] key app = [
  Pin(app: "firefox", label: "Firefox"),
  Pin(app: "org.gnome.Nautilus", label: "Files"),
] persist

keyframes hop { 0%, 100% { y: 0 }; 40% { y: -10 }; duration: 450ms }

bar Dock {
  edge: bottom; height: 64; margin: 0, $space.2, $space.2
  bg: $surface.alpha(0.72); blur: 24; radius: $radius.xl; shadow: $elevation.md
  row { id: icons; grow: 1; justify: center; align: center; gap: $space.2
    on drop(p: Pin, at: int) { pins.move(p.app, at) }
    for p in pins key p.app {
      let app = apps.all.get(p.app)
      image app?.icon ?? "application-x-executable" { size: 44; drag: p; tooltip: p.label
        cursor: pointer
        // How far the pointer is from this icon's centre, along the row.
        let off = (icons.pointer?.x ?? -1000) - (self.box.x - icons.box.x + 22)
        scale: 1 + 0.4 * (1 - off.abs() / 120).max(0)
        enter { scale: 0; opacity: 0 }
        when app == null { opacity: 0.4 }
        on click     { app?.launch(); play hop }
        on secondary { pins.remove_key(p.app) }
      }
    }
  }
}
```

Run your pointer along the dock: the icon under it is 1.4 times its
size and its neighbours a little less, by how far they are, so the
swell follows the pointer instead of jumping from icon to icon.

```example guide-5-dock-swell
```

**`icons.pointer` is where the pointer is in the row**, a point with
`x` and `y` measured from the row's top-left corner, or `null` while
the pointer is not over it (`?? -1000` puts it far away then, so
nothing swells). Any node has one; `self.pointer` is the node's own.
It changes at most once a frame. While you hold a press that began on
a node, its `pointer` keeps following, even off the node. It is measured
from where the node was when you pressed, so you can move a node by its
own `pointer` and it stays under your hand.

**`self.box` is the icon's place on the dock**, so `self.box.x -
icons.box.x + 22` is its centre along the row. `.abs()` is a number's
distance from zero and `.max(0)` keeps it from going below zero.

**`cursor: pointer` shows the hand over an icon**, as over a link; a
node without one shows the arrow, an input the text cursor. To ask
before unpinning, open a menu where you right-clicked: give the icon a
box around it holding `popup { anchor: pointer; open: <-> menu; … }`
with an "Unpin" button, and set `menu = true` in `on secondary`.
**`anchor: pointer`** opens the popup at the click rather than below
its element: a context menu.

## 6. Shaders, canvas, thumbnails, SVG and icons

This section shows the syntax without steps to copy. The shader, the SVG
and the icons need files of your own beside the config.

- **Shaders.** `shader "aurora.wgsl" { u_speed: 0.4; u_tint: $accent }`
  runs your own WGSL fragment shader; props named `u_…` are its
  uniforms, and may be any expression, tokens included. It is checked
  when the config loads and reloads when you save the `.wgsl` file. It
  runs on the GPU. Without a usable one it draws nothing, and
  `strand report` says why (a `GPU:` warning in the log says it too).
  A uniform moves like any prop: `u_burn: 0 ~ 900ms; exit { u_burn: 1 }`
  takes it to 1 as the element leaves. A whole file is at the end of this
  section.
- **Shaders over your own elements.** Give a shader children and it draws
  them: `shader "burn.wgsl" { u_burn: 0; row { … } }` lays the row out as
  usual, and the file reads it as the texture `strand_input`, to bend,
  tear or recolour it. Clicks go to where an element is laid out, not to
  where the shader draws it. Without a usable GPU the children show as
  they are.
- **Canvas.** `canvas { draw: (c) => … }` draws with code: `c.line`,
  `c.rect`, `c.circle` and `c.text`, painted with `c.fill` and
  `c.stroke`, sized by `c.width` and `c.height`. Use it for charts and
  visualisers the built-in `graph`, `arc` and `spectrum` do not cover;
  `audio.levels(audio.sink, 24)` is the sound playing now as 24 numbers
  from 0 to 1, low pitch first, for a visualiser you draw yourself. With
  `let lv = audio.levels(audio.sink, 8)`, this draws eight bars:
  `canvas { width: 80; height: 24;
  draw: (c) => { for i in [0, 1, 2, 3, 4, 5, 6, 7] { c.rect(i * 10,
  c.height * (1 - lv[i]), 8, c.height * lv[i]) }; c.fill($accent) } }`.
  Shapes collect into one path, and `c.fill` or `c.stroke` paints the
  shapes since the last paint, then starts a new path: to fill and
  stroke a shape, draw it again before the stroke. A shape with no paint
  after it draws nothing, `c.fill` before any shape paints the whole
  canvas, and later paints cover earlier ones. For shapes of your own,
  draw a path point by point: `c.move(x, y)` starts it, `c.to(x, y)`
  draws a line on, `c.arc(x, y, r, from: a, to: b)` an arc of a circle
  (angles clockwise from the right, as `rotate` turns), and `c.close()`
  joins it back to its start. `c.move(20, 20); c.arc(20, 20, 16, from:
  -90deg, to: -90deg + share * 360deg); c.close(); c.fill($accent)` is a
  pie slice. `c.fill(paint, evenodd: true)` lets a shape inside another
  cut a hole: two circles make a ring. `draw` runs again when what it
  reads changes, not every frame, so it cannot read `t` (the time in
  seconds, new every frame) or `wave(…)` (a number that swings with
  time); to animate a canvas, animate its own props (`rotate: t *
  90deg`), or use a shader.
- **Thumbnails.** `thumbnail w` shows a window `w` live, while it is
  on screen, and `thumbnail screen` a still of a monitor, taken each
  time it is shown: `for s in screens.all key s.id { thumbnail s }` is
  an overview of your monitors. A still is taken just before the
  surface showing it appears, so on its own monitor it shows what was
  there; one that appears later in a surface already open is taken
  then, and shows that surface. In a `lock`, `thumbnail screen` is the
  desktop as it was just before the lock covered it, on each monitor's
  lock; a monitor plugged in while locked has no still and draws
  nothing, so the lock's own background shows there. To style that
  monitor its own way, name the thumbnail and read `blank`:
  `thumbnail screen { id: still }`, then `when still.blank { … }`.
  With `thumbnail screen` in your lock, anyone at the machine
  sees your desktop as you left it, open windows and all, at the size
  you draw it. A still from before its surface appeared is not taken
  again while it shows: enlarge it later and it is scaled up.
- **SVG layers.** `svg "gauge.svg" { #needle { rotate: level * 270deg } }`
  draws an SVG and binds props to the element with `id="needle"` inside
  it: `rotate`, `scale`, `x`, `y`, `opacity` and `fill`. Draw a gauge
  in an editor, name the needle, and it turns with your data. Its path,
  like an `image`'s, is relative to your config directory:
  `svg "icons/gauge.svg"` is in the `icons` folder beside your files.
- **Your own icons.** Put SVG or PNG files in an `icons/` folder beside
  your config and name them as an icon theme would: `icon "wifi"` draws
  `icons/wifi.svg` (or `wifi-symbolic.svg`, or a `.png`), and on a
  machine without the file it falls back to the icon theme. A file
  whose name ends in `-symbolic` is drawn in `color`, like a theme's
  symbolic icon; any other is drawn as you made it. Every icon name is
  looked up there first, so `icons/firefox.svg` also replaces Firefox's
  icon wherever an app's or tray item's icon is shown. Adding, editing
  or removing a file there redraws the icons at once.

This is a whole shader file. It burns away what the element holds from
the bottom up as `u_burn` goes from 0 to 1:

```wgsl
@group(1) @binding(0) var<uniform> u_burn: f32;

@fragment
fn main(v: StrandVertex) -> @location(0) vec4<f32> {
    let c = textureSample(strand_input, strand_sampler, v.uv);
    // How far above the fire this pixel is.
    let above = 1.1 - v.uv.y - 1.1 * u_burn;
    let fire = vec4<f32>(1.0, 0.45, 0.1, 1.0) * c.a;
    return mix(fire, c, smoothstep(0.0, 0.1, above)) * step(0.0, above);
}
```

A card that burns as it is dismissed is then `shader "burn.wgsl" {
u_burn: 0 ~ 900ms; exit { u_burn: 1 }; row { … } }`.

- Each `u_…` prop is a `var<uniform>` of the same name in `@group(1)`,
  with a binding number of its own; a file has at most 11. A number, a
  length (in pixels), an angle (in radians) or a duration (in seconds) is
  an `f32`, a colour a `vec4<f32>`, and two to four comma values
  (`u_dir: 1, 0`) a `vec2<f32>` to `vec4<f32>`.
- Strand supplies `StrandVertex`, `strand_input`, `strand_sampler` and
  `strand`. `v.uv` runs from 0 to 1 across the element, from its top left
  corner. `strand.time` is the seconds since the element appeared,
  `strand.size` its size in pixels, `strand.scale` the monitor's scale,
  and `strand.pointer` where the pointer is in it, in pixels (`-1, -1`
  when it is elsewhere).
- The colour a file returns, and those it reads, have their red, green
  and blue already multiplied by their alpha: half-transparent white is
  `vec4<f32>(0.5)`.
- An element turned with `rotate` is given to its file as it looks,
  turned, in the upright box around it.

## 7. Plugins

When no `from dbus`, `from file`, `from dir`, `from poll` or `from
listen` service can describe what you need, a service can be written in Rust and built
into your own `strand` binary. [The plugin page](plugins.md) shows how.

## What you have

| File | Holds |
| --- | --- |
| `theme.strand` | `Look`, the settings, your token sets and `accent.txt` |
| `colors.strand` and `colors.css.tmpl` | your colours as CSS custom properties |
| `services.strand` | `ppd`, `host` and `temps` |
| `control.strand` | the `Control` panel and `Tile` |
| `dock.strand` | `Pin`, the pins and the `Dock` bar |

Together with levels 1 to 4 you have a bar on every monitor, an OSD,
notifications, a launcher, a lock screen, a password dialog, a settings
window, a control centre and a dock.
