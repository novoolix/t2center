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
    for e in fs::read_dir("/sys/bus/pci/devices").ok()?.flatten() {
        let dir = e.path();
        let vendor = fs::read_to_string(dir.join("vendor")).ok()?;
        let class = fs::read_to_string(dir.join("class")).ok()?;
        if vendor.trim().eq_ignore_ascii_case("0x106b") && class.trim().starts_with("0x04") {
            return Some(e.file_name().to_string_lossy().into_owned());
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
