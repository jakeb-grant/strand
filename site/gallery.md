# Gallery

Four example shells to run, copy and change. They are starting points and
a source of ideas, not complete shells, and none of them uses everything
Strand can do. The [guide](../docs/guide/README.md) and the
[list of services](../docs/reference/services.md) show what you can add.

The files are in
[`examples/`](https://github.com/jakeb-grant/strand/tree/main/examples),
and [Try one](#try-one) has the commands.

The editor, browser and other apps in the films are stand-ins. Yours
appear in their place.

## Island

<video class="clip" src="assets/gallery/island.mp4" poster="assets/gallery/island.jpg" width="1920" height="1080" controls loop muted playsinline preload="none" aria-label="A small glass pill at the top of the screen, over dunes at dusk, with the workspaces, a playing song and the clock. It opens into a card as the song changes, draws in round the volume, and opens again for a notification. Then it grows into a launcher: a search goes to the editor, a page shows each workspace drawn small, another plays music, and the last recolours the shell as each theme is picked"></video>

A small glass island at the top of each monitor shows the workspaces, what
is playing, the system's status and the clock. The launcher,
notifications, the admin password prompt and the lock screen all open out
of it.

The launcher also holds the settings. It has pages for apps, workspaces,
Wi-Fi, Bluetooth, sound, notifications, clipboard history, drives, the
tray, media, themes and wallpapers, and Alt with a letter jumps to one.
There is a to-do window too, with tags, due dates and repeating tasks.

<div class="shots">
<figure><a href="assets/gallery/island-media.jpg"><img src="assets/gallery/island-media.jpg" width="1200" height="675" loading="lazy" alt="The launcher open on a song: its cover, a round pause button and how far it has played"></a><figcaption>The Media page</figcaption></figure>
<figure><a href="assets/gallery/island-latte.jpg"><img src="assets/gallery/island-latte.jpg" width="1200" height="675" loading="lazy" alt="The launcher in pale blue and white, open on the list of themes"></a><figcaption>The Themes page, trying a light theme</figcaption></figure>
<figure><a href="assets/gallery/island-lock.jpg"><img src="assets/gallery/island-lock.jpg" width="1200" height="675" loading="lazy" alt="A dark card with the time, the date and a password field, over a blurred desktop"></a><figcaption>The lock screen</figcaption></figure>
</div>

|  |  |
|---|---|
| Files | [`examples/island`](https://github.com/jakeb-grant/strand/tree/main/examples/island) |
| Open the launcher | `strand toggle launcher.open` |
| Fonts | IBM Plex Sans, JetBrainsMono Nerd Font, Material Symbols Rounded |
| Uses, if installed | `qalc` for sums in the launcher, `wf-recorder` to record the screen |

## Desktop

<video class="clip" src="assets/gallery/desktop.mp4" poster="assets/gallery/desktop.jpg" width="1920" height="1080" controls loop muted playsinline preload="none" aria-label="A desktop with a bar along the top and a dock at the bottom, over a wallpaper of coloured ribbons. The icons in the dock grow under the pointer and one opens the photos. The control centre opens, the volume is dragged and Dark is pressed, then each wallpaper on the Style page changes the colour of everything. A notification arrives, a grid of apps fills the screen and is searched, another workspace slides in, and the first wallpaper comes back in light"></video>

A traditional desktop, made for the mouse. The bar has the workspaces, the
focused window, the clock and the tray. The clock opens your notifications
beside a calendar, and the status icons open a control centre with pages
for Wi-Fi, Bluetooth, sound, style and power. The dock holds the apps you
pin, which you can drag into order, and there is an app grid with search.
A lock screen, an admin password dialog and a Bluetooth pairing dialog are
included.

It comes with four wallpapers, each in light and dark, and takes its
colours from the one you pick, or from a picture or an accent colour of
your own. Your choices are saved in `dock.toml` and `settings.toml`, and
you can edit both files by hand.

<div class="shots">
<figure><a href="assets/gallery/desktop-control.jpg"><img src="assets/gallery/desktop-control.jpg" width="1200" height="675" loading="lazy" alt="The control centre under the bar: Wi-Fi, Bluetooth, four switches, a playing song, volume and brightness"></a><figcaption>The control centre, in light</figcaption></figure>
<figure><a href="assets/gallery/desktop-apps.jpg"><img src="assets/gallery/desktop-apps.jpg" width="1200" height="675" loading="lazy" alt="Three rows of app icons with their names over a blurred desktop, under a search field"></a><figcaption>The app grid</figcaption></figure>
<figure><a href="assets/gallery/desktop-lock.jpg"><img src="assets/gallery/desktop-lock.jpg" width="1200" height="675" loading="lazy" alt="The time and date in white over the wallpaper, with a password field below"></a><figcaption>The lock screen</figcaption></figure>
</div>

|  |  |
|---|---|
| Files | [`examples/desktop`](https://github.com/jakeb-grant/strand/tree/main/examples/desktop) |
| Open the app grid | `strand toggle launcher.open` |
| Fonts | Adwaita Sans, Adwaita Mono, Material Symbols Rounded |

## Rail

<video class="clip" src="assets/gallery/rail.mp4" poster="assets/gallery/rail.jpg" width="1920" height="1080" controls loop muted playsinline preload="none" aria-label="A thin metal frame round the screen, wider on the left, where the workspaces are stops on a line with a map of the windows. Windows scroll sideways. The frame opens into a drawer of pages: music, notifications, networks, and sound, where the volume is dragged along a ruled scale. The rail itself becomes that scale for a moment, a palette finds a window by name, a message opens the lower corner, and then everything turns light, changes from amber to blue, and goes back to how it was"></video>

A frame round the screen with one wide side, the rail, made for
compositors whose windows scroll sideways, such as niri. The rail lists
the workspaces, with a small map of the windows on the current one. Point
at an item on the rail and a drawer with its details opens out of the
frame until you move away. Click the item instead, or bind a key to the
command below, and the drawer stays open for you to use from the keyboard.
A command palette finds apps, windows, workspaces and actions.

Volume and brightness are ruled scales, and the rail turns into one while
you change either with a key. The System page moves the rail to the other
side and changes the accent; `rail.toml` has the rest, such as how thick
the frame is, down to none.

<div class="shots">
<figure><a href="assets/gallery/rail-sound.jpg"><img src="assets/gallery/rail-sound.jpg" width="1200" height="675" loading="lazy" alt="A drawer beside the rail with the output, the microphone and each app on a ruled scale"></a><figcaption>The drawer, on its Sound page</figcaption></figure>
<figure><a href="assets/gallery/rail-find.jpg"><img src="assets/gallery/rail-find.jpg" width="1200" height="675" loading="lazy" alt="A panel grown out of the rail, listing two windows, an app and two actions"></a><figcaption>The palette, searching for “de”</figcaption></figure>
<figure><a href="assets/gallery/rail-right.jpg"><img src="assets/gallery/rail-right.jpg" width="1200" height="675" loading="lazy" alt="The same frame in light grey and blue, with the rail and its drawer on the right"></a><figcaption>On the right, in light, with a blue accent</figcaption></figure>
</div>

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
| Fonts | Adwaita Sans, Adwaita Mono, Material Symbols Rounded |

## Pocket

<video class="clip" src="assets/gallery/pocket.mp4" poster="assets/gallery/pocket.jpg" width="1920" height="1080" controls loop muted playsinline preload="none" aria-label="A shell like a printed poster in black, red and cream. The wallpaper is the time in huge figures beside a red disc, and its pieces slide to new places on each workspace. The volume fills a tall red block along the bottom, a menu finds an app by name, two notifications slide in as black blocks, and one press swaps paper for ink. Then an accent colour is edited in the file and the disc changes with it, and the poster goes back to paper"></video>

One file of about 400 lines, and the best example to read first if you
want to write your own. It has a bar, notifications, the
tray, and a menu with app search, quick settings and Wi-Fi. The wallpaper
is a poster of the time, drawn by the shell, that rearranges itself for
each workspace. When you change the volume or brightness, a block of the
accent colour fills across the screen over the bar.

Three colours at the top of the file, the accent, the paper and the ink,
make all the others. Dark swaps the paper and the ink.

<div class="shots">
<figure><a href="assets/gallery/pocket-menu.jpg"><img src="assets/gallery/pocket-menu.jpg" width="1200" height="675" loading="lazy" alt="A menu above the bar with apps, two large red tiles reading 80 and 70, and a row of switches"></a><figcaption>The menu, with volume and brightness as tiles</figcaption></figure>
<figure><a href="assets/gallery/pocket-notes.jpg"><img src="assets/gallery/pocket-notes.jpg" width="1200" height="675" loading="lazy" alt="Two black notifications stacked above the right end of the bar"></a><figcaption>Notifications</figcaption></figure>
<figure><a href="assets/gallery/pocket-dark.jpg"><img src="assets/gallery/pocket-dark.jpg" width="1200" height="675" loading="lazy" alt="The time in cream figures on black beside a red disc with a quarter cut out"></a><figcaption>The wallpaper, in dark</figcaption></figure>
</div>

It has no lock screen.
[Level 4 of the guide](../docs/guide/level-4.md) shows how to write one.

|  |  |
|---|---|
| Files | [`examples/pocket`](https://github.com/jakeb-grant/strand/tree/main/examples/pocket) |
| Open the menu | `strand toggle shell.menu` |
| Fonts | Adwaita Sans, Material Symbols Rounded |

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

To keep a shell, copy what is in its folder to `~/.config/strand`. Strand loads every
`.strand` file in that folder as one shell, so move any config you already
have there somewhere else first. [Running a shell](start/running.md) shows
how to start it with your session and bind its keys.

None of them needs another program, though Island uses two if you have
them. The tables above list the fonts each shell uses. If one is missing the
shell still runs, with your system's default font in its place. Install
Material Symbols Rounded before you try any of them: it draws the icons,
and without it you see their names, such as `volume_up`, on top of the
text beside them. On Arch Linux the font is the package
`ttf-material-symbols-variable`. Elsewhere, download the font from
[Google's repository](https://github.com/google/material-design-icons)
and put it in `~/.local/share/fonts`.

Island and Desktop are see-through and ask the compositor to blur what is
behind them. Where the compositor can't, they are drawn less see-through
instead.
