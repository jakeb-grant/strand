# Strand

A toolkit for Wayland shells. Write bars, launchers, lock screens and
panels in one small typed language; save the file and the running shell
follows.

**[Documentation](https://strand.jacobgrant.dev)** ·
[Install](https://strand.jacobgrant.dev/start/install.html) ·
[Guide](https://strand.jacobgrant.dev/guide/index.html) ·
[Playground](https://strand.jacobgrant.dev/playground.html)

![The shell the guide builds, in use: the workspace changes, the launcher filters its list, the control centre opens and the volume moves, the accent colour changes and everything follows, a notification arrives](docs/images/shell.gif)

That is the shell the [guide](https://strand.jacobgrant.dev/guide/index.html)
builds, drawn by Strand from the guide's own files.
[The gallery](https://strand.jacobgrant.dev/gallery.html) has whole
shells to copy, from [`examples/`](examples). The first bar takes eight
lines:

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

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="site/media/hello-dark.png">
  <img src="site/media/hello-light.png" alt="The bar that file draws: the focused window's title on the left, the time in the middle, the battery on the right">
</picture>

That file is a bar on every monitor, themed and animated. It wakes only
when something it shows changes: the minute, the focused window's title,
the battery.

- **Changes move on springs.** Change a value and its prop moves there.
  Spring curves are theme tokens you can retune.
- **Save, and the shell follows.** What you changed animates to its new
  value, and the rest keeps its state: an open popup, or the text typed
  into a launcher.
- **Checked before it runs.** Every name, field and type is known before
  the shell starts. A save that does not check leaves the last good
  shell running, and the check says what is wrong and where.
- **Runs where you do.** Strand runs on sway, Hyprland, niri and labwc,
  and every build is tested on all four.

## What Strand is for

Strand is for the shell you use all day. It puts function first: a
bar that tells you what you need, a launcher, notifications and a lock
screen, each doing its job and then getting out of the way. Its
builtin services cover the desktop (windows and workspaces, audio,
network, Bluetooth, notifications, the tray, media, power, drives, the
clipboard and more), and a config can declare a service of its own
over D-Bus, a file or a command. The aim is a shell that does anything
you would reasonably ask of one, and stays pleasant to look at for
eight hours.

## Install

Strand is young, and the language may still change before 1.0. The
install script installs it for your user, or updates it:

```sh
curl -fsSL https://strand.jacobgrant.dev/install.sh | sh
```

Then write a first config, the bar above, and run it:

```sh
strand new    # writes ~/.config/strand/bar.strand
strand run
```

[Start it and bind keys](https://strand.jacobgrant.dev/start/running.html)
has the lines that start it with your compositor.

The script installs the newest release from GitHub (`--edge` the newest
build of `main`) on x86\_64 Linux with glibc 2.39 or newer. Strand
needs a Wayland compositor with layer shell, which sway, Hyprland, niri
and labwc have and GNOME does not, and four libraries a Wayland desktop
already has: PipeWire's, xkbcommon, Wayland's client library and
fontconfig
([what you need](https://strand.jacobgrant.dev/start/install.html#what-you-need)).
On any other system,
[build it from source](https://strand.jacobgrant.dev/start/install.html#build-from-source).
[CHANGELOG.md](CHANGELOG.md) lists what changed between releases, and
what a config needs edited for a new one.

## Contributing

Bug reports are welcome, and so are reports from compositors the
tests do not cover. [CONTRIBUTING.md](CONTRIBUTING.md) says what
helps, what Strand declines and how changes are proposed. Questions
and ideas go to
[Discussions](https://github.com/jakeb-grant/strand/discussions).

A fault in the lock screen, a password dialog or the installer is
reported privately: see [SECURITY.md](SECURITY.md).

[`docs/development.md`](docs/development.md) covers the crates, building
and the test suite. [`docs/design.md`](docs/design.md) is the source of
truth for how Strand behaves.

## License

Strand is licensed under either of the [Apache License, Version
2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.
Unless you say otherwise, any contribution you submit for inclusion in
Strand is licensed the same way, with no additional terms or conditions.
