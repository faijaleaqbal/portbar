use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub compact: bool,
    pub glass: bool,
    pub show_command: bool,
    pub show_sparkline: bool,
    pub show_memory: bool,
    pub show_uptime: bool,
    pub show_project_icons: bool,
    pub show_other: bool,
    pub pinned: Vec<PathBuf>,
    pub custom_scripts: Vec<portbar_core::scripts::Script>,
    pub starred: Vec<(PathBuf, String)>,
    pub stop_on_quit: bool,
    pub hidden_patterns: Vec<String>,
    pub sort_recent: bool,
    pub panel_width: u32,
    pub panel_height: u32,
    pub refresh_secs: u32,
    pub clear_minutes: u32,
    pub forget_hours: u32,
    pub hotkey: String,
    pub notifications: bool,
    pub check_updates: bool,
    pub tray_mode: String,
    pub project_icon_files: Vec<(PathBuf, PathBuf)>,
    pub project_icon_modes: Vec<(PathBuf, String)>,
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            compact: false,
            glass: true,
            show_command: true,
            show_sparkline: true,
            show_memory: false,
            show_uptime: true,
            show_project_icons: true,
            show_other: true,
            pinned: vec![],
            custom_scripts: vec![],
            starred: vec![],
            stop_on_quit: false,
            hidden_patterns: vec![],
            sort_recent: false,
            panel_width: 440,
            panel_height: 600,
            refresh_secs: 2,
            clear_minutes: 0,
            forget_hours: 24,
            hotkey: "Ctrl+Alt+P".into(),
            notifications: true,
            check_updates: true,
            tray_mode: "grid".into(),
            project_icon_files: vec![],
            project_icon_modes: vec![],
        }
    }
}
fn file() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("Portbar")
            .join("settings.json"),
    )
}
fn equal(a: &Path, b: &Path) -> bool {
    portbar_core::windows_path_key(a) == portbar_core::windows_path_key(b)
}
impl Prefs {
    pub fn load() -> Self {
        let Some(p) = file() else {
            return Self::default();
        };
        if std::fs::metadata(&p).is_ok_and(|m| m.len() <= 262144) {
            if let Ok(s) = std::fs::read_to_string(p) {
                if let Ok(mut p) = serde_json::from_str::<Self>(&s) {
                    let mut seen = std::collections::BTreeSet::new();
                    p.pinned
                        .retain(|p| seen.insert(portbar_core::windows_path_key(p)));
                    return p;
                }
            }
        }
        Self::default()
    }
    pub fn save(&self) -> Result<(), String> {
        let p = file().ok_or("APPDATA is unavailable")?;
        std::fs::create_dir_all(p.parent().ok_or("Invalid settings location")?)
            .map_err(|e| e.to_string())?;
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::runs::atomic(&p, &data)
    }
    pub fn is_pinned(&self, path: &Path) -> bool {
        self.pinned.iter().any(|p| equal(p, path))
    }
    pub fn pin(&mut self, path: PathBuf) {
        let p = path.canonicalize().unwrap_or(path);
        if !self.is_pinned(&p) && self.pinned.len() < 128 {
            self.pinned.push(p)
        }
    }
    pub fn unpin(&mut self, path: &Path) {
        self.pinned.retain(|p| !equal(p, path))
    }
}
