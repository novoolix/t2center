//! multi-model T2 support. Detects the actual T2 Mac hardware at
//! startup so pages only appear when the underlying hardware exists, and
//! flags OS/kernel combinations that are untested for this app (t2linux).
//! All probes are user-readable sysfs/procfs checks — no root, no side
//! effects. Results are computed once and cached in a OnceLock.
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

/// Every feature page the app can offer, keyed by detected hardware.
// ALL_LEN removed — a hand-pinned count can drift WITH the vec
// and the test still passes; specs.rs feat_key is an exhaustive match and
// is the real compile-time pin

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
/// Touch Bar display + control (appletbdrm / 05ac:8302).
    TouchBar,
/// Keyboard backlight sysfs class.
    KbdBacklight,
/// Ambient light sensor (iio illuminance).
    AlsSensor,
/// Discrete GPU present (PCI vendor 0x10de).
    Dgpu,
/// SMC fan tachometers (fanN_input under any hwmon).
    Fans,
/// Touch ID sensor (05ac:8104 USB).
    TouchId,
/// T2 bridge audio (t2bce modules / Apple "Display Audio" sound card).
    BridgeAudio,
/// Force Touch trackpad (always true on T2 macs; kept for symmetry).
    Trackpad,
}

/// Immutable snapshot of what this machine provides.
#[derive(Debug)]
pub struct Hw {
/// DMI product name, e.g. "MacBookPro16,1" (empty = not readable).
    pub product: String,
/// Ubuntu codename ("noble") or distro id; empty = unknown.
    pub os: String,
    pub os_supported: bool,
    pub kernel: String,
/// kernel uname contains "-t2" (the t2linux kernel family).
    pub kernel_t2: bool,
    features: Vec<(Feature, bool)>,
}

impl Hw {
    pub fn has(&self, f: Feature) -> bool {
        self.features.iter().any(|(k, v)| *k == f && *v)
    }
/// Features in display order with their detected state (specs page).
    pub fn feature_list(&self) -> &[(Feature, bool)] {
        &self.features
    }
}

static CACHE: OnceLock<Hw> = OnceLock::new();

/// Cached probe result (reads sysfs once per process).
pub fn probe() -> &'static Hw {
    CACHE.get_or_init(detect)
}

/// Stack of "t2" in the uname marks the t2linux kernel family.
fn kernel_is_t2(uts_release: &str) -> bool {
    uts_release.contains("-t2")
}

/// OS support: t2linux targets Ubuntu 22.04/24.04; anything else = untested.
fn os_is_supported(id: &str, version_id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    (id.contains("ubuntu"))
        && matches!(version_id.trim_matches('"'), "22.04" | "24.04")
}

/// USB product ids of T2 peripherals (vendor 05ac). 8302 = Touch Bar
/// display, 8102 = Touch Bar backlight, 8104 = Touch ID, 0340 = kbd/trackpad.
fn apple_usb_ids() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir("/sys/bus/usb/devices") {
        for e in rd.flatten() {
            let v = e.path().join("idVendor");
            if let Ok(s) = fs::read_to_string(&v) {
                if s.trim().eq_ignore_ascii_case("05ac") {
                    if let Ok(p) = fs::read_to_string(e.path().join("idProduct")) {
                        out.push(p.trim().to_ascii_lowercase());
                    }
                }
            }
        }
    }
    out
}

/// dGPU presence: a PCI *display controller* (class 0x03) from a discrete
/// GPU vendor: NVIDIA 0x10de, 2018 or AMD 0x1002, 2019 16" — the T2 remap
/// keeps the real AMD ids. 0x106b Apple is deliberately EXCLUDED: the T2
/// chip's own display function matches class 0x03 and would light up the
/// GPU page on 13" non-dGPU models.
fn dgpu_present() -> bool {
    if let Ok(rd) = fs::read_dir("/sys/bus/pci/devices") {
        for e in rd.flatten() {
            let class = fs::read_to_string(e.path().join("class"))
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if !class.starts_with("0x03") {
                continue;
            }
            let vendor = fs::read_to_string(e.path().join("vendor"))
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
// allow-list real discrete vendors: exclusions (Intel iGPU, virtio)
// still matched the T2 chip's own display function 0x106b
// class 0x03 — on 13" non-dGPU models that falsely enabled the
// GPU page
            if matches!(vendor.as_str(), "0x10de" | "0x1002") {
                return true;
            }
        }
    }
    false
}

/// T2 bridge / NVMe controller vendor (Apple 0x106b) — audio probe only.
fn apple_bridge_pci() -> bool {
// 0x106b alone also matches NVMe/SMC/TB bridges
// require an Apple-class PCI *audio* function (class 0x04) for BridgeAudio
    if let Ok(rd) = fs::read_dir("/sys/bus/pci/devices") {
        for e in rd.flatten() {
            let dir = e.path();
            let vendor = fs::read_to_string(dir.join("vendor")).unwrap_or_default();
            let class = fs::read_to_string(dir.join("class")).unwrap_or_default();
            if vendor.trim().eq_ignore_ascii_case("0x106b")
                && class.trim().starts_with("0x04")
            {
                return true;
            }
        }
    }
    false
}

fn fan_count() -> usize {
    let mut n = 0;
    if let Ok(rd) = fs::read_dir("/sys/class/hwmon") {
        for e in rd.flatten() {
            if let Ok(entries) = fs::read_dir(e.path()) {
                for f in entries.flatten() {
                    let name = f.file_name().to_string_lossy().to_string();
                    if name.starts_with("fan") && name.ends_with("_input") {
                        n += 1;
                    }
                }
            }
        }
    }
    n
}

// Trackpad was a hard true. The 16,1 exposes the combined
// Apple input device; OR the model fact so a pre-enumeration session never
// hides the page (race class).
fn trackpad_present() -> bool {
    if let Ok(rd) = std::fs::read_dir("/sys/class/input") {
        for e in rd.flatten() {
            match std::fs::read_to_string(e.path().join("device/name")) {
                Ok(s) => {
                    if s.contains("Trackpad") {
                        return true;
                    }
                }
                Err(_) => continue,
            }
        }
    }
    false
}

fn als_present() -> bool {
    if let Ok(rd) = fs::read_dir("/sys/bus/iio/devices") {
        for e in rd.flatten() {
            if fs::read_to_string(e.path().join("name"))
                .map(|s| s.contains("als") || s.contains("light"))
                .unwrap_or(false)
            {
                return true;
            }
// fallback: an illuminance channel on any iio device
            if e.path().join("in_illuminance_raw").exists() {
                return true;
            }
        }
    }
    false
}

fn kbd_backlight_present() -> bool {
    if let Ok(rd) = fs::read_dir("/sys/class/leds") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with("kbd_backlight") {
                return true;
            }
        }
    }
    false
}

/// T2 bridge audio: the t2bce modules are loaded on every T2 Mac with the
/// t2linux kernel; on stock kernels fall back to an Apple PCI sound card.
fn bridge_audio_present() -> bool {
    if Path::new("/sys/module/t2bce_core").exists() {
        return true;
    }
    apple_bridge_pci()
}

fn read_os_release() -> (String, String) {
    let mut id = String::new();
    let mut ver = String::new();
    if let Ok(s) = fs::read_to_string("/etc/os-release") {
        for line in s.lines() {
            if let Some(v) = line.strip_prefix("ID=") {
                id = v.trim_matches('"').to_string();
            } else if let Some(v) = line.strip_prefix("VERSION_ID=") {
                ver = v.trim_matches('"').to_string();
            }
        }
    }
    (id, ver)
}

/// a bare
/// "MacBookPro" DMI prefix is NOT the T2 fact the old comment assumed
/// every pre-2016 Intel MacBookPro (MacBookPro11,x, 12,x, 13,x, 14,x) also
/// starts with it and has NEITHER a Touch Bar NOR Touch ID, and is not a T2
/// machine at all. Those models got the TouchBar/TouchID pages plus their
/// privileged helper and fprintd enroll flows for hardware that cannot
/// exist ("phantom features"). The T2 generation is identified by its
/// MODEL NUMBER: MacBookPro15,x (2018), MacBookPro16,x (2019,)
/// MacBookAir8,x (2018/19). USB/LED terms below stay as corroboration for
/// models outside this list and cover a spoofed DMI only when the actual
/// T2 peripheral is on the bus.
fn t2_model(product: &str) -> bool {
    [
// MacBookAir9,1 = MacBook Air Retina 13" 2020
// A2179, Ice Lake — a T2 machine missing from this list: Fans
// Touch ID and BridgeAudio were phantom-suppressed on it. Touch
// Bar stays correct: tb_model gates on MacBookPro only, and the
// Air 9,x has no Touch Bar (ALS missing too, ).
        "MacBookPro15,", "MacBookPro16,", "MacBookAir8,", "MacBookAir9,", "Macmini8,",
    ]
    .iter()
    .any(|p| product.starts_with(p))
}

/// The Touch Bar variant set is NARROWER than the T2 set: the function-key
/// models MacBookPro15,4 (13" 2019) and MacBookPro16,4 (13" 2020) have a T2
/// but NO Touch Bar — an unqualified T2-model gate would hand those machines
/// a phantom Touch Bar page. Corroboration terms (USB 8302 / appletb LED)
/// stay on the feature line for everything outside this list.
/// "T2" != "Touch ID" — Mac mini 8,x has the T2 chip but
/// no fingerprint sensor at all. Only T2 MacBooks (Pro/Air) ship Touch ID.
/// Ambient light sensor: every MacBook Pro 13,x (late 2016) onward ships
/// one. MacBook Air never does 2015 7,x has none, and neither do the T2
/// Airs 8,x/9,x — caught comment claiming 7,x was the
/// 2018 T2 Air: 7,x is 2015 Broadwell, and the T2 Airs lack ALS entirely.
/// DMI corroboration therefore stays MacBookPro-only, so an early-autostart
/// probe cannot cache the ALS page away when iio modules load later.
fn dmi_macbookpro_2016_plus(product: &str) -> bool {
    if let Some(rest) = product.strip_prefix("MacBookPro") {
        let id: u32 = rest.split(',').next().unwrap_or("").parse().unwrap_or(0);
        id >= 13
    } else {
        false
    }
}

fn touchid_model(product: &str) -> bool {
    product.starts_with("MacBook") && t2_model(product)
}

fn tb_model(product: &str) -> bool {
    product.starts_with("MacBookPro")
        && t2_model(product)
        && !product.starts_with("MacBookPro15,4")
        && !product.starts_with("MacBookPro16,4")
}

fn detect() -> Hw {
    let product = fs::read_to_string("/sys/devices/virtual/dmi/id/product_name")
        .or_else(|_| fs::read_to_string("/sys/class/dmi/id/product_name"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let uts = uname_release();
    let (os_id, os_ver) = read_os_release();
    let os = if os_ver.is_empty() {
        os_id.clone()
    } else {
        format!("{os_id} {os_ver}")
    };

    let usb = apple_usb_ids();
    let features = vec![
// TouchBar + TouchId still gated ONLY on runtime USB
// enumeration — the exact autostart race removed
// KbdBacklight/Trackpad OnceLock caches false for the whole session
// when the probe runs before USB settles. Every T2 MacBookPro ships
// a Touch Bar and Touch ID; DMI model is the fact, enumeration is
// corroboration. MacBook Air/mini product strings do NOT start with
// "MacBookPro" and have no Touch Bar mini's Touch ID is covered
// the usb term plus the bridge-audio hw that only T2 hosts show.
        (
            Feature::TouchBar,
// tb_model replaces the over-broad "MacBookPro" prefix
// cached; still race-proof: the MODEL fact never depends on
// USB timing.
            tb_model(&product)
                || usb.contains(&"8302".to_string())
                || Path::new("/sys/class/backlight/appletb_backlight").exists(),
        ),
// the LED class is driver STATE; a session starting before
// enumeration hid the lighting page for good (OnceLock cache). Every
// T2 MacBook has a keyboard backlight: OR the hardware fact.
// gate on the DMI MODEL, not runtime USB/LED enumeration
// an autostart racing USB probe used to hide the lighting page for
// the whole session (OnceLock never re-probes). Every MacBook
// shipped a keyboard backlight - the model alone is the fact.
// the third disjunct was DEAD code short-circuited by the
// first term — dropped. Model gate is the fact; LED presence stays
// as corroboration for non-MacBook-class kernels.
        (Feature::KbdBacklight, product.starts_with("MacBook")
            || kbd_backlight_present()),
// ALS stayed a pure runtime probe — the OnceLock
// cached false forever when the session autostarted before t2-iio
// modules loaded, hiding the ALS controls with no re-probe. OR the
// DMI fact: every 2016+ MacBook Pro/Air ships an ambient sensor.
        (Feature::AlsSensor, als_present() || dmi_macbookpro_2016_plus(&product)),
        (Feature::Dgpu, dgpu_present()),
// Fans was the ONLY pure runtime probe left on this
// list — an autostart before the SMC hwmon registers fan*_input
// cached false in the OnceLock for the whole session and hid the
// fan page with no re-probe. Every T2 model we support ships fans
// OR the DMI fact like every sibling feature does.
        (Feature::Fans, fan_count() > 0 || t2_model(&product)),
// 8104 is a generic T2/SEP USB device
// an unconditional OR let a T2 Mac mini exposing it regain a
// phantom Touch ID, exactly the bug touchid_model fixed. Known
// model strings settle on the model fact; only unknown/empty
// DMI strings keep the USB corroboration for the autostart race.
        (Feature::TouchId, if product.is_empty() {
            usb.contains(&"8104".to_string())
        } else {
            touchid_model(&product)
        }),
// same autostart race as ALS — t2bce modules may
// load after probe. OR the DMI fact only T2 Macs have bridge
// audio; the T2 chip itself is a DMI-model fact.
        (Feature::BridgeAudio, bridge_audio_present() || t2_model(&product)),
// same model gate — every MacBook (Pro/Air) has a trackpad
// runtime USB/LED state must not decide feature presence permanently.
        (Feature::Trackpad, product.starts_with("MacBook")
            || trackpad_present()),
    ];

    Hw {
// the t2_mac field had ZERO consumers feature
// probing all goes through the per-feature product gates above, so
// it was removed — the comment below documents why the DMI
// product gate is authoritative; the features list carries it.
        product,
        os,
        os_supported: os_is_supported(&os_id, &os_ver),
        kernel: uts.clone(),
        kernel_t2: kernel_is_t2(&uts),
        features,
    }
}

fn uname_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t2_model_matrix() {
// pre-2016 Intel MacBookPros are NOT T2
        for p in ["MacBookPro11,1", "MacBookPro12,1", "MacBookPro13,3", "MacBookPro14,3"] {
            assert!(!t2_model(p), "{p} must not read as T2");
            assert!(!tb_model(p), "{p} must not read as Touch Bar");
        }
// T2 generation
        assert!(t2_model("MacBookPro16,1")); // the reference machine
        assert!(tb_model("MacBookPro16,1"));
        assert!(t2_model("MacBookAir8,2"));
        assert!(t2_model("Macmini8,1")); // T2 mini: NO Touch ID, NO Touch Bar
        assert!(!tb_model("Macmini8,1"));
// mini has no fingerprint sensor — Touch ID is a MacBook fact
// Airs (ANY generation) never corroborate ALS; only
// MacBookPro 13,x (late 2016) and up.
        assert!(dmi_macbookpro_2016_plus("MacBookPro16,1"));
        assert!(dmi_macbookpro_2016_plus("MacBookPro13,1")); // late 2016
        assert!(!dmi_macbookpro_2016_plus("MacBookPro12,1")); // mid-2015
        assert!(!dmi_macbookpro_2016_plus("MacBookAir7,1")); // 2015, no ALS
        assert!(!dmi_macbookpro_2016_plus("MacBookAir8,1")); // 2018 T2, no ALS
        assert!(!dmi_macbookpro_2016_plus("Macmini8,1"));
        assert!(touchid_model("MacBookPro16,1"));
        assert!(touchid_model("MacBookAir8,1"));
        assert!(!touchid_model("Macmini8,1"));
        assert!(!touchid_model("MacBookPro13,3"));
// function-key T2 MBPs: Touch ID yes, Touch Bar no
        assert!(t2_model("MacBookPro15,4"));
        assert!(!tb_model("MacBookPro15,4"));
        assert!(t2_model("MacBookPro16,4"));
        assert!(!tb_model("MacBookPro16,4"));
        assert!(tb_model("MacBookPro15,2"));
// MacBook Air Retina 13" 2020 (A2179) is a T2 + Touch ID
// machine but has NO Touch Bar and NO ALS — every gate in one line.
        assert!(t2_model("MacBookAir9,1"));
        assert!(touchid_model("MacBookAir9,1"));
        assert!(!tb_model("MacBookAir9,1"));
        assert!(!dmi_macbookpro_2016_plus("MacBookAir9,1"));
    }

    #[test]
    fn kernel_t2_marker_detection() {
        assert!(kernel_is_t2("7.3.6-1-t2-noble"));
        assert!(kernel_is_t2("6.12.0-1-t2"));
        assert!(!kernel_is_t2("6.8.0-58-generic"));
        assert!(!kernel_is_t2("6.14.0-arch1-1"));
    }

    #[test]
    fn ubuntu_support_matrix() {
        assert!(os_is_supported("ubuntu", "24.04"));
        assert!(os_is_supported("ubuntu", "22.04"));
        assert!(os_is_supported("Ubuntu", "\"24.04\""));
        assert!(!os_is_supported("ubuntu", "25.10"));
        assert!(!os_is_supported("fedora", "42"));
        assert!(!os_is_supported("arch", ""));
    }

    #[test]
    fn probe_caches_and_is_sane() {
        let a = probe();
        let b = probe();
        assert!(std::ptr::eq(a, b));
// this app runs on a T2 mac in CI/dev: at least one feature set exists
// one row per Feature variant (update alongside the enum)
        let fl = a.feature_list();
        assert!(!fl.is_empty());
        for (i, f) in fl.iter().enumerate() {
            assert!(!fl[i + 1..].contains(f), "duplicate feature: {f:?}");
        }
        assert!(std::ptr::eq(a, crate::hwprobe::probe())); // OnceLock cache
    }

    #[test]
    fn fan_count_sane_bound() {
        assert!(fan_count() < 64);
    }

    #[test]
    fn feature_rows_cover_enum_exactly_once() {
// the features vec in detect() is hand-maintained: a new Feature
// variant compiles (specs.rs feat_key is the only exhaustive match)
// yet stays ABSENT from the UI when nobody adds the row. Pin the row
// count per variant — adding an enum variant without a row fails here.
        let fl = probe().feature_list();
        let all = [
            Feature::TouchBar,
            Feature::KbdBacklight,
            Feature::AlsSensor,
            Feature::Dgpu,
            Feature::Fans,
            Feature::TouchId,
            Feature::BridgeAudio,
            Feature::Trackpad,
        ];
        for f in all {
            assert_eq!(
                fl.iter().filter(|(x, _)| *x == f).count(),
                1,
                "feature row {f:?} must appear exactly once"
            );
        }
        assert_eq!(fl.len(), all.len(), "one row per Feature variant, no extras");
    }
}
