//! Surface props only some surfaces take (M4): `attach` and `scrim` on a
//! `popup` or a `panel` (design.md's catalogue: "`attach: top` on a popup
//! or panel", "`scrim: $shadow.alpha(0.3)` on a popup or panel"). The
//! schema's `surface` group lists them for every surface, so a `bar`,
//! `osd` or `lock` that sets one is caught here: a bar already is the
//! edge a panel attaches to, and a scrim under a bar or an OSD would dim
//! the screen for as long as it shows.
//!
//! (M6) A `popup`'s `trigger: hover` (spec.md 6.3): the pointer opens
//! it, and its `open:` (m6-owner-fixes) only holds it open, so it is
//! never two-way; the trigger is written as is, on the popup itself,
//! never in a `when` or as an expression.
//!
//! (window) A `window` takes none of the props that place a layer-shell
//! surface (`screens`, `layer`, `anchor`, `margin`, `attach`, `scrim`,
//! `keyboard`): the compositor places, stacks and focuses it. Its
//! `open:` unset or one-way is warned: the compositor's close writes
//! only a two-way one.
//!
//! (gallery) A `panel` or `osd` takes a percentage for its size only as
//! `100%` both ways, its whole monitor; any other is warned, since the
//! surface is then sized by its content.

use super::Checker;
use crate::hir::{self, Node};

/// The props only a `popup` or `panel` takes.
const POPUP_AND_PANEL: &[&str] = &["attach", "scrim"];

impl Checker<'_> {
    /// Reports `attach` and `scrim` on a surface of `kind` other than a
    /// `popup` or `panel`, among its props and its `when` blocks'.
    pub(super) fn surface_props(&mut self, kind: &str, props: &[hir::Prop], children: &[Node]) {
        if kind == "popup" {
            self.popup_trigger(props, children);
        }
        if matches!(kind, "bar" | "panel") {
            self.exclusive(kind, props);
        }
        if matches!(kind, "panel" | "osd") {
            self.surface_percent(kind, props);
        }
        if kind == "window" {
            self.window_props(props, children);
            return;
        }
        if !matches!(kind, "bar" | "osd" | "lock") {
            return;
        }
        let whens = children.iter().filter_map(|n| match n {
            Node::When(w) => Some(&w.props),
            _ => None,
        });
        let bad: Vec<(String, crate::syntax::Span)> = props
            .iter()
            .chain(whens.flatten())
            .filter(|p| POPUP_AND_PANEL.contains(&p.name.as_str()))
            .map(|p| (p.name.clone(), p.span))
            .collect();
        for (name, span) in bad {
            self.error(
                "check::surface_prop",
                format!("`{name}` is only for a `popup` or `panel`"),
                span,
                format!("on a `{kind}`"),
            )
            .help = Some(format!(
                "put `{name}` on the `panel` or `popup` that grows out of this `{kind}`"
            ));
        }
    }
}

/// (window) The surface props a `window` has no use for, and why: the
/// compositor places it, sizes it within its `min_*`/`max_*`, and
/// focuses it, as any app's window.
const NOT_ON_A_WINDOW: &[(&str, &str)] = &[
    ("screens", "the compositor puts a window on a monitor"),
    (
        "layer",
        "a window is in the compositor's window stack, not a layer",
    ),
    ("anchor", "the compositor places a window"),
    ("margin", "the compositor places a window"),
    ("attach", "a window grows out of no edge"),
    ("scrim", "a window dims nothing behind it"),
    (
        "keyboard",
        "the compositor gives a window the keyboard while it is focused",
    ),
];

impl Checker<'_> {
    /// (window) Refuses the surface props a `window` has no use for,
    /// among its props and its `when` blocks'.
    fn window_props(&mut self, props: &[hir::Prop], children: &[Node]) {
        let whens = children.iter().filter_map(|n| match n {
            Node::When(w) => Some(&w.props),
            _ => None,
        });
        let bad: Vec<(String, &str, crate::syntax::Span)> = props
            .iter()
            .chain(whens.flatten())
            .filter_map(|p| {
                let (_, why) = NOT_ON_A_WINDOW.iter().find(|(n, _)| *n == p.name)?;
                Some((p.name.clone(), *why, p.span))
            })
            .collect();
        for (name, why, span) in bad {
            self.error(
                "check::window_prop",
                format!("a `window` takes no `{name}`"),
                span,
                why,
            )
            .help = Some(
                "a `window` takes the node props, its size (`width`, `height`, `min_width` …), \
                 `title`, `app_id`, `decorations`, `open` and `inhibit_idle`; the compositor \
                 places, stacks and focuses it"
                    .into(),
            );
        }
        self.window_min_max(props);
    }

    /// (window) A `min_width` over the `max_width` (or height) written
    /// as numbers on a window: the compositor would end Strand's whole
    /// connection on it (`xdg_toplevel.invalid_size`). One a binding
    /// makes at run time raises the maximum to the minimum
    /// (`placement::window_config`).
    fn window_min_max(&mut self, props: &[hir::Prop]) {
        let px = |name: &str| {
            let p = props.iter().find(|p| p.name == name)?;
            match &p.value.kind {
                hir::ExprKind::Number {
                    value,
                    unit: None | Some(crate::syntax::ast::Unit::Px),
                } => Some((*value, p.span)),
                _ => None,
            }
        };
        for axis in ["width", "height"] {
            let (Some((min, at)), Some((max, max_at))) =
                (px(&format!("min_{axis}")), px(&format!("max_{axis}")))
            else {
                continue;
            };
            if min <= max {
                continue;
            }
            let file = self.file();
            self.error(
                "check::window_min_max",
                format!("`min_{axis}` is over `max_{axis}` on this `window`"),
                at,
                "the least it may be",
            )
            .add_secondary(file, max_at, "over the most it may be")
            .help = Some(format!(
                "the compositor refuses a window whose minimum is over its maximum (and closes \
                 the shell's connection); make `min_{axis}` at most `max_{axis}`"
            ));
        }
    }
}

impl Checker<'_> {
    /// (window) The compositor's close (and `w.close()`) writes a
    /// two-way `open:` false; a window whose `open:` is one-way, or
    /// unset (always open), ignores it, which `xdg_toplevel` allows but
    /// leaves the user's close button doing nothing. A warning, since
    /// the program runs. `at` is the `window` keyword, for an unset one.
    pub(super) fn window_open(
        &mut self,
        props: &[hir::Prop],
        children: &[Node],
        at: crate::syntax::Span,
    ) {
        let whens = children.iter().filter_map(|n| match n {
            Node::When(w) => Some(&w.props),
            _ => None,
        });
        let opens: Vec<&hir::Prop> = props
            .iter()
            .chain(whens.flatten())
            .filter(|p| p.name == "open")
            .collect();
        if opens.iter().any(|p| p.two_way) {
            return;
        }
        let (span, label) = match opens.first() {
            Some(p) => (p.span, "one-way: the compositor's close cannot write it"),
            None => (at, "no `open:`: this window is always open"),
        };
        self.warning(
            "check::window_open",
            "the compositor's close does nothing to this `window`",
            span,
            label,
        )
        .help = Some(
            "bind it two-way, `open: <-> shown` with `state shown = false`, so closing the \
             window (its close button, `w.close()`) writes `shown` false"
                .into(),
        );
    }
}

impl Checker<'_> {
    /// (flex) `exclusive:` where it keeps nothing: a length in other
    /// units than px (layer-shell keeps pixels; it would fall back to
    /// the default), or on a `panel` with no single edge, at a corner or
    /// the centre with no `attach:` (layer-shell keeps space along one
    /// edge only). Warnings, since the program still runs.
    fn exclusive(&mut self, kind: &str, props: &[hir::Prop]) {
        let Some(p) = props.iter().find(|p| p.name == "exclusive") else {
            return;
        };
        let keeps = match &p.value.kind {
            hir::ExprKind::Bool(b) => *b,
            hir::ExprKind::Number { value, unit } => {
                if matches!(unit, Some(u) if *u != crate::syntax::ast::Unit::Px) {
                    self.warning(
                        "check::exclusive_unit",
                        "`exclusive:` keeps a length in px",
                        p.value.span,
                        "not px",
                    )
                    .help = Some(
                        "write the space to keep in px (`exclusive: 24`), or `true` for the \
                         surface's thickness"
                            .into(),
                    );
                    return;
                }
                *value > 0.0
            }
            _ => true,
        };
        if kind != "panel" || !keeps || props.iter().any(|q| q.name == "attach") {
            return;
        }
        let anchor = props.iter().find(|q| q.name == "anchor");
        let edge = match anchor.map(|a| &a.value.kind) {
            Some(hir::ExprKind::Variant(e, v)) => self
                .types
                .enum_(*e)
                .variants
                .get(*v as usize)
                .is_some_and(|n| matches!(n.as_str(), "top" | "bottom" | "left" | "right")),
            // Not written: the centre. Written as an expression: not known.
            None => false,
            Some(_) => true,
        };
        if !edge {
            self.warning(
                "check::exclusive_edge",
                "this panel keeps no space: it is not on one edge",
                p.span,
                "at a corner or the centre",
            )
            .help = Some(
                "a panel keeps space along its `attach:` edge, or the one edge its `anchor:` \
                 names (`anchor: left`); add `attach: left` (or the edge it should push \
                 windows from)"
                    .into(),
            );
        }
    }

    /// (gallery) A `width` or `height` in percent on a `panel` or `osd`,
    /// other than `100%` for both (its whole monitor): warned, with the
    /// length in terms of `screen` that says it.
    fn surface_percent(&mut self, kind: &str, props: &[hir::Prop]) {
        let percent = |p: &hir::Prop| match &p.value.kind {
            hir::ExprKind::Number { value, unit }
                if *unit == Some(crate::syntax::ast::Unit::Percent) =>
            {
                Some(*value)
            }
            _ => None,
        };
        let sizes: Vec<_> = props
            .iter()
            .filter(|p| matches!(p.name.as_str(), "width" | "height"))
            .filter_map(|p| Some((p.name.clone(), p.value.span, percent(p)?)))
            .collect();
        if sizes.len() == 2 && sizes.iter().all(|(_, _, n)| *n == 100.0) {
            return;
        }
        for (name, span, n) in sizes {
            let part = if n == 100.0 {
                String::new()
            } else {
                format!(" * {}", n / 100.0)
            };
            self.warning(
                "check::surface_percent",
                format!("this `{name}` is ignored: a `{kind}` is sized in px or by its content"),
                span,
                "a percentage",
            )
            .help = Some(format!(
                "write `{name}: screen.{name}{part}` for that much of its monitor; \
                 `width: 100%; height: 100%` together cover the whole monitor, bars included"
            ));
        }
    }

    /// (M6) A popup's `trigger`: a variant as written, on the popup;
    /// with `hover`, no two-way `open` beside it (in its props or a
    /// `when`).
    fn popup_trigger(&mut self, props: &[hir::Prop], children: &[Node]) {
        let whens: Vec<&hir::Prop> = children
            .iter()
            .filter_map(|n| match n {
                Node::When(w) => Some(&w.props),
                _ => None,
            })
            .flatten()
            .collect();
        for p in whens.iter().filter(|p| p.name == "trigger") {
            self.error(
                "check::popup_trigger",
                "a popup's `trigger` cannot change",
                p.span,
                "in a `when`",
            )
            .help = Some("write `trigger:` on the `popup` itself".into());
        }
        let mut hover = None;
        for p in props.iter().filter(|p| p.name == "trigger") {
            match p.value.kind {
                hir::ExprKind::Variant(e, v) => {
                    let en = self.types.enum_(e);
                    if en.variants.get(v as usize).is_some_and(|n| n == "hover") {
                        hover = Some(p.span);
                    }
                }
                hir::ExprKind::Error => {}
                _ => {
                    self.error(
                        "check::popup_trigger",
                        "a popup's `trigger` is `open` or `hover`, as written",
                        p.value.span,
                        "not a fixed trigger",
                    )
                    .help = Some(
                        "write `trigger: hover` or `trigger: open`; use `open:` for a popup a value opens"
                            .into(),
                    );
                }
            }
        }
        let file = self.file();
        let Some(trigger) = hover else {
            // `delay` and `grace` time the pointer: only with the trigger.
            for p in props
                .iter()
                .chain(whens.iter().copied())
                .filter(|p| matches!(p.name.as_str(), "delay" | "grace"))
            {
                self.error(
                    "check::hover_popup_prop",
                    format!("`{}` is only for a `trigger: hover` popup", p.name),
                    p.span,
                    "this popup's `open:` opens it",
                )
                .help = Some(format!(
                    "add `trigger: hover` (and remove `open:`), or remove `{}`",
                    p.name
                ));
            }
            return;
        };
        // (m6-owner-fixes) Its `open:` holds it open, one way: the
        // pointer, not the program, closes it.
        for p in props
            .iter()
            .chain(whens.iter().copied())
            .filter(|p| p.name == "open" && p.two_way)
        {
            self.error(
                "check::hover_popup_open",
                "a `trigger: hover` popup's `open:` cannot be two-way",
                p.span,
                "the pointer closes this popup",
            )
            .add_secondary(file, trigger, "`trigger: hover` here")
            .help = Some(
                "write `open: x` to hold it open while `x` is true (read `id.open` for whether it shows), or remove `trigger: hover` to bind `open: <-> x`"
                    .into(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::SourceMap;

    fn codes(src: &str) -> Vec<(String, String)> {
        let mut map = SourceMap::new();
        map.add("surfaces.strand", src.to_string());
        let c = crate::compile_with(&map, crate::schema::Schema::builtin());
        c.diagnostics
            .iter()
            .map(|d| (d.code.to_string(), d.message.clone()))
            .collect()
    }

    /// A `panel` and a `popup` take `attach` and `scrim` (the raw colours
    /// only warn).
    #[test]
    fn panels_and_popups_take_attach_and_scrim() {
        let src = r#"
bar Top { edge: top; height: 30
  popup { open: true; attach: top; scrim: #00000040; width: 100; height: 50 }
}
panel Dash { anchor: top_right; attach: top; scrim: #00000040; width: 300; height: 200 }
"#;
        let got = codes(src);
        assert!(got.iter().all(|(c, _)| c == "check::raw_color"), "{got:?}");
    }

    /// (flex review) `exclusive:` that keeps nothing is warned: on a
    /// corner or centred panel with no `attach:`, or in other units than
    /// px; on an edge, attached, or `false`, it is not.
    #[test]
    fn exclusive_that_keeps_nothing_is_warned() {
        let warned = |src: &str| -> Vec<String> {
            codes(src)
                .into_iter()
                .map(|(c, _)| c)
                .filter(|c| c.starts_with("check::exclusive"))
                .collect()
        };
        assert_eq!(
            warned("panel P { anchor: top_left; exclusive: true; width: 100; height: 50 }\n"),
            ["check::exclusive_edge"]
        );
        assert_eq!(
            warned("panel P { exclusive: 20; width: 100; height: 50 }\n"),
            ["check::exclusive_edge"]
        );
        assert_eq!(
            warned("bar B { height: 30; exclusive: 50% }\n"),
            ["check::exclusive_unit"]
        );
        for ok in [
            "panel P { anchor: left; exclusive: true; width: 100 }\n",
            "panel P { anchor: top_left; attach: left; exclusive: 40; width: 100; height: 50 }\n",
            "panel P { anchor: top_left; exclusive: false; width: 100; height: 50 }\n",
            "bar B { height: 30; exclusive: 20 }\n",
        ] {
            assert!(warned(ok).is_empty(), "{ok}");
        }
    }

    /// (gallery) A percentage of the monitor is `100%` both ways or a
    /// warning naming the `screen` length; an element inside may take any.
    #[test]
    fn a_surface_takes_only_its_whole_monitor_in_percent() {
        let warned = |src: &str| -> Vec<(String, String)> {
            let mut map = SourceMap::new();
            map.add("surfaces.strand", src.to_string());
            crate::compile_with(&map, crate::schema::Schema::builtin())
                .diagnostics
                .iter()
                .map(|d| (d.code.to_string(), d.help.clone().unwrap_or_default()))
                .collect()
        };
        for ok in [
            "panel W { layer: background; width: 100%; height: 100%; box { width: 50%; height: 10% } }\n",
            "osd O { width: 100%; height: 100% }\n",
            "bar B { height: 30; box { width: 50% } }\n",
        ] {
            assert_eq!(warned(ok), [], "{ok}");
        }
        let got = warned("panel P { width: 50%; height: 200 }\n");
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "check::surface_percent");
        assert!(got[0].1.contains("`width: screen.width * 0.5`"), "{got:?}");
        let got = warned("panel P { width: 100%; height: 40% }\n");
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].1.contains("`width: screen.width`"), "{got:?}");
    }

    /// (M6) `trigger: hover` takes no two-way `open:` (m6-owner-fixes:
    /// a one-way one, in the props or a `when`, holds it open), and
    /// `trigger` is a fixed variant on the popup itself; `trigger: open`
    /// with `open:` and `trigger: hover` alone are fine.
    #[test]
    fn a_hover_popup_takes_no_two_way_open() {
        let src = r#"
state on = false
bar Top { edge: top; height: 30
  box { size: 20; popup { trigger: hover; delay: 150ms; grace: 400ms; box { size: 40 } } }
  box { size: 20; popup { open: on; grace: 400ms; box { size: 40 } } }
  box { size: 20; popup { trigger: open; open: on; box { size: 40 } } }
  box { size: 20; popup { trigger: hover; open: on; box { size: 40 } } }
  box { size: 20; popup { trigger: hover; when on { open: true }; box { size: 40 } } }
  box { size: 20; popup { trigger: hover; open: <-> on; box { size: 40 } } }
  box { size: 20; popup { open: on; when on { trigger: hover }; box { size: 40 } } }
  box { size: 20; popup { trigger: on ? hover : open; open: on; box { size: 40 } } }
}
"#;
        let got = codes(src);
        let ours: Vec<(&str, &str)> = got
            .iter()
            .filter(|(c, _)| c.starts_with("check::"))
            .map(|(c, m)| (c.as_str(), m.as_str()))
            .collect();
        assert_eq!(
            ours,
            [
                (
                    "check::hover_popup_prop",
                    "`grace` is only for a `trigger: hover` popup"
                ),
                (
                    "check::hover_popup_open",
                    "a `trigger: hover` popup's `open:` cannot be two-way"
                ),
                ("check::popup_trigger", "a popup's `trigger` cannot change"),
                (
                    "check::popup_trigger",
                    "a popup's `trigger` is `open` or `hover`, as written"
                ),
            ],
            "{got:?}"
        );
    }

    /// A `bar`, `osd` or `lock` that sets either is an error, in its
    /// props or a `when` block.
    #[test]
    fn other_surfaces_do_not() {
        let src = r#"
state wide = false
bar Top { edge: top; height: 30; attach: top
  when wide { scrim: #00000040 }
}
osd Level { width: 100; height: 40; scrim: #00000040 }
lock Gate { attach: left }
"#;
        let got = codes(src);
        let ours: Vec<&String> = got
            .iter()
            .filter(|(c, _)| c == "check::surface_prop")
            .map(|(_, m)| m)
            .collect();
        assert_eq!(
            ours,
            [
                "`attach` is only for a `popup` or `panel`",
                "`scrim` is only for a `popup` or `panel`",
                "`scrim` is only for a `popup` or `panel`",
                "`attach` is only for a `popup` or `panel`",
            ],
            "{got:?}"
        );
    }
}
