//! Audio-DSP module. GUI over the model's seeded speaker conf in
//! ~/.config/pipewire/pipewire.conf.d/ (LV2 multiband compressor controls).
//! Changes are
//! applied in two steps: rewrite the conf (+ backup) for persistence, then
//! push the values live with `pw-cli set-param <dsp-node> Props` verified
//! filter-chain accepts `params` and applies them immediately, no PipeWire
//! restart — a restart would tear down every playing stream. Only if the
//! live push fails do we fall back to restarting pipewire/wireplumber.
//! Output switching (DSP sink vs raw ALSA sink) goes through wpctl
//! set-default; WirePlumber moves running streams to the new default
//! target. User-level only — no root, no polkit.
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
/// the model table — the same source the seed script writes its files from
/// — so a machine looks for the conf it actually received.
fn conf_name() -> Option<String> {
    crate::model::dsp_conf_names(&crate::hwprobe::probe().product).map(|(s, _)| s)
}

const CONF_DIR: &str = ".config/pipewire/pipewire.conf.d";

/// band index, has split frequency
const BANDS: [(u32, bool); 4] = [(0, false), (1, true), (2, true), (7, true)];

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
/// (no T2 audio function) is a hard error — writing the file with the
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
// prefix keeps indentation + "key =" — replace only the value part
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
    key: &'static str,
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
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            let d = s.value();
            st.borrow_mut().insert(key.to_string(), db_to_gain(d));
            v2.set_text(&format!("{d:+.1} dB"));
            dirty.touch();
        });
    }
    {
        let s2 = scale.clone();
        let st2 = store.clone();
        regs.borrow_mut().insert(key.to_string(), Rc::new(move |x: f64| {
            s2.set_value(gain_to_db(x));
            st2.borrow_mut().insert(key.to_string(), x);
        }));
    }
    row.add_suffix(&info::info_button(body_key, false));
    row.add_suffix(&val);
    row.add_suffix(&scale);
    row
}

#[allow(clippy::too_many_arguments)]
fn pct_row(
    title_key: &str,
    body_key: &str,
    initial: f64,
    store: &Rc<RefCell<HashMap<String, f64>>>,
    key: &'static str,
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
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            st.borrow_mut().insert(key.to_string(), s.value());
            v2.set_text(&format!("{:.0} %", s.value() * 100.0));
            dirty.touch();
        });
    }
    {
        let s2 = scale.clone();
        let st2 = store.clone();
        let v2 = val.clone();
        regs.borrow_mut().insert(key.to_string(), Rc::new(move |x: f64| {
            s2.set_value(x);
            v2.set_text(&format!("{:.0} %", x * 100.0));
            st2.borrow_mut().insert(key.to_string(), x);
        }));
    }
    row.add_suffix(&info::info_button(body_key, false));
    row.add_suffix(&val);
    row.add_suffix(&scale);
    row
}

#[allow(clippy::too_many_arguments)]
fn log_hz_row(
    title_key: &str,
    body_key: &str,
    initial_hz: f64,
    store: &Rc<RefCell<HashMap<String, f64>>>,
    key: &'static str,
    regs: &RegMap,
    dirty: &Dirty,
) -> adw::ActionRow {
// linear slider 0..300 maps to 10 Hz.. 10^(0+3)*10 = 100 kHz; clamp 20k
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(body_key))
        .build();
    let hz = initial_hz.max(10.0);
    let pos = 100.0 * ((hz / 10.0).log10()).clamp(0.0, 3.0);
    let val = value_label(&format!("{:.0} Hz", hz));
    let scale = gtk::Scale::builder().draw_value(false).hexpand(true).build();
    scale.set_range(0.0, 300.0);
    scale.set_value(pos);
    scale.add_css_class("t2-card");
    let st = store.clone();
    {
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            let hz = (10f64.powf(s.value() / 100.0) * 10.0).min(20000.0);
            st.borrow_mut().insert(key.to_string(), hz);
            v2.set_text(&format!("{:.0} Hz", hz));
            dirty.touch();
        });
    }
    {
        let s2 = scale.clone();
        let st2 = store.clone();
        let v2 = val.clone();
        regs.borrow_mut().insert(key.to_string(), Rc::new(move |x: f64| {
            let hz = x.max(10.0);
            s2.set_value((100.0 * ((hz / 10.0).log10())).clamp(0.0, 300.0));
            v2.set_text(&format!("{:.0} Hz", hz));
            st2.borrow_mut().insert(key.to_string(), x);
        }));
    }
    row.add_suffix(&info::info_button(body_key, false));
    row.add_suffix(&val);
    row.add_suffix(&scale);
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
    key: &'static str,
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
        let v2 = val.clone();
        let dirty = dirty.clone();
        scale.connect_value_changed(move |s| {
            let x = s.value();
            st.borrow_mut().insert(key.to_string(), x);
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
        regs.borrow_mut().insert(key.to_string(), Rc::new(move |x: f64| {
            s2.set_value(x.clamp(lo, hi));
            v2.set_text(&if unit == "dB" {
                format!("{:+.0} dB", gain_to_db(x))
            } else {
                format!("{x:.1} {unit}")
            });
            st2.borrow_mut().insert(key.to_string(), x);
        }));
    }
    row.add_suffix(&info::info_button(body_key, false));
    row.add_suffix(&val);
    row.add_suffix(&scale);
    row
}

/// All editor keys the sliders/switches own, in one place so the store
/// builder and the factory-reset live-push agree.
fn editor_keys() -> Vec<String> {
    let mut keys: Vec<String> = ["g_in", "g_out", "g_dry", "g_wet"]
        .iter().map(|k| k.to_string()).collect();
    for (b, has_f) in BANDS {
        keys.push(format!("al_{b}"));
        keys.push(format!("cr_{b}"));
        keys.push(format!("bm_{b}"));
        if has_f {
            keys.push(format!("sf_{b}"));
        }
    }
    keys
}

/// Parse every editor key out of conf text (fallbacks like the UI defaults).
fn collect_store(content: &str) -> HashMap<String, f64> {
    let mut m = HashMap::new();
    for k in editor_keys() {
        let d = match k.as_str() {
            "g_in" | "g_out" | "g_wet" => 1.0,
            "g_dry" => 0.0,
            _ if k.starts_with("al_") => 0.25,
            _ if k.starts_with("cr_") => 2.0,
            _ if k.starts_with("bm_") => 0.0,
            _ => 100.0, // sf_*
        };
        m.insert(k.clone(), parse_control(content, &k).unwrap_or(d));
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

/// Props payload for the live push. Every editor key lives on the
/// filter-chain graph node named "compressor", hence the prefix — verified
/// against module-filter-chain 1.0.7 (`params` = name/value pairs).
pub fn live_payload(store: &HashMap<String, f64>) -> String {
    let mut keys: Vec<&String> = store.keys().collect();
    keys.sort();
    let pairs: Vec<String> = keys
        .iter()
        .map(|k| format!("\"compressor:{k}\", {:.6}", store[*k]))
        .collect();
    format!("{{ \"params\": [ {} ] }}", pairs.join(", "))
}

/// Push the editor values into the running filter chain — instant, no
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
/// touching the running server.
fn persist_conf(store: &HashMap<String, f64>, content: &str) -> Result<String, String> {
    let path = conf_path().ok_or_else(|| "conf not found".to_string())?;
    let mut text = content.to_string();
    for (k, v) in store {
// bm_* are booleans written as 0/1
        let s = if k.starts_with("bm_") {
            if *v >= 0.5 { "1".to_string() } else { "0".to_string() }
        } else {
            format!("{v:.6}")
        };
        set_control(&mut text, k, &s);
    }
// backup once per session pattern like other helpers
    if let Err(e) = std::fs::copy(&path, path.with_file_name(format!("{}.t2center-bak", path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()))) {
        eprintln!("backup failed: {e}");
    }
    std::fs::write(&path, &text).map_err(|e| e.to_string())?;
    Ok(text)
}

/// Persist + push into the running chain (no restart). Used by the automatic
/// apply path — the conf rewrite keeps values surviving the next start.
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
/// default may come back as the raw sink — re-assert the DSP sink then.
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
// no group title — the page heading already names this page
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
// label, body, sink-name needle, is_dsp — needle must match the sink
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
        if is_dsp && crate::qa_hook("T2CENTER_TEST_APPLY").as_deref() == Ok("dsp_sink") {
            let b = btn.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
                b.emit_clicked();
            });
        }
    }
    outer.append(&g_sw);

// editor state
// the band editor edits the lsp mb_compressor node NAMED "compressor"
// with g_in/g_out/g_dry/g_wet mix stages — that is the structure of the
// measured 16_1 chain. Generated upstream profiles name their compressor
// nodes differently (fwoofer_bp/rwoofer_bp...) and have no mix stages:
// pushing editor keys there would fail and fall back to a full PipeWire
// restart, so the editor is only built for confs that carry its node.
    let tunable = content.contains("name = compressor");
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
    g_pre.add(&gain_row("ad-gin", "ad-gin-body", get("g_in", 1.0), -20.0, 12.0, &store, "g_in", &regs, &dirty));
    g_pre.add(&gain_row("ad-gout", "ad-gout-body", get("g_out", 1.0), -20.0, 12.0, &store, "g_out", &regs, &dirty));
    g_pre.add(&pct_row("ad-gdry", "ad-gdry-body", get("g_dry", 0.0), &store, "g_dry", &regs, &dirty));
    g_pre.add(&pct_row("ad-gwet", "ad-gwet-body", get("g_wet", 1.0), &store, "g_wet", &regs, &dirty));
    if tunable { outer.append(&g_pre); }

// bands
    let bands_snapshot = content.clone();
    for (b, has_f) in BANDS.iter().filter(|_| tunable).copied() {
        let g = adw::PreferencesGroup::builder()
            .title(format!("{} {}", tr("ad-band-title"), b))
            .build();
        if has_f {
            g.add(&log_hz_row("ad-band-f", "ad-band-f-body", parse_control(&bands_snapshot, &format!("sf_{b}")).unwrap_or(100.0), &store, Box::leak(format!("sf_{b}").into_boxed_str()) as &'static str, &regs, &dirty));
        }
        g.add(&band_row("ad-band-th", "ad-band-th-body", parse_control(&bands_snapshot, &format!("al_{b}")).unwrap_or(0.25), Spec { lo: 0.001, hi: 1.0, unit: "dB" }, &store, Box::leak(format!("al_{b}").into_boxed_str()) as &'static str, &regs, &dirty));
        g.add(&band_row("ad-band-ratio", "ad-band-ratio-body", parse_control(&bands_snapshot, &format!("cr_{b}")).unwrap_or(2.0), Spec { lo: 1.0, hi: 20.0, unit: "1:n" }, &store, Box::leak(format!("cr_{b}").into_boxed_str()) as &'static str, &regs, &dirty));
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
            let key: &'static str = Box::leak(format!("bm_{b}").into_boxed_str());
            sw.connect_state_set(move |_, on| {
                st.borrow_mut().insert(key.to_string(), if on { 1.0 } else { 0.0 });
                dirty.touch();
                glib::Propagation::Proceed
            });
            let sw2 = sw.clone();
            let st2 = store.clone();
            regs.borrow_mut().insert(format!("bm_{b}"), Rc::new(move |x: f64| {
                sw2.set_active(x >= 0.5);
                st2.borrow_mut().insert(key.to_string(), if x >= 0.5 { 1.0 } else { 0.0 });
            }));
        }
        mrow.add_suffix(&info::info_button("ad-band-mute-body", false));
        mrow.add_suffix(&sw);
        g.add(&mrow);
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
    arow.add_suffix(&info::info_button("ad-apply-body", false));
    arow.add_suffix(&apply_btn);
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
// @DSPDIR@ — the seeding script fills them at install time, and the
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
                    match parse_control(&txt, &key) {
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
    r_reset.add_suffix(&info::info_button("pw-reset-body", true));
    r_reset.add_suffix(&b_reset);
    g_apply.add(&r_reset);
    outer.append(&g_apply);

// QA hook: click apply through the real button path
    if crate::qa_hook("T2CENTER_TEST_APPLY").as_deref() == Ok("audio") {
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

    const SAMPLE: &str = "                        control = {\n                            g_in = 1.0\n                            g_dry = 0.0\n                            al_1 = 0.251189 #-12 db\n                            cr_1 = 2.0 # Ratio 0: 1..100\n                            bm_1 = 0 # Mute band 1 [boolean]\n                        }\n";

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
}
