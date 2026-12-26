//! What the app remembers between starts, in the same file as the earlier app.
//! It is next to the database, because a scan can keep the database busy.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// In pixels of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Remembered {
    pub window: Option<Place>,
    pub told_about_tray: bool,
    pub asked_about_sign_in: bool,
}

pub struct Memory {
    file: PathBuf,
    remembered: Mutex<Remembered>,
}

impl Memory {
    pub fn load(folder: &Path) -> Self {
        let file = folder.join("app.json");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        Self {
            file,
            remembered: Mutex::new(serde_json::from_str(&text).unwrap_or_default()),
        }
    }

    pub fn get(&self) -> Remembered {
        self.remembered.lock().unwrap().clone()
    }

    pub fn change(&self, change: impl FnOnce(&mut Remembered)) {
        let mut remembered = self.remembered.lock().unwrap();
        let before = remembered.clone();
        change(&mut remembered);
        if *remembered != before {
            let text = serde_json::to_string_pretty(&*remembered).unwrap_or_default();
            let _ = std::fs::write(&self.file, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_after_a_restart_and_survives_a_broken_file() {
        let folder = std::env::temp_dir().join(format!("palinex_rune_app_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let place = Place {
            x: -8,
            y: 0,
            width: 1280,
            height: 800,
            maximized: true,
        };
        Memory::load(&folder).change(|m| m.window = Some(place));
        let memory = Memory::load(&folder).get();
        assert_eq!(memory.window, Some(place));
        assert!(!memory.told_about_tray);
        std::fs::write(folder.join("app.json"), "{").unwrap();
        assert_eq!(Memory::load(&folder).get(), Remembered::default());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
