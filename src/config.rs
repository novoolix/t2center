//! App config persisted at ~/.config/t2center/config.json.
use serde::{Deserialize, Serialize};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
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

// #[derive(Default)] the Rust default said false while serde
// said true — the oversized/Err load paths (Self::default()) silently lost
// the ambient pref. Hand-written Default: ONE default everywhere.
impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: String::new(),
            accent: String::new(),
            language: String::new(),
            log_level: String::new(),
            update_on_start: false,
            ambient_user_pref: default_ambient_pref(),
        }
    }
}

impl AppConfig {
    pub fn config_dir() -> PathBuf {
        dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("t2center")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    /// Move a broken config.json out of the way WITHOUT overwriting
    /// anything: 5 rotation slots, then a timestamp park (save() never
    /// touches the parked name. the oversized path
    /// used to skip ALL of this and the next save() clobbered the file.
    fn park_broken_config(reason: &str) -> bool {
        let p = Self::config_path();
        let mut kept = false;
        let mut i = 0;
        loop {
            let bak = if i == 0 {
                p.with_file_name("config.json.bak")
            } else {
                p.with_file_name(format!("config.json.bak{i}"))
            };
            if !bak.exists() {
                // failed rename left the broken file in place
                // the NEXT save() silently clobbered the forensic original.
                // Degrade to copy: if we cannot move it out of the way, at
                // least keep a byte copy before any future save overwrites.
                if let Err(e) = std::fs::rename(&p, &bak) {
                    eprintln!("t2center: {reason}-config backup failed: {e}");
                    // copy FOLLOWS a planted symlink at
                    // predictable backup name — rename would atomically
                    // replace the link itself, copy writes THROUGH it. Only
                    // fall back to copy when the target is absent or a
                    // regular file we own (same invariant as everywhere).
                    // symlink_metadata separate copy
                    // still check-then-act - a symlink planted between them
                    // gets followed by copy(). create_new(O_EXCL)+O_NOFOLLOW
                    // closes the window atomically at the open itself.
                    let dst = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(&bak);
                    match dst {
                      Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        let md = std::fs::symlink_metadata(&bak);
                        match md {
                          Ok(md) if md.file_type().is_file() => {
                            eprintln!("t2center: refusing to overwrite existing {}", bak.display());
                          }
                          _ => eprintln!("t2center: refusing copy into non-regular {}", bak.display()),
                        }
                      }
                      Err(e) => eprintln!("t2center: forensic copy open failed: {e}"),
                      Ok(mut dst) => {
                        // arm left the just-created
                        // 0-byte bak file behind on src-open failure — the
                        // park-slot twin already drop+remove_file'd; burned a
                        // rotation name with an empty forensic file.
                        let src = match std::fs::File::open(&p) {
                            Ok(f) => f,
                            Err(e) => {
                                drop(dst);
                                let _ = std::fs::remove_file(&bak);
                                eprintln!("t2center: forensic copy open src failed: {e}");
                                // slot forever — remove_file made bak absent
                                // again, rename failed the same way, src-open
                                // failed the same way = startup spin loop.
                                // Give up: the config stays where it is.
                                break;
                            }
                        };
                        match std::io::copy(&mut &src, &mut dst) {
                            Ok(_) => {
                                kept = true;
                                eprintln!("t2center: {reason} config COPIED to {} before overwrite", bak.display())
                            }
                            // path left a 0-byte park file at
                            // the timestamped name (the adjacent src-open arm
                            // already remove_file'd) — empty forensic files
                            // accumulated and burned a name. Drop + unlink on
                            // copy failure so only a real copy survives.
                            Err(e2) => {
                                eprintln!("t2center: {reason}-config copy fallback also failed: {e2}");
                                drop(dst);
                                let _ = std::fs::remove_file(&bak);
                            }
                        }
                      }
                    }
                } else {
                    kept = true;
                }
                // unconditional break gave up after
                // FIRST slot whose rename+copy both failed, even when
                // bak2..bak4 were still free (slot-local error: racing or
                // planted non-regular bak burned the whole attempt). kept ->
                // done; otherwise advance to the next slot and retry there.
                // stays honoured: i only ever advances, no same-slot
                // retry, and the unreadable-src arms still break outright.
                if kept {
                    break;
                }
                i += 1;
                if i < 5 {
                    continue;
                }
            } else {
                i += 1;
            }
            if i >= 5 {
                // all slots full -> park under a timestamp.
                // as_secs let two parks in the same second
                // collide and rename() silently replaced the OLDER forensic
                // copy. Nanosecond stamp: collisions effectively impossible.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let park = p.with_file_name(format!("config.json.corrupt.{stamp}"));
                if let Err(e) = std::fs::rename(&p, &park) {
                    // same copy-fallback rule as the primary slot.
                    // primary slot got the atomic
                    // create_new(O_EXCL)+O_NOFOLLOW fix in this branch
                    // was still symlink_metadata + separate copy() — the
                    // exact check-then-act the comment calls a bug.
                    // failed SRC open must not
                    // leave an empty park that wedges the name forever.
                    let dst = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(&park);
                    match dst {
                        Err(e2) if e2.kind() == std::io::ErrorKind::AlreadyExists => {
                            eprintln!("t2center: refusing copy into existing/non-regular {}", park.display());
                        }
                        Err(e2) => eprintln!("t2center: forensic park open failed: {e2}"),
                        Ok(mut dst) => {
                            let src = match std::fs::File::open(&p) {
                                Ok(f) => f,
                                Err(es) => {
                                    // no bytes landed: remove the empty park
                                    drop(dst);
                                    let _ = std::fs::remove_file(&park);
                                    eprintln!("t2center: forensic park src open failed: {es}");
                                    break;
                                }
                            };
                            match std::io::copy(&mut &src, &mut dst) {
                                Ok(_) => {
                                    kept = true;
                                    eprintln!("t2center: {reason} config COPIED to {} after rename failed", park.display())
                                }
                                Err(e2) => {
                                    // 0-byte park behind and burned the stamp
                                    // name — mirror the src-open arm's cleanup.
                                    eprintln!("t2center: {reason} config, no free backup slot and park failed: {e} / copy: {e2}");
                                    drop(dst);
                                    let _ = std::fs::remove_file(&park);
                                }
                            }
                        }
                    }
                } else {
                    kept = true;
                    eprintln!("t2center: {reason} config parked at {}", park.display());
                }
                break;
            }
        }
        // load cannot keep forensic bytes it never kept.
        // The bool lets the caller shout BEFORE save() clobbers in place.
        kept
    }

    pub fn load() -> Self {
        // >2 MiB config.json is junk.
        // Treat it exactly like a parse failure: PARK it (forensics kept,
        // next save() cannot clobber it), then use the single Default.
        // metadata FOLLOWED a planted symlink — a link
        // /dev/zero or a fifo passed the size gate (stat size 0) and then
        // read_to_string blocked/looped. symlink_metadata + require a
        // regular file: a non-regular entry is treated exactly like an
        // oversized junk file (parked, Default used), matching the
        // diff-wide no-symlink-follow rule.
        if std::fs::symlink_metadata(Self::config_path())
            .map(|m| !m.file_type().is_file() || m.len() > 2_000_000)
            .unwrap_or(false)
        {
            // if NOTHING was kept, the next save clobbers
            // the original in place — that must not pass silently.
            if !Self::park_broken_config("oversized") {
                eprintln!("t2center: WARNING: oversized config could NOT be backed up; the next save will overwrite it in place");
            }
            return Self::default();
        }
        match std::fs::read_to_string(Self::config_path()) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| {
                // corrupt config: keep a forensic copy instead of silently
                // clobbering it on the next save (finding)
                if !Self::park_broken_config("corrupt") {
                    eprintln!("t2center: WARNING: corrupt config could NOT be backed up; the next save will overwrite it in place");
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
