//! Audio-DSP module. GUI over the model's seeded speaker conf in
//! ~/.config/pipewire/pipewire.conf.d/ (LV2 multiband compressor controls).
//! Changes are
//! applied in two steps: rewrite the conf (+ backup) for persistence, then
//! push the values live with `pw-cli set-param <dsp-node> Props` verified
//! filter-chain accepts `params` and applies them immediately, no PipeWire
//! restart: a restart would tear down every playing stream. Only if the
//! live push fails do we fall back to restarting pipewire/wireplumber.
//! Output switching (DSP sink vs raw ALSA sink) goes through wpctl
//! set-default; WirePlumber moves running streams to the new default
//! target. User-level only, no root, no polkit.
use crate::app::AppState;
use crate::i18n::tr;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub const DSP_SINK_NAME: &str = "effect_input.filter-chain-speakers";

/// Seeded speaker conf of this machine's profile: 10-t2_161_speakers.conf
/// on the 16,1, 10-t2_16_2_speakers.conf on the 16,2. The name comes from
/// the model table: the same source the seed script writes its files from,
/// so a machine looks for the conf it actually received.
fn conf_name() -> Option<String> {
    crate::model::dsp_conf_names(&crate::hwprobe::probe().product).map(|(s, _)| s)
}

const CONF_DIR: &str = ".config/pipewire/pipewire.conf.d";

/// band index, has split frequency
const BANDS: [(u32, bool); 4] = [(0, false), (1, true), (2, true), (7, true)];

// ---- generic graph-node controls -------------------------------------
// The band editor below only fits the measured 16_1 chain (one lsp
// mb_compressor named "compressor" with mix stages). Generated upstream
// profiles run a different chain per model: bankstown bass extender,
// lsp loudness compressors, FIR convolvers, lsp per-woofer band
// compressors/limiters. Every chain node exposes its controls in the
// conf, so the editor derives nodes + controls from the conf itself and
// keys every value as "<node>:<control>": nodes that share control
// names (fwoofer_bp/rwoofer_bp both carry al_0) never collide, in the
// conf, in the store, and in the live push (filter-chain addresses
// params as node:control: verified against the running chains on both
// models, quoted LADSPA names included).

/// one parsed `control = { key = value }` entry (quoted LADSPA names kept)
#[derive(Debug, Clone, PartialEq)]
pub struct Ctl {
    pub key: String,
    pub val: f64,
}

/// one filter-chain node that carries a control block
#[derive(Debug, Clone, PartialEq)]
pub struct GNode {
    pub name: String,
    pub plugin: Option<String>,
    pub ctls: Vec<Ctl>,
}

fn unq(s: &str) -> String {
    let t = s.trim();
    t.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(t).to_string()
}

/// Byte offset at which `tok` starts in `block` followed (after any
/// whitespace) by `next`. The generator emits both tight (`name = x`)
/// and padded (`name   = x`) forms, so exact "name = " searches miss
/// the mic-chain layout.
fn find_assign(block: &str, tok: &str, next: char) -> Option<usize> {
    let b = block.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = block[from..].find(tok) {
        let p = from + rel;
        let before_ok = p == 0 || !(b[p - 1] as char).is_alphanumeric() && (b[p - 1] as char) != '_';
        let after_ok = match block[p + tok.len()..].trim_start().chars().next() {
            Some(c) => c == next,
            None => false,
        };
        // trim_start may span the gap; the token itself must be followed
        // by whitespace or the delimiter, never more identifier chars
        let tail = b.get(p + tok.len()).copied().map(|c| c as char).unwrap_or(' ');
        let tok_end_ok = tail.is_whitespace() || tail == next;
        if before_ok && after_ok && tok_end_ok {
            return Some(p);
        }
        from = p + tok.len();
    }
    None
}

/// value after `tok =` starting at the given offset: quoted or bare word
fn value_after(block: &str, tok_off: usize) -> Option<String> {
    let rest = &block[tok_off..];
    let eq = rest.find('=')?;
    let s = rest[eq + 1..].trim_start();
    if let Some(q) = s.strip_prefix('"') {
        let e = q.find('"')?;
        return Some(q[..e].to_string());
    }
    Some(
        s.chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
            .collect(),
    )
}

/// Walk a control block ("key = value" pairs, one or many per line,
/// quoted LADSPA names allowed). Callback gets (key, value byte offsets).
fn scan_ctls(block: &str, mut f: impl FnMut(&str, usize, usize)) {
    let b = block.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let key = if b[i] == b'"' {
            i += 1;
            let s = i;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            let k = block[s..i].to_string();
            if i < b.len() {
                i += 1;
            }
            k
        } else {
            let s = i;
            while i < b.len() && b[i] != b'=' && !(b[i] as char).is_whitespace() {
                i += 1;
            }
            block[s..i].to_string()
        };
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            break;
        }
        i += 1;
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        let vs = i;
        while i < b.len() && !(b[i] as char).is_whitespace() && b[i] != b'}' {
            i += 1;
        }
        if i > vs {
            f(&key, vs, i);
        }
    }
}

/// per node: name, plugin URI/label, absolute byte range of the INSIDE
/// of its `control = { ... }` block. Node blocks are delimited by brace
/// matching inside `nodes = [ ... ]`, so builtin nodes between plugin
/// nodes can never steal the next node's control block.
fn node_ctls(content: &str) -> Vec<(String, Option<String>, usize, usize)> {
    let mut out = Vec::new();
    let Some(anchor) = content.find("nodes = [") else {
        return out;
    };
    let bytes = &content[anchor..];
    let b = bytes.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < b.len() {
        match b[i] {
            b'{' => depth += 1,
            b'}' => {
                // a '}' at depth 0 closes the block AROUND nodes = [ ... ];
                // the node array is done: stop before underflowing depth
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
        if b[i] == b'{' && depth == 1 {
            let start = i;
            let mut d = 1usize;
            let mut j = i + 1;
            while j < b.len() && d > 0 {
                match b[j] {
                    b'{' => d += 1,
                    b'}' => d -= 1,
                    _ => {}
                }
                if d > 0 {
                    j += 1;
                }
            }
            let block = &bytes[start..=j.min(b.len() - 1)];
            let name = match find_assign(block, "name", '=') {
                Some(o) => value_after(block, o).unwrap_or_default(),
                None => String::new(),
            };
            let plugin = find_assign(block, "plugin", '=').and_then(|o| value_after(block, o));
            if let Some(cp) = find_assign(block, "control", '=') {
                // cp is BLOCK-relative: walk "<ws>=" then the brace inside the block
                let mut k = cp + "control".len();
                let bb = block.as_bytes();
                while k < bb.len() && (bb[k] as char).is_whitespace() {
                    k += 1;
                }
                if k < bb.len() && bb[k] == b'=' {
                    k += 1;
                    while k < bb.len() && (bb[k] as char).is_whitespace() {
                        k += 1;
                    }
                }
                if k < bb.len() && bb[k] == b'{' {
                    k += 1;
                    // convert to a content-absolute offset ONCE, then scan
                    // the matching closing brace in the full byte slice
                    let abs_cs = anchor + start + k;
                    let cb = content.as_bytes();
                    let mut d = 1usize;
                    let mut p = abs_cs;
                    while p < cb.len() && d > 0 {
                        match cb[p] {
                            b'{' => d += 1,
                            b'}' => d -= 1,
                            _ => {}
                        }
                        if d > 0 {
                            p += 1;
                        }
                    }
                    if !name.is_empty() {
                        out.push((name, plugin, abs_cs, p));
                    }
                }
            }
            i = j;
            depth = 0;
        }
        i += 1;
    }
    out
}

/// Parse every node of a filter-chain conf: name, plugin URI and numeric
/// controls (booleans as 0/1). Handles both generator styles and both
/// brace layouts, and the quoted LADSPA control names of the mic chain.
pub fn graph_nodes(content: &str) -> Vec<GNode> {
    node_ctls(content)
        .into_iter()
        .map(|(name, plugin, s, e)| {
            let mut ctls = Vec::new();
            scan_ctls(&content[s..e], |k, vs, ve| {
                if let Ok(x) = content[s + vs..s + ve].parse::<f64>() {
                    ctls.push(Ctl { key: unq(k), val: x });
                }
            });
            GNode { name, plugin, ctls }
        })
        .filter(|n| !n.ctls.is_empty())
        .collect()
}

/// which visual kind a control gets
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CtlKind {
    Bool,
    Lin,
    /// linear gain 0..~1.5 shown as dB
    GainDb,
    Hz,
    /// milliseconds
    Ms,
    Ratio,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CtlSpec {
    /// locale key for the control's label
    pub label: &'static str,
    pub kind: CtlKind,
    pub lo: f64,
    pub hi: f64,
}

fn sp(label: &'static str, kind: CtlKind, lo: f64, hi: f64) -> CtlSpec {
    CtlSpec { label, kind, lo, hi }
}

/// lsp per-band knobs are indexed (`al_0`..`al_7`); specs are written
/// once per knob family and matched on the base name, so every band a
/// conf actually carries gets a slider.
fn base_key(key: &str) -> &str {
    match key.rsplit_once('_') {
        Some((b, tail)) if !tail.is_empty() && tail.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => key,
    }
}

/// Control metadata per plugin URI (and LADSPA label). A control with no
/// spec stays unexposed: guessing ranges for a foreign or builtin knob
/// risks writing nonsense values into the conf, and enum-style ports
/// (mode, band selection, metering toggles) get no meaningful slider.
/// Every range below is taken from the installed LV2/LADSPA port
/// metadata (lsp-plugins.lv2, bankstown.lv2, calf.lv2, *-swh TTLs).
pub fn ctl_spec(plugin: Option<&str>, key: &str) -> Option<CtlSpec> {
    let p = plugin.unwrap_or("");
    // lsp multi-band compressor: knobs repeat per band index (ce_1, sf_2,
    // al_7...). Ranges are identical per family across all 8 bands.
    if p.ends_with("mb_compressor_stereo") {
        return Some(match base_key(key) {
            "enabled" => sp("ad-ctl-enabled", CtlKind::Bool, 0.0, 1.0),
            "ce" => sp("ad-ctl-band-enable", CtlKind::Bool, 0.0, 1.0),
            "cbe" => sp("ad-ctl-xover-enable", CtlKind::Bool, 0.0, 1.0),
            "sf" => sp("ad-ctl-crossover", CtlKind::Hz, 10.0, 20000.0),
            "al" => sp("ad-ctl-threshold", CtlKind::GainDb, 0.001, 1.0),
            "cr" => sp("ad-ctl-ratio", CtlKind::Ratio, 1.0, 100.0),
            "at" => sp("ad-ctl-attack", CtlKind::Ms, 0.0, 2000.0),
            "rt" => sp("ad-ctl-release", CtlKind::Ms, 0.0, 5000.0),
            "kn" => sp("ad-ctl-knee", CtlKind::Lin, 0.0631, 1.0),
            "sla" => sp("ad-ctl-sc-lookahead", CtlKind::Ms, 0.0, 20.0),
            "rrl" => sp("ad-ctl-release-threshold", CtlKind::GainDb, 0.001, 63.095749),
            "mk" => sp("ad-ctl-makeup", CtlKind::GainDb, 0.001, 1000.0),
            "bm" => sp("ad-ctl-mute-band", CtlKind::Bool, 0.0, 1.0),
            "scr" => sp("ad-ctl-sc-reactivity", CtlKind::Ms, 0.0, 250.0),
            "scp" => sp("ad-ctl-sc-preamp", CtlKind::GainDb, 0.001, 100.0),
            "sclc" => sp("ad-ctl-sc-lo-cut-enable", CtlKind::Bool, 0.0, 1.0),
            "schc" => sp("ad-ctl-sc-hi-cut-enable", CtlKind::Bool, 0.0, 1.0),
            "sclf" => sp("ad-ctl-sc-lo-cut-freq", CtlKind::Hz, 10.0, 20000.0),
            "schf" => sp("ad-ctl-sc-hi-cut-freq", CtlKind::Hz, 10.0, 20000.0),
            "react" => sp("ad-ctl-reactivity", CtlKind::Lin, 0.0, 1.0),
            _ => return None,
        });
    }
    // lsp plain compressor (woofer limiter nodes)
    if p.ends_with("compressor_stereo") {
        return Some(match key {
            "enabled" => sp("ad-ctl-enabled", CtlKind::Bool, 0.0, 1.0),
            "al" => sp("ad-ctl-threshold", CtlKind::GainDb, 0.001, 1.0),
            "cr" => sp("ad-ctl-ratio", CtlKind::Ratio, 1.0, 100.0),
            "at" => sp("ad-ctl-attack", CtlKind::Ms, 0.0, 2000.0),
            "rt" => sp("ad-ctl-release", CtlKind::Ms, 0.0, 5000.0),
            "kn" => sp("ad-ctl-knee", CtlKind::Lin, 0.0631, 1.0),
            "sla" => sp("ad-ctl-sc-lookahead", CtlKind::Ms, 0.0, 20.0),
            "rrl" => sp("ad-ctl-release-threshold", CtlKind::GainDb, 0.001, 1.0),
            "mk" => sp("ad-ctl-makeup", CtlKind::GainDb, 0.001, 1000.0),
            _ => return None,
        });
    }
    if p.ends_with("loud_comp_mono") {
        return Some(match key {
            "enabled" => sp("ad-ctl-enabled", CtlKind::Bool, 0.0, 1.0),
            "input" => sp("ad-ctl-input-level", CtlKind::GainDb, 0.0, 3981.07),
            "fft" => sp("ad-ctl-smoothing", CtlKind::Lin, 0.0, 6.0),
            _ => return None,
        });
    }
    if p.contains("chadmed.au/bankstown") {
        return Some(match key {
            "bypass" => sp("ad-ctl-bypass", CtlKind::Bool, 0.0, 1.0),
            "amt" => sp("ad-ctl-bass-amount", CtlKind::Lin, 0.0, 15.0),
            "sat_second" => sp("ad-ctl-sat-2nd", CtlKind::Lin, 0.0, 15.0),
            "sat_third" => sp("ad-ctl-sat-3rd", CtlKind::Lin, 0.0, 15.0),
            "blend" => sp("ad-ctl-blend", CtlKind::Lin, 0.0, 1.0),
            "ceil" => sp("ad-ctl-upper-limit", CtlKind::Hz, 10.0, 250.0),
            "floor" => sp("ad-ctl-lower-limit", CtlKind::Hz, 10.0, 250.0),
            _ => return None,
        });
    }
    if p.contains("calf.sourceforge.net/plugins/BassEnhancer") {
        return Some(match key {
            "bypass" => sp("ad-ctl-bypass", CtlKind::Bool, 0.0, 1.0),
            "level_in" => sp("ad-ctl-input-level", CtlKind::GainDb, 0.015625, 64.0),
            "level_out" => sp("ad-ctl-output-level", CtlKind::GainDb, 0.015625, 64.0),
            "amount" => sp("ad-ctl-bass-amount", CtlKind::Lin, 0.0, 64.0),
            "drive" => sp("ad-ctl-gain", CtlKind::Lin, 0.1, 10.0),
            "blend" => sp("ad-ctl-blend", CtlKind::Lin, -10.0, 10.0),
            "freq" => sp("ad-ctl-centre-freq", CtlKind::Hz, 10.0, 250.0),
            "floor_active" => sp("ad-ctl-floor-active", CtlKind::Bool, 0.0, 1.0),
            "floor" => sp("ad-ctl-floor-freq", CtlKind::Hz, 10.0, 120.0),
            _ => return None,
        });
    }
    // swh LADSPA chains (mic chains on every model, by label)
    if p == "amp_1181" {
        return Some(match key {
            "Amps gain (dB)" => sp("ad-ctl-gain", CtlKind::Lin, -70.0, 70.0),
            _ => return None,
        });
    }
    if p == "sc4_1882" {
        return Some(match key {
            "RMS/peak" => sp("ad-ctl-rms-peak", CtlKind::Lin, 0.0, 1.0),
            "Attack time (ms)" => sp("ad-ctl-attack", CtlKind::Ms, 1.5, 400.0),
            "Release time (ms)" => sp("ad-ctl-release", CtlKind::Ms, 2.0, 800.0),
            "Threshold level (dB)" => sp("ad-ctl-threshold-db", CtlKind::Lin, -30.0, 0.0),
            "Ratio (1:n)" => sp("ad-ctl-ratio", CtlKind::Ratio, 1.0, 20.0),
            "Knee radius (dB)" => sp("ad-ctl-knee", CtlKind::Lin, 1.0, 10.0),
            "Makeup gain (dB)" => sp("ad-ctl-makeup", CtlKind::Lin, 0.0, 24.0),
            _ => return None,
        });
    }
    if p == "fast_lookahead_limiter_1913" {
        return Some(match key {
            "Input gain (dB)" => sp("ad-ctl-input-gain", CtlKind::Lin, -20.0, 20.0),
            "Limit (dB)" => sp("ad-ctl-limit-db", CtlKind::Lin, -20.0, 0.0),
            "Release time (s)" => sp("ad-ctl-release-s", CtlKind::Lin, 0.01, 2.0),
            _ => return None,
        });
    }
    None
}

/// keys the band editor renders: same parameter under two store keys
/// (bare vs scoped) would mean two sliders fighting, a duplicated
/// param in the live payload and a double write in the conf. Only the
/// rows actually built by the band editor belong here: everything
/// else on that node (at_0, rt_0, kn_0, sla_0, ce_0, cbe_1) is edited
/// through the generic scoped editor.
fn band_editor_bare_keys() -> Vec<String> {
    let mut v: Vec<String> = vec!["g_in".into(), "g_out".into(), "g_dry".into(), "g_wet".into()];
    for (b, has_f) in BANDS {
        v.push(format!("al_{b}"));
        v.push(format!("cr_{b}"));
        v.push(format!("bm_{b}"));
        if has_f {
            v.push(format!("sf_{b}"));
        }
    }
    v
}

/// nodes the generic editor renders: every node with a control block.
/// The lsp mb_compressor node named "compressor" is included as well:
/// only the exact bare keys the band editor already sliders
/// (band_editor_bare_keys) are skipped by the caller, so its remaining
/// knobs (attack, knee, lookahead, band-enable switches) stay editable.
/// The mic chains also carry a node called "compressor", but it is swh
/// sc4: no bare-key overlap, it stays fully generic.
pub fn generic_nodes(content: &str) -> Vec<GNode> {
    graph_nodes(content)
}

fn band_editor_owns(n: &GNode) -> bool {
    n.name == "compressor"
        && n.plugin.as_deref().unwrap_or("").ends_with("mb_compressor_stereo")
}

/// True when the band editor fits this conf: an lsp mb_compressor node
/// named "compressor" (the measured 16_1 speaker structure).
pub fn band_editor_fits(content: &str) -> bool {
    graph_nodes(content).iter().any(band_editor_owns)
}

/// Replace the numeric value of `key = value` INSIDE one node's control
/// block only. fwoofer_bp and rwoofer_bp both carry al_0: a global
/// first-match write would patch the wrong node.
pub fn set_control_in_node(content: &mut String, node: &str, key: &str, value: &str) -> bool {
    for (n, _, s, e) in node_ctls(content) {
        if n != node {
            continue;
        }
        let mut hit: Option<(usize, usize)> = None;
        scan_ctls(&content[s..e], |k, vs, ve| {
            if hit.is_none() && unq(k) == key {
                hit = Some((s + vs, s + ve));
            }
        });
        if let Some((vs, ve)) = hit {
            *content = format!("{}{}{}", &content[..vs], value, &content[ve..]);
            return true;
        }
    }
    false
}

/// store key: "<node>:<control>" for generic controls, bare for the
/// band editor (which owns the single "compressor" node)
fn skey(node: &str, key: &str) -> String {
    format!("{node}:{key}")
}

/// Parse one store key's value out of the conf: scoped keys look inside
/// their node, band keys use the global first match.
fn parse_store_key(content: &str, full: &str) -> Option<f64> {
    if let Some((node, key)) = full.split_once(':') {
        let nodes = graph_nodes(content);
        let gn = nodes.iter().find(|n| n.name == node)?;
        gn.ctls.iter().find(|c| c.key == key).map(|c| c.val)
    } else {
        parse_control(content, full)
    }
}

pub fn conf_path() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let p = home.join(CONF_DIR).join(conf_name()?);
    p.exists().then_some(p)
}

/// Profile dir of this machine, e.g. "16_1" (factory snapshot subdirectory).
fn dsp_dir() -> Option<&'static str> {
    crate::model::dsp_dir(&crate::hwprobe::probe().product)
}

/// Read a factory snapshot and fill its placeholders exactly like the
/// seeding script does: @T2PCI@ -> this machine's ALSA PCI tag, @DSPDIR@ ->
/// the installed FIR wav directory. A placeholder that cannot be resolved
/// (no T2 audio function) is a hard error: writing the file with the
/// placeholder left in it would load a filter-chain bound to a node name
/// that can never exist.
fn render_factory_src(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    if !text.contains("@T2PCI@") && !text.contains("@DSPDIR@") {
        return Ok(text);
    }
    let tag = crate::model::alsa_pci_tag().ok_or("no T2 audio PCI function")?;
    let dir = dsp_dir().ok_or("no DSP profile")?;
    Ok(text
        .replace("@T2PCI@", &tag)
        .replace("@DSPDIR@", &crate::model::dsp_wav_dir(dir)))
}

/// Parse `key = value` from the conf text (first match, comment after # ignored).
pub fn parse_control(content: &str, key: &str) -> Option<f64> {
    for line in content.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        if let Some(eq) = t.find('=') {
            if t[..eq].trim() == key {
                let rhs = &t[eq + 1..];
                let rhs = rhs.split('#').next().unwrap_or("").trim().replace(',', ".");
                if let Ok(v) = rhs.parse::<f64>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Replace the numeric value of `key = value` in-place, keeping line + comment.
pub fn set_control(content: &mut String, key: &str, value: &str) -> bool {
    let mut done = false;
    let mut out = String::with_capacity(content.len());
    for line in content.lines() {
        let t = line.trim_start();
        if !done && !t.starts_with('#') {
            if let Some(eq) = t.find('=') {
                if t[..eq].trim() == key {
                    let rhs = &t[eq + 1..];
                    let comment = rhs.find('#').map(|i| rhs[i..].to_string()).unwrap_or_default();
// prefix keeps indentation + "key =": replace only the value part
                    out.push_str(&line[..line.len() - rhs.len()]);
                    out.push(' ');
                    out.push_str(value);
                    if !comment.is_empty() {
                        out.push(' ');
                        out.push_str(&comment);
                    }
                    out.push('\n');
                    done = true;
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if done {
        *content = out;
    }
    done
}

pub fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

pub fn gain_to_db(g: f64) -> f64 {
    20.0 * (g.max(1e-6)).log10()
}

/// Parse `wpctl status` -> (default_sink_id, default_sink_name, [(id, name)]).
pub fn parse_wpctl_sinks(status: &str) -> (Option<u32>, Option<String>, Vec<(u32, String)>) {
    let mut sinks = Vec::new();
    let mut def_id = None;
    let mut def_name = None;
    let mut in_sinks = false;
    for line in status.lines() {
        let t = line.trim_end();
        let trimmed = t.trim();
// box-drawing frame precedes section headers: "├─ Sinks:"
        let bare = trimmed.trim_start_matches(['│', '├', '└', '─', ' ']);
        if bare.starts_with("Sinks:") {
            in_sinks = true;
            continue;
        }
        if in_sinks && bare.starts_with("Sink endpoints") {
            break;
        }
        if !in_sinks {
            continue;
        }
// lines look like: " * 39. MacBook Pro T2 DSP Speakers [vol: 0.88]"
        let body = bare;
        let is_default = body.starts_with('*');
        let body = body.trim_start_matches('*').trim();
        if let Some(dot) = body.find(". ") {
            if let Ok(id) = body[..dot].trim().parse::<u32>() {
                let name = body[dot + 2..].split("  [").next().unwrap_or("").trim().to_string();
                sinks.push((id, name.clone()));
                if is_default {
                    def_id = Some(id);
                    def_name = Some(name);
                }
            }
        }
    }
    (def_id, def_name, sinks)
}

fn wpctl_status() -> Option<String> {
    let out = std::process::Command::new("wpctl").arg("status").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn find_sink_id(sinks: &[(u32, String)], needle: &str) -> Option<(u32, String)> {
// match by description keyword: DSP chain vs raw Apple device.
// exact first: "Apple Audio Device" (the Speakers port) must win over
// "(Codec Output)" / "(Bridge Loopback)" variants that share the prefix.
    let l = needle.to_lowercase();
    sinks
        .iter()
        .find(|(_, n)| n.to_lowercase() == l)
        .or_else(|| sinks.iter().find(|(_, n)| n.to_lowercase().contains(&l)))
        .cloned()
}

fn value_label(text: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(text).build();
    l.add_css_class("t2-slider-value");
    l.set_width_chars(7);
    l.set_xalign(1.0);
    l
}

/// key -> updater that snaps one editor control slider/switch + label +
/// store to a value parsed from conf text. Used by the factory reset so
/// the visible controls match the file on disk.
type RegMap = Rc<RefCell<HashMap<String, Rc<dyn Fn(f64)>>>>;

#[allow(clippy::too_many_arguments)]
fn gain_row(
    title_key: &str,
    body_key: &str,
    initial_gain: f64,
    db_lo: f64,
    db_hi: f64,
    store: &Rc<RefCell<HashMap<String, f64>>>,
    key: String,
    regs: &RegMap,
    dirty: &Dirty,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(body_key))
        .build();
    let db = gain_to_db(initial_gain);
    let val = value_label(&format!("{db:+.1} dB"));
    let scale = gtk::Scale::builder().draw_value(false).hexpand(true).build();
    scale.set_range(db_lo, db_hi);
    scale.set_value(db);
    scale.add_css_class("t2-card");
    let st = store.clone();
    {
        let key = key.clone();
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            let d = s.value();
            st.borrow_mut().insert(key.clone(), db_to_gain(d));
            v2.set_text(&format!("{d:+.1} dB"));
            dirty.touch();
        });
    }
    {
        let key = key.clone();
        let s2 = scale.clone();
        let st2 = store.clone();
        regs.borrow_mut().insert(key.clone(), Rc::new(move |x: f64| {
            s2.set_value(gain_to_db(x));
            st2.borrow_mut().insert(key.clone(), x);
        }));
    }
    row.add_suffix(&val);
    row.add_suffix(&info::fixed_width(&scale, info::SLIDER_W));
    row.add_suffix(&info::info_button(body_key, false));
    row
}

#[allow(clippy::too_many_arguments)]
fn pct_row(
    title_key: &str,
    body_key: &str,
    initial: f64,
    store: &Rc<RefCell<HashMap<String, f64>>>,
    key: String,
    regs: &RegMap,
    dirty: &Dirty,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(body_key))
        .build();
    let val = value_label(&format!("{:.0} %", initial * 100.0));
    let scale = gtk::Scale::builder().draw_value(false).hexpand(true).build();
    scale.set_range(0.0, 1.0);
    scale.set_value(initial);
    scale.add_css_class("t2-card");
    let st = store.clone();
    {
        let key = key.clone();
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            st.borrow_mut().insert(key.clone(), s.value());
            v2.set_text(&format!("{:.0} %", s.value() * 100.0));
            dirty.touch();
        });
    }
    {
        let s2 = scale.clone();
        let st2 = store.clone();
        let v2 = val.clone();
        regs.borrow_mut().insert(key.clone(), Rc::new(move |x: f64| {
            s2.set_value(x);
            v2.set_text(&format!("{:.0} %", x * 100.0));
            st2.borrow_mut().insert(key.clone(), x);
        }));
    }
    row.add_suffix(&val);
    row.add_suffix(&info::fixed_width(&scale, info::SLIDER_W));
    row.add_suffix(&info::info_button(body_key, false));
    row
}

#[allow(clippy::too_many_arguments)]
fn log_hz_row(
    title_key: &str,
    body_key: &str,
    initial_hz: f64,
    lo_hz: f64,
    hi_hz: f64,
    store: &Rc<RefCell<HashMap<String, f64>>>,
    key: String,
    regs: &RegMap,
    dirty: &Dirty,
) -> adw::ActionRow {
// logarithmic slider spanning THIS control's spec range (a
// 10..250 Hz ceiling knob must not drag to 20 kHz: out-of-spec
// values reach the plugin and the conf).
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(body_key))
        .build();
    let lo = lo_hz.max(1.0);
    let hi = hi_hz.max(lo * 10.0);
    let decades = (hi / lo).log10();
    let hz = initial_hz.clamp(lo, hi);
    let pos = 100.0 * ((hz / lo).log10()).clamp(0.0, decades);
    let val = value_label(&format!("{:.0} Hz", hz));
    let scale = gtk::Scale::builder().draw_value(false).hexpand(true).build();
    scale.set_range(0.0, 100.0 * decades);
    scale.set_value(pos);
    scale.add_css_class("t2-card");
    let st = store.clone();
    {
        let key = key.clone();
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            let hz = (10f64.powf(s.value() / 100.0) * lo).clamp(lo, hi);
            st.borrow_mut().insert(key.clone(), hz);
            v2.set_text(&format!("{:.0} Hz", hz));
            dirty.touch();
        });
    }
    {
        let s2 = scale.clone();
        let st2 = store.clone();
        let v2 = val.clone();
        regs.borrow_mut().insert(key.clone(), Rc::new(move |x: f64| {
            let hz = x.clamp(lo, hi);
            s2.set_value((100.0 * ((hz / lo).log10())).clamp(0.0, 100.0 * decades));
            v2.set_text(&format!("{:.0} Hz", hz));
            st2.borrow_mut().insert(key.clone(), x);
        }));
    }
    row.add_suffix(&val);
    row.add_suffix(&info::fixed_width(&scale, info::SLIDER_W));
    row.add_suffix(&info::info_button(body_key, false));
    row
}

/// min, max, unit for a band control
struct Spec {
    lo: f64,
    hi: f64,
    unit: &'static str,
}

#[allow(clippy::too_many_arguments)]
fn band_row(
    title_key: &str,
    body_key: &str,
    initial: f64,
    spec: Spec,
    store: &Rc<RefCell<HashMap<String, f64>>>,
    key: String,
    regs: &RegMap,
    dirty: &Dirty,
) -> adw::ActionRow {
    let Spec { lo, hi, unit } = spec;
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(body_key))
        .build();
    let shown = if unit == "dB" {
        format!("{:+.0} dB", gain_to_db(initial))
    } else {
        format!("{initial:.1} {unit}")
    };
    let val = value_label(&shown);
    let scale = gtk::Scale::builder().draw_value(false).hexpand(true).build();
    scale.set_range(lo, hi);
    scale.set_value(initial);
    scale.add_css_class("t2-card");
    let st = store.clone();
    {
        let key = key.clone();
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            let x = s.value();
            st.borrow_mut().insert(key.clone(), x);
            v2.set_text(&if unit == "dB" {
                format!("{:+.0} dB", gain_to_db(x))
            } else {
                format!("{x:.1} {unit}")
            });
            dirty.touch();
        });
    }
    {
        let s2 = scale.clone();
        let st2 = store.clone();
        let v2 = val.clone();
        regs.borrow_mut().insert(key.clone(), Rc::new(move |x: f64| {
            s2.set_value(x.clamp(lo, hi));
            v2.set_text(&if unit == "dB" {
                format!("{:+.0} dB", gain_to_db(x))
            } else {
                format!("{x:.1} {unit}")
            });
            st2.borrow_mut().insert(key.clone(), x);
        }));
    }
    row.add_suffix(&val);
    row.add_suffix(&info::fixed_width(&scale, info::SLIDER_W));
    row.add_suffix(&info::info_button(body_key, false));
    row
}

/// All editor keys the sliders/switches own, derived from THIS conf:
/// the band editor's keys (when its node exists) plus every
/// spec-covered control of every other chain node, scoped as
/// "<node>:<control>". The store builder and the factory-reset
/// live-push both go through here, so they can never disagree.
fn editor_keys(content: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    if band_editor_fits(content) {
        for k in ["g_in", "g_out", "g_dry", "g_wet"] {
            keys.push(k.to_string());
        }
        for (b, has_f) in BANDS {
            keys.push(format!("al_{b}"));
            keys.push(format!("cr_{b}"));
            keys.push(format!("bm_{b}"));
            if has_f {
                keys.push(format!("sf_{b}"));
            }
        }
    }
    for n in generic_nodes(content) {
        let is_band = band_editor_fits(content) && band_editor_owns(&n);
        let owned = band_editor_bare_keys();
        for c in &n.ctls {
            if is_band && owned.contains(&c.key) {
                continue; // the band editor's bare slider owns this param
            }
            if ctl_spec(n.plugin.as_deref(), &c.key).is_some() {
                keys.push(skey(&n.name, &c.key));
            }
        }
    }
    keys
}

/// Parse every editor key out of conf text (fallbacks like the UI defaults).
fn collect_store(content: &str) -> HashMap<String, f64> {
    let mut m = HashMap::new();
    for k in editor_keys(content) {
        let d = match k.as_str() {
            "g_in" | "g_out" | "g_wet" => 1.0,
            "g_dry" => 0.0,
            _ if k.ends_with(":enabled") || k.ends_with(":bypass") => 0.0,
            _ if k.starts_with("al_") => 0.25,
            _ if k.starts_with("cr_") => 2.0,
            _ if k.starts_with("bm_") => 0.0,
            _ if k.starts_with("sf_") => 100.0,
            _ => match parse_store_key(content, &k) {
                // absent spec key: fall back to the low end of its range
                None => match k.split_once(':').and_then(|(n, c)| {
                    let nodes = graph_nodes(content);
                    let g = nodes.iter().find(|x| x.name == n)?;
                    ctl_spec(g.plugin.as_deref(), c).map(|s| s.lo)
                }) {
                    Some(lo) => lo,
                    None => 1.0,
                },
                Some(v) => v,
            },
        };
        m.insert(k.clone(), parse_store_key(content, &k).unwrap_or(d));
    }
    m
}

/// Current PipeWire node id of the DSP speaker sink. Ids are volatile
/// across service restarts, so this must be resolved at call time.
pub fn dsp_node_id() -> Option<u32> {
    let out = std::process::Command::new("pw-dump").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.as_array()?.iter().find_map(|obj| {
        if obj.pointer("/info/props/node.name")?.as_str()? == DSP_SINK_NAME {
            obj.get("id")?.as_u64().map(|i| i as u32)
        } else {
            None
        }
    })
}

/// Props payload for the live push. Band keys live on the graph node
/// named "compressor"; generic keys are already stored as
/// "<node>:<control>", which is exactly the prefix filter-chain expects
/// (verified live on both models, quoted LADSPA names included).
pub fn live_payload(store: &HashMap<String, f64>) -> String {
    let mut keys: Vec<&String> = store.keys().collect();
    keys.sort();
    let pairs: Vec<String> = keys
        .iter()
        .map(|k| {
            let full = if k.contains(':') { k.to_string() } else { format!("compressor:{k}") };
            // control names flow from the conf into a JSON payload:
            // escape the full JSON string set, not just quote+backslash
            let esc = full
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\r', "\\r")
                .replace('\t', "\\t");
            format!("\"{esc}\", {:.6}", store[*k])
        })
        .collect();
    format!("{{ \"params\": [ {} ] }}", pairs.join(", "))
}

/// Push the editor values into the running filter chain: instant, no
/// service restart, playing streams keep running.
pub fn apply_live(store: &HashMap<String, f64>) -> Result<(), String> {
    let id = dsp_node_id().ok_or_else(|| "DSP node not found".to_string())?;
    let out = std::process::Command::new("pw-cli")
        .args(["set-param", &id.to_string(), "Props", &live_payload(store)])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

/// Persist the store into the conf text (returning the updated text) without
/// touching the running server. Band keys write globally (their node is the
/// only mb_compressor); generic keys are scoped and must land inside their
/// own node's control block.
fn persist_conf(store: &HashMap<String, f64>, content: &str) -> Result<String, String> {
    let path = conf_path().ok_or_else(|| "conf not found".to_string())?;
    let nodes = graph_nodes(content);
    let mut text = content.to_string();
    for (k, v) in store {
// the spec says how a value is written: booleans stay clean 0/1,
// everything else keeps full precision
        let is_bool = match k.split_once(':') {
            Some((node, key)) => nodes
                .iter()
                .find(|n| n.name == node)
                .and_then(|n| ctl_spec(n.plugin.as_deref(), key))
                .map(|s| s.kind == CtlKind::Bool)
                .unwrap_or(false),
            None => k.starts_with("bm_"),
        };
        let s = if is_bool {
            if *v >= 0.5 { "1".to_string() } else { "0".to_string() }
        } else {
            format!("{v:.6}")
        };
        match k.split_once(':') {
            Some((node, key)) => {
                if !set_control_in_node(&mut text, node, key, &s) {
                    return Err(format!("control '{k}' not found in conf"));
                }
            }
            None => {
                set_control(&mut text, k, &s);
            }
        }
    }
// backup once per session pattern like other helpers
    if let Err(e) = std::fs::copy(&path, path.with_file_name(format!("{}.t2center-bak", path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()))) {
        eprintln!("backup failed: {e}");
    }
    std::fs::write(&path, &text).map_err(|e| e.to_string())?;
    Ok(text)
}

/// Persist + push into the running chain (no restart). Used by the automatic
// apply path: the conf rewrite keeps values surviving the next start.
fn persist_and_push(store: &HashMap<String, f64>, content: &str) -> Result<String, String> {
    let text = persist_conf(store, content)?;
    apply_live(store)?;
    Ok(text)
}

/// Explicit Apply: persist + live push; only if the live push fails PipeWire
/// down / node gone restart pipewire+wireplumber as fallback and re-assert
/// the DSP default.
fn write_conf_and_apply(store: &HashMap<String, f64>, content: &str) -> Result<(), String> {
    if persist_and_push(store, content).is_ok() {
        return Ok(());
    }
// fallback: full restart
    let out = std::process::Command::new("systemctl")
        .args(["--user", "restart", "pipewire", "wireplumber"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    ensure_dsp_default();
    Ok(())
}

/// Debouncer: editor changes apply themselves ~350 ms after the last one
/// persist to conf + push live, no button, no restart.
#[derive(Clone)]
struct Dirty {
    pending: Rc<std::cell::Cell<Option<glib::SourceId>>>,
    ping: Rc<dyn Fn()>,
}
impl Dirty {
    fn new(ping: impl Fn() + 'static) -> Self {
        Self { pending: Rc::new(std::cell::Cell::new(None)), ping: Rc::new(ping) }
    }
    fn touch(&self) {
        if let Some(id) = self.pending.take() {
            id.remove();
        }
        let f = self.ping.clone();
        let slot = self.pending.clone();
        let id = glib::timeout_add_local(std::time::Duration::from_millis(350), move || {
            slot.set(None);
            f();
            glib::ControlFlow::Break
        });
        self.pending.set(Some(id));
    }
}

/// On T2 the built-in speakers only play through the DSP filter chain raw
/// ALSA sink is silent. After a PipeWire/WirePlumber restart the saved
/// default may come back as the raw sink: re-assert the DSP sink then.
/// Returns Some(true) if the DSP sink became/kept the default, Some(false)
/// if no DSP sink appeared within the timeout, None if nothing changed.
pub fn ensure_dsp_default() -> Option<bool> {
    // first start loads LV2 bundles and FIR convolvers; a few seconds is
    // normal, so give the chain real time before calling it dead.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if let Some(status) = wpctl_status() {
            let (_id, name, sinks) = parse_wpctl_sinks(&status);
            if let Some((dsp_id, _)) = sinks.iter().find(|(_, n)| n.to_lowercase().contains("dsp")) {
                if name.map(|n| n.to_lowercase().contains("dsp")).unwrap_or(false) {
                    return Some(true);
                }
                let _ = std::process::Command::new("wpctl")
                    .args(["set-default", &dsp_id.to_string()])
                    .output();
                return Some(true);
            }
        }
        if std::time::Instant::now() >= deadline {
            return Some(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).build();
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

// live status
// no group title: the page heading already names this page
    let g_status = adw::PreferencesGroup::builder().build();
    let content = conf_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let (_def_id, def_name, _sinks) = wpctl_status().as_deref().map(parse_wpctl_sinks).unwrap_or_default();
    let (r_sink, l_sink) = {
        let row = adw::ActionRow::builder()
            .title(tr("ad-default-sink"))
            .subtitle(tr("ad-default-sink-body"))
            .build();
        let v = gtk::Label::builder()
            .label(def_name.as_deref().unwrap_or("?"))
            .build();
        v.add_css_class("t2-value-sm");
        v.set_valign(gtk::Align::Center);
        row.add_suffix(&v);
        (row, v)
    };
    let r_conf = adw::ActionRow::builder()
        .title(tr("ad-conf-state"))
        .subtitle(tr("ad-conf-state-body"))
        .build();
    let v_conf = gtk::Label::builder()
        .label(if content.is_empty() { tr("ad-conf-missing") } else { tr("ad-conf-ok") })
        .build();
    v_conf.add_css_class("t2-value-sm");
    v_conf.set_valign(gtk::Align::Center);
    r_conf.add_suffix(&v_conf);
    g_status.add(&r_sink);
    g_status.add(&r_conf);
    outer.append(&g_status);

// output switching (wpctl)
    let g_sw = adw::PreferencesGroup::builder()
        .title(tr("ad-group-switch"))
        .description(tr("ad-group-switch-body"))
        .build();
// label, body, sink-name needle, is_dsp: needle must match the sink
// description as wpctl reports it "Apple Audio Device" is the Speakers
// port; the Codec Output/Bridge Loopback variants are not speakers.
    for (label_key, body_key, needle, is_dsp) in [
        ("ad-sink-dsp", "ad-sink-dsp-body", "dsp", true),
        ("ad-sink-raw", "ad-sink-raw-body", "apple audio device", false),
    ] {
        let row = adw::ActionRow::builder()
            .title(tr(label_key))
            .subtitle(tr(body_key))
            .build();
        row.add_suffix(&info::info_button(body_key, false));
        let btn = gtk::Button::builder().label(tr("pw-apply")).valign(gtk::Align::Center).build();
        let st = state.clone();
        let ls = l_sink.clone();
        let needle = needle.to_string();
        btn.connect_clicked(move |_| {
            let Some(status) = wpctl_status() else {
                st.toast(&format!("{}: wpctl", tr("pw-apply-failed")));
                return;
            };
            let (_, _, sinks) = parse_wpctl_sinks(&status);
            let Some((id, name)) = find_sink_id(&sinks, &needle) else {
                st.toast(&format!("{}: sink", tr("pw-apply-failed")));
                return;
            };
            let r = std::process::Command::new("wpctl")
                .args(["set-default", &id.to_string()])
                .output();
            match r {
                Ok(o) if o.status.success() => {
                    st.toast(&tr(if is_dsp { "ad-switched-dsp" } else { "ad-switched-raw" }));
                    ls.set_text(&name);
                }
                Ok(o) => st.toast(&format!("{}: {}", tr("pw-apply-failed"), String::from_utf8_lossy(&o.stderr).trim())),
                Err(e) => st.toast(&format!("{}: {}", tr("pw-apply-failed"), e)),
            }
        });
        row.add_suffix(&btn);
        g_sw.add(&row);
        if is_dsp && crate::test_hook("T2CENTER_TEST_APPLY").as_deref() == Ok("dsp_sink") {
            let b = btn.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
                b.emit_clicked();
            });
        }
    }
    outer.append(&g_sw);

// editor state
// the band editor edits the lsp mb_compressor node NAMED "compressor"
// with g_in/g_out/g_dry/g_wet mix stages: that is the structure of the
// measured 16_1 chain. Generated upstream profiles name their compressor
// nodes differently (fwoofer_bp/rwoofer_bp...) and have no mix stages,
// so the band editor only appears when the conf actually carries its
// node; every other node of any chain gets its own generic group with
// spec-covered controls (see generic_nodes/ctl_spec).
    let tunable = band_editor_fits(&content);
    let get = |k: &str, d: f64| parse_control(&content, k).unwrap_or(d);
    let store: Rc<RefCell<HashMap<String, f64>>> = Rc::new(RefCell::new(collect_store(&content)));
    let content_cell: Rc<RefCell<String>> = Rc::new(RefCell::new(content.clone()));
// auto-apply: ~350 ms after the last editor change -> persist + live push
    let dirty = Dirty::new({
        let st = state.clone();
        let store = store.clone();
        let cc = content_cell.clone();
        move || {
            let snap = store.borrow().clone();
            let cur = cc.borrow().clone();
            match persist_and_push(&snap, &cur) {
                Ok(text) => *cc.borrow_mut() = text,
                Err(e) => st.toast(&format!("{}: {}", tr("pw-apply-failed"), e)),
            }
        }
    });
    let _ = get; // used by row constructors below

// preamp / mix
    let regs: RegMap = Rc::new(RefCell::new(HashMap::new()));
    let g_pre = adw::PreferencesGroup::builder()
        .title(tr("ad-group-preamp"))
        .description(tr("ad-preamp-body"))
        .build();
    g_pre.add(&gain_row("ad-gin", "ad-gin-body", get("g_in", 1.0), -20.0, 12.0, &store, "g_in".to_string(), &regs, &dirty));
    g_pre.add(&gain_row("ad-gout", "ad-gout-body", get("g_out", 1.0), -20.0, 12.0, &store, "g_out".to_string(), &regs, &dirty));
    g_pre.add(&pct_row("ad-gdry", "ad-gdry-body", get("g_dry", 0.0), &store, "g_dry".to_string(), &regs, &dirty));
    g_pre.add(&pct_row("ad-gwet", "ad-gwet-body", get("g_wet", 1.0), &store, "g_wet".to_string(), &regs, &dirty));
    if tunable { outer.append(&g_pre); }

// bands
    let bands_snapshot = content.clone();
    for (b, has_f) in BANDS.iter().filter(|_| tunable).copied() {
        let g = adw::PreferencesGroup::builder()
            .title(format!("{} {}", tr("ad-band-title"), b))
            .build();
        if has_f {
            g.add(&log_hz_row("ad-band-f", "ad-band-f-body", parse_control(&bands_snapshot, &format!("sf_{b}")).unwrap_or(100.0), 10.0, 20000.0, &store, format!("sf_{b}"), &regs, &dirty));
        }
        g.add(&band_row("ad-band-th", "ad-band-th-body", parse_control(&bands_snapshot, &format!("al_{b}")).unwrap_or(0.25), Spec { lo: 0.001, hi: 1.0, unit: "dB" }, &store, format!("al_{b}"), &regs, &dirty));
        g.add(&band_row("ad-band-ratio", "ad-band-ratio-body", parse_control(&bands_snapshot, &format!("cr_{b}")).unwrap_or(2.0), Spec { lo: 1.0, hi: 20.0, unit: "1:n" }, &store, format!("cr_{b}"), &regs, &dirty));
// mute switch
        let mrow = adw::ActionRow::builder()
            .title(tr("ad-band-mute"))
            .subtitle(tr("ad-band-mute-body"))
            .build();
        let sw = gtk::Switch::builder()
            .active(parse_control(&bands_snapshot, &format!("bm_{b}")).unwrap_or(0.0) >= 0.5)
            .valign(gtk::Align::Center)
            .build();
        {
            let st = store.clone();
            let dirty = dirty.clone();
            let key = format!("bm_{b}");
            let key2 = key.clone();
            sw.connect_state_set(move |_, on| {
                st.borrow_mut().insert(key.clone(), if on { 1.0 } else { 0.0 });
                dirty.touch();
                glib::Propagation::Proceed
            });
            let sw2 = sw.clone();
            let st2 = store.clone();
            regs.borrow_mut().insert(format!("bm_{b}"), Rc::new(move |x: f64| {
                sw2.set_active(x >= 0.5);
                st2.borrow_mut().insert(key2.clone(), if x >= 0.5 { 1.0 } else { 0.0 });
            }));
        }
        mrow.add_suffix(&sw);
        mrow.add_suffix(&info::info_button("ad-band-mute-body", false));
        g.add(&mrow);
        outer.append(&g);
    }

// generic per-node controls: every chain node with spec-covered
// controls gets its own group, regardless of model. The 16,1 band
// editor above only covers its own node; every other node of every
// profile (bankstown, loud_comp, per-woofer compressors, calf bass,
// limiter...) is edited here, node-scoped so identical control names
// in different nodes never collide. Bare keys on the band editor's
    // node are excluded too: band sliders already own them, a second
    // scoped slider would double the param in the payload and fight.
    let band_node: Option<String> = if tunable {
        graph_nodes(&bands_snapshot)
            .into_iter()
            .find(|n| band_editor_owns(n))
            .map(|n| n.name.clone())
    } else {
        None
    };
    let owned = band_editor_bare_keys();
    for n in generic_nodes(&bands_snapshot) {
        let is_band = band_node.as_deref() == Some(n.name.as_str());
        let rows: Vec<(String, CtlSpec, f64)> = n
            .ctls
            .iter()
            .filter(|c| !(is_band && owned.contains(&c.key)))
            .filter_map(|c| ctl_spec(n.plugin.as_deref(), &c.key).map(|s| (c.key.clone(), s, c.val)))
            .collect();
        if rows.is_empty() {
            continue;
        }
        let g = adw::PreferencesGroup::builder().title(n.name.clone()).build();
        for (key, spec, val) in rows {
            let full = format!("{}:{}", n.name, key);
            let body = "ad-ctl-body";
            let row: adw::ActionRow = match spec.kind {
                CtlKind::Bool => {
                    let r = adw::ActionRow::builder().title(tr(spec.label)).build();
                    let sw = gtk::Switch::builder().active(val >= 0.5).valign(gtk::Align::Center).build();
                    {
                        let st = store.clone();
                        let dirty = dirty.clone();
                        let full = full.clone();
                        let full2 = full.clone();
                        sw.connect_state_set(move |_, on| {
                            st.borrow_mut().insert(full.clone(), if on { 1.0 } else { 0.0 });
                            dirty.touch();
                            glib::Propagation::Proceed
                        });
                        let sw2 = sw.clone();
                        let st2 = store.clone();
                        regs.borrow_mut().insert(full2.clone(), Rc::new(move |x: f64| {
                            sw2.set_active(x >= 0.5);
                            st2.borrow_mut().insert(full2.clone(), x);
                        }));
                    }
                    r.add_suffix(&sw);
                    r.add_suffix(&info::info_button(body, false));
                    r
                }
                CtlKind::GainDb => {
                    // span the port's own metadata range (a makeup-gain
                    // knob reaching +60 dB must not cap at +36); only
                    // the extremes are fenced to keep the slider sane.
                    let db_lo = if spec.lo > 0.0 { gain_to_db(spec.lo).max(-96.0) } else { -96.0 };
                    let db_hi = gain_to_db(spec.hi).min(96.0);
                    gain_row(spec.label, body, val, db_lo, db_hi, &store, full, &regs, &dirty)
                }
                CtlKind::Hz => log_hz_row(spec.label, body, val, spec.lo, spec.hi, &store, full, &regs, &dirty),
                CtlKind::Ms => band_row(spec.label, body, val, Spec { lo: spec.lo, hi: spec.hi, unit: " ms" }, &store, full, &regs, &dirty),
                CtlKind::Ratio => band_row(spec.label, body, val, Spec { lo: spec.lo, hi: spec.hi, unit: " 1:n" }, &store, full, &regs, &dirty),
                CtlKind::Lin => band_row(spec.label, body, val, Spec { lo: spec.lo, hi: spec.hi, unit: "" }, &store, full, &regs, &dirty),
            };
            g.add(&row);
        }
        outer.append(&g);
    }

// apply
    let g_apply = adw::PreferencesGroup::builder()
        .title(tr("pw-presets-group"))
        .build();
    let arow = adw::ActionRow::builder()
        .title(tr("ad-apply"))
        .subtitle(tr("ad-apply-body"))
        .build();
    let apply_btn = gtk::Button::builder()
        .label(tr("pw-apply"))
        .valign(gtk::Align::Center)
        .build();
    apply_btn.add_css_class("suggested-action");
    let stc = state.clone();
    let store_c = store.clone();
    let cc = content_cell.clone();
    apply_btn.connect_clicked(move |_| {
        let snap = store_c.borrow().clone();
        let cur = cc.borrow().clone();
        match persist_and_push(&snap, &cur) {
            Ok(text) => {
                *cc.borrow_mut() = text;
                stc.toast(&tr("ad-applied"));
            }
            Err(_) => match write_conf_and_apply(&snap, &cur) {
                Ok(()) => stc.toast(&tr("ad-applied-restarted")),
                Err(e2) => stc.toast(&format!("{}: {}", tr("pw-apply-failed"), e2)),
            },
        }
    });
    arow.add_suffix(&apply_btn);
    arow.add_suffix(&info::info_button("ad-apply-more", false));
    arow.add_suffix(&info::info_button("ad-apply-body", false));
    g_apply.add(&arow);
// factory reset: restore the shipped DSP conf (repo factory/ snapshot)
    let r_reset = adw::ActionRow::builder()
        .title(tr("pw-reset"))
        .subtitle(tr("pw-reset-caption"))
        .build();
    let b_reset = gtk::Button::builder().label(tr("pw-reset-btn")).valign(gtk::Align::Center).build();
    b_reset.add_css_class("destructive-action");
    {
        let st2 = state.clone();
        let regs2 = regs.clone();
        let cc3 = content_cell.clone();
        b_reset.connect_clicked(move |_| {
// factory snapshot locations, in order: installed
// usr/local/lib/t2center/factory, next to helpers/, dev CWD
// repo run from its root, dev relative to the binary
// target/debug ->../../factory. Uniform layout: factory/<dir>/<conf>.
            let Some(name) = conf_name() else {
                st2.toast(&format!("{}: profile", tr("pw-apply-failed")));
                return;
            };
            let Some(rel) = dsp_dir().map(|d| format!("factory/{d}/{name}")) else {
                st2.toast(&format!("{}: profile", tr("pw-apply-failed")));
                return;
            };
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Some(dir) = crate::privexec::helper_path("t2center-power-apply.sh")
                .and_then(|h| std::path::Path::new(&h).parent().map(|p| p.to_path_buf()))
            {
                candidates.push(dir.join("../").join(&rel));
            }
            candidates.push(PathBuf::from(&rel));
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
                    candidates.push(dir.join(&rel));
                }
            }
            let Some(src) = candidates.iter().find(|p| p.exists()).cloned() else {
                st2.toast(&format!("{}: factory", tr("pw-apply-failed")));
                return;
            };
            let dst = match conf_path() { Some(p) => p, None => { st2.toast(&format!("{}: conf", tr("pw-apply-failed"))); return; } };
// the factory snapshot of a generated profile carries @T2PCI@ and
// @DSPDIR@: the seeding script fills them at install time, and the
// reset must fill them the same way or the restored chain targets a
// nonexistent node. The verified 16_1 conf has no placeholders.
            let rendered = match render_factory_src(&src) {
                Ok(t) => t,
                Err(e) => { st2.toast(&format!("{}: {e}", tr("pw-apply-failed"))); return; }
            };
            if let Err(e) = std::fs::write(&dst, &rendered) {
                st2.toast(&format!("{}: {e}", tr("pw-apply-failed")));
                return;
            }
// snap all sliders/switches to the restored factory values so the
// visible controls match the file (user-reported: they stayed put)
            if let Ok(txt) = std::fs::read_to_string(&dst) {
                let updaters = regs2.borrow().clone();
                for (key, upd) in updaters {
                    match parse_store_key(&txt, &key) {
                        Some(x) => upd(x),
// absent keys mean the factory default; band mutes
// are not in the stock conf at all -> off
                        None if key.starts_with("bm_") => upd(0.0),
                        None => {}
                    }
                }
// push factory values into the running chain (no restart)
                let _ = apply_live(&collect_store(&txt));
// re-base the editor text so later auto-applies build on
// factory values, not the pre-reset modified text
                *cc3.borrow_mut() = txt.clone();
            }
            if dsp_node_id().is_some() {
                st2.toast(&tr("pw-reset-applied"));
            } else {
// chain not running at all -> restart to bring it up
                let out = std::process::Command::new("systemctl").args(["--user", "restart", "pipewire", "wireplumber"]).output();
                match out {
                    Ok(o) if o.status.success() => {
                        ensure_dsp_default();
                        st2.toast(&tr("pw-reset-applied"));
                    }
                    Ok(o) => st2.toast(&format!("{}: {}", tr("pw-apply-failed"), String::from_utf8_lossy(&o.stderr).trim())),
                    Err(e) => st2.toast(&format!("{}: {e}", tr("pw-apply-failed"))),
                }
            }
        });
    }
    r_reset.add_suffix(&b_reset);
    r_reset.add_suffix(&info::info_button("pw-reset-body", true));
    g_apply.add(&r_reset);
    outer.append(&g_apply);

// test hook: click apply through the real button path
    if crate::test_hook("T2CENTER_TEST_APPLY").as_deref() == Ok("audio") {
        let b = apply_btn.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            b.emit_clicked();
        });
    }

    outer.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "                nodes = [\n                    { type = lv2\n                      plugin = \"http://lsp-plug.in/plugins/lv2/mb_compressor_stereo\"\n                      name = compressor\n                      control = {\n                            g_in = 1.0\n                            g_dry = 0.0\n                            al_1 = 0.251189 #-12 db\n                            cr_1 = 2.0 # Ratio 0: 1..100\n                            bm_1 = 0 # Mute band 1 [boolean]\n                        }\n                    }\n                ]\n";

    #[test]
    fn parse_roundtrip() {
        assert_eq!(parse_control(SAMPLE, "g_in"), Some(1.0));
        assert_eq!(parse_control(SAMPLE, "al_1"), Some(0.251189));
        assert_eq!(parse_control(SAMPLE, "missing"), None);
        let mut c = SAMPLE.to_string();
        assert!(set_control(&mut c, "al_1", "0.177828"));
        assert_eq!(parse_control(&c, "al_1"), Some(0.177828));
// comment preserved
        assert!(c.contains("al_1 = 0.177828 #-12 db"));
        assert!(set_control(&mut c, "bm_1", "1"));
        assert_eq!(parse_control(&c, "bm_1"), Some(1.0));
    }

    #[test]
    fn find_sink_exact_beats_prefix_variants() {
        let sinks = vec![
            (181u32, "Apple Audio Device (Codec Output)".to_string()),
            (185, "Apple Audio Device".to_string()),
            (188, "Apple Audio Device (Bridge Loopback)".to_string()),
            (37, "MacBook Pro T2 DSP Speakers".to_string()),
        ];
        assert_eq!(find_sink_id(&sinks, "apple audio device"), Some((185, "Apple Audio Device".into())));
        assert_eq!(find_sink_id(&sinks, "dsp"), Some((37, "MacBook Pro T2 DSP Speakers".into())));
        assert_eq!(find_sink_id(&sinks, "nonexistent"), None);
    }

    #[test]
    fn wpctl_parse_finds_default() {
        let s = " ├─ Sinks:\n │  *   39. MacBook Pro T2 DSP Speakers         [vol: 0.88]\n │      64. Apple Audio Device Speakers         [vol: 1.00]\n ├─ Sink endpoints:\n";
        let (id, name, sinks) = parse_wpctl_sinks(s);
        assert_eq!(id, Some(39));
        assert_eq!(name.as_deref(), Some("MacBook Pro T2 DSP Speakers"));
        assert_eq!(sinks.len(), 2);
        assert_eq!(find_sink_id(&sinks, "dsp"), Some((39, "MacBook Pro T2 DSP Speakers".into())));
        assert_eq!(find_sink_id(&sinks, "apple audio device"), Some((64, "Apple Audio Device Speakers".into())));
    }

    #[test]
    fn db_gain_roundtrip() {
        assert!((db_to_gain(gain_to_db(0.251189)) - 0.251189).abs() < 1e-6);
    }

    #[test]
    fn live_payload_prefixes_and_sorts() {
        let mut s = HashMap::new();
        s.insert("g_in".to_string(), 1.5);
        s.insert("bm_1".to_string(), 0.0);
        let p = live_payload(&s);
        assert!(p.starts_with("{ \"params\": [ "));
        assert!(p.contains("\"compressor:bm_1\", 0.000000"));
        assert!(p.contains("\"compressor:g_in\", 1.500000"));
// sorted: bm_1 before g_in
        assert!(p.find("bm_1").unwrap() < p.find("g_in").unwrap());
    }

    #[test]
    fn collect_store_defaults_and_values() {
        let m = collect_store(SAMPLE);
        assert_eq!(m.get("g_in"), Some(&1.0));
        assert_eq!(m.get("al_1"), Some(&0.251189));
        assert_eq!(m.get("cr_1"), Some(&2.0));
        assert_eq!(m.get("bm_1"), Some(&0.0));
// absent keys get UI defaults
        assert_eq!(m.get("al_0"), Some(&0.25));
        assert_eq!(m.get("sf_1"), Some(&100.0));
    }

    fn repo_file(rel: &str) -> String {
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel))
            .unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    #[test]
    fn parser_reads_both_generated_styles() {
// 16_2: one-line control blocks, quoted plugin URIs
        let c = repo_file("factory/16_2/10-t2_16_2_speakers.conf");
        let ns = graph_nodes(&c);
        let names: Vec<&str> = ns.iter().map(|n| n.name.as_str()).collect();
        assert!(names.contains(&"bassex"), "{names:?}");
        assert!(names.contains(&"fwoofer_bp") && names.contains(&"rwoofer_bp"));
// builtin convolvers carry config = {...}, not control = {...}: none of them
// may show up as control nodes, and none may steal a neighbouring block.
        assert!(!names.iter().any(|n| n.starts_with("conv")), "{names:?}");
        let b = ns.iter().find(|n| n.name == "bassex").unwrap();
        assert_eq!(b.ctls.iter().find(|x| x.key == "amt").unwrap().val, 1.4);
// the mic chain: quoted LADSPA names on ONE line (preamp)
        let m = repo_file("factory/16_2/11-t2_16_2_mic.conf");
        let ns = graph_nodes(&m);
        let p = ns.iter().find(|n| n.name == "preamp").unwrap();
        assert_eq!(p.plugin.as_deref(), Some("amp_1181"));
        assert_eq!(p.ctls.iter().find(|x| x.key == "Amps gain (dB)").unwrap().val, 35.0);
        let l = ns.iter().find(|n| n.name == "limiter").unwrap();
        assert_eq!(l.ctls.iter().find(|x| x.key == "Limit (dB)").unwrap().val, -1.0);
    }

    #[test]
    fn scoped_write_hits_only_the_named_node() {
// fwoofer_bp and rwoofer_bp both carry al_0: a global first-match write
// would patch the wrong node. The offset write must be exact.
        let mut c = repo_file("factory/16_2/10-t2_16_2_speakers.conf");
        assert!(set_control_in_node(&mut c, "rwoofer_bp", "al_0", "0.300000"));
        let ns = graph_nodes(&c);
        assert_eq!(
            ns.iter().find(|n| n.name == "rwoofer_bp").unwrap().ctls
                .iter().find(|x| x.key == "al_0").unwrap().val,
            0.3
        );
        assert_eq!(
            ns.iter().find(|n| n.name == "fwoofer_bp").unwrap().ctls
                .iter().find(|x| x.key == "al_0").unwrap().val,
            0.625
        );
// unknown node or key: hard failure, no partial write
        assert!(!set_control_in_node(&mut c, "nope", "al_0", "1"));
        assert!(!set_control_in_node(&mut c, "fwoofer_bp", "nope", "1"));
    }

    #[test]
    fn band_editor_node_does_not_get_duplicate_sliders() {
// the band editor writes bare keys (al_0) while the generic editor
// writes scoped keys (compressor:al_0). Both targeting one parameter
// would put it in the live payload twice and write the conf twice.
// The band node IS rendered generically now; only its bare band keys
// must drop out of the generic rows.
        let c = repo_file("factory/16_1/10-t2_161_speakers.conf");
        assert!(band_editor_fits(&c));
        let owned = band_editor_bare_keys();
        let comp = generic_nodes(&c)
            .into_iter()
            .find(|n| n.name == "compressor")
            .expect("band node must render generically too");
        let rows: Vec<String> = comp
            .ctls
            .iter()
            .filter(|x| !owned.contains(&x.key))
            .filter(|x| ctl_spec(comp.plugin.as_deref(), &x.key).is_some())
            .map(|x| x.key.clone())
            .collect();
        for k in &rows {
            assert!(!owned.contains(k), "duplicate slider on band node: {k}");
        }
// non-band controls on that node stay editable (attack, knee, ...)
        assert!(rows.iter().any(|k| k.starts_with("at_") || k.starts_with("kn_")));
// editor_keys agrees: bare band keys once, band-node extras scoped once
        let ek = editor_keys(&c);
        assert!(ek.contains(&"al_0".to_string()));
        assert!(!ek.contains(&"compressor:al_0".to_string()));
        assert!(ek.iter().any(|k| k.starts_with("compressor:at_")));
// the mic-chain sc4 node named compressor stays fully generic
        let m = repo_file("factory/16_1/11-t2_161_mic.conf");
        let sc = generic_nodes(&m).into_iter().find(|n| n.name == "compressor").unwrap();
        assert!(sc.ctls.iter().any(|x| x.key == "Ratio (1:n)"));
    }

    #[test]
    fn row_wiring_contains_no_unexpanded_placeholder_keys() {
// every store key written by a row must be a real control name:
// a placeholder left in a call site silently routes several sliders
// onto one HashMap entry (shared value, clobbered callbacks).
        let src = repo_file("src/ui/audio.rs");
        for bad in ["\"{k}\"", "\"{}\"", "\"{name}\"", "\"{b}\""] {
            assert!(!src.contains(bad), "unexpanded key placeholder: {bad}");
        }
    }

    #[test]
    fn every_factory_profile_exposes_editable_controls() {
// the core promise: each supported profile's speaker and mic conf yields
// at least one spec-covered control (that is what makes the editor
// visible on every model, not just the 16,1).
        for d in ["8_1", "8_2", "9_1", "15_1", "15_2", "15_4", "16_1", "16_2", "16_3", "16_4"] {
            for side in ["speakers", "mic"] {
                let name = if d == "16_1" {
                    format!("factory/16_1/1{}-t2_161_{side}.conf", if side == "speakers" { 0 } else { 1 })
                } else {
                    format!("factory/{d}/1{}-t2_{d}_{side}.conf", if side == "speakers" { 0 } else { 1 })
                };
                let c = repo_file(&name);
                let n_spec = generic_nodes(&c)
                    .iter()
                    .map(|n| n.ctls.iter().filter(|x| ctl_spec(n.plugin.as_deref(), &x.key).is_some()).count())
                    .sum::<usize>();
                assert!(n_spec > 0, "{name}: no editable controls");
            }
        }
    }

    #[test]
    fn band_editor_only_for_the_measured_16_1_node() {
        let spk = repo_file("factory/16_1/10-t2_161_speakers.conf");
        assert!(band_editor_fits(&spk));
// the mic chain also has a node called "compressor" but it is swh sc4:
// the band editor must NOT claim it, and its sc4 controls must stay in
// the generic editor.
        let mic = repo_file("factory/16_1/11-t2_161_mic.conf");
        assert!(!band_editor_fits(&mic));
        let n = generic_nodes(&mic).into_iter().find(|n| n.name == "compressor").unwrap();
        assert!(n.ctls.iter().any(|c| c.key == "Threshold level (dB)"));
        assert!(ctl_spec(n.plugin.as_deref(), "Threshold level (dB)").is_some());
// generated profiles: no lsp mb_compressor named compressor
        assert!(!band_editor_fits(&repo_file("factory/16_2/10-t2_16_2_speakers.conf")));
    }

    #[test]
    fn persist_roundtrip_scoped_and_bool() {
        let c = repo_file("factory/16_2/10-t2_16_2_speakers.conf");
// persist_conf writes through the filesystem-bound path, so exercise the
// pure core here instead: bool clean, float 6dp, scoped node targeting.
        let mut text = c.clone();
        assert!(set_control_in_node(&mut text, "bassex", "bypass", "1"));
        assert!(set_control_in_node(&mut text, "bassex", "amt", "2.500000"));
        assert!(set_control_in_node(&mut text, "fwoofer_bp", "sf_1", "300.000000"));
        let ns = graph_nodes(&text);
        let b = ns.iter().find(|n| n.name == "bassex").unwrap();
        assert_eq!(b.ctls.iter().find(|x| x.key == "bypass").unwrap().val, 1.0);
        assert_eq!(b.ctls.iter().find(|x| x.key == "amt").unwrap().val, 2.5);
        assert_eq!(
            ns.iter().find(|n| n.name == "fwoofer_bp").unwrap().ctls
                .iter().find(|x| x.key == "sf_1").unwrap().val,
            300.0
        );
// rwoofer_bp keeps its old crossover
        assert_eq!(
            ns.iter().find(|n| n.name == "rwoofer_bp").unwrap().ctls
                .iter().find(|x| x.key == "sf_1").unwrap().val,
            250.0
        );
    }

    #[test]
    fn live_payload_keeps_scoped_and_band_keys_apart() {
        let mut s = HashMap::new();
        s.insert("g_in".to_string(), 1.2);
        s.insert("fwoofer_bp:al_0".to_string(), 0.5);
        s.insert("bassex:amt".to_string(), 3.0);
        let p = live_payload(&s);
        assert!(p.contains("\"bassex:amt\", 3.000000"));
        assert!(p.contains("\"compressor:g_in\", 1.200000"));
        assert!(p.contains("\"fwoofer_bp:al_0\", 0.500000"));
    }
}
