# Strand and your compositor

Strand draws every bit of its own motion: springs, `enter` and `exit`,
a `morph` from one surface into another. The compositor's part is to
place and stack the surfaces Strand gives it. If the compositor also
animates them, the two animations play over each other. A launcher
meant to grow out of a bar fades in through it instead, and a panel can
jump as it comes to rest.

On Hyprland, [one rule in its config](#hyprland) turns that off. niri,
sway and labwc need nothing from you.

## Who animates what

| | Strand | The compositor |
| --- | --- | --- |
| A surface opening and closing | its `enter` and `exit`, drawn in its own buffer | shows it, and takes it away |
| A box growing, shrinking, moving | springs inside the surface | nothing |
| A box becoming another (`morph`) | from the one box to the other, across surfaces | nothing |
| Where the surface sits | asks once, as it opens | places it, keeps it there |

Hyprland, by default, also animates layer surfaces (bars, panels and
OSDs) itself. It fades one in when it appears and out when it goes, and
slides it when it changes size or place. Its fade starts just as Strand
draws the panel's first frame, so in the middle of a morph you see both
surfaces at once, one of them half transparent.

## What Strand does about it

A compositor slides a surface only when the surface changes size or
place, so Strand draws most changes inside a surface that stays as it
is:

- **A panel anchored to one edge** (`anchor: top` with no `width`) is
  stretched along that edge by the compositor itself, from its first
  frame. What it holds is laid out and springs inside it.
- **A panel with a `~` on its size** (`size: auto ~ $motion.spatial`)
  keeps the largest size it has had, and what it holds springs inside
  that.
- **Room for shadows is set aside at the start.** A panel's surface is
  larger than its box, by as much as its shadows, glows and `attach`
  fillets can reach, including the shadows a hover or a `when` adds. It
  has that room from its first frame until the config is saved again.
- **On Hyprland, a panel's own moves are painted.** An `enter { y: -14 }`
  or a `slide` moves the box inside the surface, rather than the
  surface's margins. Its fade still goes to the compositor, which only
  changes its opacity.

Three cases still resize:

- A panel sized in any other way does so when its content or its written
  size changes ([A panel the size of what it
  holds](surfaces.md#a-panel-the-size-of-what-it-holds)).
- A panel grows once, the first time a shadow needs more room than it
  kept, when the shadow is chosen in its value (`shadow: a ? b : c`) or
  read from a service. Writing the choice as a `when` avoids that.
- A bar does when a shadow that a hover adds reaches past its edge, so
  keep a bar's shadows inside it.

What Strand cannot stop is the animation a compositor plays as a
surface appears and disappears. No Wayland protocol lets a program ask
for none: on Hyprland, only a rule in your own config turns it off.

## What your compositor needs

### Hyprland

Run `strand compositor-rules` and paste what it prints into your
Hyprland config (`~/.config/hypr/hyprland.lua`). It always prints this
rule, which turns Hyprland's layer animations off for every surface
Strand makes:

```lua
hl.layer_rule({
    name = "strand-no-anim",
    match = { namespace = "^strand-.*$" },
    no_anim = true,
})
```

The command also prints blur rules for the surfaces that ask for `blur`.
Paste those only if your Hyprland has no `ext-background-effect-v1`;
Strand's log says when it is missing.

Hyprland reads its config again when you save it, or when you run
`hyprctl reload`. The rule applies to each surface the next time it
appears.

Hyprland matches a rule's `namespace` against the whole namespace, not
a part of it: `"^strand-"` alone matches no surface, and the rule does
nothing. Keep the `.*`.

With the rule, a surface with no `enter` or `exit` disappears at once
when it closes. For a fade, give it `exit { opacity: 0 }`.

`--classic` prints the same rules as `layerrule` lines for the hyprlang
config of Hyprland 0.53 to 0.56. Hyprland 0.57 and later read only Lua.

### niri

Nothing. niri does not animate layer surfaces as they appear or go.
To give Strand's surfaces niri's own shadows or background effects, use
a `layer-rule` with `match namespace="^strand-"`. niri does not need the
pattern to match the whole name.

### sway and labwc

Nothing. Neither animates layer surfaces.

### Another compositor

If yours animates layer surfaces, turn that off for Strand's: every
namespace Strand uses starts with `strand-`.

## Strand's surface names

Each layer surface has a namespace a rule can match:

| Surface | Namespace |
| --- | --- |
| `bar Top`, `panel Launcher`, `osd Level` | `strand-Top`, `strand-Launcher`, `strand-Level` |
| a panel's `scrim` | `strand-<Name>-scrim` |
| the surface that catches a click away from an open panel | `strand-<Name>-click-away` |

`hyprctl layers` and `niri msg layers` list the namespaces on screen.

## Why Strand asks for a rule

The alternative would be to keep every closed panel on screen as an empty
surface, so that Hyprland never sees one appear. Each would be a surface
on every monitor, and one on the `overlay` layer stops Hyprland from
sending a fullscreen game straight to the screen. The rule affects only
Strand's surfaces.

<!-- repo-only -->
How this is held: `a_mapped_layer_surface_sends_no_layer_state_after_its_first_configure`
(`crates/strand-surface/tests/fake.rs`) drives the renderer through the
surface manager and fails on any size, margin, anchor or zone asked for
after a surface's first configure. Hyprland itself is run nested
(`scripts/container/hyprland-nested.sh`); the rule's full match is
Hyprland 0.57's `RE2::FullMatch`
(`src/desktop/rule/matchEngine/RegexMatchEngine.cpp`), and niri's
layer rules have no open or close animation (`src/layer/mapped.rs`,
`docs/wiki/Configuration:-Layer-Rules.md`, at a8562a1). decisions.md
compositor-motion has the research.
<!-- /repo-only -->
