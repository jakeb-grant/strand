# Whole shells to copy

Four shells, each complete enough to use all day. They look nothing alike
and share no code: each is a folder of `.strand` files in the repository's
[`examples/`](https://github.com/jakeb-grant/strand/tree/main/examples),
to run as it is, copy and change.

Every clip on this page is the shell itself, drawn by Strand from those
files with invented apps, networks and messages.

## Try one

```sh
git clone --depth 1 https://github.com/jakeb-grant/strand
strand run strand/examples/island
```

Quit the bar, wallpaper and notification programs you have running first.
Two bars both take their room, one wallpaper hides the other, and only
one program can receive notifications. Ctrl-C ends the shell.

The shells follow the newest build of Strand, so an older release may not
know a word they use. `strand check strand/examples/island` says so before
you start, and [the edge channel](start/install.md#releases-and-edge) has
the newest build.

To keep one, copy its folder to `~/.config/strand`. Every `.strand` file
in there is part of one shell, so the folder should hold nothing else.
[Running a shell](start/running.md) says how to start it with your
session and bind its keys.

A shell names its fonts at the top of its main file, and the tables below
list them. With one missing the shell still runs, in your system's own
font. Material Symbols Rounded is the one to install first: it draws the
icons, and without it their names are written over the text beside them.

## Island

<video class="clip" src="assets/gallery/island.mp4" poster="assets/gallery/island.jpg" controls loop muted playsinline preload="none" aria-label="A small dark island at the top of the screen. Its highlight moves between workspaces, a volume bar takes its place for a moment, a notification grows out of it, then a launcher does: a search, the workspaces drawn small, the Wi-Fi networks, and a page of themes that recolours everything as the selection moves"></video>

A small island at the top of each monitor. The launcher, a notification,
an admin password and the lock screen all grow out of it and shrink back
into it. The launcher is the whole control panel, one list with a page
for each thing: apps, workspaces, Wi-Fi, Bluetooth, sound, notifications,
clipboard history, drives, the tray, media, themes and wallpapers, each a
key away. There is also a to-do window with tags, dates and repeats.

This is a shell in daily use, less the parts that only fit one machine.
[The full version](https://github.com/jakeb-grant/dotfiles) lives in its
owner's dotfiles.

|  |  |
|---|---|
| Files | [`examples/island`](https://github.com/jakeb-grant/strand/tree/main/examples/island) |
| Open the launcher | `strand toggle launcher.open` |
| Fonts | IBM Plex Sans, JetBrainsMono Nerd Font, Material Symbols Rounded |
| Uses, if installed | `qalc` for sums in the launcher, `wf-recorder` to record the screen |

## Desktop

<video class="clip" src="assets/gallery/desktop.mp4" poster="assets/gallery/desktop.jpg" controls loop muted playsinline preload="none" aria-label="A desktop with a bar along the top and a dock at the bottom, over drawn green hills. The pointer opens a grid of apps and starts one, then the control centre: the volume is dragged and a Wi-Fi network joined with its password. Two notifications arrive, the notification list and calendar open under the clock, and the Style page turns everything dark, then violet"></video>

A whole desktop for the mouse: a bar with the workspaces, the focused
window and the tray, a dock that keeps the apps you pin and drag, a grid
of apps with search, a control centre with pages for Wi-Fi, Bluetooth,
sound, style and power, and the notifications beside a calendar. It has
the parts that stop you too: the lock screen, the password an app asks
for to change the system, and the code of a Bluetooth device that is
pairing.

The wallpaper and every colour come from one accent, which the Style page
changes. The dock and the Style page write to `dock.toml` and
`settings.toml`, and both files can be edited by hand.

|  |  |
|---|---|
| Files | [`examples/desktop`](https://github.com/jakeb-grant/strand/tree/main/examples/desktop) |
| Open the app grid | `strand toggle launcher.open` |
| Fonts | Adwaita Sans, Adwaita Mono, Material Symbols Rounded |
| Uses, if installed | nothing |

## Rail

<video class="clip" src="assets/gallery/rail.mp4" poster="assets/gallery/rail.jpg" controls loop muted playsinline preload="none" aria-label="A slim dark rail down the left edge of the screen, with the workspaces as stops on a line and the windows of the one in use under it. A drawer slides out from behind it and turns through its pages: windows, media, network, sound and system. A command palette finds a workspace by name, the rail turns light, two notifications slide out beside the bell, and the rail fills from the bottom as the volume rises"></video>

A slim rail down one edge and nothing else until you ask, made for a
compositor whose windows scroll sideways, such as niri. The workspaces
are stops on a line, and the one you are on opens into a strip of its
windows. Point at anything on the rail and a drawer slides out for as
long as you look; click it, or press a key, and the drawer stays and
takes the keyboard. A command palette finds apps, windows, workspaces and
actions.

It has no lock screen. Its Lock asks the session to lock, which reaches
any locker that listens to logind, or a `lock` you add to the folder.
[Level 4 of the guide](../docs/guide/level-4.md) builds one.

|  |  |
|---|---|
| Files | [`examples/rail`](https://github.com/jakeb-grant/strand/tree/main/examples/rail) |
| Open the palette | `strand toggle rail.palette` |
| Open the drawer | `strand toggle drawer.open` |
| Fonts | Adwaita Sans, Material Symbols Rounded |
| Uses, if installed | nothing |

## Pocket

<video class="clip" src="assets/gallery/pocket.mp4" poster="assets/gallery/pocket.jpg" controls loop muted playsinline preload="none" aria-label="A flat, square shell over a drawn sun and hills. The bar along the bottom fills up to show the volume, a menu opens above it and finds an app as its name is typed, the volume is dragged, the Wi-Fi networks take the apps' place, two notifications slide in, and the whole desktop turns from light to dark"></video>

One file of 339 lines: a bar, a menu that finds apps and holds the quick
settings and Wi-Fi, notifications, the tray, and a wallpaper drawn from
your accent colour. The volume and brightness keys fill the bar itself.
Every colour comes from one line of its settings, and it turns light and
dark with your system. It is the one to read first if you want to write
your own. It has no lock screen;
[level 4 of the guide](../docs/guide/level-4.md) builds one.

|  |  |
|---|---|
| Files | [`examples/pocket`](https://github.com/jakeb-grant/strand/tree/main/examples/pocket) |
| Open the menu | `strand toggle shell.menu` |
| Fonts | Adwaita Sans, Material Symbols Rounded |
| Uses, if installed | nothing |
