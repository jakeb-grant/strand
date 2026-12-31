# <img src="site/assets/mark.svg" width="34" height="34" alt=""> Strand

A toolkit for Wayland shells. Write bars, launchers, lock screens and
panels in one small typed language; save the file and the running shell
follows.

**[Documentation](https://strand.jacobgrant.dev)** ·
[Install](https://strand.jacobgrant.dev/start/install.html) ·
[Guide](https://strand.jacobgrant.dev/guide/index.html) ·
[Playground](https://strand.jacobgrant.dev/playground.html)

[![Four shells in use, one after another: a pill at the top of the screen opens into a launcher that filters as you type; a drawer slides out of a side rail; a poster of the time rearranges as the workspace changes; a desktop takes its colours from each wallpaper picked](docs/images/shells.webp)](https://strand.jacobgrant.dev)

These are examples to start from or take ideas from, not complete shells,
and none of them uses everything Strand can do. The files are in
[`examples/`](examples), and
[the gallery](https://strand.jacobgrant.dev/gallery.html) has a longer
film of each. The [guide](https://strand.jacobgrant.dev/guide/index.html)
takes you through building your own.

| [![A dark glass launcher over dunes, open on a playing song](site/assets/gallery/island-small.jpg)](https://strand.jacobgrant.dev/gallery.html#island) | [![A desktop with a dock and two windows over a bright wallpaper](site/assets/gallery/desktop-small.jpg)](https://strand.jacobgrant.dev/gallery.html#desktop) |
|---|---|
| [Island](https://strand.jacobgrant.dev/gallery.html#island): a pill that opens into everything else | [Desktop](https://strand.jacobgrant.dev/gallery.html#desktop): a bar, a dock and a control centre |
| [![A dark frame with a drawer of settings open beside two windows](site/assets/gallery/rail-small.jpg)](https://strand.jacobgrant.dev/gallery.html#rail) | [![The time in huge black figures beside a red disc](site/assets/gallery/pocket-small.jpg)](https://strand.jacobgrant.dev/gallery.html#pocket) |
| [Rail](https://strand.jacobgrant.dev/gallery.html#rail): a frame round the screen, for niri | [Pocket](https://strand.jacobgrant.dev/gallery.html#pocket): a poster of the time, in one file |

A first bar takes eight lines:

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

- **Changes move on springs.** When a value changes, the sizes,
  positions and colours it controls animate to the new one. The spring
  curves are part of the theme, so you can retune them.
- **Save, and the shell follows.** What you changed animates to its new
  value, and the rest keeps its state: an open popup, or the text typed
  into a launcher.
- **Checked before it runs.** Every name, field and type is known before
  the shell starts. A save with errors leaves the last good version
  running, and the check says what is wrong and where.
- **Not tied to one compositor.** Strand runs on sway, Hyprland, niri and
  labwc, and every build is tested on all four.

## What Strand is for

Strand is for building the shell you use all day, with function ahead of
visual effects. The aim is that you can make a shell do anything you
would reasonably want from one.
[Why Strand](https://strand.jacobgrant.dev/start/why.html) says more, and
when to use something else.

Its builtin services cover windows and workspaces, audio, network,
Bluetooth, notifications, the tray, media, power, drives, the clipboard
and more. For anything else, a config can declare a service of its own
over D-Bus, a file or a command.

## Install

Strand is young, and the language may still change before 1.0. The
install script installs it for your user, or updates it:

```sh
curl -fsSL https://strand.jacobgrant.dev/install.sh | sh
```

Then write a first config, a bar like the one above, and run it:

```sh
strand new    # writes ~/.config/strand/bar.strand
strand run
```

[Start it and bind keys](https://strand.jacobgrant.dev/start/running.html)
has the lines that start it with your compositor.

The script installs the newest release from GitHub. The documentation
describes the newest build of `main`, so an example from it can use
something the release does not have yet. To install that build, end the
command with `| sh -s -- --edge`.

Both builds need x86\_64 Linux with glibc 2.39 or newer. Strand needs a
Wayland compositor with layer shell, which sway, Hyprland, niri and
labwc have and GNOME does not, and four libraries a Wayland desktop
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
