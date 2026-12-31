//! (M4) Surface hand-off to the GPU thread's WSI (docs/architecture.md,
//! "`strand-gpu`", "Surface hand-off"). One `wl_surface` moves between
//! `wl_shm` and the WSI; it is never recreated.
//!
//! - [`State::raw_handles`] (feature `gpu`): the connection's `wl_display`
//!   and the surface's `wl_surface` as `raw-window-handle` handles, for
//!   `GpuRequest::Attach`. They are lent: from then until
//!   [`State::take_back`] the `wl_surface` outlives a destroy (below),
//!   since the GPU thread may build a swapchain on it before the
//!   `Attached` reply comes back. From then the manager attaches no
//!   buffer to it (configures are still acked with bare commits): a WSI
//!   with explicit sync (`wp_linux_drm_syncobj_v1`, Mesa's Vulkan on
//!   Hyprland) owns the surface's buffers once it builds a swapchain on
//!   it, and an shm buffer committed then has no acquire point, a
//!   protocol error that ends the connection (decisions.md
//!   syncobj-lend). Its frames resume at [`State::take_back`].
//! - [`State::hand_off`]: from then the GPU thread is the surface's only
//!   committer. The manager stops attaching shm buffers (they are freed),
//!   requesting frame callbacks and calling `paint` for it, and never
//!   commits it: configures are still acked (sctk acks them) and reported
//!   (`surface_configured`, so the host sends `Resize`), and pending state
//!   (input region, layer state) is set without a commit; the next
//!   present applies it. [`State::sync_presented`], after each paint of
//!   it, sets that paint's opaque, input and blur regions the same way.
//!   With no frame to send, the host asks for a present of the last one
//!   ([`State::take_owed_commit`]).
//! - [`State::take_back`] after the GPU thread's `Released` (or when it
//!   attached the surface for readback, or ended): a handed-off surface's
//!   next shm frame is painted in full (`age` 0), frame callbacks resume;
//!   a lent one is no longer lent and paints the frames it skipped.
//! - A lent or handed-off surface the manager has to destroy is kept
//!   alive (its `wl_surface` with it), [`SurfaceHost::gpu_release`] is
//!   called, and it is destroyed at `take_back`, so the swapchain always
//!   goes first. A lock surface gives up its lock-surface role at once
//!   (`LockSurface::drop_role`), so its output may get a new one.
//! - (lock-gpu, OWNER RULING) A lock's content surface is lent and handed
//!   off like any other, once it has committed its first frame (the
//!   CPU's) and unless its output's content was renewed in this lock
//!   (`State::renew_lock_content`). Once the GPU thread may have
//!   presented to it, it is never taken back: the host renews it instead,
//!   so a lock surface never goes from the GPU thread's commits back to
//!   `wl_shm` on one `wl_surface`. (Lent and answered `Readback`, no
//!   swapchain was made, so it is taken back and stays on the CPU.)
//!   Presented, a new size or scale renews it too (`draw_handed_off`).
//!
//! Mounted inside the manager (it reads the surface records).

use super::*;

/// A surface's Wayland handles for the WSI.
#[cfg(feature = "gpu")]
#[derive(Copy, Clone, Debug)]
pub struct RawHandles {
    pub display: raw_window_handle::RawDisplayHandle,
    pub window: raw_window_handle::RawWindowHandle,
}

/// Which surfaces the GPU thread commits, which it holds handles of, and
/// the destroyed ones kept alive until it lets go of them.
#[derive(Default)]
pub(super) struct HandOffs {
    on: BTreeSet<SurfaceId>,
    /// Handles given out ([`State::raw_handles`]), not handed off yet.
    lent: BTreeSet<SurfaceId>,
    doomed: BTreeMap<SurfaceId, Surface>,
    /// Handed-off surfaces with pending state and no present known to be
    /// coming to commit it ([`State::take_owed_commit`]).
    owed: BTreeSet<SurfaceId>,
}

impl HandOffs {
    /// `id` has state pending that only a present commits.
    pub(super) fn owe_commit(&mut self, id: SurfaceId) {
        self.owed.insert(id);
    }

    /// The GPU thread commits `id`.
    pub(super) fn has(&self, id: SurfaceId) -> bool {
        self.on.contains(&id)
    }

    /// (lock-int) `id` was destroyed while the GPU thread held it: kept
    /// alive (and shown) until it lets go of it.
    pub(super) fn is_doomed(&self, id: SurfaceId) -> bool {
        self.doomed.contains_key(&id)
    }

    /// `id`'s handles are lent and it is not handed off yet: nobody
    /// commits a buffer to it.
    pub(super) fn is_lent(&self, id: SurfaceId) -> bool {
        self.lent.contains(&id)
    }

    /// `s` is being destroyed: kept if it is lent or handed off (`None`
    /// returned), else handed back to be dropped.
    pub(super) fn keep(&mut self, s: Surface) -> Option<Surface> {
        let lent = self.lent.remove(&s.id);
        if self.on.remove(&s.id) || lent {
            self.doomed.insert(s.id, s);
            None
        } else {
            Some(s)
        }
    }
}

/// (gpu-pace) How long a presented surface's callback is waited for with
/// `unanswered` presents' callbacks still owed: twice as long for each, up to
/// about a minute. Each present goes into the compositor's FIFO, so a surface
/// it does not draw would otherwise add a buffer and its fences every second,
/// and hold the GPU thread each time a buffer ran out.
fn give_up_after(unanswered: u32) -> Duration {
    THROTTLE_GIVE_UP * (1u32 << unanswered.min(6))
}

impl<H: SurfaceHost + 'static> State<H> {
    /// The connection's `wl_display` and `surface`'s `wl_surface` as raw
    /// handles (`None`: no such surface, or not configured yet), lent:
    /// they stay valid until [`State::take_back`], which the host calls
    /// once the GPU thread holds no swapchain on them (a destroy meanwhile
    /// goes through [`SurfaceHost::gpu_release`]).
    #[cfg(feature = "gpu")]
    pub fn raw_handles(&mut self, surface: SurfaceId) -> Option<RawHandles> {
        use raw_window_handle::{
            RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
        };
        use wayland_client::Proxy;
        // (lock-gpu) A lock surface after its first frame, the CPU's, and
        // with no configure pending at another size than its frames'.
        let s = self.surfaces.get_mut(&surface).filter(|s| s.configured)?;
        if let Role::Lock(l) = &s.role
            && (l.cpu_only() || !s.mapped() || s.geometry_changed())
        {
            return None;
        }
        if let Role::Lock(l) = &mut s.role {
            // Its configure, if one is pending, is at its frames' size.
            l.ack();
        }
        let s = &*s;
        let display = std::ptr::NonNull::new(self.conn.backend().display_ptr().cast())?;
        let window = std::ptr::NonNull::new(s.wl().id().as_ptr().cast())?;
        if !self.gpu.on.contains(&surface) {
            self.gpu.lent.insert(surface);
        }
        Some(RawHandles {
            display: RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display)),
            window: RawWindowHandle::Wayland(WaylandWindowHandle::new(window)),
        })
    }

    /// (lock-gpu) `surface` is lock content drawn on the CPU until the
    /// lock ends (its output's content was renewed in this lock): its
    /// handles are never lent, so the host keeps it on the CPU for good.
    /// Any other refusal of [`State::raw_handles`] for a lock surface (not
    /// mapped yet, a configure pending at another size) passes, and the
    /// host lets a later frame ask again.
    pub fn lock_kept_on_cpu(&self, surface: SurfaceId) -> bool {
        self.surfaces
            .get(&surface)
            .is_some_and(|s| matches!(&s.role, Role::Lock(l) if l.cpu_only()))
    }

    /// The GPU thread presents `surface` from now on and is its only
    /// committer. False if there is no such surface, or if the one the
    /// thread attached is gone and another was made under its id: the
    /// answer is for the old one, which its release still holds.
    pub fn hand_off(&mut self, surface: SurfaceId) -> bool {
        if self.gpu.is_doomed(surface) {
            return false;
        }
        self.cancel_deadline(surface);
        self.cancel_give_up(surface);
        self.dirty.remove(&surface);
        let Some(s) = self
            .surfaces
            .get_mut(&surface)
            .filter(|s| !matches!(&s.role, Role::Lock(l) if l.cpu_only()))
        else {
            return false;
        };
        // Busy buffers stay valid for the compositor (their memory is
        // never written again); the rest is freed while presented.
        s.buffers.destroy();
        s.forget_callback();
        s.in_flight = None;
        s.repaint = false;
        self.gpu.lent.remove(&surface);
        self.gpu.on.insert(surface);
        // Render paints its moves into the GPU's frames from now on: the
        // compositor's go back to none with the first present.
        self.clear_pose(surface);
        true
    }

    /// The GPU thread let go of `surface` (`Released`, an `Attached` for
    /// readback, or the thread ended): a surface destroyed meanwhile goes
    /// now; a lent one is no longer lent; a handed-off one is painted and
    /// committed by the manager again, starting with a full frame.
    pub fn take_back(&mut self, surface: SurfaceId) {
        self.gpu.owed.remove(&surface);
        let lent = self.gpu.lent.remove(&surface);
        if let Some(s) = self.gpu.doomed.remove(&surface) {
            // Its swapchain is gone: the wl_surface can go.
            drop(s);
            // (lock-int) A lock's stills may wait for it to go.
            self.settle_soon();
            return;
        }
        if !self.gpu.on.remove(&surface) {
            if lent && let Some(s) = self.surfaces.get_mut(&surface) {
                // Frames skipped while lent (`draw`) are drawn now; its
                // buffers were never handed over, so their ages hold.
                s.repaint = true;
                self.mark(surface);
            }
            return;
        }
        let Some(s) = self.surfaces.get_mut(&surface) else {
            return;
        };
        // A callback asked for a frame that never came is not waited for.
        s.forget_callback();
        // Everything the WSI's commits replaced is sent again with the
        // first shm frame.
        s.geometry_dirty = true;
        s.opaque.clear();
        s.blur_sent = None;
        s.last_damage.clear();
        s.repaint = true;
        self.mark(surface);
    }

    /// (audit-hung-renew) The GPU thread ended without dropping its WSI
    /// objects on `surface` (a hung device, `GpuReply::Leaked`): what the
    /// driver made on its `wl_surface` lives on (Mesa's explicit-sync
    /// surface, under which a `wl_shm` commit is a protocol error that
    /// ends the connection), so the manager never commits to it again.
    /// It is taken back ([`State::take_back`]) and destroyed with its
    /// role at once, and its node is reconciled, which makes it anew
    /// under the same id with a fresh `wl_surface`, painted on the CPU
    /// from its first configure. Lock content is renewed with
    /// [`State::renew_lock_content`] instead. False when there is no such
    /// surface (gone meanwhile, or with a parent renewed before it).
    pub fn renew_surface(&mut self, surface: SurfaceId) -> bool {
        self.take_back(surface);
        let Some(node) = self.surfaces.get(&surface).map(|s| s.node) else {
            return false;
        };
        self.destroy_surface(surface);
        self.reconcile(node);
        true
    }

    /// The GPU thread commits `surface` ([`State::hand_off`]).
    pub fn is_handed_off(&self, surface: SurfaceId) -> bool {
        self.gpu.has(surface)
    }

    /// After a paint of handed-off `surface`, with or without a frame to
    /// send: what that paint asks of the compositor besides pixels
    /// (its fade, its opaque region, the input region of a hover popup
    /// that draws nothing itself, its blur region) is set as pending state
    /// when it changed, so the present commits it with the frame. Without it a
    /// surface keeps the regions of its last shm frame: an island that
    /// grew on the GPU took the pointer only where it was before, and
    /// lost hover as soon as the pointer left that (decisions.md
    /// gpu-regions, owner-testing.md bug 23).
    pub fn sync_presented(&mut self, surface: SurfaceId) {
        // (lock-int) An exit may wait for this paint (and the frame the
        // host sends after this call, its callback asked first).
        self.lock_painted(surface);
        if !self.gpu.has(surface) {
            return;
        }
        let Some(scale) = self.surfaces.get(&surface).map(|s| s.scale) else {
            return;
        };
        // (example-shells) Its fade, which the blur behind it goes with.
        let posed = self.sync_pose(surface);
        let opaqued = self.sync_opaque(surface, scale);
        let inputs = self.sync_painted_input(surface);
        if inputs {
            self.update_catcher(surface);
        }
        let blurred = self.blurs() && {
            let rects = self.blur_rects(surface, scale);
            self.set_blur(surface, rects)
        };
        if posed || opaqued || inputs || blurred {
            self.gpu.owe_commit(surface);
        }
    }

    /// (presented-quiet) Whether handed-off `surface` has state pending
    /// that nothing will commit unless the host asks: the host sends a
    /// frame, or else `GpuRequest::Commit`, which presents its last frame
    /// again. Cleared by asking.
    pub fn take_owed_commit(&mut self, surface: SurfaceId) -> bool {
        self.gpu.owed.remove(&surface)
    }

    /// (gpu-pace) Before the host sends the GPU thread a frame or a
    /// `GpuRequest::Commit` of handed-off `surface`: asks for a frame
    /// callback as pending state, which that present commits. Until it comes,
    /// [`State::present_due`] says to send no other frame, so one
    /// surface's FIFO wait never blocks the one GPU thread with every
    /// other surface's frames queued behind it.
    pub fn ask_present_callback(&mut self, surface: SurfaceId) {
        if !self.gpu.has(surface) {
            return;
        }
        let fifo = self.wsi_fifo;
        let Some(s) = self.surfaces.get_mut(&surface) else {
            return;
        };
        // One still owed (given up on) must not pass for this one.
        s.forget_callback();
        let wl = s.wl().clone();
        wl.frame(&self.qh, FrameCallbackData(wl.clone()));
        s.callback_pending = true;
        let at = Instant::now();
        s.throttled_at = Some(at);
        s.stats.frame_requests += 1;
        self.stats.frame_requests += 1;
        let after = give_up_after(s.stale_callbacks);
        self.cancel_give_up(surface);
        if fifo {
            self.arm_give_up(surface, at + after);
        }
    }

    /// (gpu-pace) Before the host sends a `GpuRequest::Commit` of handed-off
    /// `surface`: true if what follows must wait for its answer and its frame
    /// callback, which this asks for, as a frame's. That is where the compositor
    /// has no `wp_fifo_manager_v1`: Mesa's next present would wait for this
    /// present's callback, with no timeout. With it Mesa does not wait, and the
    /// frame goes along at once.
    pub fn pace_commit(&mut self, surface: SurfaceId) -> bool {
        if self.wsi_fifo {
            return false;
        }
        self.ask_present_callback(surface);
        true
    }

    /// (gpu-pace) The frame or `GpuRequest::Commit` asked for by
    /// [`State::ask_present_callback`] failed or presented nothing: no
    /// present will commit its callback, so nothing waits for it (it comes
    /// with the next commit, and then does not count).
    pub fn forget_present_callback(&mut self, surface: SurfaceId) {
        if let Some(s) = self.surfaces.get_mut(&surface) {
            s.forget_callback();
        }
        self.cancel_give_up(surface);
        // (lock-int) An exit waiting for this frame waits no more.
        self.lock_frame_shown(surface);
    }

    /// (gpu-pace) `surface`'s next frame may go to the GPU thread: its
    /// last present's frame callback has come. A compositor shows no
    /// callback to a surface it does not draw (an output powered off), so
    /// that surface draws nothing until it is drawn again. Mesa's present
    /// waits for the same callback where the compositor has no
    /// `wp_fifo_manager_v1`, with no timeout, and would stop every other
    /// surface with it, so only with that protocol, where Mesa does not
    /// wait for callbacks, is a callback given up on, after
    /// [`THROTTLE_GIVE_UP`] and twice that for each present still unanswered
    /// ([`give_up_after`]).
    ///
    /// (lock-int) With that protocol a settled frame a lock's stills wait
    /// for goes at once too (`lock_settle.rs`); without it, it waits for
    /// the callback as any frame does, up to the settle's cap.
    pub fn present_due(&self, surface: SurfaceId) -> bool {
        self.surfaces.get(&surface).is_none_or(|s| {
            !s.callback_pending
                || (self.wsi_fifo
                    && (self.settle_owes(surface)
                        || s.throttled_at
                            .is_some_and(|t| t.elapsed() >= give_up_after(s.stale_callbacks))))
        })
    }

    /// Whether the compositor offers `wp_fifo_manager_v1` (tests: the
    /// fake offers no such global).
    #[doc(hidden)]
    pub fn set_wsi_fifo(&mut self, on: bool) {
        self.wsi_fifo = on;
    }

    /// In `draw` for a handed-off surface: no paint and no commit, but a
    /// new size or scale is reported, so the host resizes the swapchain,
    /// and set as pending state (buffer scale or viewport destination, a
    /// popup's window geometry), so the next present commits it with the
    /// new buffer.
    ///
    /// (lock-gpu) A lock surface's new size or scale is never applied
    /// under the GPU thread's commits (one at the old size after the ack
    /// or the new buffer scale would be a protocol error): it is renewed
    /// on the CPU ([`State::renew_lock_content`]).
    pub(super) fn draw_handed_off(&mut self, id: SurfaceId) {
        if self
            .surfaces
            .get(&id)
            .is_some_and(|s| matches!(s.role, Role::Lock(_)) && s.geometry_changed())
        {
            self.renew_lock_content(id);
            return;
        }
        if !self.update_geometry(id) {
            return;
        }
        if let Some(s) = self.surfaces.get_mut(&id) {
            super::commit::send_geometry(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::time::Duration;

    use strand_fake_wayland::{Fake, SurfaceGlobals};
    use strand_scene::{Damage, NodeKind, PaintTarget, Prop, PropValue};
    use wayland_client::Connection;

    use super::*;

    /// Paints each surface once, in full.
    #[derive(Default)]
    struct Once(HashSet<SurfaceId>);

    impl Painter for Once {
        fn paint(&mut self, id: SurfaceId, target: &mut PaintTarget<'_>) -> Damage {
            self.0.insert(id);
            Damage::full(target.size)
        }
        fn wants_frame(&self, id: SurfaceId) -> bool {
            !self.0.contains(&id)
        }
    }

    impl SurfaceHost for Once {}

    const PANEL: NodeId = NodeId::new(3, 0);

    fn commits(fake: &Fake) -> usize {
        fake.surfaces()
            .iter()
            .filter(|s| s.namespace.as_deref() == Some("strand-Menu"))
            .map(|s| s.commits)
            .sum()
    }

    /// A popup grab makes its layer surface `exclusive` (and the grab's
    /// end gives the keyboard back) with a commit; on a handed-off
    /// surface that is pending state for the GPU thread's next present,
    /// never a commit of the main thread's.
    #[test]
    fn a_popup_grab_does_not_commit_a_handed_off_surface() {
        let fake = Fake::compositor(SurfaceGlobals::default());
        let conn = Connection::from_socket(fake.connect()).expect("a connection to the fake");
        let mut mgr = SurfaceManager::with_connection(conn, Once::default(), Config::default())
            .expect("surface manager starts");
        let props: HashMap<Prop, PropValue> = [
            (Prop::Name, PropValue::Text("Menu".into())),
            (Prop::Anchor, PropValue::Keyword("top_left".into())),
            (Prop::Width, PropValue::Number(200.0)),
            (Prop::Height, PropValue::Number(100.0)),
        ]
        .into_iter()
        .collect();
        let spec = SurfaceSpec::resolve(NodeKind::Panel, |p| props.get(&p));
        mgr.state_mut()
            .apply_surface_change(PANEL, SurfaceChange::Created(spec));
        let ok = mgr
            .dispatch_until(Duration::from_secs(10), |_| {
                fake.layer("strand-Menu")
                    .first()
                    .is_some_and(|s| s.buffer_commits > 0)
            })
            .expect("dispatch");
        assert!(ok, "the panel never painted");
        let id = mgr.state().surfaces_of(PANEL)[0];
        // A CPU surface: the grab commits.
        let before = commits(&fake);
        mgr.state_mut().set_grab_keyboard(id, true);
        mgr.state_mut().set_grab_keyboard(id, false);
        // Called outside a dispatch here: sent now.
        mgr.state().conn.flush().expect("flush");
        // Nothing comes back to wake the loop: let the fake read them.
        mgr.dispatch_until(Duration::from_millis(200), |_| false)
            .expect("dispatch");
        assert_eq!(
            commits(&fake),
            before + 2,
            "the grab was not committed on a CPU surface"
        );
        // Handed off: nothing from the main thread.
        assert!(mgr.state_mut().hand_off(id));
        let before = commits(&fake);
        mgr.state_mut().set_grab_keyboard(id, true);
        mgr.state().conn.flush().expect("flush");
        mgr.dispatch_until(Duration::from_millis(200), |_| false)
            .expect("dispatch");
        mgr.state_mut().set_grab_keyboard(id, false);
        mgr.state().conn.flush().expect("flush");
        mgr.dispatch_until(Duration::from_millis(200), |_| false)
            .expect("dispatch");
        assert_eq!(commits(&fake), before, "committed a handed-off surface");
    }
}
