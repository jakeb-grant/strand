# Getting the repository ready to be a public project

The working checklist, started 2026-12-24. A box is ticked when the thing
is done and checked, with the commit or the setting that did it. An item
that needs the maintainer (an account, a recording, a choice) says so and
stays open until it is done.

Details of a security fault stay out of this file until the fault is
fixed: an open fault is named here by its area only.

## 1. Security

Strand is where three passwords are typed (the lock screen, the polkit
agent, the greetd login screen), and it is BlueZ's pairing agent, mounts
drives and runs the commands a config names.

### Review of the code

Read 2026-12-24. What each read found and what was done about it is in
`decisions.md`, track `public-release`.

- [x] The lock's authentication boundary: `strand-auth` (the PAM helper,
      its client, the protocol, the password buffers). No fault found
- [x] The lock's surface and run path: who may unlock, what a crash, a
      reload or a broken config does while locked. A refused lock now
      asks again, a panicking check is a refusal, and the guide says
      to supervise Strand
- [x] The polkit agent (answer length, the request's texts, `echo`, a
      late dismissal, a real test of the caller check)
- [x] The greetd login screen (a login during `start`, `echo`)
- [x] The Bluetooth pairing agent, and the network service's
      passphrases. No fault found. Passphrases stay plain strings
- [x] Report captures: what a bundle holds, and what is kept out of it
      (only pictures are copied, a surface with a password field is not
      pictured)
- [x] The IPC socket: who may connect, and what a caller can do (0600,
      the peer's user checked)
- [x] What a config may do (commands, D-Bus calls, files), written down
      as the trust model (`SECURITY.md`, guide level 5)
- [x] Every fault the review found is fixed with a test, or listed in
      SECURITY.md as a known limit
- [x] The fixes themselves reviewed by a second reader (2026-12-25): two
      were short (a report still copied a file a notification named, and
      a "show password" switch still showed the password), and are fixed
      with a test that fails without them
- [x] The public documents held against the code (2026-12-25): the
      systemd unit, what a report holds, what the session bus can reach

### Supply chain and repository settings

- [x] Private vulnerability reporting on (GitHub setting, 2026-12-24)
- [x] Secret scanning and push protection on (GitHub setting, 2026-12-24)
- [x] Dependabot alerts and security updates on (GitHub setting, 2026-12-24)
- [x] `main` can't be force-pushed or deleted (ruleset 30478317, 2026-12-24; no review rule,
      so the maintainer's own fast-forward pushes go on as they do)
- [x] One secret scan over the whole history (gitleaks, every ref, 2026-12-24: three hits, all a test's `sort_key` strings in `strand-services/tests/udisks/mod.rs`; nothing real)
- [x] A dependency advisory check: Dependabot's alerts and security
      updates do it, in place of a CI job that would go red on a day
      nothing in the repository changed. The four open alerts (rustls)
      are fixed by the 0.23.46 bump
- [x] Release archives carry a build attestation, and the install page
      says how to check one (`ci.yml`'s release job, site/start/install.md
      "Checking a download"). The first attested build, edge at
      `0d4a3c5b`, verifies with `gh attestation verify` (2026-12-25)
- [x] The install page says what the checksum does and does not prove

### Written down

- [x] `SECURITY.md`: what is in scope, how to report, which versions get
      fixes, what the response will be, and that nobody outside has
      audited the lock. Read and agreed by the maintainer (2026-12-25),
      with its first answer within a week
- [x] The guide says a config is as trusted as a shell script (level 5,
      "`permit exec`"), and `SECURITY.md` lists what one can do

## 2. Contributing and the tracker

- [x] `CONTRIBUTING.md`: what Strand is for, what it declines, what is
      welcome now (bug reports, compositor reports, docs, example shells,
      packaging), that pull requests are for small fixes to an accepted
      issue, the checks to run, that a contributor answers for what
      they submit
- [x] `CODE_OF_CONDUCT.md` (Contributor Covenant). A report goes through
      GitHub's private advisory form (2026-12-25)
- [x] Issue forms: a bug report (compositor, version, `strand check`,
      a report capture and the warning to read it first), and a chooser
      that sends questions and ideas to Discussions
- [x] A pull request template
- [x] Discussions on, with GitHub's default categories (2026-12-24)
- [x] Labels by area, by compositor, `needs: report` and `accepted`
      (2026-12-24)
- [x] Nightly failures do not fill the public issue list: a red night
      comments on the one open `nightly-red` issue, and there have been
      two such issues in all, both closed. Left as it is
- [x] A pull request from a fork runs CI without secrets and can pass:
      the CI image is public, image publishing is off for forks, and
      no workflow uses `pull_request_target` (read 2026-12-24; not yet
      seen on a real fork's pull request)
- [x] Commit messages from here on: a short subject, the rest in the body
      (CLAUDE.md and CONTRIBUTING.md say so)

## 3. README and how Strand presents itself

- [x] The README says what Strand is for: shells to live in all day,
      function first
- [x] The README carries no section on how Strand is built. One was
      drafted and the maintainer declined it (2026-12-25): AI is used
      here, the commits show it, and it needs no statement
- [x] What it needs to run (compositors, libraries) is in the README
- [x] A looping clip at the top of the README (2026-12-25): the shell
      the guide builds, in use; since 2026-12-28 the gallery's four
      shells (`scripts/site/readme-loop.sh`)
- [x] The README and the installer say what to do after installing
- [x] A gallery of whole shells to copy (2026-12-25): `examples/` holds
      four, the maintainer's own shell among them, and the site's
      Gallery page shows each in use (`scripts/site/gallery.sh`)
- [x] The Rail example run on niri itself, nested in a container
      (`scripts/container/niri-nested.sh`, 2026-12-26)
- [x] The gallery's shells redrawn and filmed again, and shown on the
      home page and the README (2026-12-28, decisions.md
      `gallery-polish`)
- [x] A link to the site shows a title, a description and a picture
- [x] A social preview image: `site/assets/social.png`, uploaded in the
      repository's settings (2026-12-25)
- [x] The new mark on the site, the README, the report pages, the
      picture a shared link shows and a phone's home-screen icon
      (2026-12-28, `scripts/site/brand.sh`)
- [x] The launch film on the site's home page (2026-12-28, a new cut
      2026-12-30, `site/assets/film.mp4`)
- [x] The new `site/assets/social.png` uploaded in the repository's
      settings, in place of the one from 2026-12-25 (2026-12-30)
- [x] `CHANGELOG.md`, with breaking language changes called out

## 4. Distribution

- [x] An AUR package: `strand-bin` 0.2.0, published 2026-12-30 and
      installed from the AUR in a fresh Arch container (the recipe is
      `packaging/aur/strand-bin`; `strand` finds its helper in
      `/usr/lib/strand` and the lock gets `/etc/pam.d/strand`)
- [ ] CI updates it at each release (the `aur` job,
      `scripts/release/aur.sh`; the secret is set, 2026-12-30). Tick
      this once the next release's run has pushed it
- [x] A release with this work in it: 0.2.0 (2026-12-30), what the
      installer gives by default. 0.1.0 has none of the security fixes
      the changelog lists
- [ ] A Nix flake
- [x] The crate name on crates.io: checked 2026-12-24, and it cannot be
      held. `strand` is an unrelated crate from 2015, and another project
      (a dependency-analysis tool, also named Strand) has published
      `strand-core`, `strand-cli` and four more since November 2026.
      `strand-shell`, `strand-services`, `strand-auth` and
      `strand-compiler` are free. Nothing is published (`publish = false`)
      and plugins depend on the git repository, so nothing breaks; the
      AUR has no other `strand`. **For the
      maintainer to weigh:** whether sharing the name with that project
      matters

## 5. The repository's own records

- [x] The working records move to `docs/internal/`, as they are:
      `decisions.md`, `features.md`, `benchmarks.md` and the guide's
      `target-checklist.md`. `eval.md` and `live-examples.md` stay in
      `docs/`: they specify two components, as `architecture.md` does
      the crates. The roadmap left design.md
      for a short "Toward 1.0" (2026-12-25)
- [x] `docs/internal/README.md` says what they are and why they are kept
- [x] Every citation of a moved file still resolves (code comments,
      scripts, `site/claims.toml`, CLAUDE.md, the tests that read docs)
- [x] `docs/development.md` reads for a newcomer: where the rules are,
      which documents say what Strand is, the three checks, then the
      crate map
- [x] "The owner", week numbers and one machine's details are out of what
      a visitor reads first (README, CONTRIBUTING, SECURITY, CHANGELOG,
      the site, the guide, `docs/development.md`). design.md and spec.md
      still say "the owner's ruling" where a decision was the owner's, and
      `docs/internal/README.md` says who that is
- [x] `spikes/` removed
- [x] The milestone scripts (`scripts/m0-exit.sh`, `m2-exit.sh`,
      `m3-shots.sh`) are kept: they still measure the budgets over whole
      minutes, and tests depend on their formats
- [x] `scripts/agent-proxy` is kept: it scores the newcomer test
- [x] `AGENTS.md` for coding agents other than Claude: a link to
      CLAUDE.md, so the two cannot drift, and CLAUDE.md tells an agent
      that does not load `CLAUDE.local.md` by itself to read it
      (2026-12-24)
- [x] CLAUDE.md points at CONTRIBUTING.md for the rules they share
- [x] `.claude/` is ignored: it is one machine's agent files

## 6. Landing it

- [x] `scripts/container/run.sh ci` from step 1 on the last commit
- [x] `scripts/container/matrix.sh`
- [x] GitHub's run of the branch green
- [x] `main` fast-forwarded to `0d4a3c5b` (the maintainer approved the
      push, 2026-12-25) and its own run green, site deployed
