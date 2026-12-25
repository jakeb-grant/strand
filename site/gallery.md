# Whole shells to copy

Four complete shells to run, copy and change. Each is a folder of
`.strand` files in the repository's
[`examples/`](https://github.com/jakeb-grant/strand/tree/main/examples),
and they share no code, so you can take any one of them by itself.

## Try one

```sh
git clone --depth 1 https://github.com/jakeb-grant/strand
strand run strand/examples/island
```

Quit any bar, wallpaper or notification program you have running first.
Otherwise you will see two bars, one wallpaper will hide the other, and
only one program can receive notifications. End any Strand shell too:
`strand toggle` and the other commands go to the one that started first.
Press Ctrl-C to end the shell you are trying.

The shells are written for the newest build of Strand and may use
features the latest release does not have yet. If
`strand check strand/examples/island` reports errors, install the newest
build from [the edge channel](start/install.md#releases-and-edge).

To keep a shell, copy its folder to `~/.config/strand`. Strand loads every
`.strand` file in that folder as one shell, so move any config you already
have there somewhere else first. [Running a shell](start/running.md) shows
how to start it with your session and bind its keys.

None of them needs another program, though Island uses two if you have
them. The tables below list the fonts each shell uses. If one is missing the
shell still runs, with your system's default font in its place. Install
Material Symbols Rounded before you try any of them: it draws the icons,
and without it you see their names, such as `volume_up`, on top of the
text beside them. On Arch Linux the font is the package
`ttf-material-symbols-variable`. Elsewhere, download the font from
[Google's repository](https://github.com/google/material-design-icons)
and put it in `~/.local/share/fonts`.

## Island

<video class="clip" src="assets/gallery/island.mp4" poster="assets/gallery/island.jpg" controls loop muted playsinline preload="none" aria-label="A small dark island at the top of the screen. Its highlight moves between workspaces, a volume bar takes its place for a moment, a notification grows out of it, then a launcher does: a search, the workspaces drawn small, the Wi-Fi networks, and a page of themes that recolours everything as the selection moves"></video>

A small island at the top of each monitor shows the workspaces, the
system's status and the clock. The launcher, notifications, the admin
password prompt and the lock screen all open out of it.

The launcher also holds the settings. It has pages for apps, workspaces,
Wi-Fi, Bluetooth, sound, notifications, clipboard history, drives, the
tray, media, themes and wallpapers, and Alt with a letter jumps to one.
There is a to-do window too, with tags, due dates and repeating tasks.

|  |  |
|---|---|
| Files | [`examples/island`](https://github.com/jakeb-grant/strand/tree/main/examples/island) |
| Open the launcher | `strand toggle launcher.open` |
| Fonts | IBM Plex Sans, JetBrainsMono Nerd Font, Material Symbols Rounded |
| Uses, if installed | `qalc` for sums in the launcher, `wf-recorder` to record the screen |

## Desktop

<video class="clip" src="assets/gallery/desktop.mp4" poster="assets/gallery/desktop.jpg" controls loop muted playsinline preload="none" aria-label="A desktop with a bar along the top and a dock at the bottom, over drawn green hills. The pointer opens a grid of apps and starts one, then the control centre: the volume is dragged and a Wi-Fi network joined with its password. Two notifications arrive, the notification list and calendar open under the clock, and the Style page turns everything dark, then violet"></video>

A traditional desktop, made for the mouse. The bar has the workspaces, the
focused window, the clock and the tray. The clock opens your notifications
beside a calendar, and the status icons open a control centre with pages
for Wi-Fi, Bluetooth, sound, style and power. The dock holds the apps you
pin, which you can drag into order, and there is an app grid with search.
A lock screen, an admin password dialog and a Bluetooth pairing dialog are
included.

The wallpaper and the colours are all made from one accent colour, which
you pick on the Style page. Your choices are saved in `dock.toml` and
`settings.toml`, and you can edit both files by hand.

|  |  |
|---|---|
| Files | [`examples/desktop`](https://github.com/jakeb-grant/strand/tree/main/examples/desktop) |
| Open the app grid | `strand toggle launcher.open` |
| Fonts | Adwaita Sans, Adwaita Mono, Material Symbols Rounded |

## Rail

<video class="clip" src="assets/gallery/rail.mp4" poster="assets/gallery/rail.jpg" controls loop muted playsinline preload="none" aria-label="A slim dark rail down the left edge of the screen, with the workspaces as stops on a line and the windows of the one in use under it. A drawer slides out from behind it and turns through its pages: windows, media, network, sound and system. A command palette finds a workspace by name, the rail turns light, two notifications slide out beside the bell, and the rail fills from the bottom as the volume rises"></video>

A slim rail down one side of the screen, made for compositors whose
windows scroll sideways, such as niri. It lists the workspaces, with a
small map of the windows on the current one. Point at an item on the rail
and a drawer with its details slides out until you move away. Click the
item instead, or bind a key to the command below, and the drawer stays
open for you to use from the keyboard. A command palette finds apps,
windows, workspaces and actions.

It has no lock screen. Its Lock command asks logind to lock the session,
so it needs a locker that responds to that, such as one started by
swayidle or hypridle, or a `lock` of your own in the folder.
[Level 4 of the guide](../docs/guide/level-4.md) shows how to write one,
and the line to add so that it answers logind.

|  |  |
|---|---|
| Files | [`examples/rail`](https://github.com/jakeb-grant/strand/tree/main/examples/rail) |
| Open the palette | `strand toggle rail.palette` |
| Open the drawer | `strand toggle drawer.open` |
| Fonts | Adwaita Sans, Material Symbols Rounded |

## Pocket

<video class="clip" src="assets/gallery/pocket.mp4" poster="assets/gallery/pocket.jpg" controls loop muted playsinline preload="none" aria-label="A flat, square shell over a drawn sun and hills. The bar along the bottom fills up to show the volume, a menu opens above it and finds an app as its name is typed, the volume is dragged, the Wi-Fi networks take the apps' place, two notifications slide in, and the whole desktop turns from light to dark"></video>

A whole shell in one file of 339 lines, and the best one to read first if
you want to write your own. It has a bar, notifications, the tray, a
wallpaper drawn in your accent colour, and a menu with app search, quick
settings and Wi-Fi. When you change the volume or brightness, the bar
itself fills up to show the level. You choose the accent colour at the top
of the file and the other colours are made from it, in light or dark to
match your system.

It has no lock screen.
[Level 4 of the guide](../docs/guide/level-4.md) shows how to write one.

|  |  |
|---|---|
| Files | [`examples/pocket`](https://github.com/jakeb-grant/strand/tree/main/examples/pocket) |
| Open the menu | `strand toggle shell.menu` |
| Fonts | Adwaita Sans, Material Symbols Rounded |
