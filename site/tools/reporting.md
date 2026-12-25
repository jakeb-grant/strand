# Reporting a glitch

When something on screen looks wrong, such as a bar that dips for a
frame or a popup that jumps, Strand can save what led up to it, replay
it and cut out the moment for whoever fixes it. You type one command;
the rest is optional.

## Save a report

While the shell runs, type in a terminal what you saw:

```sh
strand report the clock jumped when the launcher opened
```

Strand saves a report and prints where it went, with one line to paste
to your coding agent:

```text
saved a glitch report to /home/you/.local/state/strand/reports/2026-10-26_19-51-11
paste this to your coding agent:

Strand glitch report "the clock jumped when the launcher opened" at …
```

The report is a folder under `reports/` in Strand's state directory
(`$STRAND_STATE_DIR` when it is set, else `$XDG_STATE_HOME/strand`, else
`~/.local/state/strand`), named by the local date and time, readable
only by you. Strand keeps the newest 20 and deletes older ones.

### What it holds

While it runs, Strand records what drove the shell in a fixed 256 KB
buffer in memory: pointer moves, clicks, scrolls and keys, each
service's changes, the `strand set` and `toggle` commands it was sent,
reloads, and surfaces and monitors coming and going. When the buffer is
full the oldest entries go first, so how far back it reaches depends on
how busy the shell is; a replay uses at most the last two minutes.
Nothing goes to disk until you report. The report holds that
recording, every service's state at that moment, a picture of each
surface as Strand last drew it, a copy of your config's files, and
your words.

The recording never holds what you type: a key that types a character is counted,
not kept. Nothing is kept while the screen is locked or an admin
password dialog or a login screen shows, and a report asked for then is
refused.

The pictures show what the surfaces showed, a half-written message in an
ordinary field included. A surface with a password field on it, or that
shows what one holds, is not pictured.

`strand set system.replay false` turns the recording off, and it stays
off across restarts. A report then holds everything but the recording.

### Without words

`strand report` with no words prints a description of the running
shell instead: the compositor's globals with their versions, the
monitors and their scales, the memory the shell uses, the GPU's status,
and each surface's backend and frame times. It is what to attach to a
bug about your hardware or compositor. `--json` prints it as JSON.

## Watch it replayed

```sh
strand replay
```

`strand replay` replays the newest report, or the folder you name, in
a separate program, `strand-eval`. The
[install script](../start/install.md) puts it beside `strand`. If you
built Strand yourself, build it from the checkout and put it beside
`strand` too:

```sh
cargo build --release --manifest-path eval/Cargo.toml
cp eval/target/release/strand-eval "$(dirname "$(command -v strand)")/"
```

Without it, `strand replay` says so and stops.

The replay draws on the CPU into a stand-in compositor of its own, and
never touches your session's display. It writes into the report's
`replay/` folder and prints, in one line, whether its frame at the
moment you reported matched your live shell (VERIFIED or DRIFTED), then
where `replay.txt` (the replay as text, for your coding agent) and the
viewer are. Then it opens the viewer in your browser. `--no-open` leaves
it closed.

The replay does not run on your own compositor, so it does not show what
that compositor does with a surface, such as how it animates a resize or
fades in a new popup. If you saw a glitch and the replay does not show
it, suspect the compositor.

The viewer shows the frame large with the timeline under it: scrub
through the recorded window to find the moment.

## Make a clip

A clip hands the agent exactly the moment and the elements that look
wrong. In the viewer:

1. Drag across the timeline to set when, or press `[` at the start and
   `]` at the end while you scrub.
2. Click the elements on the frame, or drag a rectangle over them.
3. Add a note if you like.
4. Press **Copy for agent** and paste the text, or **Save clip** for
   one `.zip` with the frames cropped around those elements.

The same clip comes from a terminal, once the report has been
replayed:

```sh
strand replay clip --from -3.2s --to -2.4s --node '#card'
```

Times count back from the report (`-3.2s`, or `-3200ms`), and `--to`
defaults to the report itself. `--node` names an element by its `#id`,
its key or a `file:line` in your config. `--note` adds a note, and
`--save clip.zip` writes the `.zip`. The viewer shows this command for
what you selected.

## Send it to Strand

If you think the fault is in Strand and not in your config, open a
[bug report](https://github.com/jakeb-grant/strand/issues/new?template=bug.yml)
and attach the report's folder as a `.zip`, or the clip. Issues are
public, so read what you attach first. A report contains window titles,
notification text, network and device names, the host name, the picture
files your config draws and any text a surface showed.

A fault in the lock screen, a password dialog or the login screen is
reported privately: [SECURITY.md](../../SECURITY.md) says how.
