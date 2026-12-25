# How the evaluation's rules were held out

Moved here from docs/eval.md ("Checks") on 2026-12-25, as it was
written round by round. A name in brackets is a track of decisions.md.

Each rule was kept only
with no false positive over every curated and regression scenario and the
whole matrix at 60 and 144 Hz (decisions.md eval-rules; the
eval-rules-2 ones also over held-out sets C and D's correct scenarios and
three owner shells run with `eval local`). At round 4's integration
(integration-r4) the same sweep over every check: of C's 8 and D's 10
correct scenarios only D's launcher-filter fails (`vanish`, the product's
blink of a gliding row that starts outside its card's clip, left open in
eval-coverage-2; fixed in round 5, decisions.md clip-blink, after which
C and D pass every check), and two owner shells pass every check run; the third
no longer loads, since pose-transition made a `~` in a pose a load error
(its owner takes the `~` out). The eval-rules-3 arms (`vanish`'s
segment-long blink and its `blank` held to what draws, `contain`'s
`pushed` and bounded overshoot, `continuity`'s `fold`, `colour`'s `past
its end` and `palette`) were kept only with no false alarm over the gate
(88 scenarios), the matrix at 60 and 144 Hz (914 pass, 16 n/a), held-out
sets C, D and E's correct scenarios (38: only open product findings
fail, set D's launcher-filter and set E's module swap) and the two owner
shells that load (decisions.md eval-rules-3). At round 5's integration
(integration-r5, with border-eps' `snap` and bar-blank-on-exit's `other
axis` beside them, and `cut`, `other axis` and `fold` refined) the same
sweep: the gate's 93 scenarios and the matrix's 930 cells pass; of C, D
and E's 38 correct scenarios only D's launcher-filter fails, by `cut`
alone (its centred card snapped taller and glided past its panel, the
growth glide the owner is deciding; its blink is fixed), and E's module
swap passes now that the product keeps a squeezed label's layout; the
owner's `qs` and `launcher` shells pass every check run. The
eval-rules-4 arms (`placement`, `ink`'s `fills`, `contain`'s `held` on
glyphs, `continuity`'s `fold` on the parent, `redraw`'s `blend`, and
`bystander` and `envelope` on an authored turn) were kept with no false
alarm over the gate (93 scenarios), the matrix at 60 and 144 Hz (914
pass, 16 n/a), held-out sets C to F's correct scenarios (58: only open
product findings fail, D's launcher-filter and F's toasts at 144 Hz by
`cut`, the growth the owner is deciding, and F's media card by
`redraw`, a damage bug) and the owner's `qs` and `launcher` shells
(decisions.md eval-rules-4). At round 6's integration (integration-r6:
eval-rules-4, eval-coverage-3's scenarios, image cells and parent
`fold`, and damage-fraction, cross-surface-morph and unshaped-enter with
`vanish`'s pop-in sizes and `other axis` on enters) the same sweep: the
gate's 105 scenarios and the matrix's 992 cells at 60 and 144 Hz (972
pass, 20 n/a) pass, `placement`'s `fit` judging 193 images in the gate
and 2470 in the matrix; of sets C to F's 58 correct scenarios only D's
launcher-filter and F's toasts at 144 Hz fail, by `cut` alone (the
growth the owner is deciding), F's media card passing now that damage
covers what a shape paints and F's interrupted card now that an
authored turn is judged before transforms; the owner's `qs` and
`launcher` shells pass every check (`island` does not load: its config
puts `~` in a pose). The eval-rules-6 arms (`coherence`'s `ring`,
`continuity`'s fold gaps, `contain`'s `wrap`, `placement`'s `pose` and
`regions-on-wire`'s margins) were kept with no false alarm over the
gate (108 scenarios: `ring` judged 307 rings in 5 of them, the fold
gaps 271 gaps in 12, `pose` 162 frames in 3, `wrap` 209 rows at rest
and 145 loose texts in 39, none of the rows full), the matrix at 60 and 144 Hz (972 pass, 20 n/a; its fixture has
no border, no slot that folds and no pose, so these arms judge nothing
there), held-out sets G and H's 39 loading correct scenarios (only the
three open findings G's baseline already had fail, by `teleport`,
`vanish` and `tiling`; `ring` judged 1228 rings in 16 of them, the fold
gaps 596 in 6, `pose` 87 frames in 1, `wrap` 646 rows and 351 loose
texts in 26) and the owner's local probes (19 load; the fold gaps
judged 28, `wrap` 13 rows). No row at rest was full in any of them, so
`wrap` is proven on its mutants only. At round 8's integration
(integration-r8: eval-rules-7, eval-rules-8, eval-coverage-5 and the
round's fixes) the same sweep: the gate's 150 scenarios and the
matrix's 992 cells at 60 and 144 Hz (972 pass, 20 n/a, 0 changed)
pass; of practice-8's 30 scenarios 3 do not run as written (a service
nothing exports, a pointer on no shown surface) and 25 pass, the other
two failing on the growth the owner is deciding (dock-magnify-drag's
`cut`, power-menu-confirm's `fold`, decisions.md integration-r8); of
sets I and J's 40 correct scenarios 36 pass, j's two `state focused`
configs do not load, i-media-art-morph-pulse's `rest` cannot be reached
while its `wave` runs and i-toast-stack-arrive-dismiss's `cut` is the
growth again; the owner's `qs` passes and `launcher` fails only
launcher-triage's findings. Blind sets K and L (eval-finish), scored
once and now spent: K's 20 mutants were caught 18 by the rule checks
and 20 with the references, with false alarms on 2 of its 20 correct
scenarios; L's 20 mutants 17 by the rules and 19 in all, with a false
alarm on 1 of its 19 loading correct scenarios (one, a `for` over plain
data with no `key`, does not load) and one real failure, the
content-sized growth the owner is deciding (a card's shadow room grows
its panel and `glide_origin` draws it off and back). The three false
alarms were the tool's, each fixed at its cause with the scenario that
exposed it promoted (decisions.md eval-finish): an `id:` on a component
call named nothing for the `#id` selector, since the inspector's
identity did not report it on the call's root (k-media-card,
k-qs-toggles); `colour` held a fill lit with `$accent` in the click
that swaps the palette to a straight way, where its target springs too
(k-qs-toggles; see `colour` below); and a stagger child waiting hidden
at opacity 0 was traced at scale 1, not its pose's, and its turns were
counted a period early on its panel's first frame (l-app-grid-stagger;
see `stagger` below).
