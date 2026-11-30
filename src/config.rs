//! App config persisted at ~/.config/t2center/config.json.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppConfig {
    /// "auto" | "light" | "dark"
    pub theme: String,
    /// Accent color as #rrggbb, empty = GNOME/system default.
    pub accent: String,
    /// Language override (e.g. "de"); empty = follow system locale.
    pub language: String,
    /// Diagnostic log level: "off" | "errors" | "verbose" (default errors).
    pub log_level: String,
    /// Check GitHub VERSION file for a newer release at startup (default off).
    pub update_on_start: bool,
    /// GNOME ambient state captured when the lighting feature
    /// FIRST took over; Disable hands THIS back instead of forcing ON.
    #[serde(default = "default_ambient_pref")]
    pub ambient_user_pref: bool,
}

fn default_ambient_pref() -> bool {
    true
}

impl AppConfig {
    pub fn config_dir() -> PathBuf {
        dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("t2center")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    pub fn load() -> Self {
        // >2 MiB config.json is junk, but renaming
        // .bak treats a hostile/accidental size like a parse accident.
        // Use defaults and LEAVE the file (the UI's corrupt warning shows it).
        if std::fs::metadata(Self::config_path()).map(|m| m.len() > 2_000_000).unwrap_or(false) {
            eprintln!("t2center: config.json oversized, using defaults without touching it");
            return Self::default();
        }
        match std::fs::read_to_string(Self::config_path()) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| {
                // corrupt config: keep a forensic copy instead of silently
                // clobbering it on the next save (finding)
                // never overwrite an older backup (rename clobbers)
                let p = Self::config_path();
                let mut i = 0;
                loop {
                    let bak = if i == 0 {
                        p.with_file_name("config.json.bak")
                    } else {
                        p.with_file_name(format!("config.json.bak{i}"))
                    };
                    if !bak.exists() {
                        if let Err(e) = std::fs::rename(&p, &bak) {
                            eprintln!("t2center: corrupt-config backup failed: {e}");
                        }
                        break;
                    }
                    i += 1;
                    // the comment once claimed 6 — corrected, code unchanged
                    if i >= 5 {
                        // ALL 5 slots taken, the corrupt
                        // file used to stay at config.json and the very next
                        // save() clobbered it — the forensic promise silently
                        // failed. Park it under a timestamp instead: save()
                        // never touches that name, and nothing gets overwritten.
                        let stamp = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let park = p.with_file_name(format!("config.json.corrupt.{stamp}"));
                        if let Err(e) = std::fs::rename(&p, &park) {
                            eprintln!("t2center: corrupt config, no free backup slot and park failed: {e}");
                        } else {
                            eprintln!("t2center: corrupt config parked at {}", park.display());
                        }
                        break;
                    }
                }
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = Self::config_dir();
        std::fs::create_dir_all(&dir)?;
        std::fs::write(Self::config_path(), serde_json::to_string_pretty(self).unwrap())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_serde() {
        let c = AppConfig {
            theme: "dark".into(),
            accent: "#ff8800".into(),
            language: "de".into(),
            log_level: "verbose".into(),
            update_on_start: true,
            ambient_user_pref: true,
        };
        let s = serde_json::to_string(&c).unwrap();
        let d: AppConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(d.theme, "dark");
        assert_eq!(d.accent, "#ff8800");
        assert_eq!(d.language, "de");
        assert_eq!(d.log_level, "verbose");
    }

    #[test]
    fn defaults_on_missing_fields() {
        let d: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(d.log_level, "");
        assert_eq!(d.theme, "");
        // pref MUST default to true (GNOME default) or
        // old config.json silently loses the ambient-restore information
        assert!(d.ambient_user_pref);
    }
}
