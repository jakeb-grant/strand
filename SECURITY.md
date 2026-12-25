# Security

Strand is where a session's passwords are typed. It draws the lock
screen, it can be the polkit agent that asks for an admin password, and
it can be the greetd login screen. It is also BlueZ's pairing agent,
mounts drives and runs the commands a config names. This page says how
to report a fault in any of that, what Strand guards and what it leaves
to you.

Nobody outside the project has audited Strand, and one person
maintains it. A review of the paths below was done before this page
was written, and what it found is either fixed or listed under "Known
limits". Weigh that as you would for any young project before you put
it between you and your session.

## Reporting a fault

Report it privately, through
[a GitHub security advisory](https://github.com/jakeb-grant/strand/security/advisories/new)
("Report a vulnerability" on the repository's Security tab). Please do
not open a public issue for it.

A useful report says which version (`strand --version`), which
compositor, what an attacker needs to start with (another user's
account, a program running as you, a file you open, a device nearby)
and what they end with. A config or a short script that shows it is
worth more than a description.

Expect a first answer within a week. A fix goes into `main`, which the
`edge` channel installs, and then into the next release. The advisory
is published once a fixed build is out, with credit to you unless you
ask otherwise.

## Versions that get fixes

The newest release and `edge`. Older releases get none: update to
either.

## What counts

A fault is in scope when it lets someone do one of these:

- unlock a locked session, or see or type into the desktop behind the
  lock, without the password
- learn a password typed into the lock, the polkit dialog or the login
  screen, from another user's account or from a file Strand writes
- gain another user's or root's rights through Strand or its helper
  (`strand-auth`)
- act as you from another user's account, through Strand's socket or
  the files it keeps
- run a program, or write a file, by sending Strand data it reads from
  outside its config: a notification, a tray item, a media player's
  metadata, a desktop entry, an image, a Wi-Fi network's name, a
  drive's label
- install something other than the release through the install script

The sections below say what Strand treats as trusted. A report that
needs one of those to be hostile is welcome all the same when the
damage goes beyond what that program could already do as you.

## What Strand guards

The lock screen uses the compositor's session lock
(`ext-session-lock`). The compositor, not Strand, keeps the session
locked, so a Strand that crashes or is killed leaves it locked. Only a
PAM success ends a lock. The password is checked in a separate helper
process (`strand-auth`), the only part that links libpam, and the
session is released by a token that helper's success creates and that
no message over the socket or D-Bus can make. A lock whose config
breaks, whose GPU thread stalls or whose surface fails falls back to a
built-in password field. It does not fall back to unlocking.

The polkit agent gives the password to polkit's own helper
(`polkit-agent-helper-1`) and never checks it itself. It answers only
requests that come from the polkit authority. The login screen talks to
greetd over the socket greetd gave it and checks who serves that
socket.

The installer needs no root, writes only under your home directory,
edits no shell profile and no PAM file, and refuses an archive that
does not match its checksum. The checksum comes from the same release
as the archive, so it shows the download arrived whole. That the
archive was built by this repository's CI is shown by its build
attestation, which every release after 0.1.0 has:

```sh
gh attestation verify strand-*.tar.gz --repo jakeb-grant/strand
```

## What Strand trusts

### A config is a program

A `.strand` config is code, and running one is running its author's
program as you. It can start the programs it permits itself
(`permit exec` is written in the config, so it is a list for you to
read and not a limit on the author), write files anywhere you can,
call D-Bus methods, launch apps, read the clipboard and its history,
read every notification and window title, and see every key typed
into its own fields, passwords included. Read a config someone shared
before you run it, as you would a shell script. `strand check` lists
the command each `action` runs, without running any. It does not list
those of a `from poll`, a `from listen` or a `file`'s `run:`, so it is
no substitute for reading.

Strand does not check who owns the config directory or what its modes
are, as a shell does not for its startup files. A program that can
write there can do what you can.

### Programs running as you

Strand answers commands (`strand set`, `strand call`, `strand reload`)
on a socket in `$XDG_RUNTIME_DIR` that only your own user can open,
and on the session bus under `io.github.jakeb_grant.Strand`. Any
program on your session bus can use the second. It reaches your
config's exported state and settings, and also every action and
writable field of Strand's own services, whether your config uses them
or not, so such a program can power the machine off or join a network.
A sandboxed app that was given the whole session bus is one. The
services that take passwords (`auth`, `polkit`, `greetd`) are not
reachable this way, and neither way in can unlock the session.

A program running as you can also read Strand's memory, replace the
binaries of a per-user install, or show its own window that looks like
a password dialog. Strand does not defend against it.

### What the session's other programs send

Notifications, tray items and media players are data from other
programs on your session bus. Strand cuts a notification's texts and
buttons to a fixed size, decodes pictures in bounded memory and never
runs what these programs send.
Three things they can still cause are worth knowing:

- A media player names the address of its cover art, and Strand
  fetches it over HTTP or HTTPS while your config shows `media.art`,
  or the art of the players in `media.players`.
  A program that registers as a player can so make Strand request an
  address of its choosing, on your machine or your network.
- Any program can close or replace another's notification by its id.
  The notification protocol allows it.
- After a pairing you accept, Strand marks the Bluetooth device
  trusted, as most desktop pairing agents do.

## Known limits

- A password typed into a config's field is ordinary text in Strand's
  memory while the field holds it, and the last four stay there so
  that logs and reports can redact them. From the first lock or
  password field shown, Strand turns its own core dumps off, so a
  crash writes none of it to disk where the limit is honoured (a core
  file, systemd-coredump). A crash handler that ignores the limit
  still receives the dump. Only the helper's copy and the services'
  own copies are wiped.
- A PAM stack that succeeds without asking anything unlocks without a
  password. That is how fingerprint and security-key unlocking work,
  and it is also what an account with an empty password and `nullok`
  does. The stack is yours: `/etc/pam.d/strand`.
- If Strand dies while the screen is locked, the session stays locked
  with no password field until Strand runs again. A session that uses
  the lock should run Strand under a supervisor (the site's "Start it
  and bind keys" has a systemd unit), and Hyprland needs
  `misc:allow_session_lock_restore` to let the new Strand take the
  lock over.
- Locking is not instant. The lock can go up as much as half a second
  after `strand set lock.locked true` returns, so a script that locks
  and then suspends should wait a second in between.
- The polkit dialog takes the keyboard when it opens. A program
  running as you can open one while you are typing a password
  somewhere else, and the dialog then receives the rest of what you
  type. A wrong or partial password is refused by polkit, and such a
  program has simpler ways to read your keys, so Strand adds no delay.
- A `thumbnail` of a window placed inside a `lock` shows that window
  live on the lock screen. Leave window pictures out of a lock.
- While your config reads `clipboard.history`, that history (texts and
  copied pictures) is kept on disk unencrypted, readable only by you. A
  copy that its program marks as a secret, as password managers do, is
  never recorded. A password copied from anything else is.
- Notification history is kept on disk the same way while
  `notifications.remember` is on, which it is by default.
- A saved report (`strand report` with a description) is a folder with
  a copy of your config, comments included, and of the settings and
  theme files it reads, a picture of each of Strand's surfaces, every
  service's state at that moment (window titles, notification texts,
  network and device names, the host name and addresses, and what your
  own services and actions printed), the picture files your config
  draws and a recording of your recent input. The recording counts
  typed characters and does not keep them, and nothing is recorded
  while a lock, an admin password dialog or a login screen shows. The
  pictures show each surface as it was, with any text then in an
  ordinary field. A surface with a password field on it, or that shows
  what one holds, is not pictured. Read a report before you attach it
  to a public issue.
- A report redacts typed text and not what a config makes of it. A
  list row's key is kept as it is, so is a number computed from typed
  text, and a text a handler copied into other state is kept as its
  length. A compose sequence's keys are named in the input recording,
  and a monitor's description, which can include its serial number,
  is in the report too.
- The install script's `wget` fallback does not refuse a redirect from
  HTTPS to HTTP. The checksum still has to match.
