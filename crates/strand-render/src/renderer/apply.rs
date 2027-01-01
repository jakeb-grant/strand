//! Applying logic's scene diffs, and the motions each op starts.

use strand_scene::time::Instant;

use std::collections::HashMap;

use strand_scene::{NodeId, NodeKind, Prop, PropValue, SceneDiff, SceneOp, TokenScope};

use super::{MAX_GHOSTS_PER_PARENT, Renderer};
use crate::anim::{ExitKind, exit_pose, is_pose};
use crate::canvas;
use crate::flatten::{scope_tables, themed_paint};
use crate::tree::SceneError;

/// (theme-colours) What a diff that changes a token table does to the
/// props it changes too.
#[derive(Default)]
pub(super) struct Recolour {
    /// What the springing props the diff sets were before it. A table (the
    /// theme's, or a `set { }` scope's) can come before the props that
    /// read it: a save's comes first, a tick's scope whenever its binding
    /// ran. Read then, the old value would show the new colour for a frame.
    before: HashMap<(NodeId, Prop), Option<PropValue>>,
    /// The diff moves the theme's colours: the colours it changes in a
    /// drawing move with them.
    moves: bool,
}

impl Recolour {
    /// Whether a change to `prop` of a `kind` springs in this diff.
    fn springs(&self, kind: NodeKind, prop: Prop) -> bool {
        crate::anim::springs(kind, prop) || (prop == Prop::Draw && self.moves)
    }
}

/// Layout lengths that snap to a new value while the boxes they move
/// glide there (design.md, snap rules); `width`, `height` and `size`
/// spring instead.
pub(super) fn snaps_and_glides(prop: Prop) -> bool {
    use Prop::*;
    matches!(
        prop,
        MinWidth
            | MaxWidth
            | MinHeight
            | MaxHeight
            | Pad
            | Margin
            | Gap
            | Grow
            | Shrink
            | Align
            | Justify
            | Place
            | Columns
            | Wrap
            | Axis
    )
}

/// True for props layout reads: a change to one relayouts its surface;
/// any other prop (colours, `x`/`y`, opacity, shadows) only repaints.
pub fn affects_layout(prop: Prop) -> bool {
    prop.affects_layout()
}

/// The axes (width, height) a `width`, `height` or `size` sets.
fn size_axes(prop: Prop) -> [bool; 2] {
    [prop != Prop::Height, prop != Prop::Width]
}

impl Renderer {
    /// (wave-cost) Logic's new `prop` (a size) of `id` springs, and moves
    /// nothing outside a box of fixed size above it, on every surface
    /// showing it: the surface's other boxes, its size and what it asks of
    /// the compositor stay, so it needs no layout of the whole surface, no
    /// measuring and no preview, only its next frame's
    /// ([`Renderer::relayout_sized`]). What a size spring moves in a whole
    /// row of a shell must not cost a layout of the shell at each reading.
    fn size_change_stays(&self, id: NodeId, prop: Prop) -> bool {
        let root = self.tree.root_of(id);
        if self.anim.reduced()
            || !self.shown(root)
            || self.lists.still.contains(&id)
            || !self.tree.contains_live(id)
        {
            return false;
        }
        let axes = size_axes(prop);
        let mut on = self
            .surfaces
            .values()
            .filter(|s| Some(s.root) == root)
            .peekable();
        on.peek().is_some()
            && on.all(|s| {
                s.valid
                    && s.boxes.as_ref().is_some_and(|b| {
                        self.size_boundary(id, s.root, |a| self.axes_stable(a, axes, b))
                            .is_some()
                    })
            })
    }

    /// Applies one tick's diff. Failed ops are returned; the rest apply.
    pub fn apply(&mut self, diff: SceneDiff) -> Vec<SceneError> {
        // A `tooltip` (or the tokens it reads) changing while one waits
        // or shows: its text follows.
        let tooltips = diff.ops.iter().any(|op| {
            matches!(
                op,
                SceneOp::SetProp {
                    prop: Prop::Tooltip,
                    ..
                } | SceneOp::SetTokens { .. }
            )
        });
        // (M4) Media nodes this diff creates get their sources.
        let media = crate::media::created(&diff);
        for popup in self.pointing.diff_applied() {
            self.spec_dirty.insert(popup);
        }
        let errors = self.apply_ops(diff);
        self.attach_media(&media);
        // Widget state of nodes logic removed goes with them, and a
        // tooltip with its node.
        let tree = &self.tree;
        self.extras.widgets.retain(|n| tree.contains_live(n));
        if self
            .tooltip
            .as_ref()
            .is_some_and(|t| !self.tree.contains_live(t.target))
        {
            self.hide_tooltip();
        }
        if tooltips && !self.extras.widgets.hovered.is_empty() {
            self.refresh_tooltip();
        }
        // An exit this diff started is woken for even if its output
        // sends no frame.
        self.arm_timer();
        errors
    }

    pub(super) fn apply_ops(&mut self, diff: SceneDiff) -> Vec<SceneError> {
        let mut errors = Vec::new();
        // Surface roots whose subtree an op touches; `None` means all.
        // `relayout`: those whose layout it may change (anything but a
        // paint-only prop).
        let mut touched: Option<Vec<NodeId>> = Some(Vec::new());
        let mut relayout: Option<Vec<NodeId>> = Some(Vec::new());
        // (wave-cost) Surface roots where an op only set a size that stays
        // inside a box of fixed size (`size_change_stays`).
        let mut sized: Vec<NodeId> = Vec::new();
        if let Some(on) = diff.reduced_motion {
            self.set_reduced_motion(on);
        }
        // Logic took in the facts a held frame waits for: it answered.
        if let Some(seen) = diff.layout_seen {
            for s in self.surfaces.values_mut() {
                if s.query_hold.is_some_and(|(seq, _)| seq <= seen) {
                    s.query_hold = None;
                }
            }
        }
        // Surfaces this diff closes: content it removes from them may be
        // kept for their closing pose (see `closing_with_pose`).
        self.closing_now = diff
            .ops
            .iter()
            .filter_map(|op| match op {
                SceneOp::SetProp {
                    id,
                    prop: Prop::Open,
                    value: PropValue::Bool(false),
                    ..
                } => Some(*id),
                _ => None,
            })
            .collect();
        // A theme swap is planned against the table and frames on screen.
        let swap = self.plan_swap(&diff);
        let recolour = self.recolour(&diff, swap.as_ref().is_some_and(super::swap::Plan::moves));
        let mut watched = Vec::new();
        // Nodes whose `set { }` scopes may be new to a swap in flight.
        let mut scoped = Vec::new();
        for op in diff.ops {
            match &op {
                SceneOp::SetProp {
                    id,
                    prop: Prop::Watch,
                    ..
                } => watched.push(*id),
                SceneOp::SetProp {
                    id,
                    prop: Prop::Tokens,
                    ..
                }
                | SceneOp::Move { id, .. } => scoped.push(*id),
                _ => {}
            }
            // Where the node painted before the op, and the node whose
            // root to look up after it.
            let (before, after, shapes) = match &op {
                SceneOp::Create { id, .. } => (None, Some(*id), true),
                SceneOp::Remove { id, .. } => (self.tree.root_of(*id), None, true),
                SceneOp::SetProp { id, prop, .. } => {
                    (self.tree.root_of(*id), None, affects_layout(*prop))
                }
                SceneOp::Move { id, .. } => (self.tree.root_of(*id), Some(*id), true),
                SceneOp::SetTokens { .. } => {
                    touched = None;
                    relayout = None;
                    (None, None, true)
                }
            };
            // `open` sizes a content-sized surface when it opens.
            let open = matches!(
                &op,
                SceneOp::SetProp {
                    prop: Prop::Open,
                    ..
                }
            );
            // A shadow, or the coordinates of a `place: absolute` node
            // casting one, changes only the overhang a surface asks for
            // (from its layout pass, so it lays out again). A flow node's
            // paint offset never does: the overhang is taken at rest, so
            // an enter or exit animation never resizes the buffer.
            // (integration-r8) A glow reaches as a shadow does.
            let shadow = match &op {
                SceneOp::SetProp {
                    prop: Prop::Shadow | Prop::Glow | Prop::ShadowRoom,
                    ..
                } => true,
                SceneOp::SetProp {
                    id,
                    prop: Prop::X | Prop::Y,
                    ..
                } => self.tree.get(*id).is_some_and(|n| {
                    (n.get(Prop::Shadow).is_some() || n.get(Prop::Glow).is_some())
                        && matches!(n.get(Prop::Place), Some(PropValue::Keyword(k)) if k == "absolute")
                }),
                _ => false,
            };
            let stays = match &op {
                SceneOp::SetProp { id, prop, .. } if crate::anim::is_size(*prop) => {
                    self.size_change_stays(*id, *prop)
                }
                _ => false,
            };
            let shapes = shapes && !stays;
            let result = if self.animate_op(&op, &recolour) {
                Ok(())
            } else {
                self.tree.apply_op(op)
            };
            match result {
                Ok(()) => {
                    let roots: Vec<NodeId> = before
                        .into_iter()
                        .chain(after.and_then(|id| self.tree.root_of(id)))
                        .collect();
                    if stays {
                        sized.extend(roots.iter().copied());
                    } else if let Some(t) = &mut touched {
                        t.extend(roots.iter().copied());
                    }
                    if (shapes || shadow)
                        && let Some(t) = &mut relayout
                    {
                        t.extend(roots.iter().copied());
                    }
                    if shapes || shadow || open {
                        self.spec_dirty.extend(roots);
                    }
                }
                Err(e) => errors.push(e),
            }
        }
        if let Some(plan) = swap {
            self.install_swap(plan);
        }
        // Scopes the swap's plan never saw (created or changed by this
        // diff), while its roots spring.
        self.check_new_scopes(&scoped, None);
        if relayout.is_none() {
            self.spec_dirty.extend(self.tree.surface_nodes());
            self.refresh_reduced();
        }
        let tree = &self.tree;
        self.anim.retain(|id| tree.contains(id));
        self.extras.rasters.retain(|id| tree.contains(id));
        self.closed.retain(|id| tree.contains(*id));
        self.was_shown.retain(|id| tree.contains(*id));
        self.reap_exits();
        // Drop text state of nodes that are gone or no longer show text.
        let tree = &self.tree;
        let text = &self.text;
        let before = self.texts.len();
        self.texts.retain(|slot, t| {
            let keep = tree.get(slot.node).is_some_and(|n| match n.kind {
                NodeKind::Text | NodeKind::Button => n.get(Prop::Text).is_some(),
                NodeKind::Input => {
                    n.get(Prop::Text).is_some() || n.get(Prop::Placeholder).is_some()
                }
                _ => false,
            });
            if !keep && let Some((k, _)) = t.requested.take() {
                text.cancel(k);
            }
            keep
        });
        if self.texts.len() != before {
            // Dropped layouts may have freed atlas pages.
            self.refresh_retries();
        }
        let texts = &self.texts;
        self.pending.retain(|_, slot| texts.contains_key(slot));
        let tree = &self.tree;
        self.facts_sent.retain(|(_, n), _| tree.contains(*n));
        // Newly watched nodes: their box as laid out now (`facts.rs`).
        self.watch_pointer(&watched);
        self.watch_scrolls(&watched);
        self.report_watched(watched);
        let tree = &self.tree;
        self.scrolls.retain(|n, _| tree.contains(*n));
        // A surface nested in a touched one (a popup in a bar) inherits
        // from it, so it is touched too; `update` clears it again if
        // nothing it draws changed.
        // A surface whose root went with an ancestor (a popup in a removed
        // bar) is touched too: its stale frame clears until it is
        // detached.
        let tree = &self.tree;
        for s in self.surfaces.values_mut() {
            let hit = |t: &Option<Vec<NodeId>>| {
                t.as_ref()
                    .is_none_or(|t| t.iter().any(|r| tree.is_ancestor(*r, s.root)))
            };
            if !tree.contains(s.root) || hit(&relayout) {
                s.mark_layout();
            } else {
                if hit(&touched) {
                    s.mark_dirty();
                }
                // Whatever else the diff touched: only a layout shows it.
                if sized.contains(&s.root) {
                    s.mark_sized();
                }
            }
        }
        // Pages that swapped choose their slides before anything samples
        // the entering page.
        self.settle_pages();
        // `update` refreshes the specs (after collecting delivered text,
        // so nothing asked for here can already be answered).
        self.update();
        self.born.clear();
        self.lists.still.clear();
        self.closing_now.clear();
        errors
    }

    /// What an op starts moving, before it applies: logic's new value of
    /// an animatable prop springs from the old one, a node created on a
    /// shown surface enters, a removed one with an exit pose becomes a
    /// ghost (returns true: the removal is done), and structural changes
    /// glide their siblings. Nothing animates on a surface not shown
    /// with a clock, or under `reduced_motion`.
    pub(super) fn animate_op(&mut self, op: &SceneOp, recolour: &Recolour) -> bool {
        let reduced = self.anim.reduced();
        match op {
            // A row a list's window mounts (`window: true`) comes into
            // the window as it scrolls: it plays no enter pose, and its
            // siblings no FLIP (they sit at their global indexes).
            SceneOp::Create {
                id, window: true, ..
            } => {
                if self.tree.is_ghost(*id) {
                    self.anim.forget(*id);
                }
                self.lists.still.insert(*id);
            }
            // Content created under such a row comes with it, at rest.
            SceneOp::Create {
                id,
                parent: Some(parent),
                window: false,
                ..
            } if self.lists.still.contains(parent) => {
                if self.tree.is_ghost(*id) {
                    self.anim.forget(*id);
                }
                self.lists.still.insert(*id);
            }
            SceneOp::Create {
                id,
                parent,
                kind,
                index: _,
                window: false,
            } => {
                // Logic reused the id of a ghost: the tree unmounts the
                // ghost, and its motions must not carry over.
                if self.tree.is_ghost(*id) {
                    let old = self.tree.get(*id).and_then(|n| n.parent);
                    self.anim.forget(*id);
                    self.flip(old);
                }
                let root = parent.and_then(|p| self.tree.root_of(p));
                if parent.is_some() && !reduced {
                    // On screen, or opening (its first frame still to
                    // come): it enters.
                    let opening = root.is_some_and(|r| self.opening.contains(&r));
                    if opening || self.shown(root) {
                        self.anim.enter(*id);
                        self.page_created(*id, *kind, *parent);
                    } else {
                        self.born.push(*id);
                    }
                }
                self.flip(*parent);
            }
            // A row the window unmounts left the view long ago: it goes
            // at once, with no exit and no FLIP.
            SceneOp::Remove { window: true, .. } => {}
            SceneOp::Remove { id, window: false } => {
                let Some(node) = self.tree.get(*id).filter(|_| self.tree.contains_live(*id)) else {
                    return false;
                };
                let parent = node.parent;
                let surface = node.kind.is_surface();
                let root = self.tree.root_of(*id);
                let laid = self.surfaces.values().any(|s| {
                    Some(s.root) == root
                        && s.boxes.as_ref().is_some_and(|b| b.rects.contains_key(id))
                });
                // A page leaving its `pages` plays out even with no exit
                // pose of its own: it slides (`settle_pages`).
                let page = self.is_page(node);
                if !node.kind.is_surface()
                    && !reduced
                    && (is_pose(exit_pose(node))
                        || page
                        || crate::effects::transition::leaves_masked(node))
                    && laid
                    && self.shown(root)
                    // (picture-swap) Not one replaced before it was drawn.
                    && !self.anim.never_shown(*id)
                    && self.tree.ghost(*id).is_ok()
                {
                    // At most a few ghosts per parent: rows removed faster
                    // than they leave (or with no frames to leave in) end
                    // the oldest exit.
                    if let Some(p) = parent.and_then(|p| self.tree.get(p)) {
                        let mut ghosts: Vec<(Instant, NodeId)> = p
                            .children
                            .iter()
                            .filter(|c| self.anim.exiting(**c) == Some(ExitKind::Ghost))
                            .filter_map(|c| Some((self.anim.exit_started(*c)?, *c)))
                            .collect();
                        ghosts.sort();
                        let over = (ghosts.len() + 1).saturating_sub(MAX_GHOSTS_PER_PARENT);
                        for (_, g) in ghosts.into_iter().take(over) {
                            self.anim.finish_now(g);
                        }
                    }
                    self.anim.exit(*id, ExitKind::Ghost);
                    if let (true, Some(p)) = (page, parent) {
                        self.anim.pages.removed(p, *id);
                    }
                    return true;
                }
                // Content removed as its surface closes with a pose (a
                // popup's, unmounted on close): drawn at rest until the
                // pose ends, so the surface does not leave empty. (lock-
                // polish) So is what leaves a closing lock with no pose
                // of its own, while what has one plays it (above).
                if let Some(r) = root
                    && !surface
                    && !reduced
                    && (self.closing_with_pose(r) || self.lock_closing(r))
                {
                    // (lock-int) In a closing lock, the first nodes with
                    // an `exit` under one with none play theirs, as their
                    // `enter` played (an island in a full-screen column):
                    // found before the subtree turns ghost.
                    let nested = if self.lock_closing(r) {
                        self.posed_under(*id, r)
                    } else {
                        Vec::new()
                    };
                    if self.tree.ghost(*id).is_ok() {
                        self.closing_content.entry(r).or_default().push(*id);
                        for n in nested {
                            self.anim.exit(n, ExitKind::Ghost);
                        }
                        return true;
                    }
                }
                self.flip(parent);
            }
            SceneOp::Move { id, parent, .. } => {
                let old = self.tree.get(*id).and_then(|n| n.parent);
                self.flip(old);
                self.flip(*parent);
            }
            SceneOp::SetProp {
                id, prop, value, ..
            } => {
                if !self.tree.contains_live(*id) {
                    return false;
                }
                if *prop == Prop::RowFirst {
                    self.page_moving(*id);
                }
                let root = self.tree.root_of(*id);
                let animates = !reduced && self.shown(root) && !self.lists.still.contains(id);
                let kind = self.tree.get(*id).map(|n| n.kind);
                if animates && kind.is_some_and(|k| recolour.springs(k, *prop)) {
                    let old = match recolour.before.get(&(*id, *prop)) {
                        Some(old) => old.clone(),
                        None => self.shown_value(*id, *prop, value),
                    };
                    self.anim.touch(*id, *prop, old);
                }
                if animates && crate::anim::is_size(*prop) {
                    self.anim.touch_size(*id, size_axes(*prop));
                }
                // Layout lengths snap; the boxes they move glide.
                if snaps_and_glides(*prop) {
                    let parent = self.tree.get(*id).and_then(|n| n.parent);
                    self.flip(Some(*id));
                    self.flip(parent);
                }
            }
            SceneOp::SetTokens { .. } => {
                for s in self.surfaces.values_mut() {
                    s.flip_all = true;
                }
            }
        }
        false
    }

    /// (theme-colours) What `diff`, not applied yet, does to colours
    /// ([`Recolour`]); `moves`: it springs the theme's.
    fn recolour(&self, diff: &SceneDiff, moves: bool) -> Recolour {
        let mut out = Recolour {
            moves,
            ..Recolour::default()
        };
        let table = |op: &SceneOp| {
            matches!(
                op,
                SceneOp::SetTokens { .. }
                    | SceneOp::SetProp {
                        prop: Prop::Tokens,
                        ..
                    }
            )
        };
        if self.anim.reduced() || !diff.ops.iter().any(table) {
            return out;
        }
        for op in &diff.ops {
            if let SceneOp::SetProp {
                id, prop, value, ..
            } = op
                && self.tree.contains_live(*id)
                && let Some(kind) = self.tree.get(*id).map(|n| n.kind)
                && out.springs(kind, *prop)
            {
                out.before
                    .insert((*id, *prop), self.shown_value(*id, *prop, value));
            }
        }
        out
    }

    /// (theme-colours) `prop` of `id` as it is shown, its tokens resolved,
    /// before `next` takes its place. In a drawing, a paint `next` names by
    /// the same tokens stays named: it does not change, the tokens do. So
    /// does a uniform `next` leaves as it is, and one on a clock, which is
    /// read where the clock has got to.
    fn shown_value(&self, id: NodeId, prop: Prop, next: &PropValue) -> Option<PropValue> {
        let v = self.tree.get(id).and_then(|n| n.get(prop))?;
        let tables = scope_tables(&self.tree, id);
        let scope = TokenScope::new(&tables);
        match v {
            PropValue::DrawList(ops) => {
                let next = match next {
                    PropValue::DrawList(next) => &next[..],
                    _ => &[],
                };
                let left = ops.iter().enumerate().map(|(i, op)| {
                    let name = canvas::named(op);
                    if name.is_some() && name == next.get(i).and_then(canvas::named) {
                        op.clone()
                    } else {
                        canvas::resolved(op, |v| themed_paint(&scope, v))
                    }
                });
                Some(PropValue::DrawList(left.collect()))
            }
            PropValue::Uniforms(all) => {
                let next = match next {
                    PropValue::Uniforms(next) => &next[..],
                    _ => &[],
                };
                let left = all.iter().filter_map(|u| {
                    let v = match next.contains(u) || scope.reads_time(&u.1) {
                        true => u.1.clone(),
                        false => scope.resolve(&u.1)?.into_owned(),
                    };
                    Some((u.0.clone(), v))
                });
                Some(PropValue::Uniforms(left.collect()))
            }
            v => scope.resolve(v).map(std::borrow::Cow::into_owned),
        }
    }

    /// (lock-int) The outermost nodes with an exit pose strictly under
    /// `id` (a node with none, removed from closing lock `root`) that the
    /// lock's surface laid out: each plays its exit while the rest of the
    /// subtree stays drawn at rest. Not under one that has a pose (that
    /// node plays, its own subtree with it), as a removed node's ghost.
    fn posed_under(&self, id: NodeId, root: NodeId) -> Vec<NodeId> {
        let laid = |n: NodeId| {
            self.surfaces.values().any(|s| {
                s.root == root && s.boxes.as_ref().is_some_and(|b| b.rects.contains_key(&n))
            })
        };
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self
            .tree
            .get(id)
            .map(|n| n.children.clone())
            .unwrap_or_default();
        while let Some(c) = stack.pop() {
            let Some(node) = self.tree.get(c) else {
                continue;
            };
            if node.kind.is_surface() {
                continue;
            }
            if is_pose(exit_pose(node)) {
                if laid(c) {
                    out.push(c);
                }
            } else {
                stack.extend(node.children.iter().copied());
            }
        }
        out
    }
}
