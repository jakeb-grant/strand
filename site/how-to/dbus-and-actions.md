# Calling a D-Bus method or a declared action

Strand's [built-in services](../concepts/services.md) cover the usual
things. For the rest, a config declares what it needs in a line or two:
a D-Bus object's properties and methods, or a command to run. Handlers
then call them like functions, and `strand check` checks every call.

## The files

```strand file=services.strand
// services.strand: what no built-in service does
permit exec "grim", "qalc", "wf-recorder"

service ppd from dbus system "net.hadess.PowerProfiles" {
  profile: text rw = ActiveProfile
  action hold(profile: text, reason: text, app: text) = HoldProfile
}

action shot(file: path) ["grim", file]
action calc(q: text) -> text ["qalc", "-t", q]
action rec(file: path) ["wf-recorder", "-f", file]
```

```strand file=bar.strand
state query = ""

bar Top {
  edge: top; height: 32
  bg: $surface; font: $font.ui; color: $fg
  split { pad: 0, $space.3
    start { gap: $space.2
      button "Screenshot" { on click { shot("~/Pictures/shot.png") } }
    }
    center { gap: $space.2
      input { width: 160; text: <-> query; placeholder: "2 + 2" }
      text calc(query) ?? "" { color: $fg.muted }
    }
    end { gap: $space.2
      button ppd.profile { on click { ppd.hold("performance", "a long build", "strand") } }
      button rec.running ? "Stop" : "Record" {
        on click { if rec.running { rec.stop() } else { rec("/tmp/clip.mp4") } }
      }
    }
  }
}
```

Here "2 + 2" is typed and `calc` answers, then Record is clicked:

```example dbus
```

## A D-Bus object as a service

`service ppd from dbus system "net.hadess.PowerProfiles" { … }` is the
power profiles daemon on the system bus.
Strand's built-in `power` service already reads and sets the profile
(`power.profile`), so you need `ppd` only for `HoldProfile`, which
`power` does not do.

- **`profile: text rw = ActiveProfile`** is its `ActiveProfile`
  property, read as `ppd.profile` and followed live. `rw` makes it
  writable: `ppd.profile = "power-saver"` in a handler, a `<->`
  binding or `strand set ppd.profile balanced` sets the property.
- **`action hold(…) = HoldProfile`** declares one of the object's
  methods. A handler calls it as `ppd.hold("performance", "a long
  build", "strand")`; each parameter is one argument of the method.
  The call does not hold the service up, and its answer is waited for
  however long the daemon takes.
- **Its name without a call is its state.** `ppd.hold.running` is true
  while a call waits for its answer. When the daemon refuses one,
  `ppd.hold.error` is its error name and message (bolt, the Thunderbolt
  daemon, told to enroll a device it already has, gives
  `org.freedesktop.bolt.Error.Exists: device already stored`), so the
  shell can say why: `text ppd.hold.error ?? ""`. A new call clears it,
  as does an answer without an error. `.error` also says when the call
  could not be made at all (the daemon is not on the bus, or the service
  could not reach the bus), and when the service stopped before the
  answer came. A method call cannot be taken back, so there is no
  `ppd.hold.stop()`.
- **It is checked against the object's introspection**, like its
  properties: a misspelt method or property is an error with a
  did-you-mean, and so is a wrong number of arguments. When Strand
  cannot read the object's methods, they are not checked and a warning
  says so.

A service declared this way starts when the shell first reads it and
stops 5 s after its last reader goes, as the built-in ones do.

### Properties that change without a signal

A field follows its property as the daemon signals each change. Some
properties change without a signal, and the object's introspection
says so (logind's `Docked` is one). Strand warns about a field bound
to such a property, `check::dbus_unfollowed`, because it would keep the
value it read at start. Read it from something that does signal, or with
`from poll`, running `busctl get-property …` every few seconds.

### The laptop's lid

UPower signals the lid, so a `from dbus` service follows it. This one
locks the screen when the lid closes, also on a dock, where the system
leaves the lid alone:

```strand fragment
service upower from dbus system "org.freedesktop.UPower" {
  lid_closed: bool = LidIsClosed
  lid_present: bool = LidIsPresent
  on_battery: bool = OnBattery
}
on change upower.lid_closed { if upower.lid_closed { session.lock() } }
```

`session.lock()` asks the system to lock the session, and the locker you
run answers. If that is a Strand `lock` of your own, add
`on session.lock_requested { locked = true }` beside it, where `locked`
is the state that opens it ([Level 4 of the
guide](../../docs/guide/level-4.md#a-lock-screen)).

`lid_present` is false on a machine without a lid, and `on_battery`
is true while it runs from its battery (the built-in
`battery.on_battery` says the same, without declaring anything).

## A declared action runs a command

`action shot(file: path) ["grim", file]` declares a command once,
at the top level of a file. `shot("~/Pictures/shot.png")` in a handler
runs it, and `grim` saves a picture of the screen there.

- **The command is a list.** Its first item is the program, written
  out; the others are texts and the action's parameters. Each
  parameter is exactly one argument, never split on spaces (a list
  parameter one argument per item), and no shell stands between Strand
  and the program. A `path` parameter's
  `~/…` is your home folder, as everywhere Strand takes a path; a `text`
  parameter is passed as written.
- **`permit exec` lists the programs a config may run.** An action
  whose program it does not allow is a load error. `strand check`
  lists every action with its command, so you can see what a config
  runs before you run it.
- **It runs detached.** The handler does not wait for it. If the
  program cannot start, or exits with an error, Strand logs it,
  `strand watch` shows a notice, and `rec.error` says why, so the shell
  can show it too. `rec.code` is the status it ended with, `ok 0, N`
  lists the statuses that are no failure ([Exit statuses that
  are not failures](exit-statuses.md)), and `rec.lines` is what it
  printed, as a terminal shows it ([Running a long job and following it](long-job.md)).

## An action that gives back a value

`action calc(q: text) -> text ["qalc", "-t", q]` has a result type,
so its command's output is its value. In a binding, `calc(query)` is
an `Async<text>`, as `apps.search(query)` is:

- it runs when first read, and again each time `query` changes,
  ending a run still going;
- it has 10 seconds, as a polled command has;
- the last answer stays shown while the next one runs (`.pending`),
  and `.error` says why a run failed;
- `?? ""` gives the empty text until there is an answer.

A `text` result is what the program printed, trimmed. A number, a
`bool`, a colour, an enum or a `Date` is read from the printed text; a
record `type` of your own or a list is read from JSON or XML. A list can
also come from plain text, one item per line (`-> [text]` over
`pacman -Qdtq` gives one item per package), and a record from
`key=value` lines. A result cannot be a dictionary yet
(`check::dict_service`).

An XML document's root is one element, so `-> [Entry]` over an Atom feed
reads the `<feed>` itself as one entry. Declare
`type Feed { entry: [Entry] }` and `-> Feed` instead.

In a handler, `let r = await calc(q)` waits for the result.

## An action you can stop

Without a call, an action's name is its state: `rec.running` is true
while its command runs, and `rec.stop()` in a handler stops it as Ctrl-C
in a terminal would (`SIGINT`, then `SIGTERM` and `SIGKILL` if the
program will not end), so a recorder finishes its file. One button starts and
stops it, with no pid file.

## From a terminal

A service's actions can be called from a terminal too, with
`strand call`:

```sh
strand call notifications.clear
```

For a service no declaration can describe, a plugin can add one: a
binary you build from Strand's Rust library. The library is available
only from the git repository, and any commit may change it.
The guide's [plugins page](../../docs/guide/plugins.md) shows how.
