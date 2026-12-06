// Live hardware sensors (read-only; no root needed for any of these paths).
// Discovery is by hwmon `name` (hwmon numbering is not stable across boots)
// not by fixed hwmonN paths. Key sensors on macsmc_hwmon (T2)
// temp12 = TCXC (CPU max package core), temp16 = TC0P (CPU proximity)
// fan1/fan2 = the two T2 fans. coretemp gives per-core temps as fallback.

use std::fs;

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

fn read_i64(path: &str) -> Option<i64> {
    read_trimmed(path)?.parse().ok()
}

/// Machine uptime in seconds from /proc/uptime. The first field carries a
/// fractional part ("218575.13"), so it must go through f64, not an
/// integer parse.
pub fn uptime_secs() -> Option<u64> {
    let raw = read_trimmed("/proc/uptime")?;
    let secs: f64 = raw.split_whitespace().next()?.parse().ok()?;
    Some(secs as u64)
}

/// Find the hwmon dir whose `name` file equals `name`.
/// The sysfs hwmon index is stable for the machine's uptime, so the
/// discovery scan (reads every hwmon*/name) is cached per process.
pub fn hwmon_by_name(name: &str) -> Option<String> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static CACHE: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
    }
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if !c.contains_key(name) {
            let found = hwmon_discover(name);
            c.insert(name.to_string(), found);
        }
        c[name].clone()
    })
}

fn hwmon_discover(name: &str) -> Option<String> {
    let mut entries: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir("/sys/class/hwmon") {
        for e in rd.flatten() {
            let p = e.path().join("name");
            if let Some(n) = read_trimmed(p.to_str()?) {
                if n == name {
                    entries.push(e.path().to_string_lossy().into_owned());
                }
            }
        }
    }
// Prefer the lexicographically first for determinism.
    entries.sort();
    entries.into_iter().next()
}

/// Find a tempN_input in `hwmon_dir` whose tempN_label contains `label_substr`.
fn temp_by_label(hwmon_dir: &str, label_substr: &str) -> Option<f64> {
    for i in 1..=40 {
        let label_path = format!("{hwmon_dir}/temp{i}_label");
        if let Ok(label) = fs::read_to_string(&label_path) {
            if label.contains(label_substr) {
                if let Some(v) = read_i64(&format!("{hwmon_dir}/temp{i}_input")) {
                    return Some(v as f64 / 1000.0);
                }
            }
        }
    }
    None
}

pub fn cpu_package_temp() -> Option<f64> {
    if let Some(dir) = hwmon_by_name("macsmc_hwmon") {
        if let Some(v) = temp_by_label(&dir, "(TCXC)") {
            return Some(v);
        }
    }
// Fallback: coretemp "Package id 0", else max over core temps.
    if let Some(dir) = hwmon_by_name("coretemp") {
        if let Some(v) = temp_by_label(&dir, "Package id 0") {
            return Some(v);
        }
        let mut max = f64::MIN;
        let mut any = false;
        for i in 1..=32 {
            if let Some(v) = read_i64(&format!("{dir}/temp{i}_input")) {
                max = max.max(v as f64 / 1000.0);
                any = true;
            } else {
                break;
            }
        }
        if any {
            return Some(max);
        }
    }
    None
}

/// Fan tachometer values from macsmc_hwmon, one entry per fan the hardware
/// actually exposes fan1..fanN_input: discovered, not hardcoded: 16" models
/// have two fans, 13"/mini have one, iMacs up to three.
pub fn fan_rpms() -> Vec<u32> {
    let Some(dir) = hwmon_by_name("macsmc_hwmon") else {
        return Vec::new();
    };
    fan_indices(&dir)
        .into_iter()
        .filter_map(|i| read_i64(&format!("{dir}/fan{i}_input")).map(|v| v as u32))
        .collect()
}

/// Highest rpm the installed fans report as their hardware ceiling.
/// Used for a fixed rpm axis: a 13" machine spins near 7000, a 16"
/// one near 5600, so the axis must follow the hardware, not a guess.
pub fn fan_max_rpm() -> Option<u32> {
    let dir = hwmon_by_name("macsmc_hwmon")?;
    let mut hi: Option<u32> = None;
    for i in fan_indices(&dir) {
        if let Some(v) = read_i64(&format!("{dir}/fan{i}_max")) {
            if v > 0 {
                hi = Some(hi.map_or(v as u32, |h| h.max(v as u32)));
            }
        }
    }
    hi
}

/// Discover fan channel indices by scanning fanN_input files.
fn fan_indices(dir: &str) -> Vec<u32> {
    let mut idx: Vec<u32> = std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flat_map(|rd| rd.flatten())
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let rest = n.strip_prefix("fan")?.strip_suffix("_input")?;
            rest.parse::<u32>().ok()
        })
        .collect();
    idx.sort_unstable();
    idx
}

/// capacity %, status string, None if no battery iMac/MP.
pub fn battery() -> Option<(u32, String)> {
    let cap = read_i64("/sys/class/power_supply/macsmc-battery/capacity")?;
    let status = read_trimmed("/sys/class/power_supply/macsmc-battery/status")
        .unwrap_or_else(|| "Unknown".into());
    Some((cap as u32, status))
}

/// Full battery readout for the dashboard card and specs page.
/// Kernel power_supply units: energy = µWh, power = µW.
/// Health state of health = energy_full / energy_full_design same ratio
/// UPower reports as "capacity"; wear = 100 - health. Runtime estimate
/// energy_now / power_now while discharging kernel TIME_TO_EMPTY is 0 on
/// macsmc, so we compute it ourselves when the driver does not fill it.
#[derive(Clone, Debug)]
pub struct BattInfo {
    pub status: String,
    pub energy_now_wh: f64,
    pub energy_full_wh: Option<f64>,
/// None when energy_full_design is unavailable, never fake a design figure.
    pub design_wh: Option<f64>,
    pub power_w: f64,
    pub cycles: Option<i64>,
    pub health: String,
    pub wear_pct: Option<f64>,
/// Estimated minutes to empty (discharging) or to full (charging).
    pub minutes_left: Option<i64>,
/// State of health in percent (energy_full / energy_full_design).
/// None when design capacity is unknown, never fake 100 %/0 % wear.
    pub soh_pct: Option<f64>,
}

/// Wear-based condition grade as a locale key. The kernel "health" sysfs
/// field is a static factory attribute (almost always "Good") and says
/// nothing about wear; industry convention: <80% SoH -> service the
/// battery (what macOS labels "Service Recommend"/"Service Battery").
pub fn soh_grade(soh_pct: f64) -> &'static str {
    if soh_pct >= 90.0 {
        "b-grade-high"
    } else if soh_pct >= 80.0 {
        "b-grade-good"
    } else if soh_pct >= 70.0 {
        "b-grade-fair"
    } else {
        "b-grade-service"
    }
}

pub fn battery_info() -> Option<BattInfo> {
    let base = "/sys/class/power_supply/macsmc-battery";
    let status = read_trimmed(&format!("{base}/status")).unwrap_or_else(|| "Unknown".into());
    let energy_now_wh = read_i64(&format!("{base}/energy_now"))? as f64 / 1_000_000.0;
// energy_full==0 is an uncalibrated placeholder, not a capacity
    let energy_full_wh = read_i64(&format!("{base}/energy_full"))
        .map(|v| v as f64 / 1_000_000.0)
        .filter(|v| *v > 0.0);
    let design_wh = read_i64(&format!("{base}/energy_full_design"))
        .map(|v| v as f64 / 1_000_000.0)
// 0 is the uncalibrated-driver placeholder, never a "0 Wh Original"
        .filter(|v| *v > 0.0);
    let power_w = read_i64(&format!("{base}/power_now"))
        .map(|v| v as f64 / 1_000_000.0)
        .unwrap_or(0.0);
    let cycles = read_i64(&format!("{base}/cycle_count"));
    let health = read_trimmed(&format!("{base}/health")).unwrap_or_else(|| "Unknown".into());
// both readings must genuinely exist; guard band can push energy_full
// over design -> cap SoH at 100, wear >= 0
// both readings must genuinely exist energy_full==0 = uncalibrated, not
// "0% health"; guard band can push energy_full over design -> cap at 100
    let soh_raw = match (energy_full_wh, design_wh) {
        (Some(f), Some(d)) if d > 0.0 && f > 0.0 => Some((f / d * 100.0).clamp(1.0, 100.0)),
        _ => None,
    };
    let wear_pct = soh_raw.map(|soh| (100.0 - soh).clamp(0.0, 100.0));
    let tte = read_i64(&format!("{base}/time_to_empty_now")).unwrap_or(0);
    let ttf = read_i64(&format!("{base}/time_to_full_now")).unwrap_or(0);
// bind the time source to the STATUS so number and runtime/charge-time
// label can never disagree (a stale tte while charging must not win)
    let charging = status.eq_ignore_ascii_case("Charging");
    let minutes_left = if charging {
        if ttf > 0 {
            Some(ttf / 60)
        } else if power_w.abs() > 0.1 {
// battery-reported charge watt only: the AC adapter reading
// includes system draw and would fake a too-short time.
// NO `?` here: it would poison the whole battery_info card
// vanishes just because the time ESTIMATE lacks a capacity.
            match energy_full_wh {
// guard band: energy_now can exceed energy_full -> no real
// gap, no fake "1 min". CV-phase current taper inflates the
// estimate -> 12 h sanity cap.
                Some(full) if full - energy_now_wh > 0.0 =>
                    Some(((full - energy_now_wh) / power_w.abs() * 60.0)
                        .clamp(1.0, 720.0) as i64),
                _ => None,
            }
        } else {
            None
        }
    } else if tte > 0
        && !status.eq_ignore_ascii_case("Full")
        && !status.eq_ignore_ascii_case("Not charging")
    {
        Some(tte / 60)
    } else if power_w.abs() > 0.1
        && energy_now_wh > 0.0
        && status.eq_ignore_ascii_case("Discharging")
    {
// magnitude: some drivers sign power_now negative on discharge
// energy_now == 0 is the driver placeholder -> no "1 min" fake
        Some((energy_now_wh / power_w.abs() * 60.0).clamp(1.0, 1440.0) as i64)
    } else {
        None
    };
// 0 min is a sysfs placeholder, not an estimate -> show nothing
    let minutes_left = minutes_left.filter(|m| *m > 0);
    Some(BattInfo {
        status,
        energy_now_wh,
        energy_full_wh,
        design_wh,
        power_w,
        cycles,
        health,
        wear_pct,
        minutes_left,
        soh_pct: soh_raw,
    })
}

/// Current frequency operating range (GHz) from cpufreq scaling bounds
/// used to plot the CPU-takt sparkline at its REAL scale instead of
/// auto-ranging noise to full height.
pub fn cpu_freq_bounds_ghz() -> Option<(f64, f64)> {
// aggregate over ALL cores with cpufreq: the average samples every core
// so the axis must span what the average can reach a single core can be
// heterogeneous or offline. kHz -> GHz.
    let rd = std::fs::read_dir("/sys/devices/system/cpu").ok()?;
    let mut lo_a = f64::INFINITY;
    let mut hi_a = 0.0f64;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.len() <= 3
            || !name.starts_with("cpu")
            || !name[3..].chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let base = format!("/sys/devices/system/cpu/{name}/cpufreq");
// scaling_max_freq = the governor's CURRENT ceiling battery/TDP
// throttled, matching what scaling_cur_freq can actually reach
// cpuinfo_max_freq only as fallback -> axis top stays honest so the
// curve does not stick in the lower third under throttling.
        let hi = read_trimmed(&format!("{base}/scaling_max_freq"))
            .and_then(|v| v.parse::<f64>().ok())
            .or_else(|| {
                read_trimmed(&format!("{base}/cpuinfo_max_freq"))
                    .and_then(|v| v.parse::<f64>().ok())
            });
        let (Some(lo), Some(hi)) = (
            read_trimmed(&format!("{base}/scaling_min_freq")).and_then(|v| v.parse::<f64>().ok()),
            hi,
        ) else {
            continue;
        };
        let (lo, hi) = (lo / 1_000_000.0, hi / 1_000_000.0);
        if hi > lo {
            lo_a = lo_a.min(lo);
            hi_a = hi_a.max(hi);
        }
    }
    if hi_a > lo_a && lo_a.is_finite() {
        Some((lo_a, hi_a))
    } else {
        None
    }
}

/// Average current CPU frequency in MHz over all online cpu* cpufreq dirs.
pub fn cpu_avg_freq_mhz() -> Option<f64> {
    let mut sum = 0i64;
    let mut n = 0i64;
    if let Ok(rd) = fs::read_dir("/sys/devices/system/cpu") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.len() <= 3
                || !name.starts_with("cpu")
                || !name[3..].chars().all(|c| c.is_ascii_digit())
            {
                continue;
            }
            if let Some(khz) = read_i64(&format!("{}/cpufreq/scaling_cur_freq", e.path().display())) {
                sum += khz;
                n += 1;
            }
        }
    }
    if n == 0 {
        None
    } else {
        Some(sum as f64 / n as f64 / 1000.0)
    }
}

/// dGPU state: (present, power_state e.g. "D3cold"|"D0", blacklisted).
pub fn dgpu_state() -> (bool, String, bool) {
    const PCI: &str = "0000:03:00.0";
    let present = std::path::Path::new(&format!("/sys/bus/pci/devices/{PCI}")).exists();
    let power = if present {
        read_trimmed(&format!("/sys/bus/pci/devices/{PCI}/power_state")).unwrap_or_default()
    } else {
        String::new()
    };
    let blacklisted = fs::read_to_string("/etc/modprobe.d/blacklist-amdgpu.conf")
        .map(|c| c.contains("blacklist amdgpu"))
        .unwrap_or(false);
    (present, power, blacklisted)
}

/// Whether the amdgpu kernel module is currently loaded.
pub fn amdgpu_loaded() -> bool {
    std::path::Path::new("/sys/module/amdgpu").exists()
}

/// EFI gpu-power-prefs mux value (gmux boot order): byte after the 4-byte
/// attribute header. Some(1) = Intel-first (safe to switch the dGPU off)
/// Some(7) = AMD-first, None = variable not readable/absent.
pub fn gpu_mux() -> Option<u8> {
    let rd = fs::read_dir("/sys/firmware/efi/efivars").ok()?;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("gpu-power-prefs-") {
            let bytes = fs::read(e.path()).ok()?;
            if bytes.len() >= 5 {
                return Some(bytes[4]);
            }
        }
    }
    None
}

/// Driver that owns the internal eDP panel ("i915" | "amdgpu" |...).
pub fn panel_driver() -> Option<String> {
    let rd = fs::read_dir("/sys/class/drm").ok()?;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
// connector dirs look like card1-eDP-1; the driver lives on the card
        let card = name.split('-').next()?;
        if !name.contains("-eDP-") {
            continue;
        }
        let link = fs::read_link(format!("/sys/class/drm/{card}/device/driver")).ok()?;
        return link.file_name().map(|s| s.to_string_lossy().into_owned());
    }
    None
}


/// Current power-management state (all readable without root on this box).
pub struct PowerState {
    pub no_turbo: bool,
    pub max_perf_pct: u32,
    pub epp_ac: String,
    pub pl1_w: f64,
    pub pl2_w: f64,
    /// package power the chip itself declares as its ceiling
    /// (constraint_0_max_power_uw); 0 = firmware reports none/unknown.
    pub pl_max_w: f64,
    pub tlp_active: bool,
}

pub fn power_state() -> PowerState {
    let no_turbo = read_i64("/sys/devices/system/cpu/intel_pstate/no_turbo").unwrap_or(0) == 1;
    let max_perf_pct = read_i64("/sys/devices/system/cpu/intel_pstate/max_perf_pct").unwrap_or(100) as u32;
// EPP of cpu0 (AC state while plugged in)
    let epp_ac = read_trimmed("/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference")
        .unwrap_or_default();
    let pl1_uw = read_i64("/sys/class/powercap/intel-rapl:0/constraint_0_power_limit_uw").unwrap_or(0);
    let pl2_uw = read_i64("/sys/class/powercap/intel-rapl:0/constraint_1_power_limit_uw").unwrap_or(0);
    let pl_max_uw = read_i64("/sys/class/powercap/intel-rapl:0/constraint_0_max_power_uw").unwrap_or(0);
    let tlp_active = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", "tlp"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    PowerState {
        no_turbo,
        max_perf_pct,
        epp_ac,
        pl1_w: if pl1_uw == 0 { f64::MAX } else { pl1_uw as f64 / 1e6 },
        pl2_w: if pl2_uw == 0 { f64::MAX } else { pl2_uw as f64 / 1e6 },
        pl_max_w: pl_max_uw as f64 / 1e6,
        tlp_active,
    }
}

/// The saved per-source assignment (grid profile, battery profile,
/// battery turbo switch). The state file is root-only, so the answer
/// comes from the control daemon's status verb. Deliberately NOT
/// privexec::run_helper: that route falls back to a pkexec spawn when
/// the daemon is unavailable, which would block the page build and pop
/// an unattended polkit prompt. A daemon-only read fails fast instead.
pub fn power_assignment() -> Option<(String, String, bool)> {
// dev builds must not talk to the INSTALLED daemon (it may predate the
// fields this parser reads: same staleness rule as package_energy_uj).
    if crate::privexec::exe_is_dev_build() && crate::test_hook("T2CENTER_TEST_SOCKET").is_err() {
        return None;
    }
    let reply = crate::ctl::request(
        &crate::ctl::CtlReq {
            cmd: "power".to_string(),
            args: vec!["status".to_string()],
        },
        std::time::Duration::from_millis(800),
    )
    .ok()?;
    if !reply.ok {
        return None;
    }
    let field = |k: &str| -> Option<String> {
        reply
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()))
    };
    let ps_ac = field("ps_ac=")?;
    let ps_bat = field("ps_bat=")?;
    let preset = |v: &str| v == "-" || matches!(v, "cool" | "balanced" | "performance");
    if !preset(&ps_ac) || !preset(&ps_bat) {
        return None;
    }
    // only an explicit 0/1 counts; anything else means the read is not
    // trustworthy and the switch stays insensitive
    let turbo_bat = match field("turbo_bat=").as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => return None,
    };
    Some((ps_ac, ps_bat, turbo_bat))
}

/// Watts drawn by the package. The energy counter is a cumulative
/// reading: the previous sample plus its timestamp are kept here, so
/// every call costs one counter read and no sleep. The first sample has
/// no delta yet and returns None; the caller shows "-" until then.
/// Wraps in the counter are handled by watts_between.
pub fn package_power_w() -> Option<f64> {
    static PREV: std::sync::Mutex<Option<(u64, std::time::Instant)>> =
        std::sync::Mutex::new(None);
    let now_uj = package_energy_uj()?;
    let now = std::time::Instant::now();
    let mut prev = PREV.lock().ok()?;
    let last = *prev;
    *prev = Some((now_uj, now));
    let (prev_uj, prev_t) = last?;
    watts_between(prev_uj, now_uj, now.duration_since(prev_t).as_secs_f64())
}

/// Long-term power cap (PL1) in watts, world-readable RAPL constraint 0.
/// 0 means "no limit" and maps to f64::MAX so callers can filter it out.
pub fn pl1_limit_w() -> f64 {
    read_i64("/sys/class/powercap/intel-rapl:0/constraint_0_power_limit_uw")
        .filter(|v| *v > 0)
        .map(|v| v as f64 / 1e6)
        .unwrap_or(f64::MAX)
}

/// Parsed /etc/t2fand.conf (per-fan curve settings). Missing file -> defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct FanCfg {
    pub low_temp: i32,
    pub high_temp: i32,
    pub speed_curve: String, // linear|exponential|logarithmic
    pub always_full_speed: bool,
}

impl Default for FanCfg {
    fn default() -> Self {
        Self {
            low_temp: 65,
            high_temp: 85,
            speed_curve: "logarithmic".into(),
            always_full_speed: false,
        }
    }
}

/// Minimal ini reader for the two known fan sections.
pub fn fan_conf() -> Option<(FanCfg, FanCfg)> {
    let text = fs::read_to_string("/etc/t2fand.conf").ok()?;
    let mut out: [Option<FanCfg>; 2] = [None, None];
    let mut cur: Option<&mut Option<FanCfg>> = None;
// borrow-checker-friendly: two passes over lines
    let mut section = String::new();
    let mut vals: [Vec<(String, String)>; 2] = Default::default();
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') && l.ends_with(']') {
            section = l[1..l.len() - 1].to_lowercase();
        } else if let Some((k, v)) = l.split_once('=') {
            let idx = match section.as_str() {
                "fan1" => 0,
                "fan2" => 1,
                _ => continue,
            };
            vals[idx].push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let _ = &mut cur;
    for idx in 0..2 {
        if vals[idx].is_empty() {
            return None;
        }
        let mut cfg = FanCfg::default();
        for (k, v) in &vals[idx] {
            match k.as_str() {
                "low_temp" => cfg.low_temp = v.parse().unwrap_or(cfg.low_temp),
                "high_temp" => cfg.high_temp = v.parse().unwrap_or(cfg.high_temp),
                "speed_curve" => cfg.speed_curve = v.clone(),
                "always_full_speed" => cfg.always_full_speed = v == "true",
                _ => {}
            }
        }
        out[idx] = Some(cfg);
    }
    Some((out[0].clone()?, out[1].clone()?))
}

/// fan*_min / fan*_max rpm bounds for live scale ranges.
pub fn fan_bounds() -> Vec<(u32, u32)> {
    let Some(dir) = hwmon_by_name("macsmc_hwmon") else {
        return Vec::new();
    };
    fan_indices(&dir)
        .into_iter()
        .filter_map(|i| {
            let mn = read_i64(&format!("{dir}/fan{i}_min"))? as u32;
            let mx = read_i64(&format!("{dir}/fan{i}_max"))? as u32;
            Some((mn, mx))
        })
        .collect()
}

thread_local! {
    /// /proc/stat baseline for cpu_load_pct: the dashboard calls it once
    /// per tick from the UI thread; a fresh thread simply returns None
    /// on its first call.
    static CPU_LOAD_LAST: std::cell::RefCell<Option<(u64, u64)>> = const { std::cell::RefCell::new(None) };
}

/// Whole-CPU busy percent from /proc/stat, delta between calls (the
/// kernel counters are cumulative).
pub fn cpu_load_pct() -> Option<f64> {
    let cur = proc_stat_totals()?;
    let prev = CPU_LOAD_LAST.with(|c| c.replace(Some(cur)));
    match prev {
        Some((pi, pt)) if cur.1 > pt => {
            let dt = cur.1 - pt;
            let di = cur.0.saturating_sub(pi);
            Some(((dt - di) as f64 / dt as f64 * 100.0).clamp(0.0, 100.0))
        }
        _ => None,
    }
}

/// Drop the /proc/stat baseline (call when the dashboard reappears after
/// being hidden): the next cpu_load_pct re-seeds instead of averaging
/// load across the hidden gap.
pub fn cpu_load_rebaseline() {
    CPU_LOAD_LAST.with(|c| c.replace(None));
}

/// (idle+jiffies, total jiffies) from the aggregate cpu line.
fn proc_stat_totals() -> Option<(u64, u64)> {
    let first = std::fs::read_to_string("/proc/stat").ok()?.lines().next()?.to_string();
    let mut it = first.split_whitespace();
    if it.next() != Some("cpu") {
        return None;
    }
    let mut vals: Vec<u64> = Vec::with_capacity(10);
    for v in it {
        vals.push(v.parse().ok()?);
    }
    if vals.len() < 4 {
        return None;
    }
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    let total: u64 = vals.iter().sum();
    Some((idle, total))
}

/// Throttle state of the CPU package: (event count, total throttled ms).
/// world-readable; cumulative counters -> the dashboard tracks deltas.
pub fn package_throttle() -> Option<(u64, u64)> {
    let c = read_i64("/sys/devices/system/cpu/cpu0/thermal_throttle/package_throttle_count")?;
    let ms = read_i64("/sys/devices/system/cpu/cpu0/thermal_throttle/package_throttle_total_time_ms").unwrap_or(0);
    Some((c.max(0) as u64, ms.max(0) as u64))
}

/// dGPU busy percent (amdgpu sysfs). None on machines without the
/// attribute (no discrete GPU at all).
pub fn gpu_busy_percent() -> Option<u32> {
    let rd = std::fs::read_dir("/sys/class/drm").ok()?;
    for e in rd.flatten() {
        let p = format!("{}/device/gpu_busy_percent", e.path().display());
        if let Some(v) = read_i64(&p) {
            return Some(v.clamp(0, 100) as u32);
        }
    }
    None
}

/// Live package energy counter (microjoules). The sysfs file is
/// root-only (0400), so this goes through the control daemon (a plain
/// read verb, no helper spawn, no prompt); None when the daemon is
/// unavailable. Delta between calls is computed by the caller.
pub fn package_energy_uj() -> Option<u64> {
// dev builds (cargo run/test in the repo) must not talk to the
// INSTALLED daemon: it may predate this verb (same rule as try_daemon).
    if crate::privexec::exe_is_dev_build() && crate::test_hook("T2CENTER_TEST_SOCKET").is_err() {
        return None;
    }
    let reply = crate::ctl::request(
        &crate::ctl::CtlReq {
            cmd: "power".to_string(),
            args: vec!["energy".to_string()],
        },
        std::time::Duration::from_millis(400),
    )
    .ok()?;
    if !reply.ok {
        return None;
    }
    parse_energy_uj(&reply.stdout)
}

/// Watts between two energy counter samples. The counter wraps at
/// max_energy_range_uj (world-readable), roughly every 2.5 h at full
/// load: a decreasing pair is one wrap, not a broken sample.
pub fn watts_between(prev_uj: u64, now_uj: u64, dt_s: f64) -> Option<f64> {
    // Two RAPL counters read microseconds apart give a meaningless quotient;
    // the smallest honest window is well below any refresh tick.
    if dt_s < 0.25 {
        return None;
    }
    let range = read_i64("/sys/class/powercap/intel-rapl:0/max_energy_range_uj")
        .filter(|v| *v > 0)
        .unwrap_or(0) as u64;
    let de = if now_uj >= prev_uj {
        now_uj - prev_uj
    } else if range > 0 {
        (range - prev_uj) + now_uj + 1
    } else {
        return None;
    };
    Some((de as f64 / 1e6) / dt_s)
}

/// Extract energy_uj=<digits> from the power helper's energy reply.
fn parse_energy_uj(out: &str) -> Option<u64> {
    out.lines().find_map(|l| {
        l.trim()
            .strip_prefix("energy_uj=")
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| v.parse().ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hwmon_discovery_finds_macsmc_on_this_machine_or_is_empty() {
// CI-safe: only assert the function runs and returns a consistent shape.
        let d = hwmon_by_name("macsmc_hwmon");
        if let Some(dir) = d {
            assert!(std::path::Path::new(&format!("{dir}/name")).exists());
        }
    }

    #[test]
    fn fan_rpms_shape() {
        let v = fan_rpms();
        assert!(v.len() <= 3);
    }

    #[test]
    fn fan_conf_parses_or_none() {
        if let Some((a, b)) = fan_conf() {
            assert!(a.low_temp > 20 && a.low_temp < a.high_temp && a.high_temp < 110);
            assert!(matches!(
                b.speed_curve.as_str(),
                "linear" | "exponential" | "logarithmic"
            ));
        }
    }

    #[test]
    fn load_delta_math() {
// idle rose more than total -> negative load would leak out of the
// formula; clamp must hold. equal totals -> no sample.
        let busy = (100u64, 1000u64);
        let more_idle = (200u64, 1100u64);
        let load = |a: (u64, u64), b: (u64, u64)| -> Option<f64> {
            if b.1 <= a.1 { return None; }
            let dt = b.1 - a.1;
            let di = b.0.saturating_sub(a.0);
            Some(((dt - di) as f64 / dt as f64 * 100.0).clamp(0.0, 100.0))
        };
        assert_eq!(load(busy, more_idle), Some(0.0));
        assert_eq!(load((0, 1000), (100, 1100)), Some(0.0));
        assert!(load(busy, (100, 1000)).is_none());
    }

    #[test]
    fn energy_watts_handles_wrap() {
        // same reading -> exactly 0 W (an idle tick barely moves the
        // counter; zero is the true answer, not a missing sample)
        assert_eq!(watts_between(1000, 1000, 1.0), Some(0.0));
        // no time base -> no answer at all
        assert!(watts_between(1000, 2000, 0.0).is_none());
        // on this machine the range file is readable; wrap math:
        let range = read_i64("/sys/class/powercap/intel-rapl:0/max_energy_range_uj");
        if let Some(r) = range.filter(|v| *v > 0) {
            let r = r as u64;
            let w = watts_between(r - 1_000_000, 999_999, 2.0).expect("wrap delta");
            assert!((w - 1.0).abs() < 0.001, "wrap gave {w}");
        }
    }

    #[test]
    fn energy_reply_parses_only_digits() {
        assert_eq!(parse_energy_uj("energy_uj=123456\n"), Some(123456));
        assert_eq!(parse_energy_uj("energy_uj=123x\n"), None);
        assert_eq!(parse_energy_uj("energy_uj=\n"), None);
        assert_eq!(parse_energy_uj("other=5\n"), None);
    }

    #[test]
    fn cpu_temp_plausible_if_present() {
        if let Some(t) = cpu_package_temp() {
            assert!(t > -20.0 && t < 130.0, "implausible {t}");
        }
    }
}
