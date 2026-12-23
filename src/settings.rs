use std::path::PathBuf;

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub snow: bool,
    pub frost: bool,
    pub auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            snow: true,
            frost: true,
            auto_update: true,
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("FrostWin").join("settings.ini"))
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Self::default();
        let Some(path) = settings_path() else {
            return s;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return s;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let Some(b) = parse_bool(v) else {
                continue;
            };
            match k.trim() {
                "snow" => s.snow = b,
                "frost" => s.frost = b,
                "auto_update" => s.auto_update = b,
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) {
        let Some(path) = settings_path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let body = format!(
            "snow={}\nfrost={}\nauto_update={}\n",
            self.snow as u8, self.frost as u8, self.auto_update as u8
        );
        let _ = std::fs::write(path, body);
    }
}
