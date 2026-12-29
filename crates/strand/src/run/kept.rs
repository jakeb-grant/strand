//! (kept-size) The largest size each panel has had, kept across sessions so
//! a panel maps at the size it will need and never resizes to open
//! (decisions.md kept-size). Tied to the config that measured it: a changed
//! config starts again, at the next start or the reload that commits it, so
//! a card made smaller does not stay reserved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FILE: &str = "panel-sizes.json";

/// The file, and the config it belongs to: the one running.
#[derive(Debug)]
pub(crate) struct KeptFile {
    /// `None` without a state directory: panels then measure each session.
    path: Option<PathBuf>,
    config: u64,
}

impl KeptFile {
    pub(crate) fn of(config_dir: &Path) -> Self {
        Self {
            path: strand_core::persist::state_dir().map(|d| d.join(FILE)),
            config: config_hash(config_dir),
        }
    }

    /// A reload committed the config hashed `config`: from now on sizes are
    /// saved under it. True if that is another config than the one before,
    /// whose sizes then no longer count.
    pub(crate) fn follow(&mut self, config: u64) -> bool {
        std::mem::replace(&mut self.config, config) != config
    }

    /// What this config measured before: nothing for a missing, unreadable
    /// or older file.
    pub(crate) fn load(&self) -> BTreeMap<String, (f32, f32)> {
        let text = self
            .path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok());
        text.and_then(|t| parse(&t, self.config))
            .unwrap_or_default()
    }

    /// Written whole and renamed into place. A failure only costs the next
    /// session a resize.
    pub(crate) fn save(&self, kept: &BTreeMap<String, (f32, f32)>) {
        let Some(path) = &self.path else {
            return;
        };
        let text = encode(kept, self.config);
        let tmp = path.with_extension("tmp");
        let wrote = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&tmp, text))
            .and_then(|()| std::fs::rename(&tmp, path));
        if let Err(e) = wrote {
            log::warn!("{}: {e}", path.display());
        }
    }
}

fn encode(kept: &BTreeMap<String, (f32, f32)>, config: u64) -> String {
    let sizes: serde_json::Map<String, serde_json::Value> = kept
        .iter()
        .map(|(n, (w, h))| (n.clone(), serde_json::json!([w, h])))
        .collect();
    serde_json::json!({"config": config.to_string(), "sizes": sizes}).to_string()
}

fn parse(text: &str, config: u64) -> Option<BTreeMap<String, (f32, f32)>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if v.get("config")?.as_str()? != config.to_string() {
        return None;
    }
    let mut out = BTreeMap::new();
    for (name, size) in v.get("sizes")?.as_object()? {
        let (w, h) = (size.get(0)?.as_f64()?, size.get(1)?.as_f64()?);
        out.insert(name.clone(), (w as f32, h as f32));
    }
    Some(out)
}

/// Every `.strand` file the config in `dir` loads, names and contents, in
/// name order: the loader's own list, which takes each folder once however
/// many links lead to it.
pub(crate) fn config_hash(dir: &Path) -> u64 {
    let files = strand_compiler::source::find_files(dir).map_or_else(|_| Vec::new(), |f| f.files);
    let mut bytes = Vec::new();
    for f in files {
        bytes.extend_from_slice(f.to_string_lossy().as_bytes());
        bytes.extend(std::fs::read(&f).unwrap_or_default());
    }
    strand_core::persist::value_hash(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (review) Two links back to the folder they are in: walked by path
    /// they branch at every level down to the system's limit of links, and
    /// the shell never started.
    #[test]
    fn a_config_with_links_to_itself_is_hashed_at_once() {
        let dir = std::env::temp_dir().join(format!("strand-kept-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bar.strand"), "bar B {}").unwrap();
        let plain = config_hash(&dir);
        for link in ["a", "b"] {
            std::os::unix::fs::symlink(&dir, dir.join(link)).unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let of = dir.clone();
        std::thread::spawn(move || tx.send(config_hash(&of)));
        let hash = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(hash, Ok(plain), "the same files, once each");
        std::fs::write(dir.join("bar.strand"), "bar C {}").unwrap();
        assert_ne!(config_hash(&dir), plain, "an edit is a new config");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_config_a_reload_committed_is_followed_once() {
        let mut file = KeptFile {
            path: None,
            config: 7,
        };
        assert!(!file.follow(7), "the same config: its sizes still count");
        assert!(file.follow(8));
        assert!(!file.follow(8));
        assert!(file.load().is_empty(), "no state directory, no sizes");
    }

    #[test]
    fn sizes_come_back_only_for_the_config_that_measured_them() {
        let kept = BTreeMap::from([("strand-Island".to_string(), (0.0, 378.0))]);
        let text = encode(&kept, 7);
        assert_eq!(parse(&text, 7), Some(kept));
        assert_eq!(parse(&text, 8), None);
        assert_eq!(parse("not json", 7), None);
    }
}
