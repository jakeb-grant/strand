# Why Strand

If you work at a computer, its desktop is in front of you for most of the
day. On a compositor such as Hyprland, niri, sway or labwc, the bar, the
launcher, the notifications and the lock screen are yours to choose.
Together they are called the *shell*.

Programs such as Waybar and SwayNC each cover one part of it, and are quick
to set up. Quickshell went much further, and made it practical to build a
whole shell of your own design. What it asks for in return is code: a full
shell in QML can run to thousands of lines, and you need to be comfortable
programming to write it or change it.

Strand gives you that freedom for the shell you work in every day, with far
less code and in a form that more people can pick up.

## Made for the long run

A lock screen that makes you win a round of Space Invaders, or a bar and
background with liquid physics and realistic refraction, is great fun for a
day. Both are less fun the twentieth time you unlock your computer, or when
all you want is to read the clock. Strand is for the shell you still want to
use after that.

So it puts function first, and the aim is that a shell can do anything you
would reasonably want from one. There is still plenty of room to make it
your own: the four shells in the [gallery](../gallery.md) look nothing
alike. A shell also has to stay out of the way while you work, so when
nothing on screen is changing, Strand
[does no work](../concepts/performance.md#an-idle-shell-does-no-work).

## Less code

Strand has a small typed language made for shells. Its expressions will look
familiar if you have seen TypeScript. The work every shell needs is already
done: a bar appears on each monitor, changes are animated, and
[30 built-in services](../concepts/services.md) keep the volume, network,
notifications and the rest up to date.

Eight lines make a working bar. One of the [example shells](../gallery.md),
with a bar, a menu, notifications and quick settings but no lock screen, is
a single file of 413 lines. The shell that Strand was first written to
replace was about 7,300 lines of QML, and its replacement was about 2,300
lines of Strand. The two were not the same design, so read that as one
person's result and not a benchmark.

## Something a coding agent can use

You can describe the shell you want and let a coding agent write it. Every
page here is also plain Markdown, listed in
[llms.txt](https://strand.jacobgrant.dev/llms.txt), so the agent can read
how Strand works before it starts. `strand check` then reports misspelt
names and wrong types with the file and line, which lets the agent find and
fix its own mistakes. If a bad save does get through, the last good version
of your shell keeps running.

## When to use something else

- Waybar, SwayNC and a launcher already do what you want. There is less to
  learn.
- You want the most elaborate effects you can get, and ease of use comes
  second. Other toolkits give that more attention.
- You know QML, or want the widest choice of finished shells to start from.
  Quickshell has a larger community and many more of them.
- You need a project with a long history or a team behind it. Strand is new
  and has one maintainer.
