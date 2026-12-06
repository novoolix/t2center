//! Hardware detail page. Static-ish spec sheet: CPU, iGPU
//! dGPU + VRAM, RAM size/speed, SSD size/model/link, WLAN/BT module.
//! All values come from world-readable sysfs / lspci, with one optional
//! dmidecode call (skipped silently when not root).
use crate::app::AppState;
use crate::i18n::tr;
use crate::ui::info;
use adw::prelude::*;
use std::rc::Rc;

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// First line of a command's stdout, None when the command is unavailable.
fn cmd(prog: &str, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new(prog).args(args).output().ok()?;
    o.status.success().then_some(o.stdout).map(|b| String::from_utf8_lossy(&b).trim().to_string())
}

fn row(title_key: &str, value: String, body: &str) -> adw::ActionRow {
    let r = adw::ActionRow::builder()
        .title(tr(title_key))
        .build();
    let v = gtk::Label::builder().label(value).wrap(true).xalign(1.0).build();
    v.add_css_class("t2-value-sm");
    v.set_valign(gtk::Align::Center);
    v.set_max_width_chars(42);
    r.add_suffix(&v);
    r.add_suffix(&info::info_button(body, false));
    r
}

/// Total RAM as the installed marketing size (e.g. "32 GB").
/// MemTotal lies kernel/firmware reservations: 31.2 GiB on a 32 GB
/// machine; the truth is online memory blocks in sysfs
/// block_size_bytes x count of state=="online" memoryN dirs.
/// Industry convention: RAM sold as "GB" is binary GiB -> no 1000/1024
/// fudge, just the label (DECISIONS.md).
pub fn ram_total() -> String {
    if let Some(gib) = ram_online_gib() {
        return format!("{:.0} GB", gib);
    }
    read("/proc/meminfo")
        .and_then(|m| {
            m.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<f64>().ok())
        })
// no ceil: 31.3 GiB must not masquerade as "32 GB" installed
// this path measures MemTotal (usable), so show it honestly
        .map(|kb| format!("{:.1} GB", kb / 1024.0 / 1024.0))
        .unwrap_or_else(|| "?".into())
}

/// Online memory blocks == installed on the T2 (no hotplug; DECISIONS.md).
fn ram_online_gib() -> Option<f64> {
// the file is HEX (8000000 = 128 MiB), not decimal
    let bs = u64::from_str_radix(
        std::fs::read_to_string("/sys/devices/system/memory/block_size_bytes")
            .ok()?
            .split_whitespace()
            .next()?,
        16,
    )
    .ok()?;
    if bs == 0 {
        return None;
    }
    let mut blocks = 0u64;
    for e in std::fs::read_dir("/sys/devices/system/memory").ok()? {
// a single unreadable entry must not sink the whole read
        let Ok(e) = e else { continue };
        let p = e.path();
// an entry without a usable name is skipped, not fatal
        let Some(name) = p.file_name().and_then(|o| o.to_str()).map(String::from) else {
            continue;
        };
        if name.len() <= 6
            || !name.starts_with("memory")
            || !name[6..].chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        if let Ok(st) = std::fs::read_to_string(p.join("state")) {
            if st.trim() == "online" {
                blocks += 1;
            }
        }
    }
    if blocks == 0 {
        return None;
    }
    Some((blocks * bs) as f64 / (1024.0 * 1024.0 * 1024.0))
}

/// RAM speed from dmidecode (needs root; "" when unavailable).
pub fn ram_speed() -> String {
// dmidecode needs root; run it plainly and skip silently when unavailable.
// Never sudo/pkexec from this page: RAM speed is a nice-to-have UI rule
// reports only with explicit user action, no implicit root calls.
    cmd("dmidecode", &["-t", "memory"])
        .and_then(|o| {
            if o.contains("Configured Memory Speed") {
                o.lines()
                    .find(|l| l.contains("Configured Memory Speed"))
                    .and_then(|l| l.split(':').nth(1))
                    .map(|v| v.trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_default()
}

pub fn gather() -> Vec<(&'static str, String, &'static str)> {
    let mut out: Vec<(&'static str, String, &'static str)> = Vec::new();

// CPU
    let cpu = read("/proc/cpuinfo")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with("model name"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_else(|| "?".into());
    let cores = cmd("nproc", &[]).unwrap_or_else(|| "?".into());
    let gov = read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").unwrap_or_default();
    let speed = ram_speed();
    out.push(("sp-cpu", format!("{cpu} · {cores} threads · {gov}"), "sp-cpu-body"));

// RAM: total / used / free (free = MemAvailable: honest "reclaimable" view)
    let ram_detail = read("/proc/meminfo")
        .and_then(|m| {
            let g = |k: &str| {
                m.lines()
                    .find(|l| l.starts_with(k))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|v| v.parse::<f64>().ok())
            };
            let (t, av) = (g("MemTotal:")?, g("MemAvailable:")?)
                ;
// headline = INSTALLED size (online memory blocks), detail =
// USABLE size (MemTotal): deliberately two different measures
// the gap is kernel/firmware reservation, labelled "nutzbar"
// so the two numbers never read as a contradiction
            Some(format!(
                " · {} {:.1} GB · {} {:.1} GB · {} {:.1} GB",
                tr("sp-ram-free"), av / 1048576.0,
                tr("sp-ram-used"), (t - av) / 1048576.0,
                tr("sp-ram-usable"), t / 1048576.0,
            ))
        })
        .unwrap_or_default();
    out.push((
        "sp-ram",
        format!(
            "{}{}{}",
            ram_total(),
            ram_detail,
            if speed.is_empty() { String::new() } else { format!(" · {speed}") }
        ),
        "sp-ram-body",
    ));

// one lspci pass reused by iGPU/dGPU/WLAN lookups
    let lspci_all = cmd("lspci", &["-nn"]).unwrap_or_default();

// iGPU
    let igpu = lspci_all.clone()
        .lines()
        .find(|l| l.contains("VGA") && l.contains("Intel"))
// keep the full product description ("Navi 14 [Radeon...] [1002:7340]")
// cutting at the first " [" left only the vendor token
        .map(|l| l.split(": ").nth(1).unwrap_or("").trim().to_string())
        .unwrap_or_else(|| "?".into());
    out.push(("sp-igpu", igpu, "sp-igpu-body"));

// dGPU + VRAM size from BAR (BAR2 is usually VRAM aperture on Navi)
    let (dgpu_present, _dgpu_power, dgpu_off) = crate::sensors::dgpu_state();
// resolve the AMD dGPU's real name via lspci (sensors only gives power state)
// class-filtered (display controllers only) so other AMD chips can't match
// NO fallback to dgpu_power: a power state ("D0") is not a product name.
    let dgpu_name = lspci_all
        .lines()
        .filter(|l| l.contains("[0300]") || l.contains("VGA") || l.contains("Display controller"))
        .find(|l| l.contains("[1002:"))
// keep the full product description ("Navi 14 [Radeon...] [1002:7340]")
// cutting at the first " [" left only the vendor token
        .map(|l| l.split(": ").nth(1).unwrap_or("").trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_default();
// resource lines: 0=Region0, 1=Region1, 2=Region2 (VRAM aperture on Navi).
// Format per line: start end flags -> size = end - start + 1.
// While the dGPU is muxed off its BARs read as 0, so only show a real size.
// dynamic BDF: scan class 0x030000 display controllers for the AMD vendor
// chip, mirroring the lspci name match (no hardcoded slot)
    let amd_bdf = std::path::Path::new("/sys/bus/pci/devices")
        .read_dir()
        .ok()
        .into_iter()
        .flat_map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()))
        .find(|bdf| {
            let base = format!("/sys/bus/pci/devices/{bdf}");
            read(&format!("{base}/class")).as_deref().map(|c| c.trim() == "0x030000").unwrap_or(false)
                && read(&format!("{base}/vendor")).as_deref().map(|v| v.trim() == "0x1002").unwrap_or(false)
        });
    let bar2 = amd_bdf
        .as_ref()
        .and_then(|bdf| read(&format!("/sys/bus/pci/devices/{bdf}/resource")))
        .and_then(|r| {
            r.lines().nth(2).and_then(|l| {
                let cols: Vec<&str> = l.split_whitespace().collect();
                let start = cols.first().and_then(|h| u64::from_str_radix(h.trim_start_matches("0x"), 16).ok())?;
                let end = cols.get(1).and_then(|h| u64::from_str_radix(h.trim_start_matches("0x"), 16).ok())?;
                Some(end.saturating_sub(start) + 1)
            })
        })
        .filter(|span| *span > 1) // disabled BAR (start==end) yields span 1 -> drop
        .map(|span| {
            let gib = span as f64 / (1024.0 * 1024.0 * 1024.0);
            if gib >= 1.0 {
                format!(" · {:.0} GiB BAR", gib)
            } else {
                format!(" · {:.0} MiB BAR", span as f64 / (1024.0 * 1024.0))
            }
        })
        .unwrap_or_default();
    let dstate = if dgpu_off { tr("sp-dgpu-off") } else { String::new() };
// no discrete GPU on this model: the row would read "not installed ·
// disabled" and suggest the app switched something off. The tile only
// exists where there is a dGPU to report on.
    if dgpu_present {
        let sep = if dstate.is_empty() { "" } else { " " };
        out.push(("sp-dgpu", format!("{dgpu_name}{bar2}{sep}{dstate}"), "sp-dgpu-body"));
    }

// SSD
    let model = read("/sys/class/nvme/nvme0/model").unwrap_or_else(|| "?".into());
    let size = cmd("lsblk", &["-d", "-b", "-o", "SIZE", "/dev/nvme0n1"])
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(|b| format!("{:.0} GB", b / 1e9))
        .unwrap_or_else(|| "?".into());
    let nvme_bdf = read("/sys/class/nvme/nvme0/device")
        .or_else(|| {
            std::fs::canonicalize("/sys/class/nvme/nvme0/device")
                .ok()
                .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
        })
        .unwrap_or_default();
    let link = read(&format!("/sys/bus/pci/devices/{nvme_bdf}/current_link_speed"))
        .map(|s| {
// sysfs already spells "8.0 GT/s PCIe" on this kernel: don't double it
            if s.contains("PCIe") {
                format!(" · {s}")
            } else {
                format!(" · {s} PCIe")
            }
        })
        .unwrap_or_default();
    out.push(("sp-ssd", format!("{model} · {size}{link}"), "sp-ssd-body"));

// WLAN/BT
    let wlan = lspci_all
        .lines()
        .find(|l| l.contains("Network controller"))
        .map(|l| {
            let name = l.split(": ").nth(1).unwrap_or("").split(" [").next().unwrap_or("").trim();
            name.to_string()
        })
        .unwrap_or_else(|| "?".into());
    let bt = if std::path::Path::new("/sys/class/bluetooth/hci0").exists() { "hci0" } else { "-" };
    out.push(("sp-wifi", format!("{wlan} · BT {bt}"), "sp-wifi-body"));

// Battery: original design capacity vs what still fits, wear, cycles, runtime
    if let Some(b) = crate::sensors::battery_info() {
        let wear = b.wear_pct.map(|w| format!(" · {:.0}% {}", w, tr("sp-batt-wear"))).unwrap_or_default();
        let cyc = b.cycles.map(|c| format!(" · {c} {}", tr("sp-batt-cycles"))).unwrap_or_default();
        let est = b
            .minutes_left
            .map(|m| {
// wording must match the direction: time TO EMPTY vs time TO FULL
                let lbl = if b.status.eq_ignore_ascii_case("Charging") {
                    tr("sp-batt-chargestime")
                } else {
                    tr("sp-batt-runtime")
                };
                format!(" · {} {} h {:02} min", lbl, m / 60, m % 60)
            })
// status label already says "voll", no second one here
            .unwrap_or_default();
        let status_lbl = match b.status.as_str() {
            "Charging" => tr("pill-charging"),
            "Full" | "Not charging" => tr("pill-full"),
            "Discharging" => tr("pill-discharging"),
// raw sysfs token never lands in the UI untranslated
            _ => tr("pill-na"),
        };
        out.push((
            "sp-batt",
            format!(
                "{}{}{} · {} · {}{}{}",
                match b.energy_full_wh {
                    Some(f) => format!("{f:.1} Wh"),
                    None => "-".to_string(),
                },
                match (b.energy_full_wh, b.design_wh) {
                    (Some(_), Some(d)) => format!(" / {:.1} Wh {}", d, tr("sp-batt-original")),
                    _ => String::new(),
                },
                wear,
                match b.soh_pct {
                    Some(v) => format!("{:.0} % {}", v, tr(crate::sensors::soh_grade(v))),
                    None => tr("pill-na").to_string(),
                },
                status_lbl,
                est,
                cyc
            ),
            "sp-batt-body",
        ));
    }

// machine + OS
    let hw = crate::hwprobe::probe();
    let prod = if hw.product.is_empty() { "?".to_string() } else { hw.product.clone() };
    let kern = cmd("uname", &["-r"]).unwrap_or_default();
    let os = read("/etc/os-release")
        .and_then(|r| r.lines().find(|l| l.starts_with("PRETTY_NAME=")).map(|l| l.trim_start_matches("PRETTY_NAME=").trim().trim_matches('"').to_string()))
        .unwrap_or_default();
    out.push(("sp-machine", format!("{prod} · {os} · Linux {kern}"), "sp-machine-body"));
// tested-environment hint: same OS+kernel family as the
// developer box -> high confidence; otherwise flag it plainly.
    let tested = hw.os_supported && hw.kernel_t2;
    out.push((
        "sp-tested-env",
        tr(if tested { "hw-env-tested" } else { "hw-env-untested" }),
        "hw-env-body",
    ));

// per-feature availability on this exact machine user-readable
// probes; see hwprobe. One row per feature with ok/none pill text.
    use crate::hwprobe::Feature;
    let feat_key = |f: Feature| match f {
        Feature::TouchBar => "hw-feat-touchbar",
        Feature::KbdBacklight => "hw-feat-kbdbl",
        Feature::AlsSensor => "hw-feat-als",
        Feature::Dgpu => "hw-feat-dgpu",
        Feature::Fans => "hw-feat-fans",
        Feature::TouchId => "hw-feat-touchid",
        Feature::BridgeAudio => "hw-feat-audio",
        Feature::Trackpad => "hw-feat-trackpad",
    };
    for (f, ok) in hw.feature_list() {
        out.push((
            feat_key(*f),
            tr(if *ok { "hw-feat-yes" } else { "hw-feat-no" }),
            "hw-feat-body",
        ));
    }

    out
}

pub fn build(_state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).build();
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let g = adw::PreferencesGroup::builder()
        .title(tr("sp-group"))
        .description(tr("sp-group-body"))
        .build();
    for (key, value, body) in gather() {
        g.add(&row(key, value, body));
    }
    outer.append(&g);

    let note = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
    note.append(&info::caption("sp-source-caption"));
    note.append(&info::info_button("sp-source-body", false));
    outer.append(&note);

    outer.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gather_has_all_rows() {
        let g = gather();
        assert!(g.len() >= 7);
// count is battery-conditional: assert the rows that MUST exist
// (the dGPU row only exists on models that HAVE a discrete GPU).
        for key in ["sp-cpu", "sp-ram", "sp-igpu", "sp-ssd", "sp-wifi", "sp-machine"] {
            assert!(g.iter().any(|(k, _, _)| *k == key), "missing row {key}");
        }
        if crate::sensors::dgpu_state().0 {
            assert!(g.iter().any(|(k, _, _)| *k == "sp-dgpu"), "dGPU model must show the row");
        } else {
            assert!(!g.iter().any(|(k, _, _)| *k == "sp-dgpu"), "no-dGPU model must hide the row");
        }
        assert!(!ram_total().is_empty());
    }

    #[test]
    fn every_gather_row_key_has_en_locale() {
// "sp-tested-env" rendered as a raw key in the Specs
// page because NO locale defined it. locales_are_key_complete only
// cross-checks locales against en.toml: code keys were unchecked.
        let en = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/locales/en.toml"
        ))
        .expect("locales/en.toml readable");
        for (key, _, body) in gather() {
// substring `contains` over-matches when some
// value embeds "<key> ="; compare exact key lines instead.
            assert!(
                en.lines().any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                "missing en locale key {key}"
            );
            assert!(
                en.lines().any(|l| l.trim_start().starts_with(&format!("{body} ="))),
                "missing en locale body {body}"
            );
        }
    }
}
