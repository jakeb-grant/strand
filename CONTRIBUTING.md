# Contributing to Strand

Strand is a toolkit for building desktop shells: a bar, a launcher,
notifications, a lock screen. It puts function ahead of visual effects,
and aims to let a shell do anything a person would reasonably want from
one. One person maintains it, so bug reports are the most useful thing
you can send, and pull requests need to be small and agreed on first.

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

New builtin services are rarely added, because a config can already
declare its own (`from dbus`, `from poll`, `from listen`, `from file`) or
use a [plugin](https://strand.jacobgrant.dev/guide/plugins.html). A
service becomes a builtin only when neither of those can do the job and
most desktops have the thing it talks to.

The language also changes rarely. A change that removes a concept from it
is easier to accept than one that adds a concept.

Strand is for Wayland compositors on Linux. X11, other operating
systems and purely decorative effects are out of scope.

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
the lock screen is in it. It does contain window titles, notification
text, network and device names, the host name and any text a surface
showed. Read it before attaching it to a public issue.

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

Use any tools you like, AI tools included, as long as you can answer for
the result:

- Submit only what you have read, understood and run. A pull request
  whose author cannot explain it is closed.
- Write issues and comments yourself, and do not paste in generated text
  you have not read.

## Licence

Strand is licensed under either of the Apache License 2.0 or the MIT
license. A contribution submitted for inclusion is licensed the same
way, with no additional terms.
