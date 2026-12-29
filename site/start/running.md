# Running a shell

This page covers making a shell, starting it, editing it while it runs
and checking it from a terminal. [Level 1 of the
guide](../../docs/guide/level-1.md) takes you through the first steps
with a small bar and explains each line of it.

## Where the config lives

A shell is a directory of `.strand` files. By default it is
`$XDG_CONFIG_HOME/strand`, or `~/.config/strand` when
`XDG_CONFIG_HOME` is not set. Every command on this page that takes a
directory uses that one when you give none.

Every `.strand` file in the directory is part of one shell, down to
three directories below it. There is no entry file and nothing to
import. Files and directories whose names start with `.` are skipped,
and symlinks are followed, so a config kept in a dotfiles repository
and linked into place works. `strand check` warns about `.strand`
files that sit deeper than three directories, since they are not
loaded.

## Make a shell

```sh
strand new
```

`strand new` writes one file, `bar.strand`, a small starter bar, and
prints where it went:

```text
wrote /home/you/.config/strand/bar.strand
start it with `strand run`
```

It makes the directory if it is missing. It refuses a directory that
already holds anything, even a hidden file, and writes nothing there.
`strand new ~/shells/test` writes into another directory instead.

## Start it

```sh
strand run
```

`strand run` stays in the foreground until the compositor goes away or
it gets SIGINT or SIGTERM (Ctrl-C in its terminal). Before it ends it
saves any settings, and any state your config marks `persist` (kept
between runs), that are not on disk yet. `strand run ~/shells/test` runs
another directory.

The starter bar ends with the battery's charge, which reads 0% on a
computer that has no battery. [Level 3 of the
guide](../../docs/guide/level-3.md#battery) hides it there.

If the directory has no `.strand` files yet, the shell starts with
nothing to show and waits: the first file you save there appears.

## Save to change it

Leave `strand run` running. Strand watches the config directory, and
each save changes the running shell instead of restarting it: a
changed value animates to its new one, and state you did not touch is
kept, such as an open popup or the text in a launcher. Files saved
together, as "save all" does, count as one change.

A save with errors leaves the last good version running. A quarter of a
second later an overlay lists the problems, and it closes once you fix
them. [Troubleshooting](../help/troubleshooting.md#the-error-overlay)
says what the overlay does.

Strand keeps a copy of the last config that had no errors in
`$XDG_CACHE_HOME/strand/last-good` (`~/.cache/strand/last-good` by
default). A config that is broken when the shell starts runs that last
good version, with the overlay up. With no last good version yet, only
the overlay shows until you fix the file.

## Check it

```sh
strand check
```

`strand check` reads every `.strand` file of the config as one
program, type-checks it without running it, and prints what is wrong,
with the file, the line and often a "did you mean" fix. It exits with
an error status when it finds an error, so it works in scripts and
before you start the shell. It ends with a summary line:

```text
strand check: 1 file in /home/you/.config/strand: 0 errors, 0 warnings
```

`strand check ~/shells/test` checks another directory. Given a file,
`strand check bar.strand` checks it together with the rest of its
config and prints only the problems in that file. A file inside your
config directory is checked with all of that config; a file anywhere
else is checked with its own directory as the config, and relative
paths in it (a settings file, an image) are found from there. To check
a config kept somewhere else, such as a dotfiles repository, give its
directory.

## Format it

```sh
strand fmt
```

`strand fmt` rewrites `.strand` files in Strand's one style. With no
path it formats the config directory; it also takes directories and
files. With `--check` it writes nothing, lists each file that is not
formatted and exits with an error status when there is one:

```text
not formatted: /home/you/.config/strand/bar.strand
strand fmt: 2 files, 1 not formatted
```

A file with syntax errors is reported and left as it was. A symlinked
file stays a link, and the file it points to is formatted. Your editor's
format command uses the same formatter (see
[Editor setup](../tools/editor.md)).

## Watch what it does

```sh
strand watch
```

`strand watch` connects to the running shell and prints each event
until the shell ends: reloads, state that was reset, runtime errors and
notices. For a reload it prints how long it took, what kind of edit it
was, which files it applied (`committed`) or left out because of an error
(`held back`), and which state it kept. Saving the starter bar with a new
height, then with a typo, looks like this:

```text
reload (20.6 ms): prop
  committed: /home/you/.config/strand/bar.strand
reload (18.0 ms): no change
  held back: /home/you/.config/strand/bar.strand
  /home/you/.config/strand/bar.strand:5:14: error[check::unknown_prop]: unknown prop "heigth" on "bar"; did you mean "height"?
```

`strand watch --json` prints the same events as one JSON object per
line, for scripts. Its first line, `{"event":"watching","v":1}`, says
that no event after it is missed.

## Reload by hand

```sh
strand reload
strand reload --hard
```

You rarely need `strand reload`: saving already reloads. It rescans
the config now and prints that reload's event as `strand watch` does.

`strand reload --hard` also drops every state that is not `persist`
and makes every surface again. Use it when the shell is stuck in a state
that a normal save does not fix. While the lock screen is shown, a
hard reload waits until you unlock.

## Change values from a terminal

```sh
strand set theme.look mocha
strand set audio.sink.volume +5%
strand toggle launcher.open
strand toggle audio.sink.muted
strand get theme.look
```

These talk to the running shell:

- `strand set <path> <value>` writes an exported `state`, a settings
  field, a service field the service lets you write, or a token. The
  value is read as the target's type. For a service's number, a signed
  number or percentage, such as `+5%`, steps from its current value.
- `strand toggle <path>` flips an exported `bool` state, a `bool`
  settings field or a `bool` dictionary entry (an absent entry becomes
  `true`). It also flips a service's `bool` field you may write, such as
  `audio.sink.muted`.
- `strand get <path>` prints an exported value, a settings field or a
  token. It does not read a service: write `export let muted =
  audio.sink.muted` in `sound.strand`, and `strand get sound.muted`
  prints it.
- After a [dictionary](../concepts/language.md#dictionaries), the rest
  of the path is one key: `strand get island.last_win.3` prints one
  entry, and `strand set prefs.scale.org.gnome.Nautilus 0.5` writes one.

A path is `file.name` for a value a file exports (`launcher.open` is
the `export state open` of `launcher.strand`), `service.field` for a
service (`audio.sink.volume`) and `$name` for a token. `strand set
'$accent' '#ff5555'` lays a token over the theme until `strand clear
'$accent'` takes it off. Bind these commands to keys in your
compositor ([Start it and bind keys](#start-it-and-bind-keys) shows
how).

## Logs

The shell logs to its standard error. `STRAND_LOG` sets how much: a
level, one of `off`, `error`, `warn`, `info`, `debug` and `trace`, with
`warn` the default. Each line names its level and where it came from:

```text
strand: WARN strand::run::logic: no IPC socket (strand reload, strand watch): …
```

```sh
STRAND_LOG=info strand run
```

`info` adds what the shell does as it runs, such as each surface
mapped, each reload and each service starting or stopping. The topic `damage`
(`STRAND_LOG=damage`, or `STRAND_LOG=info,damage` with a level) prints
one line per painted frame with the rectangles it repainted.

## Icons

An `icon` looks for its name in the `icons/` folder beside your config
(`icons/wifi.svg` or `.png`), then in your desktop's icon theme: the one
the settings portal names, else GTK's `gtk-icon-theme-name`, else
Adwaita. To use another theme without changing the desktop's, set
`STRAND_ICON_THEME` in the environment `strand run` starts in. A file in
`icons/` still wins over it.

## Start it and bind keys

Start `strand run` from your compositor's startup commands, so it runs
in the session's environment. The compositor finds `strand` on its own
`PATH`, which may not hold `~/.local/bin`, where the
[install script](install.md) links it. If the shell does not start
from there, write its full path in place of `strand` in the lines
below: `~/.local/bin/strand`, or `/home/you/.local/bin/strand` where
the compositor does not expand `~`. Strand does not grab keys:
whichever compositor you use, you bind a key there to a `strand` command.
These are the lines for three compositors, to start the shell and open
a launcher on Super+D. The starter bar has no launcher: [level 4 of the
guide](../../docs/guide/level-4.md#an-app-launcher) adds one, and this
key then opens it.

sway, in `~/.config/sway/config`:

```sh
exec strand run
bindsym $mod+d exec strand toggle launcher.open
```

Hyprland, in its Lua config (`~/.config/hypr/hyprland.lua`, Hyprland
0.55 and later, and its only kind of config from 0.57):

```lua
hl.on("hyprland.start", function()
    hl.exec_cmd("strand run")
end)
hl.bind("SUPER + D", hl.dsp.exec_cmd("strand toggle launcher.open"))
```

and below them what `strand compositor-rules` prints, so Hyprland
leaves Strand's surfaces to Strand's own animations
([Strand and your compositor](../concepts/compositors.md)). If your
Hyprland still reads `~/.config/hypr/hyprland.conf`, the two lines are
`exec-once = strand run` and
`bind = SUPER, D, exec, strand toggle launcher.open`, and
`strand compositor-rules --classic` prints the rules for it.

niri, in `~/.config/niri/config.kdl`:

```kdl
spawn-at-startup "strand" "run"
```

and in the `binds` section the file already has, since niri takes only
one, in place of its own line for `Mod+D`:

```kdl
Mod+D { spawn "strand" "toggle" "launcher.open"; }
```

On labwc, put `strand run &` in `~/.config/labwc/autostart`, and bind the
key in `~/.config/labwc/rc.xml` to an `Execute` action whose `command` is
`strand toggle launcher.open`.

Keys that should work while the screen is locked, such as volume and
brightness, take a flag: `bindsym --locked` in sway, `{ locked = true }`
as `hl.bind`'s third argument in Hyprland (with `repeating = true` there
to repeat while held, which sway and niri do already), and
`allow-when-locked=true` in niri. Your compositor's own documentation
has the rest.

The shell connects to the display `WAYLAND_DISPLAY` names, and the
commands above reach it through a socket in `$XDG_RUNTIME_DIR` named
for that display (`strand-wayland-1.sock`). Its log then goes wherever
your compositor sends its programs' standard error.

A second `strand run` on the same display finds the socket taken: it
runs, but with no socket, so `strand watch` and the other commands
keep reaching the first one. To run a second shell on purpose, give it
its own `STRAND_SOCKET` and `STRAND_STATE_DIR`.

### If your config locks the screen

A config with a `lock` should be started by something that starts
Strand again when it dies. The compositor keeps a locked session
locked when its locker goes away, so with Strand gone there is no
password field until it runs again. A systemd user unit does it:

```ini
[Unit]
Description=Strand shell
PartOf=graphical-session.target
After=graphical-session.target
StartLimitIntervalSec=0

[Service]
ExecStart=%h/.local/bin/strand run
Restart=on-failure
RestartSec=100ms
RestartSteps=5
RestartMaxDelaySec=2s
TimeoutStopSec=10
KillMode=process
OOMPolicy=continue

[Install]
WantedBy=graphical-session.target
```

Save it as `~/.config/systemd/user/strand.service`, with `ExecStart`
naming your `strand` by its full path. The apps you open from the shell
run inside the unit. `KillMode=process` leaves them running when Strand
is stopped or restarted, where systemd would otherwise end them all,
and `OOMPolicy=continue` keeps Strand up when one of them runs out of
memory. Strand does not stop while the session is locked, so
`TimeoutStopSec=10` keeps a shutdown from the lock screen to ten
seconds; systemd would wait 90.

A unit does not see your compositor's environment, and without
`WAYLAND_DISPLAY` Strand cannot start. Have the compositor run these
two in place of `strand run`, in this order:

```sh
systemctl --user import-environment PATH WAYLAND_DISPLAY DISPLAY \
    XDG_CURRENT_DESKTOP SWAYSOCK HYPRLAND_INSTANCE_SIGNATURE NIRI_SOCKET
systemctl --user start strand.service
```

A variable your compositor does not set is skipped with a notice. Put
both in a script the compositor starts, or join them with `&&` in one
`sh -c`. The log is then in the journal (`journalctl --user -u strand`).

The Strand that systemd starts again finds the session locked and shows
a built-in password field. On Hyprland, also turn on its
`misc:allow_session_lock_restore` option, which lets a new locker take
over a session whose locker died.
