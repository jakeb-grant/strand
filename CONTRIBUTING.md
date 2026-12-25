# Contributing to Strand

Strand is a toolkit for desktop shells that people live in all day: a
bar, a launcher, notifications, a lock screen. It favours function over
spectacle, and it aims to let a shell do anything a person would
reasonably want from one. Strand has one maintainer, and that shapes
what follows: bug reports are welcome today, and code from outside is
taken in small pieces.

## What helps most

- A bug report with the output of `strand report` (below).
- A report from a compositor the tests do not cover. Every build is
  tested on sway, Hyprland, niri and labwc; anything else is known only
  from reports.
- A fix to the documentation, whether a wrong sentence or a missing
  step.
- A shell worth copying, posted under Show and tell in Discussions.
- Packaging for a distribution.

## What Strand declines

The builtin services already cover most of a desktop, so the bar for a
new one is high. A service starts as a declaration in a config
(`from dbus`, `from poll`, `from listen`, `from file`) or as a
[plugin](https://strand.jacobgrant.dev/guide/plugins.html). It becomes
a builtin only when those cannot express it and most desktops have the
thing it talks to.

The language changes rarely. A proposal has to pass the question
`docs/design.md` asks of every change: does it remove a concept, or add
one?

Strand is for Wayland compositors on Linux. X11, other operating
systems and effects that exist only to be looked at are out of scope.

## Reporting a bug

Open an issue with the bug form. It asks for:

- the compositor and its version, and `strand --version`;
- what `strand check` prints for the config;
- the output of `strand report` with no words after it, which describes
  the running shell (the compositor's globals, the monitors, the GPU's
  status);
- for something that looked wrong on screen, a saved report
  ([Reporting a glitch](https://strand.jacobgrant.dev/tools/reporting.html)).

A saved report holds a recording of the shell's input, every service's
state, a picture of each surface, the picture files the config draws
and a copy of the config with its settings and theme files, comments
included. The recording leaves out typed characters, and nothing from
the lock screen is in it. Window titles, notification text, network and
device names, the host name and whatever text a surface showed are.
Read it before attaching it to a public issue.

A fault in the lock screen, the admin password dialog, the login screen
or the installer is not for the issue tracker. [SECURITY.md](SECURITY.md)
says how to report one privately.

The [code of conduct](CODE_OF_CONDUCT.md) holds wherever the project is
discussed.

## Proposing a change

Questions and ideas go to Discussions. An idea becomes an issue once
the maintainer agrees it should happen, and that issue carries the
`accepted` label.

## Pull requests

A pull request is welcome when it fixes an `accepted` issue and stays
small. One that arrives without an issue, adds a feature or reshapes
working code will usually be closed with a pointer to Discussions. This
will loosen as the project grows.

Every fix comes with a test that fails without it. A commit message has
a subject of at most 72 characters and says the rest in its body.

## Building and testing

[`docs/development.md`](docs/development.md) covers the crates, the
build and the test suite. The tests run in a container that matches CI,
so Docker is needed. Before a commit:

```sh
scripts/container/run.sh cargo fmt --all
scripts/container/run.sh cargo clippy --workspace --all-targets -- -D warnings
scripts/container/run.sh affected     # the tests of the crates you changed
```

CI runs the whole suite on the pull request.

## Answering for what you submit

Which tools you write with is your business, AI tools included. What
matters is who answers for the work:

- Submit only what you have read, understood and run. A pull request
  whose author cannot explain it is closed.
- Write issues and comments yourself. Text pasted into the tracker
  unread wastes the one maintainer's time.

## Licence

Strand is licensed under either of the Apache License 2.0 or the MIT
license. A contribution submitted for inclusion is licensed the same
way, with no additional terms.
