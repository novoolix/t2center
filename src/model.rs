//! Single source for model facts: which DSP profile a T2 model has and
//! where its audio silicon sits. Model identity is a DMI fact; the DSP
//! table mirrors the profile set shipped under /usr/local/share/t2center/
//! dsp (upstream t2-apple-audio-dsp FIRs) plus the measured 16_1 chain.
//! Every UI gate (Setup row, audio page, conf names) asks THIS module —
//! scattered product-string comparisons are what made model support
//! untraceable.
use std::fs;

/// DSP profile for a DMI product name: (profile dir, measured on our own
/// hardware). `Some((dir, false))` means the FIRs come from the T2 Linux
/// team, not from a measurement of this app — the UI must say so.
/// `None` = no profile exists for that model anywhere: no row, no page.
pub fn dsp_profile(product: &str) -> Option<(&'static str, bool)> {
    match product {
        // the chain this app measures end-to-end (confs + FIR WAVs of the
        // speakers161 package) — verified
        "MacBookPro16,1" => Some(("16_1", true)),
        // upstream t2-apple-audio-dsp master profiles (not re-measured here)
        "MacBookPro16,2" => Some(("16_2", false)),
        "MacBookPro16,3" => Some(("16_3", false)),
        "MacBookPro16,4" => Some(("16_4", false)),
        "MacBookPro15,1" => Some(("15_1", false)),
        "MacBookPro15,2" => Some(("15_2", false)),
        "MacBookPro15,4" => Some(("15_4", false)),
        "MacBookAir8,1" => Some(("8_1", false)),
        "MacBookAir8,2" => Some(("8_2", false)),
        "MacBookAir9,1" => Some(("9_1", false)),
        _ => None,
    }
}

/// Profile dir of this machine, e.g. "16_1".
pub fn dsp_dir(product: &str) -> Option<&'static str> {
    dsp_profile(product).map(|(d, _)| d)
}

/// Seeded speaker conf name for a profile: 16_1 keeps the upstream package
/// names (161, no underscore); generated profiles use the dir verbatim.
/// The seed script, the audio page and the factory reset must agree on
/// these exact strings — one definition, no per-module literals.
pub fn dsp_conf_names(product: &str) -> Option<(String, String)> {
    let d = dsp_dir(product)?;
    if d == "16_1" {
        Some((
            "10-t2_161_speakers.conf".into(),
            "11-t2_161_mic.conf".into(),
        ))
    } else {
        Some((
            format!("10-t2_{d}_speakers.conf"),
            format!("11-t2_{d}_mic.conf"),
        ))
    }
}

/// FIR wav directory of a generated profile on disk (verified 16_1 uses
/// the distro package's /usr/share/pipewire/devices/apple instead).
pub fn dsp_wav_dir(dir: &str) -> String {
    format!("/usr/local/share/t2center/dsp/{dir}")
}

/// One prerequisite line from factory/<dir>/requirements.txt, the same
/// file the seeder gates on. `kind` is lv2 | ladspa | wav, `arg` the
/// bundle dir, LADSPA .so basename or a wav path/glob (@DSPDIR@ left as
/// written in the file, resolved against this profile).
#[derive(Debug, PartialEq)]
pub struct Requirement {
    pub kind: String,
    pub arg: String,
}

impl Requirement {
    pub fn satisfied(&self, dir: &str) -> bool {
        use std::path::Path;
        match self.kind.as_str() {
            "lv2" => Path::new(&format!("/usr/lib/lv2/{}/manifest.ttl", self.arg)).is_file(),
            "ladspa" => Path::new(&format!("/usr/lib/ladspa/{}.so", self.arg)).is_file(),
            "wav" => {
                let arg = self.arg.replace("@DSPDIR@", &dsp_wav_dir(dir));
                match glob_one(&arg) {
                    Some(p) => Path::new(&p).is_file(),
                    None => false,
                }
            }
            // an unknown kind fails the gate: skipping it would let the
            // app call a profile ready against a prerequisite it never checked
            _ => false,
        }
    }
}

/// Expand a path that may end in a `*.wav`-style glob to the first real
/// file in its directory (matching the seeder's `ls $arg`).
fn glob_one(pattern: &str) -> Option<String> {
    let (dname, suffix) = match pattern.rsplit_once('/') {
        Some((d, s)) => (d, s),
        None => (".", pattern),
    };
    if suffix.contains('*') {
        let ext = suffix.rsplit('.').next().unwrap_or("").to_string();
        let rd = fs::read_dir(dname).ok()?;
        for e in rd.flatten() {
            if e.path().extension().map_or(false, |x| x == std::ffi::OsStr::new(&ext)) {
                return Some(e.path().to_string_lossy().into_owned());
            }
        }
        None
    } else if std::path::Path::new(pattern).exists() {
        Some(pattern.to_string())
    } else {
        None
    }
}

/// Parse factory/<dir>/requirements.txt from the same candidate roots the
/// audio page uses for factory confs: installed tree first, then the dev
/// repo layout. None when the file is nowhere to be found — the caller
/// then reports the profile as not ready rather than guessing a plugin set.
pub fn profile_requirements(dir: &str) -> Option<Vec<Requirement>> {
    let rel = format!("requirements.txt");
    let mut roots: Vec<std::path::PathBuf> = vec![std::path::PathBuf::from("/usr/local/lib/t2center/factory")];
    if let Some(h) = crate::privexec::helper_path("t2center-power-apply.sh") {
        if let Some(p) = std::path::Path::new(&h).parent().map(|p| p.join("../factory")) {
            roots.push(p);
        }
    }
    roots.push(std::path::PathBuf::from("factory"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()).map(|p| p.join("factory")) {
            roots.push(p);
        }
    }
    for r in roots {
        let f = r.join(dir).join(&rel);
        if let Ok(txt) = fs::read_to_string(&f) {
            let mut out = Vec::new();
            for line in txt.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let (kind, arg) = match line.split_once(' ') {
                    Some((k, a)) => (k.trim().to_string(), a.trim().to_string()),
                    None => (line.to_string(), String::new()),
                };
                out.push(Requirement { kind, arg });
            }
            return Some(out);
        }
    }
    None
}

/// Profile dir of this machine's ALSA PCI tag, e.g. "pci-0000_04_00.3".
/// PipeWire's ALSA monitor names every node of the T2 sound card after
/// the PCI function hosting it (16,1: 04:00.3, 16,2: e6:00.3). Anything
/// keyed on a node name (the MMAP rule, raw-sink targeting) MUST use
/// this, not a literal — a 16,2 with a 16,1 literal silently matches
/// nothing.
pub fn alsa_pci_tag() -> Option<String> {
    pci_audio_function().map(|f| pci_tag(&f))
}

/// PCI function of the Apple T2 audio device: vendor 0x106b, class 0x04
/// (multimedia controller). Other Apple PCI functions are NVMe/USB/TB.
fn pci_audio_function() -> Option<String> {
// sorted like the seeder's python scan: if a machine ever shows more
// than one Apple multimedia function, both routes must settle on the
// same one. An unreadable vendor/class belongs to some other device —
// skip it, never abort the whole scan over it.
    let mut names: Vec<String> = match fs::read_dir("/sys/bus/pci/devices") {
        Ok(rd) => rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
        Err(_) => return None,
    };
    names.sort();
    for name in names {
        let dir = std::path::Path::new("/sys/bus/pci/devices").join(&name);
        let vendor = match fs::read_to_string(dir.join("vendor")) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let class = match fs::read_to_string(dir.join("class")) {
            Ok(c) => c,
            Err(_) => continue,
        };
        if vendor.trim().eq_ignore_ascii_case("0x106b") && class.trim().starts_with("0x04") {
            return Some(name);
        }
    }
    None
}

/// Pure mapping: sysfs PCI dir name -> the id PipeWire embeds in ALSA
/// node names. "0000:e6:00.3" -> "pci-0000_e6_00.3" (colons to
/// underscores, dot + function kept).
pub fn pci_tag(sysfs_name: &str) -> String {
    format!("pci-{}", sysfs_name.replace(':', "_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_tag_matches_measured_node_names() {
        // both machines measured: node names carry exactly this form
        assert_eq!(pci_tag("0000:04:00.3"), "pci-0000_04_00.3");
        assert_eq!(pci_tag("0000:e6:00.3"), "pci-0000_e6_00.3");
    }

    const ALL_PRODUCTS: [&str; 10] = [
        "MacBookPro16,1", "MacBookPro16,2", "MacBookPro16,3", "MacBookPro16,4",
        "MacBookPro15,1", "MacBookPro15,2", "MacBookPro15,4",
        "MacBookAir8,1", "MacBookAir8,2", "MacBookAir9,1",
    ];

    #[test]
    fn every_profile_ships_a_requirements_file() {
        // the seeder and the readiness gate both read these files; a
        // profile without one silently loses its plugin gate
        for p in ALL_PRODUCTS {
            let dir = dsp_profile(p).unwrap().0;
            let f = format!("factory/{dir}/requirements.txt");
            assert!(std::path::Path::new(&f).exists(), "missing {f}");
        }
    }

    #[test]
    fn generated_requirements_name_no_bundle_the_confs_avoid() {
        // the swh LV2 limiter appears in exactly the two graphs that
        // reference it — over-blocking the rest silently kills their DSP
        let read = |d: &str| std::fs::read_to_string(format!("factory/{d}/requirements.txt")).unwrap();
        for d in ["16_2", "16_3", "15_2", "15_4", "8_1", "8_2", "9_1"] {
            assert!(!read(d).contains("fast_lookahead_limiter-swh"), "{d} must not gate on the swh LV2 limiter");
            assert!(read(d).contains("bankstown.lv2"), "{d} gates on bankstown");
        }
        for d in ["15_1", "16_4"] {
            assert!(read(d).contains("fast_lookahead_limiter-swh"), "{d} uses the swh LV2 limiter");
        }
    }

    #[test]
    fn requirement_lines_parse_into_known_kinds() {
        for p in ALL_PRODUCTS {
            let dir = dsp_profile(p).unwrap().0;
            let f = format!("factory/{dir}/requirements.txt");
            let txt = std::fs::read_to_string(&f).unwrap();
            for line in txt.lines().filter(|l| !l.trim().is_empty()) {
                let (kind, arg) = line.split_once(' ').unwrap_or((line, ""));
                assert!(matches!(kind, "lv2" | "ladspa" | "wav"), "{f}: unknown kind {kind}");
                assert!(!arg.is_empty(), "{f}: empty arg in {line}");
            }
        }
    }

    #[test]
    fn dsp_table_covers_the_measured_pair() {
        assert_eq!(dsp_profile("MacBookPro16,1"), Some(("16_1", true)));
        assert_eq!(dsp_profile("MacBookPro16,2"), Some(("16_2", false)));
        // mac mini / pre-T2 models: no profile anywhere -> hide everything
        assert_eq!(dsp_profile("Macmini8,1"), None);
        assert_eq!(dsp_profile("MacBookPro13,3"), None);
        assert_eq!(dsp_profile(""), None);
        // exactly one verified profile — everything else is upstream data
        let verified: Vec<_> = ["MacBookPro16,1", "MacBookPro16,2", "MacBookAir9,1"]
            .iter()
            .filter(|p| dsp_profile(p).is_some_and(|(_, v)| v))
            .collect();
        assert_eq!(verified, vec![&"MacBookPro16,1"]);
    }

    #[test]
    fn dirs_are_unique_and_wellformed() {
        let mut seen = std::collections::HashSet::new();
        let all = [
            "MacBookPro16,1", "MacBookPro16,2", "MacBookPro16,3", "MacBookPro16,4",
            "MacBookPro15,1", "MacBookPro15,2", "MacBookPro15,4",
            "MacBookAir8,1", "MacBookAir8,2", "MacBookAir9,1",
        ];
        for p in all {
            let (dir, _) = dsp_profile(p).expect("table row missing");
            assert!(dir.chars().all(|c| c.is_ascii_digit() || c == '_'), "{dir}");
            assert!(seen.insert(dir), "duplicate dir {dir}");
        }
        assert_eq!(seen.len(), 10);
    }

    #[test]
    fn conf_names_match_the_seeded_files() {
        // the seed writes these exact names into the user's conf dir; the
        // audio page and the factory reset look for the same strings
        let (spk, mic) = dsp_conf_names("MacBookPro16,1").unwrap();
        assert_eq!(spk, "10-t2_161_speakers.conf");
        assert_eq!(mic, "11-t2_161_mic.conf");
        let (spk, mic) = dsp_conf_names("MacBookPro16,2").unwrap();
        assert_eq!(spk, "10-t2_16_2_speakers.conf");
        assert_eq!(mic, "11-t2_16_2_mic.conf");
        assert!(dsp_conf_names("Macmini8,1").is_none());
        // the shipped FIR dir matches what the generator renders into
        // @DSPDIR@ (asserted by the packaging contract)
        assert_eq!(dsp_wav_dir("16_2"), "/usr/local/share/t2center/dsp/16_2");
    }

    #[test]
    fn this_machine_produces_a_tag_when_it_has_t2_audio() {
        // dev/CI runs on a T2 mac: the tag must be non-empty and shaped
        if crate::hwprobe::probe().has(crate::hwprobe::Feature::BridgeAudio) {
            let t = alsa_pci_tag().expect("T2 audio PCI function must be visible");
            assert!(t.starts_with("pci-0000_") && t.ends_with(".3"), "{t}");
        }
    }
}
