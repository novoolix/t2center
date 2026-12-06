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
/// Dashboard tile ids the user switched ON in edit mode. Unknown ids
/// are dropped on load. None (missing field on old configs) = the
/// default set, computed from the hardware by the dashboard itself;
/// Some(vec![]) = the user deliberately hid every tile, which must
/// survive restarts exactly like any other selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dash_tiles: Option<Vec<String>>,
/// Dashboard tile order as the user dragged it in the edit mode grid.
/// Same Option semantics as dash_tiles: None = catalogue order,
/// Some(list) = explicit order. Unknown ids are dropped on load, ids
/// the list does not mention are appended in catalogue order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dash_order: Option<Vec<String>>,
/// Written by every save from this version on. A file WITHOUT it came
/// from a release where the tile selection was a plain array: an
/// untouched selection was routinely persisted as [], and there []
/// meant "no choice made yet", not "show nothing". Reading such a
/// file with the new meaning blanks the dashboard on upgrade, so the
/// marker is what tells the two apart.
    #[serde(default, skip_serializing_if = "is_unversioned")]
    pub config_version: u32,
}

const CURRENT_CONFIG_VERSION: u32 = 1;

fn is_unversioned(v: &u32) -> bool {
    *v == 0
}

fn default_ambient_pref() -> bool {
    true
}

// with #[derive(Default)] the Rust default said false while serde
// said true: the oversized/Err load paths (Self::default) silently lost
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
            dash_tiles: None,
            dash_order: None,
            config_version: 0,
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
/// anything: 5 rotation slots, then a timestamp park save never
/// touches the parked name.: the oversized path
/// used to skip ALL of this and the next save clobbered the file.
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
// a failed rename left the broken file in place and
// the NEXT save silently clobbered the forensic original.
// Degrade to copy: if we cannot move it out of the way, at
// least keep a byte copy before any future save overwrites.
                if let Err(e) = std::fs::rename(&p, &bak) {
                    eprintln!("t2center: {reason}-config backup failed: {e}");
// copy FOLLOWS a planted symlink at the
// predictable backup name: rename would atomically
// replace the link itself, copy writes THROUGH it. Only
// fall back to copy when the target is absent or a
// regular file we own (same invariant as everywhere).
// symlink_metadata + separate copy was
// still check-then-act - a symlink planted between them
// gets followed by copy. create_new(O_EXCL)+O_NOFOLLOW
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
// this arm left the just-created
// 0-byte bak file behind on src-open failure: the
// park-slot twin already drop+remove_file'd; burned a
// rotation name with an empty forensic file.
// forensic copy open src: plain File::open BLOCKED forever on a
// FIFO at p (no writer) and FOLLOWED a symlink planted between the
// earlier symlink_metadata guard and this open - the exact blocking
// the regular-file gate above exists to prevent, reintroduced on the
// rename-failure branch. O_NOFOLLOW refuses links at open time,
// O_NONBLOCK makes a FIFO open return immediately; both close the
// check-then-act window because the decision IS the open.
                        let src = match std::fs::OpenOptions::new()
                            .read(true)
                            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                            .open(&p)
                        {
                            Ok(f) if f.metadata().map(|m| m.is_file()).unwrap_or(false) => f,
                            Ok(_) => {
                                drop(dst);
                                let _ = std::fs::remove_file(&bak);
                                eprintln!("t2center: forensic copy refused non-regular source {}", p.display());
                                break;
                            }
                            Err(e) => {
                                drop(dst);
                                let _ = std::fs::remove_file(&bak);
                                eprintln!("t2center: forensic copy open src failed: {e}");
// `continue` retried the SAME
// slot forever: remove_file made bak absent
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
// this path left a 0-byte park file at
// the timestamped name the adjacent src-open arm
// already remove_file'd: empty forensic files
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
// the unconditional break gave up after the
// FIRST slot whose rename+copy both failed, even when
// bak2..bak4 were still free slot-local error: racing or
// planted non-regular bak burned the whole attempt. kept ->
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
// slots are.bak +.bak1..4 = 5
            if i >= 5 {
// all slots full -> park under a timestamp.
// as_secs let two parks in the same second
// collide and rename silently replaced the OLDER forensic
// copy. Nanosecond stamp: collisions effectively impossible.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let park = p.with_file_name(format!("config.json.corrupt.{stamp}"));
                if let Err(e) = std::fs::rename(&p, &park) {
// same copy-fallback rule as the primary slot.
// the primary slot got the atomic
// create_new(O_EXCL)+O_NOFOLLOW fix in, this branch
// was still symlink_metadata + separate copy: the
// exact check-then-act the comment calls a bug.
// and a failed SRC open must not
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
// a failed copy left the
// 0-byte park behind and burned the stamp
// name: mirror the src-open arm's cleanup.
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
// The bool lets the caller shout BEFORE save clobbers in place.
        kept
    }

    pub fn load() -> Self {
// a >2 MiB config.json is junk.
// Treat it exactly like a parse failure: PARK it forensics kept
// next save cannot clobber it, then use the single Default.
// metadata FOLLOWED a planted symlink: a link to
// dev/zero or a fifo passed the size gate (stat size 0) and then
// read_to_string blocked/looped. symlink_metadata + require a
// regular file: a non-regular entry is treated exactly like an
// oversized junk file (parked, Default used), matching the
// diff-wide no-symlink-follow rule.
        if std::fs::symlink_metadata(Self::config_path())
            .map(|m| !m.file_type().is_file() || m.len() > 2_000_000)
            .unwrap_or(false)
        {
// if NOTHING was kept, the next save clobbers
// the original in place: that must not pass silently.
            if !Self::park_broken_config("oversized") {
                eprintln!("t2center: WARNING: oversized config could NOT be backed up; the next save will overwrite it in place");
            }
            return Self::default();
        }
        match std::fs::read_to_string(Self::config_path()) {
            Ok(s) => {
                let mut c: Self = serde_json::from_str(&s).unwrap_or_else(|_| {
// corrupt config: keep a forensic copy instead of silently
// clobbering it on the next save
                    if !Self::park_broken_config("corrupt") {
                        eprintln!("t2center: WARNING: corrupt config could NOT be backed up; the next save will overwrite it in place");
                    }
                    Self::default()
                });
                c.migrate();
                c
            }
            Err(_) => Self::default(),
        }
    }

/// True when the file on disk came from a NEWER release (marker above
/// what this binary knows). Such a file may hold fields this build
/// would drop on rewrite, so the config stays read-only.
    pub fn newer_than_this_build(&self) -> bool {
        self.config_version > CURRENT_CONFIG_VERSION
    }

/// Pre-marker files (config_version 0) persisted an untouched tile
/// selection as [], which back then meant "no choice made". The same
/// value now means "show nothing", so an upgrading user who never
/// edited tiles would wake up to a blank dashboard. Read the old
/// sentinel as no choice, and stamp the marker so the file never
/// needs this again.
    fn migrate(&mut self) {
        if self.config_version != 0 {
            return;
        }
        if self.dash_tiles.as_deref().is_some_and(|v| v.is_empty()) {
            self.dash_tiles = None;
        }
        if self.dash_order.as_deref().is_some_and(|v| v.is_empty()) {
            self.dash_order = None;
        }
        self.config_version = CURRENT_CONFIG_VERSION;
    }

    pub fn save(&self) -> std::io::Result<()> {
// a file written by a newer release may hold fields this build does
// not know; rewriting it (even with the marker re-stamped) would
// silently drop them. Config stays read-only for that file: the save
// is refused, the newer original on disk keeps every field.
        if self.newer_than_this_build() {
            eprintln!("t2center: config.json came from a newer release; refusing to rewrite it");
            return Ok(());
        }
        let dir = Self::config_dir();
        std::fs::create_dir_all(&dir)?;
// every file written here carries the marker: the next load then knows
// the empty-list values in it are deliberate choices, not the old
// "no choice made" sentinel, and a hide-everything selection written
// by this version survives intact.
        let mut out = self.clone();
        out.config_version = CURRENT_CONFIG_VERSION;
        std::fs::write(Self::config_path(), serde_json::to_string_pretty(&out).unwrap())?;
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
            dash_tiles: Some(vec!["temp".into(), "power".into()]),
            dash_order: Some(vec!["power".into(), "temp".into()]),
            config_version: CURRENT_CONFIG_VERSION,
        };
        let s = serde_json::to_string(&c).unwrap();
        let d: AppConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(d.theme, "dark");
        assert_eq!(d.accent, "#ff8800");
        assert_eq!(d.language, "de");
        assert_eq!(d.log_level, "verbose");
        assert_eq!(d.dash_tiles, Some(vec!["temp".to_string(), "power".to_string()]));
        assert_eq!(d.dash_order, Some(vec!["power".to_string(), "temp".to_string()]));
    }

    #[test]
    fn defaults_on_missing_fields() {
        let d: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(d.log_level, "");
        assert_eq!(d.theme, "");
// the pref MUST default to true (GNOME default) or an
// old config.json silently loses the ambient-restore information
        assert!(d.ambient_user_pref);
        assert!(d.dash_tiles.is_none());
        assert!(d.dash_order.is_none());
    }

    #[test]
    fn tile_selection_roundtrip() {
        let d: AppConfig = serde_json::from_str(r#"{"dash_tiles": ["temp","gpu"]}"#).unwrap();
        assert_eq!(d.dash_tiles, Some(vec!["temp".to_string(), "gpu".to_string()]));
        // a hidden-everything selection survives restarts as Some([])
        let e: AppConfig = serde_json::from_str(r#"{"dash_tiles": []}"#).unwrap();
        assert_eq!(e.dash_tiles, Some(Vec::new()));
        // and it serializes back out (not skipped as if unset)
        let s = serde_json::to_string(&e).unwrap();
        assert!(s.contains(r#""dash_tiles":[]"#), "{s}");
        // an unset field is absent from the written file
        // the drag order has the same Option semantics
        let d = AppConfig { dash_order: Some(vec!["batt".into(), "temp".into()]), ..AppConfig::default() };
        let s = serde_json::to_string(&d).unwrap();
        assert!(s.contains(r#""dash_order":["batt","temp"]"#), "{s}");
        let back: AppConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(back.dash_order, Some(vec!["batt".to_string(), "temp".to_string()]));
        // an empty order round-trips too (user moved nothing = valid state)
        let e: AppConfig = serde_json::from_str(r#"{"dash_order": []}"#).unwrap();
        assert_eq!(e.dash_order, Some(Vec::new()));
        let n = AppConfig::default();
        let sn = serde_json::to_string(&n).unwrap();
        assert!(!sn.contains("dash_tiles"), "{sn}");
        assert!(!sn.contains("dash_order"), "{sn}");
        assert!(!sn.contains("config_version"), "{sn}");
    }

    #[test]
    fn pre_marker_empty_tiles_migrate_to_default_set() {
        // old releases persisted an untouched selection as [] and there
        // [] meant "no choice made": such a file must NOT blank the
        // dashboard on upgrade (config_version absent = pre-marker).
        let d: AppConfig = serde_json::from_str(
            r#"{"theme":"dark","dash_tiles":[],"dash_order":[]}"#,
        )
        .unwrap();
        assert_eq!(d.config_version, 0);
        let mut d = d;
        d.migrate();
        assert!(d.dash_tiles.is_none());
        assert!(d.dash_order.is_none());
        assert_eq!(d.config_version, CURRENT_CONFIG_VERSION);
        // a marked file keeps an explicit hide-everything choice
        let e: AppConfig = serde_json::from_str(
            r#"{"config_version":1,"dash_tiles":[],"dash_order":[]}"#,
        )
        .unwrap();
        let mut e = e;
        e.migrate();
        assert_eq!(e.dash_tiles, Some(Vec::new()));
        assert_eq!(e.dash_order, Some(Vec::new()));
    }

    #[test]
    fn newer_config_stays_read_only() {
        // a marker above what this build knows = a newer release wrote
        // the file: migrate must not touch it and the load must flag
        // it so save() refuses the rewrite instead of dropping fields
        // this version does not know about.
        let d: AppConfig = serde_json::from_str(
            r#"{"config_version":9,"dash_tiles":[],"dash_order":["gpu"],"future_field":true}"#,
        )
        .unwrap();
        assert!(d.newer_than_this_build());
        let mut d = d;
        d.migrate();
        assert_eq!(d.config_version, 9);
        assert_eq!(d.dash_tiles, Some(Vec::new()));
        assert_eq!(d.dash_order, Some(vec!["gpu".to_string()]));
        // save() refuses this file, so the on-disk original survives
        let tmp = std::env::temp_dir().join(format!(
            "t2center-newcfg-{}-{}",
            std::process::id(),
            d.config_version
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &tmp);
        let before = r#"{"config_version":9,"future_field":true}"#;
        std::fs::create_dir_all(AppConfig::config_dir()).unwrap();
        std::fs::write(AppConfig::config_path(), before).unwrap();
        let mut c = AppConfig::default();
        c.config_version = 9;
        c.save().unwrap();
        let after = std::fs::read_to_string(AppConfig::config_path()).unwrap();
        assert_eq!(after, before, "newer config must not be rewritten");
        std::env::remove_var("XDG_CONFIG_HOME");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
