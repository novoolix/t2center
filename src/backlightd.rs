//! T2 Center backlight daemon: keyboard-auto-dim + touch-bar dim sync + ALS.
//!
//! Why: the T2 keyboard LED (`:white:kbd_backlight`) has no idle timer in the
//! kernel, while the touch bar does (hid_appletb_kbd autodim/dim_timeout/
//! idle_timeout). This daemon gives the keyboard the same behaviour, keeps the
//! two in sync (same dim time for both), adds "dim to minimum as an
//! announcement, then off" and optionally drives BOTH levels from the T2
//! ambient light sensor (`iio:device0` als).
//!
//! Runs as a systemd system service (root), reads /etc/t2center/backlight.json
//! (written by the app via pkexec helper). Pure std + libc.

use serde::{Deserialize, Serialize};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;

pub const CONFIG_PATH: &str = "/etc/t2center/backlight.json";
/// fixed delay between "dimmed to minimum" (announcement) and full off
pub const OFF_DELAY_S: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct Profile {
    /// 0 = never auto-dim; else seconds of inactivity until DIM to minimum
    pub dim_after: u64,
    /// true = keyboard follows the dim schedule; false = keyboard always on
    pub link_kbd: bool,
    /// follow the ambient light sensor for the brightness LEVEL
    pub als: bool,
    /// manual keyboard level when als is off (0..100 %)
    pub kbd_max: u32,
    /// manual tiny-dfr ActiveBrightness when als is off (0..255)
    pub tb_max: u32,
    /// extra: when the built-in display is DPMS-off, blank bar+keyboard now
    #[serde(default)]
    pub screen_off_blanks: bool,
    /// true = T2 owns the built-in display brightness via ALS (GNOME ambient off)
    #[serde(default)]
    pub als_display: bool,
    /// display ceiling in % of hardware max (20..100)
    #[serde(default = "default_disp_cap")]
    pub disp_cap: u32,
    /// display floor in % of hardware max (0..50)
    #[serde(default = "default_disp_floor")]
    pub disp_floor: u32,
    /// optional night cap in % (0 = disabled)
    #[serde(default)]
    pub night_cap: u32,
    /// night window, local hours [from, to), wraps over midnight
    #[serde(default)]
    pub night_from: u32,
    #[serde(default)]
    pub night_to: u32,
    /// ALS response curve calibration . 0 in any
    /// of the three = use the MBP16,1 built-ins (500/6000/15000). Other T2
    /// models or window-offset sensors can be tuned per profile without a
    /// rebuild; values must satisfy dark < mid < full to take effect.
    #[serde(default)]
    pub als_dark: i64,
    #[serde(default)]
    pub als_mid: i64,
    #[serde(default)]
    pub als_full: i64,
}

fn default_disp_cap() -> u32 {
    100
}
fn default_disp_floor() -> u32 {
    15
}

fn default_profile() -> Profile {
    Profile {
        dim_after: 60,
        link_kbd: true,
        als: false,
        kbd_max: 100,
        tb_max: 128,
        screen_off_blanks: false,
        als_display: false,
        disp_cap: 100,
        disp_floor: 15,
        night_cap: 0,
        night_from: 22,
        night_to: 7,
        als_dark: 0,
        als_mid: 0,
        als_full: 0,
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    #[serde(default = "default_profile")]
    pub ac: Profile,
    #[serde(default = "default_profile")]
    pub battery: Profile,
}

impl Default for Config {
    fn default() -> Self {
        Self { ac: default_profile(), battery: default_profile() }
    }
}

/// Hot-reload variant: a truncated/half-written file must NOT reset the
/// running profile to factory defaults — keep the last good config until a
/// complete one lands the mtime poll can read
/// helper's non-atomic write window).
/// "ac":{},"battery":{}} is an OBJECT and passed the old
/// gate — serde then filled BOTH profiles with factory defaults (dim_after
/// 60, link_kbd true): the very regression the gate exists to prevent.
/// Presence alone is not enough: demand the fields serde has no default for
/// (mirrors the helper JSONCHK schema gate at install time).
pub fn raw_profile_complete(v: &serde_json::Value) -> bool {
    // mere presence was not enough — {"kbd_max":"abc"} passed
    // this gate, then from_value() failed and the boot wait-loop turned into
    // a silent forever-retry. Demand a NON-NEGATIVE INTEGER here, so a type
    // break never even reaches the parser (and the wait loop keeps waiting
    // for a real profile, which the 60-s journal line explains).
    ["ac", "battery"].iter().all(|side| {
        v.get(*side)
            .and_then(|p| p.as_object())
            .map(|o| {
                ["dim_after", "kbd_max", "tb_max"].iter().all(|k| {
                    // kbd_max/tb_max are u32 in the model
                    // oversized value passed this gate, failed serde
                    // AFTERWARDS, and parked the daemon in the boot
                    // wait-loop with a schema-valid-looking file on disk.
                    let v = match o.get(*k).and_then(|n| n.as_u64()) {
                        Some(v) => v,
                        None => return false,
                    };
                    if *k == "dim_after" {
                        return v <= 500_000;
                    }
                    v <= u64::from(u32::MAX)
                })
                // link_kbd/als carry NO serde default in Profile
                // a file without them parses fine here but fails the daemon's
                // serde and parks it in the boot wait-loop behind an
                // "active" unit. All three gates (JSONCHK, config_schema_ok,
                // here) must accept exactly the serde-parsable set.
                // NUMERIC ceilings deliberately differ
                // this gate is a TYPE/COMPLETENESS gate (clamp() is the
                // enforcement authority for wide values); the helper gates
                // are UX gates with the tighter clamp-parity bounds. A value
                // the helpers reject can therefore only reach this gate via a
                // hand-edit, where clamp() still limits what hits sysfs.
                && ["link_kbd", "als"].iter().all(|k| {
                    o.get(*k).and_then(|x| x.as_bool()).is_some()
                })
                // OPTIONAL fields with a serde default must
                // still have the RIGHT TYPE when present — a string in
                // screen_off_blanks or night_from passed this gate, failed
                // serde, and parked the daemon in the boot wait-loop while
                // the helper gates (JSONCHK, config_schema_ok) reject it.
                && ["screen_off_blanks", "als_display"]
                    .iter()
                    .all(|k| match o.get(*k) {
                        None => true,
                        Some(x) => x.is_boolean(),
                    })
                && ["als_dark", "als_mid", "als_full"]
                    .iter()
                    .all(|k| match o.get(*k) {
                        None => true,
                        Some(x) => x.is_i64() && x.as_i64().unwrap_or(0) >= 0,
                    })
                // these optional fields are u32 in the model
                // same serde-after-gate parking bug as the required ones.
                && ["disp_cap", "disp_floor", "night_cap", "night_from", "night_to"]
                    .iter()
                    .all(|k| match o.get(*k) {
                        None => true,
                        Some(x) => matches!(x.as_u64(), Some(v) if v <= u64::from(u32::MAX)),
                    })
            })
            .unwrap_or(false)
    })
}

/// files written before link_kbd/als became serde-required
/// fail ALL three strict gates, so an upgrade silently parked the daemon in
/// the boot wait-loop. Migrate exactly that one legacy shape: both sides
/// with valid ints but the two bools simply absent -> inject the FACTORY
/// values. "both true" contradicted default_profile for als
/// (factory als:false) and would have switched ambient dimming on
/// unasked; git history shows every GUI-written file carried both bools
/// since M15, so this shape only comes from hand-edits — there is no
/// "historical behavior" to inherit and the factory value is the only
/// defensible one. link_kbd stays true (== factory true == the original
/// hard-wired follow-the-dim behaviour). Any other defect still faces the
/// strict gates.
pub fn migrate_legacy_profile(mut v: serde_json::Value) -> serde_json::Value {
    for side in ["ac", "battery"] {
        let o = v.get_mut(side).and_then(|x| x.as_object_mut());
        let Some(o) = o else { continue };
        let ints_ok = ["dim_after", "kbd_max", "tb_max"]
            .iter()
            .all(|k| o.get(*k).and_then(|n| n.as_u64()).is_some());
        let bools_clean = ["link_kbd", "als"].iter().all(|k| {
            matches!(o.get(*k), None | Some(serde_json::Value::Bool(_)))
        });
        if ints_ok && bools_clean {
            // key factory defaults, NOT blanket true
            for (k, v) in [("link_kbd", true), ("als", false)] {
                o.entry(k.to_string()).or_insert(serde_json::Value::Bool(v));
            }
        }
    }
    v
}

/// count double quotes that are neither backslash-escaped
/// nor inside an inline comment (a `#` outside a string ends the line).
fn unescaped_quote_parity(l: &str) -> u32 {
    let mut q = 0u32;
    let mut in_s = false;
    let mut esc = false;
    for c in l.chars() {
        if esc {
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            in_s = !in_s;
            q += 1;
        } else if c == '#' && !in_s {
            break;
        }
    }
    q
}

/// daemon's config reads were the ONE place
/// skipped the file-wide O_NOFOLLOW invariant (sysfs + write paths all use
/// it). Same-directory symlink + writable dir is blocked by the helper's
/// dirs_root_owned gate, but the invariant should hold at the reader too.
/// Single open: O_NOFOLLOW + size cap on the fd (validated bytes == read
/// bytes), same discipline as every other root read here.
pub const CONFIG_MAX_BYTES: u64 = 262_144;
fn read_config_text(path: &str) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    // defense-in-depth: every HELPER write-verb
    // enforces dirs_root_owned (root-owned AND not group/world-writable),
    // but the root daemon read its config with O_NOFOLLOW alone — a
    // world-writable /etc/t2center (package bug, hand-chmod) lets a local
    // user plant a REGULAR backlight.json that O_NOFOLLOW cannot catch, and
    // the daemon would apply it as root. Same invariant, same file shape:
    // refuse while the parent dir is foreign-owned or group/world-writable.
    // Enforced only for the PRIVILEGED reader (geteuid==0, i.e. the daemon):
    // unit tests read via user-owned temp dirs and must keep working.
    if unsafe { libc::geteuid() } == 0 {
        if let Some(dir) = std::path::Path::new(path).parent() {
            let md = std::fs::symlink_metadata(dir).ok()?;
            use std::os::unix::fs::MetadataExt;
            if !md.file_type().is_dir() || md.uid() != 0 || (md.mode() & 0o022) != 0 {
                // silent None made "config dir
                // rejected" indistinguishable from "no config" — the daemon
                // sat idle with zero evidence. Say it.
                eprintln!("t2center-backlightd: config dir {} fails the root-owned/not-writable invariant — config read refused", dir.display());
                return None;
            }
        }
    }
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let len = f.metadata().ok()?.len();
    if len > CONFIG_MAX_BYTES {
        return None;
    }
    // metadata said small, but the file could grow
    // between stat and read (sysfs/inotify-adjacent writes). Cap the READ
    // itself and re-verify the actually-read length — "validated bytes ==
    // read bytes", the rule every helper validator already follows.
    let mut s = String::new();
    let read_ok = std::io::Read::read_to_string(
        &mut std::io::Read::take(&f, CONFIG_MAX_BYTES + 1),
        &mut s,
    );
    match read_ok {
        Ok(_) if (s.len() as u64) <= CONFIG_MAX_BYTES => Some(s),
        _ => None,
    }
}

pub fn reload_config(path: &str, cur: &Config) -> Config {
    // boot wait-loop demands BOTH profile objects
    // raw JSON; hot reload used to accept {} / {"ac":{...}} and serde filled
    // the gap with aggressive Config::default() — same hole, one tick later.
    // Anything incomplete keeps the last known good config.
    match read_config_text(path) {
        Some(s) => serde_json::from_str::<serde_json::Value>(&s)
            .ok()
            // hot reload was the last gate without the legacy
            // migration. A pre-0.7.4 file boots fine and passes the helper
            // gate, but any mtime touch made reload silently REFUSE it and
            // freeze the stale in-memory config until a full restart.
            .map(migrate_legacy_profile)
            .filter(|v| raw_profile_complete(v))
            .and_then(|v| serde_json::from_value::<Config>(v).ok())
            .map(clamp)
            .unwrap_or_else(|| cur.clone()),
        None => cur.clone(),
    }
}

/// Root daemon trust boundary: whatever ends up in the JSON gets hard
/// clamped before it can reach sysfs or the tiny-dfr config pool
/// review — JSON syntax was validated, value ranges were not).
pub fn clamp(mut c: Config) -> Config {
    for p in [&mut c.ac, &mut c.battery] {
        p.kbd_max = p.kbd_max.min(100);
        p.tb_max = p.tb_max.min(255);
        p.dim_after = p.dim_after.min(3600);
        p.disp_cap = p.disp_cap.clamp(20, 100);
        p.disp_floor = p.disp_floor.min(50);
        // floor above the cap silently made
        // floor the effective cap — keep the ordering the UI assumes.
        p.disp_floor = p.disp_floor.min(p.disp_cap);
        p.night_cap = p.night_cap.min(100);
        p.night_from = p.night_from.min(23);
        p.night_to = p.night_to.min(23);
        // als_* were the last unbounded ints in the trust
        // boundary — 1e6 is ~30x the brightest reading this IIO channel has
        // ever produced (~34k on this box).
        p.als_dark = p.als_dark.clamp(0, 1_000_000);
        p.als_mid = p.als_mid.clamp(0, 1_000_000);
        p.als_full = p.als_full.clamp(0, 1_000_000);
    }
    c
}

/// ambient-light scale 0.2..1.0 (calibrated on this MacBookPro16,1:
/// dark ≈0-300, screen-only ≈5k, lit room ≈12k, bright ≈34k)
/// `als_scale` response curve: (dark, mid, full) in raw iio units; a 0 or
/// unordered triple falls back to the MBP16,1 built-ins .
pub fn als_curve(prof: &Profile) -> (i64, i64, i64) {
    let (d, m, f) = (prof.als_dark, prof.als_mid, prof.als_full);
    if d > 0 && m > d && f > m {
        (d, m, f)
    } else {
        (500, 6000, 15000)
    }
}

pub fn als_scale_curve(raw: i64, dark: i64, mid: i64, full: i64) -> f64 {
    if raw <= dark {
        0.2
    } else if raw >= full {
        1.0
    } else if raw <= mid {
        0.2 + 0.3 * (raw - dark) as f64 / (mid - dark) as f64
    } else {
        0.5 + 0.5 * (raw - mid) as f64 / (full - mid) as f64
    }
}

pub fn als_scale(raw: i64) -> f64 {
    als_scale_curve(raw, 500, 6000, 15000)
}

/// keyboard level given state: idle phase (0 active, 1 dimmed, 2 off) and scale
/// hardware ceiling of the keyboard LED; read once at daemon start,
/// 14660 is only the MacBookPro16,1 fallback (multi-model M17)
// 0 = not read yet LED node may not have enumerated when
// the daemon starts at boot); the MBP16,1 value is only the fallback
static KBD_HW_MAX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn kbd_hw_max() -> u64 {
    let v = KBD_HW_MAX.load(std::sync::atomic::Ordering::Relaxed);
    if v == 0 {
        14660
    } else {
        v
    }
}

pub fn init_kbd_hw_max() {
    if let Some(m) = read_sys("/sys/class/leds/:white:kbd_backlight/max_brightness") {
        if m > 0 {
            KBD_HW_MAX.store(m as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

pub fn kbd_level(max_pct: u32, scale: f64, phase: u8) -> u32 {
    let max = (max_pct.min(100) as f64 / 100.0 * kbd_hw_max() as f64) as u32;
    if max == 0 {
        return 0; // user said 0%: the dim announcement must not light it up
    }
    match phase {
        0 => (max as f64 * scale) as u32,
        // announcement floor must never be BRIGHTER than the active level
        // 300 "announcement minimum" was tuned
        // MBP16,1 ceiling of 14660 (~2 %). On a panel with a small real
        // max_brightness it was a huge fraction — scale it with the true
        // hardware ceiling instead (still >=3 so it never dies fully).
        1 => (max as f64 * scale * 0.2)
            .max((kbd_hw_max() as f64 * 0.02).max(3.0))
            .min(max as f64 * scale) as u32,
        _ => 0,
    }
}

// ---------- tiny evdev reader (no deps) ----------
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Ev {
    _tv: [i64; 2],
    _type: u16,
    code: u16,
    value: i32,
}

// mirrors the kernel input_event ONLY on 64-bit
// 32-bit build timeval shrinks to 8 bytes and every evdev read would
// misparse silently. Fail at compile time instead.
const _: () = assert!(
    std::mem::size_of::<Ev>() == std::mem::size_of::<libc::input_event>(),
    "Ev must match the kernel input_event layout of THIS target");

fn open_evdev(p: &str) -> Option<OwnedFd> {
    use std::fs::File;
    use std::os::fd::IntoRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        // daemon spawns systemctl apply_tb_level
        // tiny-dfr restart); without O_CLOEXEC evdev fds leak into kids.
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(p)
        .ok()
        .map(|f: File| unsafe { OwnedFd::from_raw_fd(f.into_raw_fd()) })
}

struct InputWatcher {
    paths: Vec<PathBuf>,
    fds: Vec<(PathBuf, OwnedFd)>,
    last_event: std::time::Instant,
    last_scan: std::time::Instant,
}

fn candidate_paths() -> Vec<PathBuf> {
    // Model-independent (CLI finding): the by-id symlinks carry
    // the USB product string, identical across all T2 MacBook Pro models.
    let mut v: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/dev/input/by-id") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.contains("Apple_Internal_Keyboard")
                && (name.ends_with("-event-kbd") || name.ends_with("-event-mouse"))
            {
                if let Ok(t) = std::fs::canonicalize(e.path()) {
                    v.push(t);
                }
            }
        }
    }
    if !v.is_empty() {
        return v;
    }
    // fallback: this 16,1's by-path topology (older kernels without by-id)
    for link in [
        "/dev/input/by-path/pci-0000:04:00.1-usb-0:5:1.1-event-kbd",
        "/dev/input/by-path/pci-0000:04:00.1-usb-0:5:1.2-event-mouse",
    ] {
        if let Ok(t) = std::fs::canonicalize(link) {
            v.push(t);
        }
    }
    v
}

impl InputWatcher {
    fn new() -> Self {
        Self {
            paths: candidate_paths(),
            fds: Vec::new(),
            last_event: std::time::Instant::now(),
            last_scan: std::time::Instant::now(),
        }
    }

    /// returns true if any activity happened since the last call
    fn poll(&mut self) -> bool {
        // (re)open missing fds; drop fds whose device disappeared, and reset
        // the idle clock on (re)open so a re-enumerated keyboard is not
        // instantly treated as idle (finding).
        // by-id scan+canonicalize at most every 5 s: static after boot,
        // loop runs every 100 ms (perf)
        if self.last_scan.elapsed().as_secs() >= 5 {
            self.paths = candidate_paths();
            self.last_scan = std::time::Instant::now();
        }
        // ): a transient empty udev window (device
        // re-enumeration) made candidate_paths() return nothing for one scan
        // and retain closed EVERY open keyboard fd; open failures leave no fd
        // entry, so the next non-empty scan could not resurrect them via the
        // push path either — idle detection silently died until the manual
        // 30 s re-init. Keep fds through an EMPTY scan; they are dropped by
        // the next non-empty scan that genuinely lacks the device.
        if !self.paths.is_empty() {
            self.fds.retain(|(p, _)| self.paths.iter().any(|q| q == p));
        }
        for p in &self.paths {
            if !self.fds.iter().any(|(q, _)| q == p) {
                if let Some(fd) = open_evdev(p.to_str().unwrap_or("")) {
                    self.fds.push((p.clone(), fd));
                    self.last_event = std::time::Instant::now();
                }
            }
        }
        let mut activity = false;
        for (_, fd) in &self.fds {
            let pfd = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let mut arr = [pfd];
            let rc = unsafe { libc::poll(arr.as_mut_ptr(), 1, 0) };
            if rc <= 0 {
                continue;
            }
            // drain (bounded so a flood cannot stall the loop)
            for _ in 0..64 {
                let mut ev = Ev::default();
                let n = unsafe {
                    libc::read(
                        fd.as_raw_fd(),
                        &mut ev as *mut Ev as *mut libc::c_void,
                        std::mem::size_of::<Ev>(),
                    )
                };
                if n != std::mem::size_of::<Ev>() as isize {
                    break;
                }
                // EV_KEY (1) or EV_ABS (3) with a change = activity
                if (ev._type == 1 || ev._type == 3) && ev.value != 2 {
                    activity = true;
                }
            }
        }
        if activity {
            self.last_event = std::time::Instant::now();
        }
        activity
    }

    fn idle_secs(&self) -> u64 {
        self.last_event.elapsed().as_secs()
    }
}

// ---------- sysfs helpers ----------
fn write_sys(path: &str, val: &str) {
    // errors used to vanish entirely, so "applied/active"
    // the UI could not be distinguished from a wedged I2C write when
    // debugging. Every stateful write path already read-verifies (gmux via
    // set_gmux return, LEDs via read_sys, TB level via current_tiny_state),
    // so the state machine does not depend on this — but the journal now
    // SEES the failure instead of pretending success.
    // every other root write in this codebase refuses
    // symlinks; this was the one exception. O_NOFOLLOW on the sysfs paths
    // costs nothing and closes the last inconsistent write path.
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(mut f) => {
            use std::io::Write;
            if let Err(e) = f.write_all(val.as_bytes()).and_then(|_| f.flush()) {
                eprintln!("t2center-backlightd: sysfs write failed {path}={val}: {e}");
            }
        }
        Err(e) => eprintln!("t2center-backlightd: sysfs open failed {path}: {e}"),
    }
}

fn read_sys(path: &str) -> Option<i64> {
    // in HEAD: read_sys was the only root
    // read path left on plain fs::read_to_string while every other read in
    // this file uses O_NOFOLLOW (read_config_text, sysfs writers' readback).
    // sysfs itself is not user-writable, so this is defence-in-depth for the
    // file-wide invariant, not an exploitable hole. Small take-cap: sysfs
    // scalars are tiny; the cap doubles as a read-bound (same "validated
    // bytes" discipline as read_config_text).
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let mut s = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(&f, 64), &mut s).ok()?;
    s.trim().parse().ok()
}

/// hardcoded to macsmc-ac and failed OPEN
/// "on AC" on any read error -> the battery profile could be silently
/// ignored forever. Discover the supply like the ALS node does, and on a
/// transient read failure keep the LAST known state instead of guessing.
/// old OnceLock pinned the FALLBACK path for the whole
/// session whenever the T2 power node had not enumerated at first tick —
/// same boot-race class already fixed for kbd_hw_max
/// TB baseline . Pin ONLY on a successful discovery; until then
/// caller retries every tick.
fn ac_source_fresh() -> Option<String> {
    if std::path::Path::new("/sys/class/power_supply/macsmc-ac/online").exists() {
        return Some("/sys/class/power_supply/macsmc-ac/online".to_string());
    }
    if let Ok(rd) = std::fs::read_dir("/sys/class/power_supply") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let p = e.path().join("online");
            // bare "ac" substring also matches names
            // acpi-battery, pinning the bright AC profile on battery power.
            // Word-boundary match + explicit battery exclusion.
            let words: Vec<&str> = name.split(|c: char| !c.is_ascii_alphanumeric()).collect();
            let acish = (words.iter().any(|w| *w == "ac" || *w == "adapter" || *w == "charger")
                || name.ends_with("-ac"))
                && !name.contains("battery");
            if acish && p.exists() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

static AC_SRC: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn ac_source() -> Option<&'static str> {
    if let Some(s) = AC_SRC.get() {
        return Some(s.as_str());
    }
    // node was missing this ran EVERY 100 ms control
    // tick — read_dir("/sys/class/power_supply") + per-entry exists() at
    // ~10x/s for the whole boot. Same retry discipline as every other
    // re-probe in this file: at most one scan per 5 s.
    // used UNIX_EPOCH wall-clock seconds — after
    // backward NTP step (fast-forward RTC at boot, timesyncd steps back)
    // prev sat ahead of `now` for the whole step and NO re-scan could ever
    // fire: the 60-s fallback pinned AC profile on battery for hours.
    // Monotonic Instant (thread_local: ac_source is only ever called from
    // the control loop thread, same discipline as the screen_on() cache).
    thread_local! {
        static NEXT_SCAN: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    }
    let due = NEXT_SCAN.with(|c| match c.get() {
        None => true,
        Some(t) => t.elapsed() >= std::time::Duration::from_secs(5),
    });
    if due {
        NEXT_SCAN.with(|c| c.set(Some(std::time::Instant::now())));
        if let Some(found) = ac_source_fresh() {
            let _ = AC_SRC.set(found);
            return AC_SRC.get().map(|s| s.as_str());
        }
    }
    None
}

/// Some = proven state (or last known after a transient); None = UNPROVEN
/// attempts. unwrap_or(true) made "unknown"
/// mean AC -> a battery user ran the bright AC profile until the first
/// successful read, potentially forever if the node never enumerated.
fn ac_online(last: &mut Option<bool>) -> Option<bool> {
    match ac_source() {
        Some(src) => match std::fs::read_to_string(src)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
        {
            Some(v) => {
                *last = Some(v == 1);
                Some(v == 1)
            }
            // I2C transient must not flip the active profile.
            // unknown state falls back to last known but STAYS
            // unknown, so the next tick retries.
            None => *last,
        },
        // no power node at all yet: retry discovery (bounded by the caller).
        None => *last,
    }
}

/// built-in panel DPMS state: any eDP connector "On" counts as screen on
/// (both muxed GPUs expose an eDP connector; only the active one is On).
/// runs on every 100 ms tick twice: main loop
/// display_tick) and read_dir(/sys/class/drm) churned a real syscall storm
/// for zero benefit — DPMS flips at most every few seconds. Value cached
/// for 1 s; the daemon loop is single-threaded so a plain Cell fits.
fn screen_on() -> bool {
    use std::cell::RefCell;
    use std::time::Instant;
    thread_local! {
        static CACHE: RefCell<(Instant, bool)> = RefCell::new((
            // far in the past: first call always computes
            Instant::now().checked_sub(std::time::Duration::from_secs(60)).unwrap_or_else(Instant::now),
            true,
        ));
    }
    CACHE.with(|c| {
        let (t, v) = c.borrow().clone();
        if t.elapsed() < std::time::Duration::from_secs(1) {
            return v;
        }
        let mut seen = false;
        let mut on = false;
        if let Ok(rd) = std::fs::read_dir("/sys/class/drm") {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !name.contains("eDP") {
                    continue;
                }
                if let Ok(s) = std::fs::read_to_string(format!("/sys/class/drm/{name}/dpms")) {
                    seen = true;
                    if s.trim() == "On" {
                        on = true;
                        break;
                    }
                }
            }
        }
        // no connector found: assume on (never blank blindly)
        let v = if seen { on } else { true };
        *c.borrow_mut() = (Instant::now(), v);
        v
    })
}

pub const ALS_PATH: &str = "/sys/bus/iio/devices/iio:device0/in_illuminance_raw";

/// discover the illuminance attribute like hwprobe does
// hardcoding iio:device0 silently pins ALS to full brightness on models
// where the sensor sits on another device index.
fn als_source() -> Option<&'static str> {
    // same boot-race class as ac_source — the IIO node can
    // enumerate late; pinning the ALS_PATH fallback in a OnceLock then lasted
    // the whole session (ALS dead forever). Pin only on real discovery.
    static ALS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(s) = ALS.get() {
        return Some(s.as_str());
    }
    if let Ok(rd) = std::fs::read_dir("/sys/bus/iio/devices") {
        // helper's status verb picks the ALS
        // name-first (als / als-* / *light* + any-illuminance fallback),
        // this loop took the FIRST in_illuminance_raw in readdir order.
        // On a multi-sensor kernel the helper showed one device's lux and
        // the daemon regulated off another. Same priority here: name match
        // wins, any-device stays the fallback (dir order only as last tie).
        let mut fallback: Option<String> = None;
        for e in rd.flatten() {
            let p = e.path().join("in_illuminance_raw");
            if !p.exists() {
                continue;
            }
            let name = std::fs::read_to_string(e.path().join("name"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let named = name == "als"
                || name.starts_with("als-")
                || name.contains("light");
            if named {
                let _ = ALS.set(p.to_string_lossy().into_owned());
                return ALS.get().map(|s| s.as_str());
            }
            if fallback.is_none() {
                fallback = Some(p.to_string_lossy().into_owned());
            }
        }
        if let Some(f) = fallback {
            let _ = ALS.set(f);
            return ALS.get().map(|s| s.as_str());
        }
    }
    // nothing found yet: retry on the next tick; the caller skips the sample
    // while None (read_sys on a missing path yields nothing anyway)
    None
}

/// median of the last <=5 samples: the sensor glitches (TV in view, hand in
/// front). One sample per ALS tick, NO sleeping — the old 5x60 ms burst
/// blocked the 100 ms control loop and delayed keyboard wake up to ~360 ms
pub fn als_median(samples: &[i64]) -> Option<i64> {
    if samples.is_empty() {
        return None;
    }
    let mut s = samples.to_vec();
    s.sort();
    Some(s[s.len() / 2])
}

// ---------- built-in display ALS (gmux_backlight) ----------
pub const GMUX_PATH: &str = "/sys/class/backlight/gmux_backlight/brightness";

// old gmux_max fallback (unwrap_or 65535) is GONE
// display_tick holds the tick instead of writing against a pseudo-max.

/// local wall-clock hour (0..23)
fn local_hour() -> u32 {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm = std::mem::zeroed::<libc::tm>();
        libc::localtime_r(&t, &mut tm);
        tm.tm_hour as u32
    }
}

/// night window test, wraps over midnight when from > to
pub fn in_night(h: u32, from: u32, to: u32) -> bool {
    if from == to {
        // UI has two free 0-23 dropdowns and same-hour means "no window" to
        // every user; a silent 24 h cap is the worse failure. night_cap=0
        // remains the explicit off.
        false
    } else if from < to {
        h >= from && h < to
    } else {
        h >= from || h < to
    }
}

/// desired display level in % (floor..cap, cap may drop to night_cap)
pub fn display_target_pct(scale: f64, prof: &Profile, h: u32) -> f64 {
    let mut floor = (prof.disp_floor as f64 / 100.0).clamp(0.0, 0.5);
    let mut cap = (prof.disp_cap as f64 / 100.0).clamp(0.2, 1.0);
    if prof.night_cap > 0 && in_night(h, prof.night_from, prof.night_to) {
        // clamp caps night_cap at every config input, but
        // this function must not trust its caller — re-clamp locally.
        cap = cap.min((prof.night_cap.min(100)) as f64 / 100.0);
        // inside the night window the floor must not silently
        // undo an explicit night cap (night_cap=5 + floor=15 -> stayed 15 %).
        if floor > cap {
            floor = cap;
        }
    }
    if cap < floor {
        cap = floor;
    }
    (floor + (cap - floor) * scale).clamp(0.0, cap)
}

struct DisplayCtl {
    /// what we last wrote (for external-write/override detection)
    last_written: i64,
    max_cache: i64,
    /// paused until (manual F1/F2 detected): hand control back for a while
    paused_until: Option<std::time::Instant>,
    // distance from the target after LAST write. A ramp
    // keeps shrinking this distance is IN FLIGHT, not wedged.
    last_want: i64,
    /// DPMS was off last tick
    was_off: bool,
}

/// Time-sliced ramp the control loop must never park longer
/// than its own tick. One call spends at most 8 steps (~80 ms); a target
/// still far away is picked up by the NEXT tick (display_tick re-enters with
/// `seen` = what we just wrote, so the ramp simply continues). The old 40
/// steps x 10 ms = 400 ms block delayed keyboard-wake detection 4x past the
/// documented <=0.2 s promise.
/// Returns (what sysfs holds now, stalled): stalled=true means the value is
/// NOT moving toward the target (wedged I2C / write-gated driver) and the
/// caller must back off, not keep trying.
fn set_gmux(v: i64) -> (i64, bool) {
    let step = 2000i64;
    let mut x = match read_sys(GMUX_PATH) {
        Some(x) => x,
        // read failed (transient I2C): still push the target once instead of
        // silently skipping the write (review finding), but report back
        // what sysfs actually holds so the caller can detect a wedge .
        // FAILED follow-up read must not echo the target
        // that faked success and hid a wedged gmux forever
        None => {
            write_sys(GMUX_PATH, &v.to_string());
            return (read_sys(GMUX_PATH).unwrap_or(i64::MIN), true);
        }
    };
    // bounded per-tick ramp: if the write never sticks (locked brightness,
    // wedged I2C give up after ~8 steps instead of spinning
    // resume next tick when the value IS moving
    let mut steps = 0u32;
    let start_x = x;
    while x != v && steps < 8 {
        steps += 1;
        let d = if x < v { step.min(v - x) } else { step.min(x - v) };
        x = if x < v { x + d } else { x - d };
        write_sys(GMUX_PATH, &x.to_string());
        // pi/ this runs in the control loop — 25 ms x 40 stalled
        // key-wake ~1 s; 10 ms keeps the fade smooth and the stall bounded
        std::thread::sleep(std::time::Duration::from_millis(10));
        // few steps check whether ANYTHING moved
        // a write-gated or wedged gmux otherwise burns all its steps + sleeps
        if steps == 3 {
            if read_sys(GMUX_PATH).unwrap_or(start_x) == start_x {
                // stalled: report the real value and let the caller back off
                return (read_sys(GMUX_PATH).unwrap_or(x), true);
            }
        }
    }
    // report what sysfs actually holds now caller must not treat
    // ineffective write as a user override); stalled=false also covers "budget
    // exhausted while moving" — next tick finishes the ramp
    (read_sys(GMUX_PATH).unwrap_or(x), false)
}

fn display_tick(prof: &Profile, scale: f64, dc: &mut DisplayCtl, kbd_ramped: bool) {
    if !prof.als_display {
        return;
    }
    // one state-carrying ramp per 100 ms tick (see set_kbd_led)
    if kbd_ramped {
        return;
    }
    if !std::path::Path::new(GMUX_PATH).exists() {
        // no gmux backlight here (or not ready yet): gmux_max()'s 65535
        // fallback must not make us write against a nonexistent path
        return;
    }
    let off = !screen_on();
    if off {
        // never write while the panel is DPMS-off; remember to reapply on wake
        dc.was_off = true;
        return;
    }
    let woke = std::mem::replace(&mut dc.was_off, false);
    // transient I2C read failure must not mix the 65535
    // pseudo-max with a real brightness — keep the last known max
    let max = match read_sys("/sys/class/backlight/gmux_backlight/max_brightness") {
        Some(m) => {
            dc.max_cache = m;
            m
        }
        None if dc.max_cache > 0 => dc.max_cache,
        // cold-start transient I2C failure used to fall
        // back to gmux_max()'s 65535 pseudo-max — the exact full-blast-on-
        // unknown-scale failure the touch-bar side forbids (tb_max_cached).
        // Hold this tick instead: the loop retries in 100 ms and a real read
        // fills max_cache before anything is ever written against a guess.
        None => return,
    };
    let seen = read_sys(GMUX_PATH).unwrap_or(dc.last_written);
    // someone else wrote brightness (F1/F2, slider): pause ALS takeover.
    // delta that appeared across DPMS off (driver quirk;)
    // is NOT a user override: re-sync on the wake tick instead of pausing.
    let thr = (max as f64 * 0.01) as i64;
    if woke {
        dc.last_written = seen;
    } else if dc.last_written != i64::MIN && (seen - dc.last_written).abs() > thr {
        dc.paused_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(900));
        dc.last_written = seen;
        return;
    }
    if let Some(u) = dc.paused_until {
        // pause is absolute: waking the panel must not revoke the documented
        // 15-min hand-back to manual control
        if std::time::Instant::now() < u {
            return;
        }
        dc.paused_until = None;
    }
    let want_pct = display_target_pct(scale, prof, local_hour());
    let want = (want_pct * max as f64) as i64;
    // deadband: don't chase tiny differences (visible flicker / I2C churn)
    // i128 deltas so the i64,MIN failure sentinel cannot
    // overflow in debug builds
    if (want as i128 - seen as i128).unsigned_abs() < (max as f64 * 0.03) as u128 && !woke {
        return;
    }
    let (after, stalled) = set_gmux(want);
    // do not store the i64,MIN read-failure sentinel as if
    // were a real sysfs value — keep the last trusted one so the dead-band
    // comparison stays meaningful (the stalled back-off covers the wedge).
    if after != i64::MIN {
        dc.last_written = after;
    }
    // old absolute 30%-distance gate paused a ramp
    // still making progress — 30 s freeze per 8-step segment, minutes for a
    // big jump, contradicting set_gmux's "budget exhausted while moving —
    // next tick finishes the ramp". Wedge = our value did NOT move toward
    // the target since the previous tick (locked driver, wedged I2C).
    // last_want == MIN is the FIRST tick: no baseline yet, so "no progress"
    // cannot be claimed — a mid-ramp return there must NOT pause.
    let progress = dc.last_want == i64::MIN
        || (after as i128 - want as i128).unsigned_abs()
            < (dc.last_want as i128 - want as i128).unsigned_abs();
    // Ehrenmann: after a failed sysfs read `after`
    // i64::MIN sentinel; storing it looked like "first tick" and re-armed
    // the exempt rule every round, disabling no-progress wedge detection.
    // Keep the last real baseline instead (the stalled leg still covers it).
    if after != i64::MIN {
        dc.last_want = after;
    }
    if stalled || (!progress && after != want) {
        // our write never took effect (locked driver, wedged I2C): track the
        // real value and back off 30 s — never claim a user override that
        // never happened, never hot-loop the retry .
        // time-sliced ramp a mid-ramp return is NORMAL
        // only far from the target; the old 3 % gate would have mistaken a
        // ramp still in flight for a wedge. 30 % = genuinely not moving.
        dc.paused_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
    }
}

// unreadable max_brightness wedged I2C — the exact
// scenario the rest of this file handles with keep-last-known) used to
// clamp the bar restore to a hardcoded 2 (~off). Cache like DisplayCtl.
static TB_MAX_CACHE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
fn tb_max_cached() -> i64 {
    use std::sync::atomic::Ordering;
    match read_sys("/sys/class/backlight/appletb_backlight/max_brightness") {
        Some(m) if m > 0 => {
            TB_MAX_CACHE.store(m, Ordering::Relaxed);
            m
        }
        _ => {
            // claiming "clamped by the kernel" — LIVE on this very box
            // max_brightness is 2 and the sysfs parser CLAMPS WRITES, so
            // 255 was a full-blast write, worse than the 2 it replaced.
            // Read the node again at use time (this fn already does); on a
            // transient failure fall back to the cache, cold to 2 (dim is
            // recoverable, full-blast on unknown scale is not).
            let c = TB_MAX_CACHE.load(Ordering::Relaxed);
            if c > 0 { c } else { 2 }
        }
    }
}

// missing LED node used to hit the blind write below
// every 100 ms tick -> open-failed ~10x/second into journald forever.
// Back off 10 s per failure; the boot-race class still recovers.
// moved to module scope — the keystroke-WAKE path had
// one stateful write bypassing this backoff (wedged node = unverified
// write per keystroke). Wake now consults AND arms it after a failed
// readback.
// display (DisplayCtl,paused_until) and the touch
// bar (apply_tb_level reverify) both protect against manual/external writes;
// the kbd LED had no such guard — an F-key dimmed level was ramped back to
// profile within ~100 ms. Node reads a value we did NOT last write => manual
// change: pause profile normalization for 30 s (same shape as the display rule).
static KBD_LAST_WRITTEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
static KBD_EXTERNAL_UNTIL: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
static KBD_NODE_BACKOFF: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

fn set_kbd_led(v: u32) -> bool {
    // returns true if this call consumed the bounded
    // write-ramp (up to 20x5 ms of blocking sleep). The caller chain feeds
    // that into display_tick so the gmux ramp (up to 8x10 ms) yields the
    // same 100 ms tick — both ramps in one tick starve the evdev poll and
    // push the documented <=0.2 s key-wake past its budget.
    const P: &str = "/sys/class/leds/:white:kbd_backlight/brightness";
    // consult the armed backoff BEFORE branching. A node
    // READABLE but write-gated cleared the backoff at the top of the
    // readable branch on every tick, only to re-arm at the wedge break —
    // the exact ~30-writes-per-second spin this backoff exists to stop.
    // Armed = no writes on ANY path for 10 s.
    if let Some(t) = *KBD_NODE_BACKOFF.lock().unwrap_or_else(|p| p.into_inner()) {
        if t.elapsed() < std::time::Duration::from_secs(10) {
            return false;
        }
    }
    if let Some(cur) = read_sys(P) {
        let cur = cur as u32;
        // external-write detection u32,MAX = we never
        // wrote, no baseline to compare against yet).
        {
            let mut ext = KBD_EXTERNAL_UNTIL.lock().unwrap_or_else(|p| p.into_inner());
            let last = KBD_LAST_WRITTEN.load(std::sync::atomic::Ordering::Relaxed);
            if last != u32::MAX && last != cur {
                *ext = Some(std::time::Instant::now());
                KBD_LAST_WRITTEN.store(cur, std::sync::atomic::Ordering::Relaxed);
                return false;
            }
            if let Some(u) = *ext {
                if u.elapsed() < std::time::Duration::from_secs(30) {
                    return false;
                }
                *ext = None;
            }
        }
        if cur == v {
            // healthy node already at target: an expired backoff is done
            *KBD_NODE_BACKOFF.lock().unwrap_or_else(|p| p.into_inner()) = None;
            KBD_LAST_WRITTEN.store(cur, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        // ramp gently (max ~0.3 s) so changes are not a hard flicker;
        // bounded: a wedged/locked LED must not spin the loop
        // halve dwell and double step — the ramp stays smooth
        // but the worst-case block of the 100 ms control loop drops to 100 ms
        let step = 3000u32;
        let mut x = cur;
        let mut steps = 0u32;
        let mut wedged = false;
        while x != v && steps < 20 {
            steps += 1;
            let d = if x < v { step.min(v - x) } else { step.min(x - v) };
            x = if x < v { x + d } else { x - d };
            write_sys(P, &x.to_string());
            // 30 ms x 20 stalled key-wake ~0.6 s in the loop
            std::thread::sleep(std::time::Duration::from_millis(5));
            // mirror set_gmux's early abort — a wedged
            // LED burned all 20 steps (~200 ms) at every phase change
            if steps == 3 && read_sys(P).map(|x| x as u32).unwrap_or(cur) == cur {
                // remember WHY the ramp ended — a wedged LED
                // gets no unconditional follow-up write (that was the last
                // un-backed-off write on this path).
                // arm the 10 s backoff HERE too — without
                // next 100 ms tick re-ran the whole ramp ~30x/s against a
                // stuck LED, the exact spurious-write class the backoff
                // exists to stop.
                wedged = true;
                *KBD_NODE_BACKOFF.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
                break;
            }
        }
        if x != v && !wedged {
            write_sys(P, &v.to_string());
            // state-carrying root write
            // without read-verify — the project rule (set_gmux, set_tb_idle,
            // stop path) is "the read is the authority". On mismatch the
            // LED is write-gated or wedged late: back off like a failed
            // node probe instead of believing success.
            if read_sys(P).map(|r| r as u32) != Some(v) {
                *KBD_NODE_BACKOFF.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
            }
        }
        // remember what we last commanded x on a wedged
        // ramp, v otherwise) so the NEXT tick can tell our value from a
        // manual F-key write.
        // // storing x on a wedge LOOKS like it arms
        // external detector against our own failed write — but wedging arms
        // KBD_NODE_BACKOFF (10 s) at the break, and the backoff is consulted
        // BEFORE this branch, so the x-vs-cur mismatch is never read while
        // it would misfire. After 10 s one classified tick costs one
        // external-pause and re-baselines to cur; the backoff then re-arms
        // on the next ramp attempt. No unbounded spin: never >1 write per
        // 10 s against a stuck node. Documented, behaviour kept.
        steps > 0
    } else {
        // unreadable node: no baseline for external-write detection
        KBD_LAST_WRITTEN.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        let mut back = KBD_NODE_BACKOFF.lock().unwrap_or_else(|p| p.into_inner());
        match *back {
            Some(t) if t.elapsed() < std::time::Duration::from_secs(10) => {}
            _ => {
                // one honest probe per 10 s, not ten per second
                write_sys(P, &v.to_string());
                *back = Some(std::time::Instant::now());
            }
        }
        false
    }
}

/// sync the kernel touch-bar idle params (hid_appletb_kbd) with our schedule
fn set_tb_idle(dim_after: u64, last: &mut (u64, bool), skip_until: &mut Option<std::time::Instant>) {
    // unreadable module param (kernel without the driver)
    // made ok_ad false forever -> 30 sysfs open/write/read per second;
    // back off a full minute on any unreadable readback
    if let Some(t) = *skip_until {
        if std::time::Instant::now() < t {
            return;
        }
        *skip_until = None;
    }
    // touch-bar dim/off are kernel-owned; mirror our dim schedule onto them.
    // dim_after=0 -> disable kernel autodim entirely (bar stays on).
    // cap AT THE WRITE PATH (helper UX bound 3600), so no
    // future un-clamped load path can pump a huge idle_timeout into a root
    // sysfs param even if clamp() discipline slips elsewhere.
    let dim_after = dim_after.min(3600);
    let want = (dim_after, dim_after != 0);
    if *last == want {
        return;
    }
    write_sys("/sys/module/hid_appletb_kbd/parameters/autodim", if want.1 { "Y" } else { "N" });
    if dim_after > 0 {
        write_sys("/sys/module/hid_appletb_kbd/parameters/dim_timeout", &dim_after.to_string());
        write_sys(
            "/sys/module/hid_appletb_kbd/parameters/idle_timeout",
            &(dim_after + OFF_DELAY_S).to_string(),
        );
    }
    // remember the state once the kernel actually accepted
    // it; a rejected write must not pin `last` and hide the failure forever
    let ok_ad = std::fs::read_to_string("/sys/module/hid_appletb_kbd/parameters/autodim")
        .map(|s| s.trim().eq_ignore_ascii_case(if want.1 { "Y" } else { "N" }))
        .unwrap_or(false);
    let ok_t = dim_after == 0
        || (read_sys("/sys/module/hid_appletb_kbd/parameters/dim_timeout") == Some(dim_after as i64)
            && read_sys("/sys/module/hid_appletb_kbd/parameters/idle_timeout")
                == Some((dim_after + OFF_DELAY_S) as i64));
    if ok_ad && ok_t {
        if dim_after == 0 {
            // 4th report: live autodim=OFF left the daemon-pushed
            // aggressive timeouts in the module params; restore the captured
            // baseline so a later re-enable cannot inherit them
            // same invariant on the baseline backup
            // values become root sysfs writes, so the read must be as
            // hardened as every other root-side read here.
            if let Some(s) = read_config_text("/etc/t2center/tb-kernel.bak") {
                // validate before root sysfs writes (digits only).
                // same 3600 ceiling the helper stop-verb applies
                // SAME backup file — trust-boundary
                // parity: both writers of these params clamp identically.
                fn num(v: Option<&str>, limit: u64) -> Option<&str> {
                    v.filter(|v| {
                        !v.is_empty()
                            && v.bytes().all(|b| b.is_ascii_digit())
                            // gate restores BOTH kernel
                            // params from one backup line; the daemon itself
                            // writes idle_timeout = dim_after+OFF_DELAY_S,
                            // i.e. up to 3630. A single 3600 ceiling made a
                            // legit self-written baseline un-restorable
                            // forever after a crash between write and
                            // capture. Per-position ceilings instead.
                            && v.parse::<u64>().unwrap_or(u64::MAX) <= limit
                    })
                }
                let mut it = s.split_whitespace();
                if let (Some(_a), Some(d), Some(i)) = (
                    it.next(),
                    num(it.next(), 3600),
                    num(it.next(), 3600 + OFF_DELAY_S),
                ) {
                    write_sys("/sys/module/hid_appletb_kbd/parameters/dim_timeout", d);
                    write_sys("/sys/module/hid_appletb_kbd/parameters/idle_timeout", i);
                }
            }
        }
        *last = want;
    } else {
        // back off on ANY non-convergence — a driver that clamps
        // the timeouts we push would otherwise hammer 3 writes + 3 reads
        // every 100 ms forever
        *skip_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(60));
    }
}

fn set_kbd_idle(prof: &Profile, scale: f64, phase: u8, screen_off: bool) -> bool {
    if prof.link_kbd {
        set_kbd_led(kbd_level(prof.kbd_max, scale, phase))
    } else {
        // UI promises "Aus = Tastaturbeleuchtung bleibt
        // immer an, nur die Touch Bar dimmt" — idle-off must NOT kill the
        // unlinked keyboard; only the explicit screen-off blank may
        let lvl = if phase == 2 && screen_off {
            0
        } else {
            // link_kbd=OFF promises the keyboard NEVER follows
            // ambient light ("only the Touch Bar dims") — multiplying by the
            // ALS scale dimmed it anyway whenever als=true. Fixed level now.
            (prof.kbd_max.min(100) as f64 / 100.0 * kbd_hw_max() as f64) as u32
        };
        set_kbd_led(lvl)
    }
}

/// parse a TOML scalar: stock tiny-dfr configs carry inline comments
/// ("ActiveBrightness = 128 # bar level") — strip everything after '#'
pub fn parse_tiny_value(v: &str) -> Option<u32> {
    v.split('#').next()?.trim().parse::<u32>().ok()
}

/// (ActiveBrightness, AdaptiveBrightness) as the file REALLY holds;
/// None when the file or a key is unreadable.
fn current_tiny_state() -> Option<(u32, bool)> {
    // read-side O_NOFOLLOW invariant stopped
    // at config.json. A planted symlink at /etc/tiny-dfr/config.toml made
    // the daemon read attacker content (and a dangling link made
    // current_tiny_state None -> endless restart attempts).
    tiny_state_in(&read_config_text("/etc/tiny-dfr/config.toml")?)
}

/// parse only TOP-LEVEL keys — exactly the scope the writer
/// (apply_tb_level) and the stop-PYREV operate on. A layout section carrying
/// the same key names must never masquerade as the daemon's state.
pub fn tiny_state_in(s: &str) -> Option<(u32, bool)> {
    let mut ab: Option<u32> = None;
    let mut ad: Option<bool> = None;
    // WRITE side (apply_tb_level, PYREV) only ever touches
    // TOP-LEVEL keys; a layout section carrying the same key names used to
    // be read here as if it were the daemon's state -> silent no-apply or
    // phantom adaptive mode. Read only where we write.
    let mut in_section = false;
    for line in s.lines() {
        // section headers like [layout] carry no '=': skip, don't abort
        if line.trim_start().starts_with('[') {
            in_section = true;
            continue;
        }
        let val = match line.split_once('=') {
            Some((_, v)) => v,
            None => continue,
        };
        let key = line.trim().split('=').next().unwrap_or("").trim().to_string();
        if in_section {
            continue;
        }
        if key == "ActiveBrightness" {
            ab = parse_tiny_value(val);
        } else if key == "AdaptiveBrightness" {
            ad = Some(val.split('#').next().unwrap_or("").trim() == "true");
        }
    }
    Some((ab?, ad?))
}

/// snapshot the kernel touch-bar params at daemon start — BEFORE
/// the first tick rewrites them. The pkexec helper could not do this reliably:
/// if the enabled service already started at boot, its capture saw the
/// daemon's own values instead of the kernel baseline. stop restores them.
fn capture_tb_baseline() {
    const BAK: &str = "/etc/t2center/tb-kernel.bak";
    if std::path::Path::new(BAK).exists() {
        // EMPTY bak can only come from a crash between
        // O_EXCL open and the write - the pristine baseline would be lost
        // forever and stop would later restore wrong kernel params. A
        // non-empty bak keeps first-touch semantics untouched.
        if std::fs::metadata(BAK).map(|m| m.len() > 0).unwrap_or(false) {
            return; // one-time baseline
        }
        let _ = std::fs::remove_file(BAK);
    }
    let rd = |p: &str| std::fs::read_to_string(p).ok().map(|s| s.trim().to_string());
    let a = rd("/sys/module/hid_appletb_kbd/parameters/autodim");
    let d = rd("/sys/module/hid_appletb_kbd/parameters/dim_timeout");
    let i = rd("/sys/module/hid_appletb_kbd/parameters/idle_timeout");
    if let (Some(a), Some(d), Some(i)) = (a, d, i) {
        // last production root write
        // via plain std::fs::write (follows a planted symlink; errors eaten
        // by `let _ =`). Same O_EXCL|O_NOFOLLOW discipline as everywhere
        // else, and a failure gets logged — losing the pristine baseline is
        // exactly what made un-lovable.
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let r = (|| -> std::io::Result<()> {
            std::fs::create_dir_all("/etc/t2center")?;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL)
                .open(BAK)?;
            f.write_all(format!("{a} {d} {i}\n").as_bytes())?;
            Ok(())
        })();
        if let Err(e) = r {
            eprintln!("t2center-backlightd: tb-kernel baseline capture FAILED: {e} — stop/restore will lack pristine values");
        }
    }
}

/// set tiny-dfr ActiveBrightness (+ AdaptiveBrightness=false) and restart it,
/// rate-limited so the bar never flickers from ALS jitter
/// Advisory lock both writers of /etc/tiny-dfr/config.toml must hold
/// (helper uses flock(1) on the same file). Dropped on return.
fn tb_lock() -> Option<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    // root-owned dir — /run/lock is world-writable, so any
    // local user could hold an advisory lock there forever (helper DoS).
    // NOT under /run/t2center either — systemd deletes
    // dir on every daemon stop/restart (RuntimeDirectory), which would hand
    // daemon and helper different lock inodes. /var/lib persists.
    let _ = std::fs::create_dir_all("/var/lib/t2center");
    // lock FILE was still world-openable 0644 via shell
    // redirect), so any user could hold LOCK_EX and DoS both writers. Create
    // it root-only; tighten an existing one on every daemon start.
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // lock was the ONE root write here without
    // O_NOFOLLOW — a planted symlink at tinydfr.lock made the daemon
    // chmod(0600)+open an attacker-chosen target. Same trust boundary as
    // read_config_text: refuse a foreign-owned/writable state dir, refuse
    // the symlink at open.
    if let Ok(md) = std::fs::symlink_metadata("/var/lib/t2center") {
        use std::os::unix::fs::MetadataExt;
        if !md.file_type().is_dir() || md.uid() != 0 || (md.mode() & 0o022) != 0 {
            eprintln!("t2center-backlightd: /var/lib/t2center fails the root-owned/not-writable invariant — lock refused");
            return None;
        }
    }
    let l = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open("/var/lib/t2center/tinydfr.lock")
        .ok()?;
    // mode(0o600) only applies at CREATION; a pre-existing 0644 lock from an
    // older install must be tightened too
    // chmod IS the DoS-hardening - a silent failure
    // leaves a 0644 lock any local user can hold LOCK_EX on. Log it.
    if let Err(e) = l.set_permissions(std::fs::Permissions::from_mode(0o600)) {
        eprintln!("t2center-backlightd: cannot tighten tinydfr.lock to 0600: {e}");
    }
    // LOCK_EX blocked the 100 ms control loop INDEFINITELY if
    // helper wedged. Non-blocking: busy -> skip this tick, helper wins.
    if unsafe { libc::flock(l.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return None;
    }
    Some(l)
}

fn apply_tb_level(
    prof: &Profile,
    scale: f64,
    last_restart: &mut std::time::Instant,
    last_tb: &mut u32,
    last_reverify: &mut std::time::Instant,
    tb_pending: &mut Option<(u32, std::time::Instant)>,
    // consecutive failed restart attempts -> backoff exponent
    fail_streak: &mut u32,
) {
    // no-block only proves the RESTART JOB
    // queued; tiny-dfr itself can still fail to come up. Readback authority
    // means: ~3 s later, verify the unit actually came up before recording
    // the level as applied. Failed start -> u32::MAX (restart-pending) so
    // the 60 s cycle re-writes+retries instead of the file short-circuit
    // claiming "applied" forever while the bar sits on the old level.
    if let Some((pw, at)) = *tb_pending {
        if at.elapsed() >= std::time::Duration::from_secs(3) {
            *tb_pending = None;
            let active = std::process::Command::new("/usr/bin/systemctl")
                .args(["is-active", "--quiet", "tiny-dfr"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if active {
                *last_tb = pw;
                // success ends the backoff streak
                *fail_streak = 0;
            } else {
                // MAIN failure mode job queued
                // unit dead) and it used to reset nothing — the backoff only
                // grew on exec failures. Count it too.
                *fail_streak = fail_streak.saturating_add(1);
                eprintln!("t2center-backlightd: tiny-dfr restart job queued but unit not active — level {} will be retried (backoff streak {})", pw, *fail_streak);
                *last_tb = u32::MAX;
            }
        }
    }
    let want = if prof.als { (255.0 * scale.max(0.2) * (prof.tb_max as f64 / 255.0)) as u32 } else { prof.tb_max };
    if want == *last_tb {
        // touchbar helper may have mv'd over level since we
        // recorded it — outside the flicker window, re-verify the file rather
        // than trusting last_tb forever
        if last_restart.elapsed().as_secs() < 300
            || last_reverify.elapsed() < std::time::Duration::from_secs(5)
        {
            return;
        }
        // external-edit re-check at most every 5 s — steady state
        // used to re-open+parse the whole config on every 100 ms tick
        *last_reverify = std::time::Instant::now();
        if current_tiny_state() == Some((want, false)) {
            return;
        }
    }
    // hard throttle: never restart the bar twice within 60 s (TV/light
    // flicker must not machine-gun tiny-dfr, finding.
    // permanently broken tiny-dfr unit made that 60 s
    // floor an UNBOUNDED root-restart loop (one systemctl restart per
    // minute, forever). Every consecutive failure doubles the floor:
    // 60, 120, 240, 480, 960 s (capped); a verified start resets it.
    let throttle = 60u64 << (*fail_streak).min(4);
    if last_restart.elapsed().as_secs() < throttle {
        return;
    }
    if last_restart.elapsed().as_secs() < 300 && (*last_tb as i64 - want as i64).abs() < 60 {
        return; // small change within 5 min: skip (bar restart flickers)
    }
    let conf = "/etc/tiny-dfr/config.toml";
    // on models WITHOUT a Touch Bar or before tiny-dfr
    // installed) this file never exists; the loop still ran lock + backup
    // copy + metadata + read at 100 ms cadence for the whole uptime,
    // creating dirs and churning the lock inode for a feature that can
    // never apply. No file -> nothing to do, ever.
    if !std::path::Path::new(conf).exists() {
        return;
    }
    // backup USED to run before tb_lock
    // window the touchbar helper could be mid-replace and the "original"
    // backup would capture a tampered state forever. Copy happens inside
    // the lock below instead.
    // never rewrite tiny-dfr's config when nothing changed (install-safe);
    // require AdaptiveBrightness=false, otherwise a stock
    // config with the same level short-circuits and leaves adaptive mode on
    // failed tiny-dfr restart set last_tb=u32,MAX
    // short-circuit re-claimed "file already
    // holds the level" and returned WITHOUT restarting — the bar kept
    // running the old brightness forever while the daemon believed it
    // applied. u32::MAX = restart pending: bypass the file-only shortcut.
    let restart_pending = *last_tb == u32::MAX;
    if !restart_pending && current_tiny_state() == Some((want, false)) {
        // file already holds the level (covers als mode too): no I/O, no restart
        *last_tb = want;
        return;
    }
    // exclusive lock SHARED with the touchbar helper around
    // read-modify-rename-restart; the mtime CAS alone leaves a micro-window
    let Some(_tb_lock) = tb_lock() else {
        // lock busy (helper installing) — retry next tick
        return;
    };
    // one-time backup so Deaktivieren/factory paths can restore
    // user's original tiny-dfr config; INSIDE the lock
    let bak = format!("{conf}.t2center-daemon-bak");
    if !std::path::Path::new(&bak).exists() {
        let _ = std::fs::copy(conf, &bak);
    }
    let conf_mtime = std::fs::metadata(conf).ok().and_then(|m| m.modified().ok());
    if let Some(s) = read_config_text(conf) {
        let mut out = String::new();
        let mut done_ad = false;
        let mut done_ab = false;
        // two keys are TOP-LEVEL TOML keys; rewriting
        // same-named key inside a [section] corrupts user layout data
        let mut in_section = false;
        for line in s.lines() {
            let t = line.trim();
            if t.starts_with('[') {
                in_section = true;
            }
            // exact TOML key match: a prefix match would clobber unrelated
            // keys sharing the prefix
            let key = if in_section { "" } else { t.split('=').next().unwrap_or("").trim() };
            if key == "AdaptiveBrightness" {
                out.push_str("AdaptiveBrightness = false");
                done_ad = true;
            } else if key == "ActiveBrightness" {
                out.push_str(&format!("ActiveBrightness = {want}"));
                done_ab = true;
            } else {
                out.push_str(line);
            }
            out.push('\n');
        }
        let mut extra = String::new();
        if !done_ad {
            extra.push_str("AdaptiveBrightness = false\n");
        }
        if !done_ab {
            // factory layout has no ActiveBrightness key at all: without
            // appending it, `want` is silently never applied
            extra.push_str(&format!("ActiveBrightness = {want}\n"));
        }
        if in_section {
            // appending at EOF would land inside the LAST
            // section — our top-level keys go to the very top instead
            out = format!("{extra}{out}");
        } else {
            out.push_str(&extra);
        }
        // rename (not mv of a fixed shared name): the dir is root-owned so a
        // symlink race is impossible, but rename is atomic and dep-free
        // unique per writer (pid): crash debris or a second writer cannot
        // collide on a fixed shared name
        let tmp = format!("{conf}.{}.tmp", std::process::id());
        // std,fs,write follows symlinks and a plain create
        // reuses/collides; O_NOFOLLOW|O_EXCL matches every other root write
        // project. the helper gates every INPUT TOML
        // but nobody gated this scanner's OUTPUT: validate before rename so
        // a malformed rewrite can never brick tiny-dfr's live config.
        let wrote = (|| -> std::io::Result<()> {
            let t = out.trim();
            if t.is_empty() || out.len() > 2_000_000 {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "output size"));
            }
            for l in t.lines() {
                let l = l.trim();
                // blank lines reached the "not a key line" arm and the whole
                // rewrite failed forever — factory/touchbar.toml CONTAINS
                // blank lines, so a Factory Reset + ALS silently killed all
                // touch-bar level updates. PYREV (4th writer) skips them.
                if l.is_empty() || l.starts_with("#") {
                    continue;
                }
                if l.starts_with("[[") {
                    if !l.ends_with("]]") {
                        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "unbalanced table header"));
                    }
                } else if l.starts_with('[') {
                    if !l.ends_with(']') {
                        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "unbalanced section header"));
                    }
                }
                // bracket balance alone let string/key
                // fragments through — a rewrite that cut a line mid-string
                // must fail HERE, not in tiny-dfr's parser on next start.
                // Same shape rules as the helper stop-revert validator
                // lineage: odd quotes, dangling inline tables
                // bare non-key lines are rejected.
                // bare parity count rejected legal TOML
                // with escaped quotes ("a\"b" -> 3) and comment quotes
                // (k = "v" # sagte "hi -> 3); a rewrite of an already
                // installed config then failed forever and ALS stopped
                // applying. Count unescaped quotes, cut at a comment that
                // starts outside a string.
                if unescaped_quote_parity(&l) % 2 == 1 {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "unbalanced quotes"));
                }
                if l.starts_with('{') && !(l.ends_with('}') || l.ends_with("},")) {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "unbalanced inline table"));
                }
                // multi-line array continuations ("100,", "1,")
                // have no '=' and no bracket — PYREV accepts them via
                // isdigit(); the daemon gate must agree (KEEP IN SYNC).
                if !l.starts_with(['}', ']', '"', '{', '['])
                    && !l.starts_with(|c: char| c.is_ascii_digit())
                    && !l.contains('=')
                {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a key line"));
                }
            }
            if !out.lines().any(|l| l.trim() == "AdaptiveBrightness = false") {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "AdaptiveBrightness line missing"));
            }
            if !out.lines().any(|l| l.trim().starts_with("ActiveBrightness = ")) {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "ActiveBrightness line missing"));
            }
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL)
                .open(&tmp)
                // refuse-and-replace parity with every helper
                // path - a crashed-run leftover at this PID-unique name must
                // not wedge the apply forever. The name carries OUR pid, so
                // unlinking it can never race another writer.
                .or_else(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        let _ = std::fs::remove_file(&tmp);
                        std::fs::OpenOptions::new()
                            .write(true)
                            .create(true)
                            .truncate(true)
                            .mode(0o600)
                            .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL)
                            .open(&tmp)
                    } else {
                        Err(e)
                    }
                })?;
            std::io::Write::write_all(&mut f, out.as_bytes())?;
            std::io::Write::flush(&mut f)?;
            // tmp is 0600 (private while half-written)
            // renaming it over the live file used to leave tiny-dfr's config
            // world-UNreadable, flipping the mode back and forth against the
            // helper paths' 644. Restore the shared mode before rename.
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o644))
        })()
            .and_then(|_| {
                // optimistic concurrency: if the touchbar helper installed a
                // new layout between our read and rename, let it win instead
                // renaming a stale copy over
                let now = std::fs::metadata(conf).ok().and_then(|m| m.modified().ok());
                if now != conf_mtime {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(std::io::Error::new(std::io::ErrorKind::Other, "conf changed"));
                }
                std::fs::rename(&tmp, conf)
            })
            .inspect_err(|_| {
                // the CAS-reject path already unlinks; a failed write must
                // not leave {pid}.tmp debris that would wedge later O_EXCL
                // creates forever.
                let _ = std::fs::remove_file(&tmp);
            })
            .is_ok();
        // only restart tiny-dfr and remember the level once the new config
        // really landed (failed write must not look applied)
        if wrote {
            // failed restart must not record the level as applied
            // otherwise the value short-circuits forever and the bar stays stale
            // no-block this waited for the WHOLE
            // restart job (seconds) inside the 100 ms control loop — the
            // very keyboard-wake latency worked to remove.
            // --no-block returns once the job is queued; tiny-dfr's own
            // restart policy covers a failing start.
            let ok = std::process::Command::new("/usr/bin/systemctl")
                .args(["restart", "--no-block", "tiny-dfr"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                // do NOT commit the level yet — verification
                // above commits it once the unit is provably active.
                *tb_pending = Some((want, std::time::Instant::now()));
            } else {
                // arm the backoff for the NEXT attempt
                *fail_streak = fail_streak.saturating_add(1);
                // on failure the OLD last_tb let
                // current_tiny_state() short-circuit claim the level was
                // applied (the file already holds it) although tiny-dfr was
                // never restarted. Invalidate: after the 60 s throttle the
                // level runs through write+restart again.
                *last_tb = u32::MAX;
            }
            // throttle per ATTEMPT, not per success
            // permanently failing restart must retry no sooner than the 60 s
            // flicker throttle, not every 100 ms tick
            *last_restart = std::time::Instant::now();
        } else {
            // failed config write must ALSO respect
            // throttle — without this the whole read/rewrite cycle retried
            // every 100 ms tick when the write kept failing.
            *last_restart = std::time::Instant::now();
        }
    }
}

pub fn run() {
    init_kbd_hw_max();
    capture_tb_baseline();
    // missing/corrupt profile must NOT fail open
    // Config::default() at boot (Restart=always re-arms aggressive dimming
    // every start; the interactive verbs refuse it since — wait
    // a real profile instead (set creates it, stop disables the unit).
    let mut wait_logged = std::time::Instant::now();
    let cfg0 = loop {
        // serde fills MISSING profiles with defaults, so a valid
        // but incomplete file ({} / {"ac":{}}) resurrected the aggressive
        // Config::default() dimming this wait-loop was meant to prevent.
        // Demand both profile objects explicitly in the raw JSON.
        if let Some(v) = read_config_text(CONFIG_PATH)
            .map(|s| serde_json::from_str::<serde_json::Value>(&s))
        {
            if let Ok(v) = v {
                // migrate the single legacy shape first so
                // upgraded install keeps auto-dim instead of wait-looping.
                let v = migrate_legacy_profile(v);
                if raw_profile_complete(&v) {
                    if let Ok(c) = serde_json::from_value::<Config>(v) {
                        break clamp(c);
                    }
                }
            }
        }
        // trace: eternal silent wait looked like a healthy
        // 'active' daemon; log the reason once a minute so the journal shows
        // WHY no profile is applied yet (this is a deliberate wait,).
        if wait_logged.elapsed().as_secs() >= 60 {
            eprintln!("t2center-backlightd: waiting for a complete profile at {CONFIG_PATH} (none applied yet)");
            wait_logged = std::time::Instant::now();
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    };
    let mut watcher = InputWatcher::new();
    let mut mtime: Option<std::time::SystemTime> =
        std::fs::metadata(CONFIG_PATH).ok().and_then(|m| m.modified().ok());
    let mut cfg = cfg0;
    let mut last_tb: u32 = u32::MAX;
    let mut last_tb_reverify = std::time::Instant::now();
    let mut tb_pending: Option<(u32, std::time::Instant)> = None;
    let mut tb_fail_streak: u32 = 0;
    let mut last_tb_idle: (u64, bool) = (u64::MAX, false);
    let mut tb_idle_skip: Option<std::time::Instant> = None;
    // start OUT of the throttle window: the first brightness application must
    // not be blocked for 60 s after boot/reload
    let mut last_restart =
        std::time::Instant::now() - std::time::Duration::from_secs(600);
    let mut cur_scale = 1.0f64; // hysteresis state for the ALS level
    let mut disp = DisplayCtl {
        last_written: i64::MIN,
        paused_until: None,
        last_want: i64::MIN,
        was_off: false,
        max_cache: 0,
    };
    let mut tb_blank: Option<bool> = None;
    let mut tb_bak = std::path::Path::new("/etc/t2center/tb-kernel.bak").exists();
    let mut tb_try = std::time::Instant::now();
    // AC state is UNKNOWN until proven by a read. Boot default
    // AC + fail-open on a transient read meant battery users ran the AC
    // profile for the whole session when I2C was not ready at first read.
    let mut ac_last: Option<bool> = None;
    let mut first_profile_at: Option<std::time::Instant> = None;
    let mut last_als = std::time::Instant::now();
    let mut als_samples: Vec<i64> = Vec::new();

    loop {
        // hot-reload config on change
        if let Ok(m) = std::fs::metadata(CONFIG_PATH) {
            if let Ok(t) = m.modified() {
                if Some(t) != mtime {
                    mtime = Some(t);
                    cfg = reload_config(CONFIG_PATH, &cfg);
                    last_tb = u32::MAX;
                    // reload is user intent — leave the restart
                    // throttle window or the new value waits 60 s unseen.
                    // same rule covers the 60 s kernel-param
                    // backoff — clear it too or the new dim_after sits unseen.
                    last_restart = std::time::Instant::now()
                        - std::time::Duration::from_secs(600);
                    tb_idle_skip = None;
                }
            }
        }
        // retry the LED ceiling while unset boot race
        // keyboard enumeration used to pin wrong percentages all session)
        if KBD_HW_MAX.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            init_kbd_hw_max();
        }
        // same boot race applies to the touch-bar baseline
        // module may enumerate AFTER daemon start. Retry until captured
        // (capture_tb_baseline is a no-op once the backup file exists).
        if !tb_bak {
            // attempt every tick, not every 10 s — narrows
            // window in which a param write could poison the baseline
            // on TB-less T2 machines (mini/Air)
            // module NEVER appears — the 500 ms retry burned ~6 doomed sysfs
            // reads per second for the whole session. Absent module -> slow.
            let tb_mod_present = std::path::Path::new("/sys/module/hid_appletb_kbd").exists();
            let tb_interval_ms: u128 = if tb_mod_present { 500 } else { 30_000 };
            if tb_try.elapsed().as_millis() >= tb_interval_ms {
                capture_tb_baseline();
                tb_try = std::time::Instant::now();
                tb_bak = std::path::Path::new("/etc/t2center/tb-kernel.bak").exists();
            }
        }
        let ac = ac_online(&mut ac_last);
        if ac.is_none() && first_profile_at.is_none() {
            first_profile_at = Some(std::time::Instant::now());
        }
        // UNPROVEN hold the last applied profile
        // instead of assuming AC; no prior profile -> apply nothing this tick.
        let decided = ac.or(ac_last).or_else(|| {
            first_profile_at
                .filter(|t| t.elapsed().as_secs() > 60)
                .map(|_| {
                    // guard: a box whose power nodes never
                    // enumerate must not sit dark forever — log, default.
                    // default used to be AC, which
                    // pinned the BRIGHTEST profile forever on a battery machine
                    // whose node vanished mid-session — the exact error class
                    // this file avoids elsewhere ("battery is darker/safer").
                    // Unknown state now takes the darker battery branch: a dim
                    // screen is recoverable via the GUI, a permanent full-blast
                    // drain is not. Still a stored decision no log
                    // spam) and a late-enumerating node overrides via `ac`.
                    eprintln!("t2center-backlightd: no power_supply node after 60 s, assuming battery (darker fallback)");
                    false
                })
        });
        let Some(ac_flag) = decided else {
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        };
        // >60 s AC fallback never stored its decision, so
        // same journal line fired every tick forever. Remember it; a late-
        // enumerating node still overrides via `ac` on the next tick.
        if ac.is_none() && ac_last.is_none() {
            ac_last = Some(ac_flag);
        }
        let mut prof = if ac_flag { cfg.ac } else { cfg.battery };
        // mixed als_display left GNOME ambient AND the daemon
        // writing gmux at once (UI only toasts about it). Mirror the UI rule:
        // the daemon takes the panel ONLY when both profiles want ALS, so
        // the inactive profile never loses auto-brightness and the active
        // one never fights GNOME for the same sysfs file.
        prof.als_display = cfg.ac.als_display && cfg.battery.als_display;
        let active = watcher.poll();
        let screen_off = prof.screen_off_blanks && !screen_on();
        if active && !screen_off {
            // key/touchpad press: restore keyboard instantly (no ramp wait).
            // suppressed while screen_off_blanks has the panel off
            // a keystroke must not re-light the kbd into a dark room).
            // wake must NOT be link_kbd-gated
            // unlinked profile goes 0 on idle phase 2 and stayed dark until
            // the next level tick (and never wakes from screen-off blank
            // because the ramp only fires once per phase change)
            const P: &str = "/sys/class/leds/:white:kbd_backlight/brightness";
            let lvl = kbd_level(prof.kbd_max, if prof.als { cur_scale } else { 1.0 }, 0);
            // failed sysfs read used to look like "0=dark"
            // and wrote lvl blind (up to full) over an UNKNOWN level — the
            // exact blast this file's failed-read rule forbids. Write only
            // on a confirmed 0.
            if lvl > 0 {
                // honour the shared LED backoff here too.
                // live INSIDE `if let Some(t) = KBD_NODE_BACKOFF` — in the
                // healthy state that is None, the pattern never matched and
                // the instant-restore never fired (dead code; recovery only
                // via the 100 ms level-tick ramp). Correct logic: skip ONLY
                // while a backoff is armed and unexpired, else write.
                let armed_skip = (*KBD_NODE_BACKOFF
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()))
                .map(|t| t.elapsed() < std::time::Duration::from_secs(10))
                .unwrap_or(false);
                if !armed_skip {
                    if let Some(cur) = read_sys(P) {
                        if cur == 0 {
                            write_sys(P, &lvl.to_string());
                            // read-is-authority: a write that never sticks
                            // arms the same 10 s backoff instead of firing
                            // blind on every keystroke.
                            // FAILED readback must arm too
                            // unwrap_or(lvl) silently treated "node unreadable"
                            // as "write stuck" and let the next keystroke fire
                            // same write-flood class fought.
                            // SUCCESSFUL wake write must
                            // record KBD_LAST_WRITTEN (the value actually in
                            // the node, kernel clamp included). Without it the
                            // next set_kbd_led saw last != cur, mistook our own
                            // wake for an external write and suppressed
                            // auto-dim for 30 s after EVERY wake.
                            let after = read_sys(P).unwrap_or(0);
                            if after == 0
                                && lvl > 0 {
                                *KBD_NODE_BACKOFF.lock().unwrap_or_else(|p| p.into_inner()) =
                                    Some(std::time::Instant::now());
                            } else {
                                // read_sys yields i64; the node is sysfs
                                // brightness (0..max, clamped by the kernel
                                // itself) — same u32 cast set_kbd_led uses.
                                KBD_LAST_WRITTEN
                                    .store(after.max(0) as u32, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                    }
                }
            }
        }
        let idle = watcher.idle_secs();

        // ALS level (median-filtered, sampled ~every 2 s; commit changes > 5 %)
        let scale = if prof.als || prof.als_display {
            if last_als.elapsed().as_secs() >= 2 {
                last_als = std::time::Instant::now();
                if let Some(v) = als_source().and_then(read_sys) {
                    // "v > 0" discarded legitimate 0 readings
                    // in real darkness (calibration says dark is ~0-300) the
                    // median never filled and cur_scale froze at 1.0: ALS on
                    // meant FULL brightness in the dark, the exact inversion.
                    // read_sys already maps errors to None; the 5-median is
                    // the glitch filter.
                    als_samples.push(v);
                    if als_samples.len() > 5 {
                        als_samples.remove(0);
                    }
                }
                if let Some(raw) = als_median(&als_samples) {
                    // profile curve built-in MBP16,1
                    // defaults unless als_dark/mid/full are configured)
                    let (d, m, f) = als_curve(&prof);
                    let s = als_scale_curve(raw, d, m, f);
                    if (s - cur_scale).abs() > 0.05 {
                        cur_scale = s;
                    }
                }
            }
            cur_scale
        } else {
            // resetting the hysteresis state here made
            // next ALS side (e.g. AC plug-in) start at scale 1.0 = full
            // brightness and converge down — a visible flash for the user.
            // Keep the last ALS scale; the sampler re-converges within ~2 s
            // and non-ALS profiles use their fixed level regardless.
            // return cur_scale to match the stated
            // contract — every current consumer gates on prof.als itself,
            // so this is behavior-neutral but closes the latent trap.
            cur_scale
        };

        // idle phase: 0 active, 1 dimmed (announcement), 2 off
        let phase = if screen_off {
            // screen off = blank everything immediately (no announcement:
            // nobody can see it in the dark)
            2
        } else if prof.dim_after == 0 {
            0
        } else if idle < prof.dim_after {
            0
        } else if idle < prof.dim_after + OFF_DELAY_S {
            1
        } else {
            2
        };

        // the ALS toggle for the DISPLAY (als_display) must not dim the
        // keyboard: keyboard follows ALS only via prof.als
        let kbd_scale = if prof.als { scale } else { 1.0 };
        let kbd_ramped = set_kbd_idle(&prof, kbd_scale, phase, screen_off);
        // screen_off_blanks promises the bar goes dark with the screen; the
        // kernel autodim timeouts are far too slow
        if prof.screen_off_blanks {
            let blanked = screen_off;
            if tb_blank != Some(blanked) {
                tb_blank = Some(blanked);
                let back = if blanked {
                    0
                } else {
                    // return to the CONFIGURED bar level
                    // max_brightness flashed 100 % until the next throttled
                    // apply_tb_level tick (up to 60 s)
                    // prof.tb_max is the tiny-dfr
                    // 0..255 scale, appletb brightness is ABSOLUTE (max 2
                    // live) — lvl.min(mx) pinned full blast at any level >0.
                    // Convert proportionally (ceil keeps a configured low
                    // level visible), mirroring tiny-dfr's own mapping.
                    let mx = tb_max_cached();
                    let lvl = if prof.als {
                        (255.0 * scale.max(0.2) * (prof.tb_max as f64 / 255.0)) as i64
                    } else {
                        prof.tb_max as i64
                    };
                    (lvl.max(0) as f64 * mx as f64 / 255.0).ceil() as i64
                };
                write_sys(
                    "/sys/class/backlight/appletb_backlight/brightness",
                    &back.to_string(),
                );
            }
        } else if tb_blank.take().is_some() {
            // path used max_brightness — the same 100 %
            // flash the blanked=false path fixed in . Return
            // CONFIGURED bar level instead.
            let mx = tb_max_cached();
            let lvl = if prof.als {
                (255.0 * scale.max(0.2) * (prof.tb_max as f64 / 255.0)) as i64
            } else {
                prof.tb_max as i64
            };
            write_sys(
                "/sys/class/backlight/appletb_backlight/brightness",
                &((lvl.max(0) as f64 * mx as f64 / 255.0).ceil() as i64).to_string(),
            );
        }
        // trace: the baseline retry runs every 10 s, but
        // set_tb_idle wrote autodim/dim_timeout/idle_timeout on the FIRST
        // tick the module appeared — a late capture then stored OUR values as
        // the kernel baseline; stop later restores them and deletes the file,
        // losing the true defaults forever. Never touch the params until the
        // pristine baseline is on disk.
        if tb_bak {
            set_tb_idle(prof.dim_after, &mut last_tb_idle, &mut tb_idle_skip);
        }
        // bar is blanked by screen_off_blanks, a tiny-dfr
        // restart would re-apply the config brightness and un-blank the bar —
        // skip the level machinery until the panel is back
        if !(prof.screen_off_blanks && screen_off) {
            apply_tb_level(&prof, scale, &mut last_restart, &mut last_tb, &mut last_tb_reverify, &mut tb_pending, &mut tb_fail_streak);
        }
        // if the keyboard already burned its bounded ramp
        // tick, the display ramp holds one tick (100 ms) — invisible for ALS,
        // and the documented wake latency stops being starved.
        display_tick(&prof, scale, &mut disp, kbd_ramped);

        // event-driven: short tick keeps keyboard wake at <=~0.2 s
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tiny_value_strips_inline_comments() {
        assert_eq!(parse_tiny_value("128"), Some(128));
        assert_eq!(parse_tiny_value("128   # bar level"), Some(128));
        assert_eq!(parse_tiny_value(" 42 #x"), Some(42));
        assert_eq!(parse_tiny_value("abc"), None);
        assert_eq!(parse_tiny_value(""), None);
    }

    #[test]
    fn als_median_gates_glitches() {
        assert_eq!(als_median(&[10000, 5, 10000]), Some(10000)); // dark glitch
        assert_eq!(als_median(&[1, 2, 3, 4, 200000]), Some(3)); // bright glitch
        assert_eq!(als_median(&[7]), Some(7));
        assert_eq!(als_median(&[]), None);
    }

    #[test]
    fn als_scale_anchors() {
        // measured on this machine: dark <=300, screen-only ~5k, room ~12k
        assert!((als_scale(0) - 0.2).abs() < 1e-9);
        assert!((als_scale(500) - 0.2).abs() < 1e-9);
        assert!((als_scale(6000) - 0.5).abs() < 1e-9);
        assert!((als_scale(15000) - 1.0).abs() < 1e-9);
        assert!(als_scale(34000) == 1.0);
        assert!(als_scale(3000) > als_scale(1000));
    }

    #[test]
    fn kbd_levels() {
        // 100 % at scale 1.0, active phase = full max (fallback hw max 14660)
        assert_eq!(kbd_hw_max(), 14660);
        assert_eq!(kbd_level(100, 1.0, 0), 14660);
        // announcement phase = 20 % with a floor
        assert_eq!(kbd_level(100, 1.0, 1), (14660.0 * 0.2) as u32);
        assert_eq!(kbd_level(0, 1.0, 1), 0); // 0 % user setting stays dark (fix)
        // dim announcement must never be brighter than the active level
        assert!(kbd_level(2, 1.0, 1) <= kbd_level(2, 1.0, 0));
        assert!(kbd_level(10, 0.2, 1) <= kbd_level(10, 0.2, 0));
        // off phase
        assert_eq!(kbd_level(100, 1.0, 2), 0);
        // half scale
        assert_eq!(kbd_level(100, 0.5, 0), 7330);
        // clamped pct
        assert_eq!(kbd_level(150, 1.0, 0), 14660);
    }

    #[test]
    fn config_parse_both_profiles() {
        let j = r#"{"ac":{"dim_after":60,"link_kbd":true,"als":true,"kbd_max":90,"tb_max":200,"screen_off_blanks":true},
                    "battery":{"dim_after":30,"link_kbd":false,"als":false,"kbd_max":60,"tb_max":100,"screen_off_blanks":false}}"#;
        let c: Config = serde_json::from_str(j).unwrap();
        assert!(c.ac.screen_off_blanks && !c.battery.screen_off_blanks);
        assert_eq!(c.ac.dim_after, 60);
        assert_eq!(c.battery.dim_after, 30);
        assert!(!c.battery.link_kbd);
    }

    #[test]
    fn reload_keeps_last_good_on_corrupt_write() {
        // half-written JSON during a helper install must not reset
        // the live profile to factory defaults
        let dir = std::env::temp_dir().join(format!("t2c-reload-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("backlight.json");
        std::fs::write(&f, "{\"ac\": {\"dim_after\": 0, \"link_kbd\": true, \"als\": true, \"kbd_max\": 5, \"tb_max\": 90, \"screen_off_blanks\": false, \"als_display\": false, \"disp_cap\": 80, \"disp_floor\": 20, \"night_cap\": 40, \"night_from\": 22, \"night_to\": 7}, \"battery\": {\"dim_after\": 0, \"link_kbd\": true, \"als\": false, \"kbd_max\": 7, \"tb_max\": 60, \"screen_off_blanks\": false, \"als_display\": false, \"disp_cap\": 70, \"disp_floor\": 20, \"night_cap\": 40, \"night_from\": 22, \"night_to\": 7}}").unwrap();
        let good = reload_config(f.to_str().unwrap(), &Config::default());
        assert_eq!(good.ac.dim_after, 0);
        assert_eq!(good.ac.kbd_max, 5);
        std::fs::write(&f, "{ truncated").unwrap();
        let kept = reload_config(f.to_str().unwrap(), &good);
        assert_eq!(kept.ac.dim_after, 0);
        assert_eq!(kept.ac.kbd_max, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn u32_gate_rejects_oversize() {
        // kbd_max is u32 in the model; the gate must fail it BEFORE serde,
        // or the daemon parks in the boot loop with the bad file on disk.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"ac":{"dim_after":300,"kbd_max":5000000000,"tb_max":255,"link_kbd":true,"als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#,
        )
        .unwrap();
        assert!(!raw_profile_complete(&v), "kbd_max beyond u32 passed the gate");
        // these three bounds were untested
        let v2: serde_json::Value = serde_json::from_str(
            r#"{"ac":{"dim_after":500001,"kbd_max":5,"tb_max":255,"link_kbd":true,"als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#,
        )
        .unwrap();
        assert!(!raw_profile_complete(&v2), "dim_after beyond 500000 passed the gate");
        let v3: serde_json::Value = serde_json::from_str(
            r#"{"ac":{"dim_after":300,"kbd_max":5,"tb_max":255,"link_kbd":true,"als":true,"disp_cap":4294967296},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#,
        )
        .unwrap();
        assert!(!raw_profile_complete(&v3), "disp_cap beyond u32 passed the gate");
    }
    #[test]
    fn empty_profile_objects_rejected() {
        // "ac":{},"battery":{}} is an OBJECT and slipped
        // old is_some() gate; serde then filled BOTH profiles with the
        // factory defaults. Field presence, not object presence, is the gate.
        let v: serde_json::Value = serde_json::from_str(r#"{"ac":{},"battery":{}}"#).unwrap();
        assert!(!raw_profile_complete(&v));
        let v2: serde_json::Value =
            serde_json::from_str(r#"{"ac":{"kbd_max":5},"battery":{}}"#).unwrap();
        assert!(!raw_profile_complete(&v2));
        let full: serde_json::Value = serde_json::from_str(
            // link_kbd/als are serde-required now, so the "full"
            // fixture must carry them — without them the gate rejects by design.
            r#"{"ac":{"dim_after":0,"kbd_max":5,"tb_max":90,"link_kbd":true,"als":true},"battery":{"dim_after":60,"kbd_max":7,"tb_max":60,"link_kbd":true,"als":false}}"#,
        )
        .unwrap();
        assert!(raw_profile_complete(&full));
    }

    #[test]
    fn reload_config_accepts_legacy_file() {
        // boot/helper/repair migrated legacy files, hot reload
        // refused one on any mtime touch and froze the stale config.
        let dir = std::env::temp_dir().join(format!("t2c_legacy_rl_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("backlight.json");
        std::fs::write(
            &p,
            r#"{"ac":{"dim_after":300,"kbd_max":80,"tb_max":100,"screen_off_blanks":false,"als_display":false,"disp_cap":85,"disp_floor":15,"night_cap":0,"night_from":22,"night_to":7},"battery":{"dim_after":30,"kbd_max":70,"tb_max":90,"screen_off_blanks":true,"als_display":false,"disp_cap":70,"disp_floor":15,"night_cap":40,"night_from":21,"night_to":7}}"#,
        )
        .unwrap();
        let got = reload_config(p.to_str().unwrap(), &Config::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got.ac.dim_after, 300);
        // migration injects FACTORY values link_kbd true
        // als FALSE) — a blanket true switched ambient dimming on unasked.
        assert!(got.ac.link_kbd && got.battery.link_kbd);
        assert!(!got.ac.als && !got.battery.als);
    }

    #[test]
    fn legacy_profile_without_bools_migrates() {
        // pre-link_kbd/als files self-heal at boot...
        let legacy = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100}}"#;
        let v: serde_json::Value = serde_json::from_str(legacy).unwrap();
        assert!(!raw_profile_complete(&v), "legacy unexpectedly complete");
        let m = migrate_legacy_profile(v);
        assert!(raw_profile_complete(&m), "legacy file not migrated");
        // ...but wrong TYPES are never migrated, only absent keys are.
        let badt = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":"yes"},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(badt).unwrap();
        assert!(!raw_profile_complete(&migrate_legacy_profile(v)), "bad type migrated");
    }

    #[test]
    fn all_gates_agree_on_same_fixtures() {
        // three validators guard the root
        // daemon's config (helper JSONCHK at Apply, config_schema_ok at
        // start/restart/repair, raw_profile_complete+clamp here). Their
        // divergence repeatedly parked the daemon behind an "active" unit
        // test pins the DAEMON-side pair against
        // exact fixtures the helper-side gates are probed with in CI
        // ~/. /cache/scratch/h28, so a gate edit that drifts on any
        // one of them fails here, not at boot.
        let fixtures: [(&str, bool); 6] = [
            // (fixture, must_pass_raw_profile_complete_after_migration)
            (r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":true,"als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#, true),
            // legacy shape: helper heals, daemon migrates -> both accept
            (r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100}}"#, true),
            // wrong type: NO gate may accept (helper refuses, daemon must too)
            (r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":"yes","als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#, false),
            // missing bool on one side: helper refuses; daemon accepts ONLY via migration
            (r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"als":false}}"#, true),
            // profile object missing: every gate refuses
            (r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":true,"als":true}}"#, false),
            // empty object: every gate refuses
            (r#"{}"#, false),
        ];
        for (txt, want) in fixtures {
            let v: serde_json::Value = serde_json::from_str(txt).unwrap();
            let migrated = migrate_legacy_profile(v);
            assert_eq!(
                raw_profile_complete(&migrated),
                want,
                "daemon gate disagrees on fixture: {txt}"
            );
            // serde must never be STRICTER than the raw gate (a gate pass
            // that serde then refuses would park the daemon); serde being
            // more LENIENT on incomplete objects is the known hole
            // the raw gate exists to plug — allowed, pinned here as such.
            let parsed: Result<Config, _> = serde_json::from_value(migrated.clone());
            assert!(!parsed.is_err() || !want, "raw gate accepted but serde refused: {txt}");
            if want {
                // whatever all gates accept must survive clamp() unchanged
                let c = parsed.unwrap();
                let clamped = clamp(c);
                assert!(clamped.ac.dim_after <= 3600 && clamped.battery.dim_after <= 3600);
                assert!(clamped.ac.kbd_max <= 100 && clamped.ac.tb_max <= 255);
            }
        }
    }

    #[test]
    fn factory_touchbar_layout_survives_daemon_validator() {
        // daemon validator rejected BLANK lines
        // and digit-only array continuations that PYREV accepts. The shipped
        // factory layout has real blank lines — after a Factory Reset the
        // daemon's apply_tb_level rewrite failed forever (ALS dead, only a
        // journal line). Pin the actual factory file through the same rules.
        let src = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"), "/factory/touchbar.toml"))
            .expect("factory layout must ship with the crate");
        for (ln, raw) in src.trim().lines().enumerate() {
            let l = raw.trim();
            if l.is_empty() || l.starts_with("#") {
                continue;
            }
            if l.starts_with("[[") {
                assert!(l.ends_with("]]"), "factory line {ln}: table header");
            } else if l.starts_with('[') {
                assert!(l.ends_with(']'), "factory line {ln}: section header");
            }
            assert_eq!(unescaped_quote_parity(l) % 2, 0, "factory line {ln}: quotes");
            if l.starts_with('{') {
                assert!(l.ends_with('}') || l.ends_with("},"), "factory line {ln}: inline table");
            }
            let key_like = l.starts_with(['}', ']', '"', '{', '['])
                || l.starts_with(|c: char| c.is_ascii_digit())
                || l.contains('=');
            assert!(key_like, "factory line {ln} would fail the daemon validator: {l}");
        }
    }

    #[test]
    fn serde_required_bools_rejected_at_gate() {
        // link_kbd/als have no serde default — the boot gate must
        // reject files missing them, not wait behind an "active" unit.
        let no_link = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(no_link).unwrap();
        assert!(!raw_profile_complete(&v), "missing link_kbd passed the gate");
        let bad_type = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":"yes","als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(bad_type).unwrap();
        assert!(!raw_profile_complete(&v), "link_kbd string passed");
        let good = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":true,"als":true},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(good).unwrap();
        assert!(raw_profile_complete(&v), "valid profile rejected");
        // typed-reject of broken OPTIONAL fields.
        let bad_opt = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":true,"als":true,"screen_off_blanks":"yes"},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(bad_opt).unwrap();
        assert!(!raw_profile_complete(&v), "string screen_off_blanks passed");
        let bad_nf = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":true,"als":true,"night_from":"x"},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(bad_nf).unwrap();
        assert!(!raw_profile_complete(&v), "string night_from passed");
        let neg = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":true,"als":true,"disp_floor":-5},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(neg).unwrap();
        assert!(!raw_profile_complete(&v), "negative disp_floor passed");
        let good_opt = r#"{"ac":{"dim_after":300,"kbd_max":100,"tb_max":255,"link_kbd":true,"als":true,"screen_off_blanks":true,"night_from":22,"als_full":900},"battery":{"dim_after":30,"kbd_max":80,"tb_max":100,"link_kbd":true,"als":false}}"#;
        let v: serde_json::Value = serde_json::from_str(good_opt).unwrap();
        assert!(raw_profile_complete(&v), "valid optional fields rejected");
    }

    #[test]
    fn type_broken_profile_rejected_at_gate() {
        // "kbd_max":"abc"} is valid JSON with the keys all
        // PRESENT — the old contains_key() gate waved it through, then
        // from_value() failed and the boot wait-loop retried forever without
        // ever applying a profile. The gate itself must demand integers.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"ac":{"dim_after":60,"kbd_max":"abc","tb_max":90},"battery":{"dim_after":60,"kbd_max":7,"tb_max":60}}"#,
        )
        .unwrap();
        assert!(!raw_profile_complete(&v));
        // bools sneak past JSON-as-int in some parsers: rejected here too
        let v2: serde_json::Value = serde_json::from_str(
            r#"{"ac":{"dim_after":60,"kbd_max":true,"tb_max":90},"battery":{"dim_after":60,"kbd_max":7,"tb_max":60}}"#,
        )
        .unwrap();
        assert!(!raw_profile_complete(&v2));
        // negatives: as_u64 fails on -1
        let v3: serde_json::Value = serde_json::from_str(
            r#"{"ac":{"dim_after":-5,"kbd_max":5,"tb_max":90},"battery":{"dim_after":60,"kbd_max":7,"tb_max":60}}"#,
        )
        .unwrap();
        assert!(!raw_profile_complete(&v3));
    }

    #[test]
    fn reload_rejects_incomplete_profile_json() {
        // } or {"ac":{...}} is VALID json and serde would fill
        // the missing side with the aggressive Config::default(). The hot
        // reload must apply the same "both profile objects present" gate as
        // the boot wait-loop, keeping the last known good config.
        let dir = std::env::temp_dir().join(format!("t2c-reload2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("backlight.json");
        std::fs::write(
            &f,
            "{\"ac\":{\"dim_after\":0,\"link_kbd\":true,\"als\":true,\"kbd_max\":5,\"tb_max\":90,\"screen_off_blanks\":false,\"als_display\":false,\"disp_cap\":80,\"disp_floor\":20,\"night_cap\":40,\"night_from\":22,\"night_to\":7},\"battery\":{\"dim_after\":0,\"link_kbd\":true,\"als\":false,\"kbd_max\":7,\"tb_max\":60,\"screen_off_blanks\":false,\"als_display\":false,\"disp_cap\":70,\"disp_floor\":20,\"night_cap\":40,\"night_from\":22,\"night_to\":7}}",
        )
        .unwrap();
        let good = reload_config(f.to_str().unwrap(), &Config::default());
        std::fs::write(&f, "{}").unwrap();
        let kept = reload_config(f.to_str().unwrap(), &good);
        assert_eq!(kept.ac.kbd_max, 5);
        std::fs::write(&f, "{\"ac\":{\"kbd_max\":42}}").unwrap();
        let kept2 = reload_config(f.to_str().unwrap(), &good);
        assert_eq!(kept2.ac.kbd_max, 5, "incomplete json must not replace the good profile");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tiny_state_ignores_section_keys() {
        // identical keys inside a layout section used to be read
        // the daemon's state -> apply short-circuits on the wrong value.
        let s = "AdaptiveBrightness = false\nActiveBrightness = 100\n\n[PrimaryLayerKeys]\nAdaptiveBrightness = true\nActiveBrightness = 999\n";
        assert_eq!(tiny_state_in(s), Some((100, false)));
        // real config shape: keys top-level, layout below
        assert_eq!(tiny_state_in("ActiveBrightness = 128 # bar level\nAdaptiveBrightness = false\n[PrimaryLayerKeys]\nIcon = \"search\"\n"), Some((128, false)));
    }

    #[test]
    fn clamp_bounds_hostile_config() {
        // root daemon must never trust JSON value ranges
        let raw = r#"{"ac":{"dim_after":99999999,"link_kbd":true,"als":false,"kbd_max":4000,"tb_max":999999,"screen_off_blanks":false,"als_display":false,"disp_cap":1000,"disp_floor":9999,"night_cap":777,"night_from":99,"night_to":98}}"#;
        let c: Config = serde_json::from_str(raw).unwrap();
        let c = clamp(c);
        assert_eq!(c.ac.kbd_max, 100);
        assert_eq!(c.ac.tb_max, 255);
        assert_eq!(c.ac.dim_after, 3600);
        assert_eq!(c.ac.disp_cap, 100);
        assert_eq!(c.ac.disp_floor, 50);
        assert_eq!(c.ac.night_cap, 100);
        assert_eq!(c.ac.night_from, 23);
        assert_eq!(c.ac.night_to, 23);
        // defaults survive clamping
        let d = clamp(Config::default());
        assert_eq!(d.ac.kbd_max, 100);
    }

    #[test]
    fn config_defaults_on_partial_json() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c.ac, default_profile());
        assert_eq!(c.battery.dim_after, 60);
        assert!(!c.ac.screen_off_blanks);
        assert!(!c.ac.als_display);
        assert_eq!(c.ac.disp_cap, 100);
        assert_eq!(c.ac.disp_floor, 15);
    }

    #[test]
    fn display_target_floor_cap_night() {
        let mut p = default_profile();
        p.als_display = true;
        // scale 1.0, cap 100 % -> full; scale 0 -> floor
        assert!((display_target_pct(1.0, &p, 12) - 1.0).abs() < 1e-9);
        assert!((display_target_pct(0.0, &p, 12) - 0.15).abs() < 1e-9);
        // cap 60 %: scale 1 -> 0.6
        p.disp_cap = 60;
        assert!((display_target_pct(1.0, &p, 12) - 0.6).abs() < 1e-9);
        // night cap 30 % only inside the window
        p.night_cap = 30;
        p.night_from = 22;
        p.night_to = 7;
        assert!((display_target_pct(1.0, &p, 23) - 0.3).abs() < 1e-9);
        assert!((display_target_pct(1.0, &p, 12) - 0.6).abs() < 1e-9);
        // floor always wins over night cap
        assert!(display_target_pct(0.0, &p, 23) >= 0.15);
    }

    #[test]
    fn night_window_wraps_midnight() {
        assert!(in_night(23, 22, 7));
        assert!(in_night(3, 22, 7));
        assert!(!in_night(12, 22, 7));
        // non-wrapping window
        assert!(in_night(13, 12, 14));
        assert!(!in_night(15, 12, 14));
        // same start+end hour = no window, not
        // 24 h cap (two free dropdowns; same hour reads as OFF)
        assert!(!in_night(0, 12, 12));
        assert!(!in_night(12, 12, 12));
        assert!(!in_night(23, 12, 12));
    }

    #[test]
    fn night_cap_below_floor_is_not_neutralized() {
        // night_cap=5 with disp_floor=15 used to sit at
        // 15 % floor all night — the floor must step down inside the night
        // window so an explicit cap is actually honored.
        let mut p = Config::default().ac;
        p.disp_floor = 15;
        p.disp_cap = 85;
        p.night_cap = 5;
        p.night_from = 22;
        p.night_to = 7;
        let t = display_target_pct(1.0, &p, 23);
        assert!(t <= 0.05 + 1e-9, "night cap was neutralized: {t}");
        // daytime: the floor still guards normally
        assert!(display_target_pct(1.0, &p, 12) >= 0.15);
    }
}
