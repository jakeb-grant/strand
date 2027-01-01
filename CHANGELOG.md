# Changelog

Newest first. A change that can stop a config from working as it did on
the release before is listed under **Changed, and may need an edit**.
The language may still change before 1.0.

## Unreleased

### Added

- A `shader` can hold elements and draw them: they are the texture its
  file reads as `strand_input`, so it can bend, tear, burn or recolour
  part of a shell. Without a usable GPU they show as they are. The guide
  has a whole shader file (level 5, section 6).
- A shader's `u_…` props can be set in `enter` and `exit`, so an element
  can burn away as it leaves.
- `strand check` refuses a shader file with more than 11 uniforms, which
  no frame could be drawn with.

### Changed

- Each `u_…` prop moves by its own `~`. Before, a `~` on one did nothing:
  all of a shader's moved together on the default spring, and a change to
  one restarted the others.

### Fixed

- Of two `when` blocks on a shader that hold at once, both count. Only
  the last one's `u_…` props did.
- A `u_…` prop that reads `t` no longer runs again from 0 when another
  prop of its shader changes.
- `thumbnail screen` shows the screen on compositors that give its pixels
  red first, such as sway 1.12 on some GPUs. It stayed blank.
- A `thumbnail screen` drawn larger than 1280×720 is sharp as it appears.
- A panel that shows its own monitor in a `thumbnail screen` has the
  picture in its first frame, and no longer shows itself in it when the
  thumbnail changes size later.
- A `thumbnail` added to a panel already open is drawn at once. It stayed
  empty until something else in the panel changed.

## 0.2.2 (2026-12-31)

Fixes colours that flashed or ran ahead during a theme switch, and an
error overlay cut off on narrow monitors. No config needs an edit.

### Added

- `strand check` offers `true`, `false` or `null` for a misspelling of
  one (`dark: bool? = ture`).

### Fixed

- A colour with a timed animation (`~ 200ms`), changed by the same click
  that switches the theme, could flash a colour neither theme has. It
  now reaches its new colour on time.
- A `canvas` changes colour together with the box around it when the
  theme switches. It used to jump to the new colour at once.
- Saving a change to the theme showed the new colours for one frame
  before animating to them.
- The error overlay fits a monitor narrower than 960 px, such as a
  portrait one. Both ends and the close mark were cut off.
- A top or bottom panel sized by its content is tall enough for text
  that wraps. The last lines could be cut off.
- A picture that fades in over another, such as a new wallpaper, waits
  until it is decoded. If a small copy of it was already on screen, that
  copy was blown up and shown blurred first.
- Closing a panel with a blurred background ends smoothly. The blur
  stayed after the panel had faded, then vanished at once.
- A panel no longer flickers as it opens or shows another page. It asked
  for its size before its text was measured, then resized in view.
- A panel sized by a box inside it with an animated size
  (`height: auto ~ …`) keeps its largest size, as one with the animation
  on itself does. It used to resize each time.
- `strand replay` plays reports from configs with a file named like a
  service, such as `tray.strand` or `power.strand`.
- The Rail example shows windows as equal tiles on every compositor.
  On Hyprland and sway they could get too narrow for their icons.
- With several identical monitors, unplugging one could leave the others
  with their old `Screen.id` until something on screen changed.

## 0.2.1 (2026-12-30)

Works with niri 26.12, and fixes window previews that stayed empty on
sway, niri and labwc. No config needs an edit.

### Added

- On niri 26.12, `thumbnail w` shows a window. Earlier versions of niri
  do not let one be captured.
- On niri 26.12, `win.rect` is the place of a tiled window that is in
  view. One scrolled out of view still has none.

### Fixed

- The Rail and Island examples drew windows over each other in their
  workspace previews on niri 26.12.
- A window's live preview could stay empty until the window drew again,
  when the panel it is in grew as it opened, or when the window was
  already shown in another preview.

## 0.2.0 (2026-12-30)

Adds power profiles and removable drives, dictionaries in the language
and in settings files, keyboard control of buttons, sliders and lists,
and four example shells to start from in [`examples/`](examples). It also fixes
security problems in the lock screen, the admin password dialog,
notifications and saved reports, so update from 0.1.0. Some configs need
an edit: run `strand check` after you update.

### Changed, and may need an edit

A config that checked on 0.1.0 can now fail `strand check`:

- A file named `power.strand` or `drives.strand` that exports anything
  is `check::redeclared`: both names are builtin services now. Rename
  the file and what reads `power.name` or `drives.name`.
- An event handler written directly in an `if`, `for` or `match` body is
  `check::misplaced`. It checked on 0.1.0 and never ran. Put it on an
  element, or in a `when`.
- `n /= 2` and `n *= 0.5` on an `int`, and `w *= 2px`, are refused: a
  compound assignment is accepted only where its long form is.
- A qualified variant pattern against a value that is not that enum
  (`match mode { Look.dark => … }` over a `text`) is a load error. It
  never matched.
- A declared service's field or action named `ready` is
  `check::reserved_field`: every service has `ready` now.
- `strand check` reads each settings file the config declares. One that
  cannot be read or is not TOML is an error.
- A component call's own parameter or handler that reads a `let` from
  the call's block (`Chip { tip: said; let said = "x" }`) is
  `check::unknown_name`. It checked on 0.1.0 and failed when the shell
  ran. Declare the `let` before the call.

- `+`, `-` and `%` between a percentage and a length (`100% - 20px`) or
  an `int` are refused. They added the bare numbers, so `100% - 20px` was
  80%. To fill what is left, use `grow: 1`.

Numbers:

- A percentage beside a fraction is one too: `audio.sink.volume +=
  5%` is a step of 0.05, and `audio.sink.volume > 50%` compares with 0.5.
  `5%` was read as 5 there, so the first set a volume of 50% to 5.5% and
  the second was never true. A `float` state with a percentage as its
  default (`state level: float = 50%`) starts at 0.5, not 50: one that was
  saved keeps its old number until it is set again. A size declared
  `float` (`component Card(w: float = 300)`) takes `100%` as 1, so declare
  it `length`.
- A whole number is not added to a percentage: write `100% - 20%`, not
  `100% - 20`.
- A value that is a percentage or a plain number, with no type of its own
  (`let w = on ? 100% : 300`), gives a warning. So does a percentage
  beside a number that may be a fraction or not (`state level = 0`, then
  `level > 50%`). Both work as before; `let w: length = …` and
  `state level: float = 0` say what is meant.

Keys and focus:

- `on key(k)` only observes, and no longer keeps Tab from moving focus.
  To keep Tab, claim it: `on key "tab" { … }`.
- `button`, `slider` and `segmented` take focus: they are Tab stops, and
  Return or space on a focused one runs its `on activate`, else its
  `on click`.
- One press of Return is one `on activate` on an `input` and a `list`. A
  held Return no longer repeats.
- A click in an `input`, or on a `slider` or `segmented` whose `value` is
  two-way, no longer runs the `on click` of the element around it, nor
  activates the `list` row it is in. For both, give the control
  `on click { propagate() }`.
- `apps.search` has no operators: `!`, `^`, `$` and `'` are plain
  characters.

Monitors:

- `screens.all` is in layout order, left to right, and no longer in the
  order the monitors were plugged in. The fallback for `screens.focused`
  is the leftmost monitor.
- `Screen.id` can differ for some monitors: identical ones are numbered
  by connector name, and a compositor's own suffix is dropped from the
  description. Anything saved by `Screen.id` for such a monitor needs
  saving again.
- `outputs.all` is ordered by connector name.
- `outputs.succeeded` comes only once the monitors show what was asked.
  An apply the compositor acknowledged and did not carry out is
  `outputs.failed`.

Services and commands:

- `polkit.request` is null for one update between two queued requests,
  so a dialog closes and opens again for the second. Clear its input in
  `on show`.
- A polkit request's `message`, `command` and `action_id` are one line
  of at most 512 characters: line breaks and other control characters
  are spaces. A polkit answer may be 510 bytes, one fewer than before.
- `polkit.request.echo` and `greetd.echo` are false whenever the prompt
  is empty.
- When the compositor refuses a lock, the lock's `open:` state is set
  back to `false`. It stayed `true` before, and the next request to lock
  did nothing.
- An action's notice, a call's `.error` and a `file`'s `run` notice give
  the reason a command failed after the part that says it did
  (`` `pacman` failed (exit status: 1) ``). They held that part alone.
- A file, or a command's output, that starts with `<` and parses as XML
  is read as XML.
- A file or a command's output that a service or an action reads may be
  4 MiB (it was 1 MiB), and one over that is refused whole instead of
  being read cut short.
- A polled file removed after it was read sets its fields null.
- `remove_key` of a key the list does not hold does nothing. It was a
  handler error.

Settings files:

- A key a record does not have is a bad value: the field keeps its last
  good value, with a notice. 0.1.0 ignored such keys.
- A duration written as a bare number must be finite and not negative.

Surfaces and look:

- A percentage in `pad` or `margin` (`pad: 9%, 0`) is a load error. It
  was ignored, with every other side of the same `pad`. Work the length
  out from a size, such as `screen.height * 0.09`.
- A closed `bar`, `panel`, `osd` or `window` runs only its own events.
  Its `on change`, service and timer handlers run once, for what they
  missed, when it opens.
- A reload that keeps a surface shown no longer runs its `on show`.
- A handler's error freezes nothing. On 0.1.0 the whole component froze
  until a reload.
- `hit: none` on a surface's root lets the pointer through to what is
  behind the surface wherever no element takes input.
- A content-sized panel or OSD anchored to one edge spans the monitor
  along that edge and never resizes there.
- `width: 100%; height: 100%` on a `panel` or `osd` covers its whole
  monitor, bars included, as a wallpaper does. It was ignored, and the
  surface took the size of its content. Any other percentage there is
  still ignored, now with a warning.
- On Hyprland, paste the new first rule `strand compositor-rules`
  prints. It turns Hyprland's layer animations off for Strand's
  surfaces.
- A written `radius:` on a `slider` rounds the track's ends.
- Arithmetic on whole-number literals alone is an `int`
  (`let n = 24 * 60` was a `float`). `/` stays a `float`.

Nothing was removed or renamed among the `strand` commands and their
flags, the elements, props, events, functions, tokens and the builtin
services' fields.

### Added

Services:

- `power`: the power profile, from power-profiles-daemon.
- `drives`: removable drives, with `mount()`, `unmount()` and `eject()`.
- `ready` on every service, builtin, plugin and declared: true once the
  service has answered.
- `bluetooth.request`: Strand as the pairing agent, so a pairing dialog
  is an ordinary panel.
- `audio`: a device's profiles, and moving a stream to another device.
- `media`: shuffle, loop, volume, `raise()` and `seek(by)`.
- `network`: `forget()`, joining a hidden network, `wifi_present`.
- `brightness.keyboard`, `battery.on_battery`, `keyboard.layout_code`,
  `Screen.x` and `Screen.y`, `Output.id`, `Workspace.move_to(screen)`,
  `Notification.can_activate`.

Declared services and actions:

- `ok 0, N…` lists exit statuses that are not failures.
- List parameters, one argument per item.
- An action's run has `error`, `code` and `lines`, and an action may
  fill fields from its output.
- XML documents, such as feeds, read into declared types.
- A `Date` field reads RFC 3339, RFC 2822 and Unix time.
- A `path` parameter that starts `~/` is expanded.

Language:

- Dictionaries: `[K: V]`, with `keys`, `values`, `entries`, `filter`,
  `remove` and `clear`. They persist, survive a reload and are tables in
  a settings file.
- Key claims: `on key "ctrl+n", "down" (k) { … }`, `propagate()` and
  `on key_release(k)`.
- `focus:` on any element, `arrows: focus`, `node.focus()` and
  `node.reveal()`.
- Scrolling from code: `scroll_to` and `scroll_by`.
- `list`: `next()`, `prev()`, `first()`, `last()`, `select(i)`,
  `activate()`, `wrap:`, `axis: horizontal` and `columns:`.
- `xs.fuzzy(query, by)` and `xs.get(key)`.
- `text` with `markup: html`.
- `palette(from:, …)`, `json(value)` and `numbers(text)`.
- A `file`'s `text:` may read state, settings and services.
- Settings files take records as sections and lists of records as
  arrays of tables, and a write keeps the file's comments.
- Dead keys and Compose in an `input`.

Tools:

- `strand get`, `set` and `toggle` reach one dictionary entry.
- `strand toggle` flips a service's field too: bind the mute key to
  `strand toggle audio.sink.muted`. `strand get` of a service's field
  says how to export it.
- `strand check` reports a settings file's problems at its line.
- The language server knows dictionaries, an action's output and a
  settings file's problems.
- `strand report` records the runs of actions and the lines they print,
  and `strand replay` plays them back.

### Fixed

- Emoji are drawn, in their font's colours. One that only a colour font
  has (most of them, with Noto Color Emoji) left a blank space, in a
  notification or a window title as in your own text.
- A panel, OSD, bar or window with no `enter` or `exit` of its own
  closed without playing the `exit` of what it held, so the last
  notification in a stack vanished where the others slid away. It stays
  up until they have played. One with a `bg` still closes at once.
- Hyprland: a surface on the GPU could freeze for good, and an animated
  panel on an idle monitor ran at one frame a second.
- Hyprland: most panels and OSDs no longer resize or move once shown, so
  the compositor does not animate them over Strand's own motion.
  [Strand and your
  compositor](https://strand.jacobgrant.dev/concepts/compositors.html#what-strand-does-about-it)
  says which still resize.
- niri: a workspace's `windows` are in the order of its scrolling strip,
  and follow a column that is moved. They were in the order they opened.
- sway: a new window's `rect` could be 25 px out, and a surface on a
  powered-off output stalled every surface.
- labwc, wayfire and river: the lock showed on one monitor with
  another's `screen`.
- A save made by deleting and creating the file could blank the shell.
- `audio.levels` could stall the whole PipeWire session.
- Strand holds less GPU memory once it draws on the GPU: 126 MiB, down
  from 286 MiB, measured on an Intel GPU.
- Still GIF and WebP images kept their decoders: 40 large thumbnails
  could hold 1.3 GB.
- `hover` and the cursor follow content that moves under a still
  pointer.
- A session locked while no monitor was on, as when the lid closes
  before sleep, came back with Strand's built-in password field in place
  of your lock screen, until you unlocked.
- A lock with a large blur froze or flickered.
- Stopping an action (`rec.stop()` for an action named `rec`) did nothing
  to its program until it was killed four seconds later.
- Desktop entries with shell-style quoting launched with broken
  arguments.
- A panel made again while it is open (its `keyboard` turned
  `exclusive`) came up blank, then without its text and icons for as
  long as it stayed open.
- Dragging a `slider` inside a `list`'s row no longer runs the row's
  `on activate` when the button is let go.
- A bar's button can close the `keyboard: exclusive` panel it opened
  (`on click { menu = !menu }`). The press closed the panel as a click
  away, and the click then opened it again.
- A handler that moved a closed panel to another monitor and opened it
  logged an error.
- Tooltips take their text colour from the palette (`$inverse_fg`). It
  was always white, which could not be read in a dark palette.
- An `input` whose placeholder is wider than its box shows the start of
  it, not the end, and long text with the caret at its start is cut at
  the box.
- A component whose value cannot be computed, such as a ratio over a
  total that is still 0 at login, runs on once it can be. It stayed
  outlined in red until the next save.
- A theme colour or size written to a settings file, a `persist` state or
  a service's field (`prefs.accent = $accent`) is saved as the value it
  has. Nothing useful was saved before.
- An open panel that turns its `keyboard` from `exclusive` to `none`, as
  a palette does while it closes, plays its `exit` to the end.
- A `fit: cover` picture in a box over 4096 px on a side, such as a
  wallpaper on a 5120 px monitor, had its edges smeared.
- Window and screen thumbnails could stop at an old picture after the
  window was resized.
- A tray icon whose name no icon theme has shows the picture the app
  sends with it.
- Notifications sent with a stack tag, as volume scripts do, replace the
  one before, and so do those sent with `notify-send -r` and an id of
  your own choosing.
- Notifications and the D-Bus commands come back after the session bus
  restarts.
- `pkill strand; strand run &` could leave the new shell without its
  command socket, so `strand reload` and keys bound to `strand toggle`
  did nothing.
- `strand compositor-rules --classic` prints rules Hyprland 0.53 to 0.56
  reads. It printed the form of older versions.
- Suspend in the Desktop and Island examples locks the screen first.
- Strand ends within ten seconds of being told to when the config is on a
  network folder that has gone.
- A setting changed at the moment another program saves the same file no
  longer empties the file or drops the other program's change.
- Hyprland and labwc: a menu, calendar or other popup opened by a click
  closed again at once when its `open` was bound with `<->`, and a right
  click on a launcher tile closed the launcher.
- niri: typing and Escape reach a popup opened from a bar.
- A choice in a menu leaves the panel it is in open, also a panel with no
  `keyboard:` of its own (niri, labwc and Hyprland closed it).
- A popup of a panel drawn on the GPU opens on Hyprland, and closes with
  Escape on sway.
- A panel with `keyboard: on_demand` that closes when it loses the
  keyboard stays open when you click in it, or in a menu of its own.
- On sway such a panel closed as it opened when a window had the keyboard,
  and when a notification came. On labwc it closed when it changed its
  size.
- On niri such a panel closes when you click the button that opened it. The
  click closed it and opened it again.
- A click on an entry of the Desktop example's tray menu was sent to the
  app twice.
- On sway 1.9 and older, Escape or a click on a window closes a popup.
  Most stayed open, tray menus among them.
- Editing an `enum` or a `type` while Strand runs no longer loses values
  saved with `persist`: a variant or field you had just added was saved
  as nothing until a restart, and a value in a popup that was closed at
  the time was not saved at all.
- `loginctl lock-session` and an idle daemon lock the screen also when
  the login service was slow to answer as Strand started.
- A Wi-Fi password joins the secured network when an open one of the same
  name is nearer (NetworkManager).
- On the login screen, a password typed while a fingerprint is awaited is
  used, and an account the system refuses without asking anything is
  tried every three seconds and no longer without a pause.
- The launcher shows an app installed into an applications folder that
  was not there when Strand started.
- What was under the pointer no longer stays hovered when the mouse is
  unplugged, nor a surface focused when the keyboard is.
- A left click on a tray icon closes the menu a right click opened there,
  and any other popup whose element does nothing with `open` at a click.
- Selecting text in an `input`, or dragging a slider, past its edge no
  longer runs the `on click` of the card around it.
- With two monitors, a tray menu of the Desktop and Pocket examples opens
  on the one you clicked. It opened on both.
- A list whose item type you edit while Strand runs starts again with its
  default when the values no longer fit. It was lost at the next start.
- Removing the last entry of a dictionary in a settings file stays
  removed. Its default came back at the next start.
- Each save of a config kept a few kilobytes for as long as Strand ran.
- `install.sh --uninstall` keeps `~/.local/share/strand/schemas`, which a
  `strand` built with your own services writes. An install that was killed
  no longer leaves its download there after the next one.
- Every command of an action failed when Strand was started by a program
  that ignores the end of its children.
- `scripts/report-view.sh --out DIR` replaces an earlier replay in DIR and
  leaves a folder of anything else alone. It emptied any folder.

### Security

- The session can be locked again after the compositor refuses a lock, or
  ends one twice. Before, every later request did nothing and only the
  log said so.
- A saved report copies a file your config draws, or takes its palette
  from, only when it is a picture. A notification could name any file
  as its image, and a report then held a copy of it.
- A saved report has no picture of a surface with a password field on
  it, or of one that shows what the field holds. The field's bullets
  showed the password's length, and a "show password" switch the
  password.
- A password field switched to plain text is still a password field to
  logs and reports: what is typed into it after the switch is redacted
  too.
- Saved state (notification history, `persist` values, the changes kept
  beside a settings file) is written readable by you alone, also in a
  directory Strand did not create.
- The command socket is readable by you alone wherever
  `STRAND_SOCKET` puts it, and a connection from another user is
  refused.
- From the first lock or password field shown, Strand leaves no core
  dump, which would hold what was typed.
- `scripts/container/run.sh eval replay` replays someone else's report
  in a container with no network and a read-only checkout, and takes no
  file from it at a path programs are run from. `strand replay` runs on
  your own system: use it for your own reports.
- The session stays locked with a password field on it when the
  compositor closes Strand's connection, and when Strand starts again
  while locked and its config folder is gone. Before, Strand ended and
  the lock had no field to type in.
- Another program could end Strand's connection to D-Bus with one
  malformed message, so that a later request to lock was never heard
  (RUSTSEC-2026-0724).
- A picture made to do harm (an SVG with endless nesting or repeated
  references, a JPEG that claims a huge size or thousands of passes)
  could end the shell or hang it. A notification can carry one. Such a
  picture is refused, and SVGs are drawn by a process of their own,
  which is ended after five seconds or at 1.5 GB. The palette taken from
  a wallpaper refuses the same JPEGs.
- `strand check`, `strand fmt`, `strand compositor-rules` and the
  language server read a `.strand` file of at most 1 MiB, as the shell
  does. A link in a config you only wanted to look at could fill the
  memory.
- A shader file is at most 256 KiB, and no longer ends `strand check`,
  the editor's language server or the shell however deeply it nests.
- A report that holds a link, a path out of itself or a recording that
  unpacks to gigabytes is not replayed, and a replay ends when it takes
  more than 12 GB of memory.
- `strand replay` writes to its own cache folder, or to the checkout
  `STRAND_EVAL_CHECKOUT` names. It wrote into the folder it was run in
  when that looked like a checkout, so an archive with a report and a
  planted link in it could overwrite any of your files.
- `strand check`, `strand fmt` and the language server end when one
  config takes more than 4 GB of memory or a minute of work. Nested
  `reduce` calls, a type that holds itself, a settings file with
  thousands of wrong values and a palette file with long names no longer
  come near either.
- An animated picture of thousands of large frames, or a PNG with a
  thousand million rows, no longer holds up every other picture and the
  end of the shell. A notification can carry one.
- A tray item's menu is read up to 1,000 entries, and a tray item's or a
  media player's names and texts up to 16 KB. A menu without an end or
  an icon name of thousands of dashes could make the shell hold more
  than half a gigabyte.
- `strand fmt` no longer writes through a link that a config folder from
  someone else holds beside the file, which could overwrite any file of
  yours.
- One notification with thousands of short links or underlines in it no
  longer ends the shell.
- A program that sends thousands of notifications at once, registers
  hundreds of tray items or opens hundreds of media players, or a player
  that never stops changing its title, no longer freezes the shell or
  fills its memory. `notifications.popups` holds at most 100, and
  `notifications.all` the rest. A notification's `body` holds at most
  8 KB, down from 64 KB.
- A program that asks for text you copied in Strand more than a thousand
  times and reads none of it no longer ends the shell. Strand also holds
  as many open files as the system allows it, where a session's usual
  limit is 1,024; the programs it starts keep the usual one.
- On the login screen, a click on an error of the greeter's config no
  longer opens an editor.
- A PipeWire node with malformed volume properties, or an error message
  from PipeWire that is not text, could end the shell.
- A media player with megabytes of metadata could make the shell hold
  more than a gigabyte, or stop its media controls.
- Wi-Fi: a password typed for a saved network is not sent to a network
  of the same name with weaker security, and a saved enterprise (802.1X)
  network is not saved over with a password. With iwd, a network of the
  same name without a password could be joined in place of the saved one.
- A second `strand` started while the screen is locked no longer clears
  the mark that brings the lock back after a crash, also after the first
  has crashed and come back once.
- polkit: a command line could draw a second line in the dialog or
  reverse how it reads. A dismissal sent as one dialog closed could
  fall on the next request.
- greetd: a `login` or `cancel` sent while the session was starting
  left the login screen up until greetd killed it.
- The built-in lock field no longer stays on "Checking…" if the check
  itself fails inside Strand.
- A tray item can no longer point the icon search outside its own
  icon directory, or at a directory tree with no end.
- polkit: an answer typed for one request could be given to the next
  one's helper. `polkit.request` is now null between two requests, and
  nothing answers the next one meanwhile.
- The session stays locked in more cases: when the compositor ends the
  lock during its closing animation, when the GPU thread stalls, and when
  a fault repeats in a later lock session.
- A key claim that would take typed keys on or around a password input
  is a load error.
- Notifications: another program could take over an app's notification
  by its id and receive its actions and typed reply.
- One notification sender or tray item can no longer make the shell
  hold gigabytes, and a crafted PNG can no longer make the decoder
  allocate 1.3 GB.
- `media.art` asks a player's host for its art only while the config
  shows it.
- A small WebP file can no longer make the shell hold hundreds of
  megabytes with a frame far larger than its picture.
- A `file`'s temporary file is created readable by its owner alone.
- Release archives carry a build attestation
  ([SECURITY.md](SECURITY.md)).
- [SECURITY.md](SECURITY.md) says how to report a fault, what Strand
  guards and what it trusts.

## 0.1.0 (2026-10-30)

The first release.
