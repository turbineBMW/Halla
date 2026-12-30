//! User preferences, stored as JSON.
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, path::PathBuf, rc::Rc};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub follow_omarchy_theme: bool,
    /// Fade the sidebar's background so the desktop shows through (see `sidebar`).
    pub transparent_sidebar: bool,
    /// How opaque that background is, from 0 (clear) to 1 (solid).
    pub sidebar_opacity: f32,
    /// Underline misspelled words in notes.
    pub spell_check: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { follow_omarchy_theme: true, transparent_sidebar: false, sidebar_opacity: 0.8, spell_check: true }
    }
}

fn path() -> Option<PathBuf> {
    directories::ProjectDirs::from("dev", "turbinebmw", "halla").map(|d| d.config_dir().join("settings.json"))
}

thread_local! {
    static SHARED: Rc<RefCell<Settings>> = Rc::new(RefCell::new(Settings::load()));
}

/// The interface's one copy. GTK thread only.
pub fn shared() -> Rc<RefCell<Settings>> { SHARED.with(Rc::clone) }

/// Change a setting and save.
pub fn update(change: impl FnOnce(&mut Settings)) {
    let shared = shared();
    change(&mut shared.borrow_mut());
    shared.borrow().save();
}

impl Settings {
    pub fn load() -> Self {
        path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = path() else { return };
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(path.parent().expect("has a parent"))?;
            // Written aside first, so a crash never leaves half a file.
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
            std::fs::rename(&tmp, &path)
        };
        if let Err(e) = write() { tracing::warn!("saving settings: {e}"); }
    }
}
