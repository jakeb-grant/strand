//! The VM's side of theming: `material(seed:)`, `material(image:)` and
//! `import(…)` through `strand-theme`, and the files they read.
//!
//! One [`ThemeHost`] lives as long as the [`crate::instantiate::Instance`]
//! (a reload keeps it, a hard one too: `Instance::reload_hard` hands it
//! to the new VM, so a wallpaper being quantised is not started again
//! and the palette writer is not dropped). `material(image:)` asks its [`Quantiser`], which answers from
//! a `stat` and quantises off-thread; when a job finishes, the worker
//! wakes a core task that bumps [`ThemeHost`]'s generation signal, which
//! every `material(image:)` and file `import` reads, so the palette
//! re-evaluates (and the token table with it) in the next flush. A file
//! the watcher saw change does the same through
//! [`ThemeHost::files_changed`].

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use strand_core::{Error, Runtime, Signal};
use strand_scene::Color;
use strand_theme::image::{Lookup, Quantiser};
use strand_theme::{Options, Palette, Variant};

/// Set by the quantiser's worker thread; awaited by the host's task.
#[derive(Default)]
struct Notify {
    fired: bool,
    waker: Option<Waker>,
}

struct Wait(Arc<Mutex<Notify>>);

impl Future for Wait {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut n = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::take(&mut n.fired) {
            Poll::Ready(())
        } else {
            n.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// What `material(image:)` and `import()` share (see the module docs).
pub struct ThemeHost {
    /// Started on the first `material(image:)`.
    quantiser: RefCell<Option<Quantiser>>,
    cache_dir: Option<PathBuf>,
    config_dir: Option<PathBuf>,
    generation: Signal<u64>,
    notify: Arc<Mutex<Notify>>,
    /// Wallpapers the current evaluations look up (to watch, with their
    /// link targets), each with how many evaluations read it: a reading
    /// memo that re-runs or is dropped lets go of its paths, so a
    /// wallpaper no longer used is no longer watched.
    images: RefCell<BTreeMap<PathBuf, usize>>,
    /// Files the current evaluations `import()`, counted the same way.
    imports: RefCell<BTreeMap<PathBuf, usize>>,
    /// The watch list changed since [`ThemeHost::take_files_changed`].
    files_dirty: Cell<bool>,
    /// The last palette the token table was made with (this run, or
    /// persisted by an earlier one): what a palette that fails to
    /// evaluate falls back to, so a broken theme file never shows
    /// default colours.
    last_palette: RefCell<Option<Palette>>,
    /// Writes the last palette off the logic thread (started on the
    /// first write).
    writer: std::cell::OnceCell<Option<strand_theme::FileWriter>>,
    /// The runtime `generation` lives in (disposed with the host).
    rt: strand_core::WeakRuntime,
    /// (M5) [`ThemeHost::read_only`]: the palette is remembered in memory
    /// only and the quantiser caches no seed.
    read_only: bool,
    /// (M5) The palette root pinned by the offline mount: the persisted
    /// palette, used in place of evaluating `use palette` for the current
    /// mode (the other mode is still evaluated).
    pinned: Option<Palette>,
}

/// (M5) The persisted last palette's file name, in [`ThemeHost`]'s cache
/// directory (`$XDG_STATE_HOME/strand/palettes/palette`): `strand export`
/// pins the palette root to it offline.
pub const LAST_PALETTE: &str = "palette";

/// (M5) The persisted last palette in `palettes` (the persist store's
/// sibling, `Storage::palette_dir`), if there is a readable one.
pub fn persisted_palette(palettes: &Path) -> Option<Palette> {
    let text = std::fs::read_to_string(palettes.join(LAST_PALETTE)).ok()?;
    Palette::from_text(&text)
}

impl std::fmt::Debug for ThemeHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThemeHost")
            .field("images", &self.images.borrow().len())
            .finish_non_exhaustive()
    }
}

impl ThemeHost {
    /// `cache_dir`: where wallpaper seeds are kept (`None`: memory only);
    /// `config_dir`: what relative paths are read against.
    pub fn new(rt: &Runtime, cache_dir: Option<PathBuf>, config_dir: Option<PathBuf>) -> Rc<Self> {
        Self::make(rt, cache_dir, config_dir, false)
    }

    /// (M5) A host for the offline mount (decisions.md m5-tools, "the
    /// CLI", step 2): it reads the persisted palette from `palettes` and
    /// pins the palette root to it, but writes nothing there:
    /// [`ThemeHost::remember_palette`] keeps the palette in memory only,
    /// and the quantiser (only started when nothing is persisted) reads
    /// the shell's seed index there and stores no seed
    /// (`Quantiser::read_only`).
    pub fn read_only(
        rt: &Runtime,
        palettes: Option<PathBuf>,
        config_dir: Option<PathBuf>,
    ) -> Rc<Self> {
        Self::make(rt, palettes, config_dir, true)
    }

    fn make(
        rt: &Runtime,
        cache_dir: Option<PathBuf>,
        config_dir: Option<PathBuf>,
        read_only: bool,
    ) -> Rc<Self> {
        let last = cache_dir.as_deref().and_then(persisted_palette);
        let host = Rc::new(ThemeHost {
            quantiser: RefCell::new(None),
            cache_dir,
            config_dir,
            generation: rt.signal(0u64),
            notify: Arc::default(),
            images: RefCell::default(),
            imports: RefCell::default(),
            files_dirty: Cell::new(false),
            last_palette: RefCell::new(None),
            writer: std::cell::OnceCell::new(),
            rt: rt.downgrade(),
            read_only,
            pinned: if read_only { last.clone() } else { None },
        });
        *host.last_palette.borrow_mut() = last;
        // The task that takes finished quantiser jobs: idle (no wakeups)
        // until the worker fires `notify`. Spawned here, outside any
        // scope, so no reload or re-evaluation cancels it.
        let notify = host.notify.clone();
        let weak = Rc::downgrade(&host);
        let wrt = rt.downgrade();
        rt.untrack(|rt| {
            rt.spawn(async move {
                loop {
                    Wait(notify.clone()).await;
                    let (Some(host), Some(rt)) = (weak.upgrade(), wrt.upgrade()) else {
                        return Ok(());
                    };
                    let any = host
                        .quantiser
                        .borrow_mut()
                        .as_mut()
                        .is_some_and(Quantiser::poll);
                    if any {
                        host.bump(&rt);
                    }
                }
            })
        });
        host
    }

    /// `~/x` against `$HOME`, a relative path against the config
    /// directory.
    pub fn resolve(&self, path: &str) -> PathBuf {
        strand_theme::import::resolve(path, self.config_dir.as_deref())
    }

    /// Counts a read of `path` in `set` until the reading evaluation
    /// re-runs or is dropped.
    fn hold(
        self: &Rc<Self>,
        rt: &Runtime,
        set: fn(&ThemeHost) -> &RefCell<BTreeMap<PathBuf, usize>>,
        path: PathBuf,
    ) {
        let n = {
            let mut m = set(self).borrow_mut();
            let n = m.entry(path.clone()).or_insert(0);
            *n += 1;
            *n
        };
        if n == 1 {
            self.files_dirty.set(true);
        }
        let weak = Rc::downgrade(self);
        rt.on_cleanup(move || {
            let Some(host) = weak.upgrade() else { return };
            let mut m = set(&host).borrow_mut();
            if let Some(n) = m.get_mut(&path) {
                *n -= 1;
                if *n == 0 {
                    m.remove(&path);
                    host.files_dirty.set(true);
                }
            }
        });
    }

    fn bump(&self, rt: &Runtime) {
        if let Ok(g) = self.generation.get_untracked(rt) {
            let _ = self.generation.set(rt, g.wrapping_add(1));
        }
    }

    /// `material(seed:, …)`.
    pub fn material_seed(&self, seed: Color, opts: Options) -> Palette {
        strand_theme::from_seed(seed, opts)
    }

    /// `material(image:, …)`: the palette of the wallpaper's seed, or a
    /// pending one holding the last palette made from an image.
    pub fn material_image(
        self: &Rc<Self>,
        rt: &Runtime,
        path: &str,
        opts: Options,
    ) -> Result<ImagePalette, Error> {
        self.generation.get(rt)?;
        let path = self.resolve(path);
        self.hold(rt, |h| &h.images, path.clone());
        let mut q = self.quantiser.borrow_mut();
        if q.is_none() {
            // Read-only: the shell's seed index is read, never written.
            let made = match (self.cache_dir.clone(), self.read_only) {
                (Some(dir), true) => Quantiser::read_only(dir),
                (cache, _) => Quantiser::new(cache),
            };
            match made {
                Ok(new) => {
                    let notify = self.notify.clone();
                    new.set_waker(move || {
                        let mut n = notify.lock().unwrap_or_else(PoisonError::into_inner);
                        n.fired = true;
                        if let Some(w) = n.waker.take() {
                            w.wake();
                        }
                    });
                    *q = Some(new);
                }
                Err(e) => return Ok(ImagePalette::Failed(e.to_string(), None)),
            }
        }
        let Some(quantiser) = q.as_mut() else {
            return Ok(ImagePalette::Failed("no quantiser".into(), None));
        };
        let palette = |c: Color| strand_theme::from_seed(c, opts).with_source("wallpaper");
        Ok(match quantiser.lookup(&path) {
            Lookup::Ready(c) => ImagePalette::Ready(palette(c)),
            Lookup::Pending { last } => ImagePalette::Pending(last.map(palette)),
            Lookup::Failed { error, last } => ImagePalette::Failed(error, last.map(palette)),
        })
    }

    /// `import(source)`.
    pub fn import(self: &Rc<Self>, rt: &Runtime, source: &str) -> Result<Palette, String> {
        if let Some(file) = strand_theme::import::file_of(source, self.config_dir.as_deref()) {
            let _ = self.generation.get(rt);
            self.hold(rt, |h| &h.imports, file);
        }
        strand_theme::import(source, self.config_dir.as_deref()).map_err(|e| e.to_string())
    }

    /// (M5) A `file` output's template, read as an import is: tracked by
    /// the running computation and watched while it holds it, so an edit
    /// re-renders the output.
    pub fn read_template(self: &Rc<Self>, rt: &Runtime, path: &Path) -> std::io::Result<String> {
        let _ = self.generation.get(rt);
        self.hold(rt, |h| &h.imports, path.to_path_buf());
        std::fs::read_to_string(path)
    }

    /// The watcher saw these files change: anything read from them is
    /// read again (quantised again only if the content changed).
    pub fn files_changed(&self, rt: &Runtime, paths: &[PathBuf]) -> bool {
        let mut hit = false;
        {
            let images = self.images.borrow();
            let imports = self.imports.borrow();
            let mut q = self.quantiser.borrow_mut();
            for p in paths {
                if images.contains_key(p) {
                    if let Some(q) = q.as_mut() {
                        q.invalidate(p);
                    }
                    hit = true;
                }
                hit |= imports.contains_key(p);
            }
        }
        if hit {
            self.bump(rt);
        }
        hit
    }

    /// Wallpapers and imported files the current evaluations read.
    pub fn files(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        (
            self.images.borrow().keys().cloned().collect(),
            self.imports.borrow().keys().cloned().collect(),
        )
    }

    /// (public-release) `path`, one of [`ThemeHost::files`]' wallpapers,
    /// gave a palette: it is a picture.
    pub fn read_image(&self, path: &Path) -> bool {
        self.quantiser
            .borrow()
            .as_ref()
            .is_some_and(|q| q.read(path))
    }

    /// Whether [`ThemeHost::files`] changed since the last call.
    pub fn take_files_changed(&self) -> bool {
        self.files_dirty.replace(false)
    }

    /// Waits for running quantiser jobs (tests, `strand check`), then
    /// lets the next flush see their results.
    pub fn wait_images(&self, rt: &Runtime, timeout: std::time::Duration) -> bool {
        let done = self.quantiser.borrow_mut().as_mut().is_none_or(|q| {
            let done = q.wait(timeout);
            // Reported here, as the bump below re-evaluates every reader.
            q.poll();
            done
        });
        self.bump(rt);
        done
    }

    /// (M5) Whether a wallpaper is still being quantised (a `file` output
    /// writes nothing until it resolves, even while `??` gives the screen
    /// a fallback). Also while a finished job is not reported yet: a
    /// lookup that took it does not re-run the token table made from the
    /// fallback, the report's bump does. Tracked: the reader runs again
    /// when a job ends.
    pub fn images_pending(&self, rt: &Runtime) -> bool {
        let _ = self.generation.get(rt);
        self.quantiser
            .borrow()
            .as_ref()
            .is_some_and(Quantiser::settling)
    }

    /// How many images were decoded and quantised.
    pub fn quantised(&self) -> usize {
        self.quantiser
            .borrow()
            .as_ref()
            .map_or(0, Quantiser::quantised)
    }

    /// The token table was made with `palette`: kept (and persisted,
    /// when it changed) as the last good one.
    pub fn remember_palette(&self, palette: &Palette) {
        if self.last_palette.borrow().as_ref() == Some(palette) {
            return;
        }
        *self.last_palette.borrow_mut() = Some(palette.clone());
        if let Some(dir) = self.cache_dir.as_ref().filter(|_| !self.read_only) {
            // Best effort, off the logic thread (a slow home directory
            // must not stall a frame): the palette in memory still holds
            // this run.
            let writer = self
                .writer
                .get_or_init(|| strand_theme::FileWriter::new().ok());
            if let Some(w) = writer {
                w.write(dir.join(LAST_PALETTE), palette.to_text());
            }
        }
    }

    /// Waits up to `timeout` for the last palette to reach the disk
    /// (tests; dropping the host waits too).
    pub fn sync(&self, timeout: std::time::Duration) -> bool {
        self.writer
            .get()
            .and_then(Option::as_ref)
            .is_none_or(|w| w.flush(timeout))
    }

    /// The last good palette ([`ThemeHost::remember_palette`]).
    pub fn last_palette(&self) -> Option<Palette> {
        self.last_palette.borrow().clone()
    }

    /// (M5) The palette root the offline mount pins
    /// ([`ThemeHost::read_only`]): the persisted palette, if any.
    pub fn pinned(&self) -> Option<&Palette> {
        self.pinned.as_ref()
    }

    /// The config directory relative paths are read against.
    pub fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }
}

impl Drop for ThemeHost {
    fn drop(&mut self) {
        // Wake the task taking quantiser results: it finds the host gone
        // and ends, instead of staying parked for the runtime's life.
        let mut n = self.notify.lock().unwrap_or_else(PoisonError::into_inner);
        n.fired = true;
        if let Some(w) = n.waker.take() {
            w.wake();
        }
        drop(n);
        // Its generation signal belongs to no scope: it goes with it.
        if let Some(rt) = self.rt.upgrade() {
            self.generation.dispose(&rt);
        }
    }
}

/// [`ThemeHost::material_image`]'s answer.
#[derive(Debug, Clone, PartialEq)]
pub enum ImagePalette {
    Ready(Palette),
    /// Being quantised: the last image palette, to hold meanwhile.
    Pending(Option<Palette>),
    /// No palette from this image (missing, not an image).
    Failed(String, Option<Palette>),
}

/// The variant named `name` (the schema's `Variant` enum).
pub fn variant(name: &str) -> Variant {
    Variant::from_name(name).unwrap_or_default()
}
