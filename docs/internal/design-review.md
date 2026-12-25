# How the design was chosen

Moved here from design.md on 2026-12-25. It is the record of the reviews
the first design went through in October 2026, as it was written then.

The first-principles proposal won 3 of 4 critic lenses, the minimal DSL won the fourth, and TSX won none. The biggest remaining risk is the cost of building a language and its tooling, not the runtime.

**How the three proposals scored** (out of 10)

| Lens | Minimal DSL | TSX with signals | First-principles (chosen) |
| --- | --- | --- | --- |
| Newcomer ergonomics | 7 | 5 | 7.5 |
| Power user, complex GUIs | 6 | 5 | 8 |
| Implementability and performance | 8 | 5 | 7 |
| Theming, tokens and reload | 7 | 5 | 8 |

TSX lost on every lens for the same reasons: a JS runtime's memory and startup cost, positional hook identity on reload, and closures that defeat true idle. The minimal DSL won on performance because it is easier to implement; its disambiguation rules were grafted into the final grammar.

**What the adversarial reviews changed**

- **Reload reset the node you were editing.** Matching used a hash of the node's props, so editing a prop broke the match. Fixed with source-span mapping first, and state only on components.
- **Handlers could keep stale logic.** A handler's hash missed changes to the functions and lets it calls. Fixed with Merkle hashes over everything a handler reaches.
- **Monitors can't be keyed by EDID serial**, which `wl_output` doesn't expose. Fixed by matching on make, model and description.
- **Atomic write-back broke symlinked dotfiles.** Fixed by following symlinks and redirecting read-only Nix targets to an overlay.
- **Launcher open animations would repaint 1.25 Mpx on the CPU every frame.** Fixed by animating surface-level poses in the compositor.
- **Two component call syntaxes, ambiguous lexing, colliding token names, and three different open/dismiss patterns.** Fixed with one call shape, comma shorthands, `$elevation` vs `$shadow`, and `<->`.
- **The ergonomics review cut about a third of the syntax concepts.** It merged `:hover` variants into `when`, the 8-level precedence table into source order, `list … item` into `for`, and string format specs into plain functions.
