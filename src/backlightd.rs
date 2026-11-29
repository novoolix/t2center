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
}

fn default_profile() -> Profile {
    Profile {
        dim_after: 60,
        link_kbd: true,
        als: false,
        kbd_max: 100,
        tb_max: 128,
        screen_off_blanks: false,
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

pub fn load_config(path: &str) -> Config {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// ambient-light scale 0.2..1.0 (calibrated on this MacBookPro16,1:
/// dark ≈0-300, screen-only ≈5k, lit room ≈12k, bright ≈34k)
pub fn als_scale(raw: i64) -> f64 {
    const DARK: i64 = 500;
    const MID: i64 = 6000;
    const FULL: i64 = 15000;
    if raw <= DARK {
        0.2
    } else if raw >= FULL {
        1.0
    } else if raw <= MID {
        0.2 + 0.3 * (raw - DARK) as f64 / (MID - DARK) as f64
    } else {
        0.5 + 0.5 * (raw - MID) as f64 / (FULL - MID) as f64
    }
}

/// keyboard level given state: idle phase (0 active, 1 dimmed, 2 off) and scale
pub fn kbd_level(max_pct: u32, scale: f64, phase: u8) -> u32 {
    let max = (max_pct.min(100) as f64 / 100.0 * 14660.0) as u32;
    match phase {
        0 => (max as f64 * scale) as u32,
        1 => (max as f64 * scale * 0.2).max(300.0) as u32,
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

fn open_evdev(p: &str) -> Option<OwnedFd> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(p)
        .ok()
        .map(|f| unsafe { OwnedFd::from_raw_fd(f.as_raw_fd()) })
}

struct InputWatcher {
    paths: Vec<PathBuf>,
    fds: Vec<(PathBuf, OwnedFd)>,
    last_event: std::time::Instant,
}

fn candidate_paths() -> Vec<PathBuf> {
    // stable-ish paths for the internal keyboard + trackpad on T2
    let mut v: Vec<PathBuf> = Vec::new();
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
        Self { paths: candidate_paths(), fds: Vec::new(), last_event: std::time::Instant::now() }
    }

    /// returns true if any activity happened since the last call
    fn poll(&mut self) -> bool {
        // (re)open missing fds
        self.paths = candidate_paths();
        self.fds.retain(|(_, f)| f.try_clone().is_ok());
        for p in &self.paths {
            if !self.fds.iter().any(|(q, _)| q == p) {
                if let Some(fd) = open_evdev(p.to_str().unwrap_or("")) {
                    self.fds.push((p.clone(), fd));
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
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(path) {
        use std::io::Write;
        let _ = f.write_all(val.as_bytes());
        let _ = f.flush();
    }
}

fn read_sys(path: &str) -> Option<i64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn ac_online() -> bool {
    read_sys("/sys/class/power_supply/macsmc-ac/online").unwrap_or(1) == 1
}

/// built-in panel DPMS state: any eDP connector "On" counts as screen on
/// (both muxed GPUs expose an eDP connector; only the active one is On)
fn screen_on() -> bool {
    let mut seen = false;
    if let Ok(rd) = std::fs::read_dir("/sys/class/drm") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.contains("eDP") {
                continue;
            }
            if let Ok(s) = std::fs::read_to_string(format!("/sys/class/drm/{name}/dpms")) {
                seen = true;
                if s.trim() == "On" {
                    return true;
                }
            }
        }
    }
    // no connector found: assume on (never blank blindly)
    !seen
}

fn als_raw() -> Option<i64> {
    // scan a few samples; the sensor occasionally returns 0 glitches
    let mut best = None;
    for _ in 0..3 {
        if let Some(v) = read_sys("/sys/bus/iio/devices/iio:device0/in_illuminance_raw") {
            if v > 0 {
                best = Some(v);
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    best.or_else(|| read_sys("/sys/bus/iio/devices/iio:device0/in_illuminance_raw"))
}

fn set_kbd_led(v: u32) {
    const P: &str = "/sys/class/leds/:white:kbd_backlight/brightness";
    if let Some(cur) = read_sys(P) {
        let cur = cur as u32;
        if cur == v {
            return;
        }
        // ramp gently (max ~0.3 s) so changes are not a hard flicker
        let step = 1500u32;
        let mut x = cur;
        while x != v {
            let d = if x < v { step.min(v - x) } else { step.min(x - v) };
            x = if x < v { x + d } else { x - d };
            write_sys(P, &x.to_string());
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    } else {
        write_sys(P, &v.to_string());
    }
}

/// sync the kernel touch-bar idle params (hid_appletb_kbd) with our schedule
fn set_tb_idle(dim_after: u64, last: &mut (u64, bool)) {
    // touch-bar dim/off are kernel-owned; mirror our dim schedule onto them.
    // dim_after=0 -> disable kernel autodim entirely (bar stays on).
    let want = (dim_after, dim_after != 0);
    if *last == want {
        return;
    }
    *last = want;
    write_sys("/sys/module/hid_appletb_kbd/parameters/autodim", if want.1 { "Y" } else { "N" });
    if dim_after > 0 {
        write_sys("/sys/module/hid_appletb_kbd/parameters/dim_timeout", &dim_after.to_string());
        write_sys(
            "/sys/module/hid_appletb_kbd/parameters/idle_timeout",
            &(dim_after + OFF_DELAY_S).to_string(),
        );
    }
}

fn set_kbd_idle(prof: &Profile, scale: f64, phase: u8) {
    if prof.link_kbd {
        set_kbd_led(kbd_level(prof.kbd_max, scale, phase));
    } else {
        set_kbd_led((prof.kbd_max.min(100) as f64 / 100.0 * 14660.0 * scale) as u32);
    }
}

fn current_active_brightness() -> u32 {
    std::fs::read_to_string("/etc/tiny-dfr/config.toml")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.trim().starts_with("ActiveBrightness"))
                .and_then(|l| l.split('=').nth(1))
                .and_then(|v| v.trim().parse::<u32>().ok())
        })
        .unwrap_or(128) // tiny-dfr default
}

/// set tiny-dfr ActiveBrightness (+ AdaptiveBrightness=false) and restart it,
/// rate-limited so the bar never flickers from ALS jitter
fn apply_tb_level(prof: &Profile, scale: f64, last_restart: &mut std::time::Instant, last_tb: &mut u32) {
    let want = if prof.als { (255.0 * scale.max(0.2) * (prof.tb_max as f64 / 255.0)) as u32 } else { prof.tb_max };
    if want == *last_tb {
        return;
    }
    if last_restart.elapsed().as_secs() < 300 && (*last_tb as i64 - want as i64).abs() < 60 {
        return; // small change within 5 min: skip (bar restart flickers)
    }
    let conf = "/etc/tiny-dfr/config.toml";
    // never rewrite tiny-dfr's config when nothing changed (install-safe)
    if !prof.als && want == current_active_brightness() {
        *last_tb = want;
        return;
    }
    if let Ok(s) = std::fs::read_to_string(conf) {
        let mut out = String::new();
        let mut done_ad = false;
        for line in s.lines() {
            let t = line.trim();
            if t.starts_with("AdaptiveBrightness") {
                out.push_str("AdaptiveBrightness = false");
                done_ad = true;
            } else if t.starts_with("ActiveBrightness") {
                out.push_str(&format!("ActiveBrightness = {want}"));
            } else {
                out.push_str(line);
            }
            out.push('\n');
        }
        if !done_ad {
            out.push_str("AdaptiveBrightness = false\n");
        }
        let _ = std::fs::write("/etc/tiny-dfr/.backlightd.tmp", &out);
        let _ = std::process::Command::new("mv").args(["-f", "/etc/tiny-dfr/.backlightd.tmp", conf]).status();
        let _ = std::process::Command::new("systemctl").args(["restart", "tiny-dfr"]).status();
        *last_tb = want;
        *last_restart = std::time::Instant::now();
    }
}

pub fn run() {
    let cfg0 = load_config(CONFIG_PATH);
    let mut watcher = InputWatcher::new();
    let mut mtime: Option<std::time::SystemTime> =
        std::fs::metadata(CONFIG_PATH).ok().and_then(|m| m.modified().ok());
    let mut cfg = cfg0;
    let mut last_tb: u32 = u32::MAX;
    let mut last_tb_idle: (u64, bool) = (u64::MAX, false);
    let mut last_restart = std::time::Instant::now();
    let mut cur_scale = 1.0f64; // hysteresis state for the ALS level

    loop {
        // hot-reload config on change
        if let Ok(m) = std::fs::metadata(CONFIG_PATH) {
            if let Ok(t) = m.modified() {
                if Some(t) != mtime {
                    mtime = Some(t);
                    cfg = load_config(CONFIG_PATH);
                    last_tb = u32::MAX;
                }
            }
        }
        let prof = if ac_online() { cfg.ac } else { cfg.battery };
        watcher.poll();
        let idle = watcher.idle_secs();

        // ALS level (smoothed; only commit changes > 5 %)
        let scale = if prof.als {
            let raw = als_raw().unwrap_or(15000);
            let s = als_scale(raw);
            if (s - cur_scale).abs() > 0.05 {
                cur_scale = s;
            }
            cur_scale
        } else {
            cur_scale = 1.0;
            1.0
        };

        // idle phase: 0 active, 1 dimmed (announcement), 2 off
        let phase = if prof.screen_off_blanks && !screen_on() {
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

        set_kbd_idle(&prof, scale, phase);
        set_tb_idle(prof.dim_after, &mut last_tb_idle);
        apply_tb_level(&prof, scale, &mut last_restart, &mut last_tb);

        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // 100 % at scale 1.0, active phase = full max
        assert_eq!(kbd_level(100, 1.0, 0), 14660);
        // announcement phase = 20 % with a floor
        assert_eq!(kbd_level(100, 1.0, 1), (14660.0 * 0.2) as u32);
        assert_eq!(kbd_level(0, 1.0, 1), 300); // floor even at 0 %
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
    fn config_defaults_on_partial_json() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c.ac, default_profile());
        assert_eq!(c.battery.dim_after, 60);
        assert!(!c.ac.screen_off_blanks);
    }
}
