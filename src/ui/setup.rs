//! Setup assistant. Detects missing T2 Linux components repo feed
//! t2 kernel, fan daemon, TLP, tiny-dfr, Touch ID, audio DSP, APFS and
//! installs/activates them through the pkexec helper `t2center-setup-apply.sh`
//! which only accepts allowlisted package/service names. A confirm dialog
//! gates every privileged action (same risk pattern as fan/power pages).
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

/// One detectable component of the T2 Linux stack.
#[derive(Clone, Copy)]
pub struct Component {
/// apt package that must be installed (None = the repo feed itself).
    pub pkg: Option<&'static str>,
/// systemd unit that must be enabled (None = nothing to enable).
    pub svc: Option<&'static str>,
/// true = the unit may legitimately be 'static' (device-activated: tiny-dfr).
    pub svc_static_ok: bool,
/// i18n key for the row title.
    pub title_key: &'static str,
/// user-level fix that is neither an apt package nor a systemd unit
/// e.g. "mmap" = WirePlumber disable-mmap rule for the t2bce driver.
    pub fix: Option<&'static str>,
}

/// True when this machine has a DSP profile at all (measured or upstream).
/// The confs and FIR wavs only exist for models in the dsp table; any
/// other model gets no row, no audio page, and the seed refuses to
/// install what it cannot verify.
pub fn dsp_supported() -> bool {
    crate::model::dsp_profile(&crate::hwprobe::probe().product).is_some()
}

/// True when the profile for this machine was measured by this project
/// end-to-end (only the 16_1 chain). Upstream-sourced profiles are
/// offered but labeled unmeasured in the UI.
pub fn dsp_verified() -> bool {
    crate::model::dsp_profile(&crate::hwprobe::probe().product).is_some_and(|(_, v)| v)
}

/// Profile dir of this machine, e.g. "16_1" — one source so conf names
/// cannot drift per module.
pub fn dsp_dir() -> Option<&'static str> {
    crate::model::dsp_dir(&crate::hwprobe::probe().product)
}

/// The rows for this machine. A row the hardware cannot use is NOT shown
/// with a green Ok — an unusable row is not an information, it is noise:
/// it cannot be fixed, cannot be verified and reads as a lie on models
/// without a profile.
pub fn components() -> Vec<Component> {
    components_for(dsp_supported())
}

fn components_for(dsp: bool) -> Vec<Component> {
    vec![
        Component { pkg: None, svc: None, svc_static_ok: false, title_key: "setup-repo", fix: None },
        Component { pkg: Some("KERNEL"), svc: None, svc_static_ok: false, title_key: "setup-kernel", fix: None },
        Component { pkg: Some("t2fanrd"), svc: Some("t2fanrd"), svc_static_ok: false, title_key: "setup-fan", fix: None },
        Component { pkg: Some("tlp"), svc: Some("tlp"), svc_static_ok: false, title_key: "setup-power", fix: None },
        Component { pkg: Some("tiny-dfr"), svc: Some("tiny-dfr"), svc_static_ok: true, title_key: "setup-touchbar", fix: None },
        Component { pkg: Some("t2-touchid"), svc: Some("kait2en-t2-touchid"), svc_static_ok: false, title_key: "setup-touchid", fix: None },
        Component { pkg: Some("apple-t2-audio-config"), svc: None, svc_static_ok: false, title_key: "setup-audio", fix: None },
        Component { pkg: None, svc: None, svc_static_ok: false, title_key: "setup-dsp", fix: Some("audio-dsp") },
        Component { pkg: None, svc: None, svc_static_ok: false, title_key: "setup-mmap", fix: Some("mmap") },
        Component { pkg: None, svc: None, svc_static_ok: false, title_key: "setup-atkey", fix: Some("atkey") },
        Component { pkg: Some("apfs-dkms"), svc: None, svc_static_ok: false, title_key: "setup-apfs", fix: None },
    ]
    .into_iter()
    .filter(|c| dsp || c.fix != Some("audio-dsp"))
    .collect()
}

/// WirePlumber rule that fixes the t2bce_audio driver's MMAP silence bug
/// the staging T2 audio driver returns zeroes under MMAP_INTERLEAVED access
/// so PipeWire routes all playback into silence while ALSA reports RUNNING.
/// RW_INTERLEAVED (what aplay uses) works; disable-mmap forces RW_INTERLEAVED.
/// The PCI tag comes from the probe: the 16,1 card sits on 04:00.3, the 16,2
/// on e6:00.3 — a hardcoded tag matches nothing on the other model, which is
/// exactly how a 13" machine ended up with the row green and the rule dead.
pub fn mmap_fix_lua() -> Option<String> {
    let tag = crate::model::alsa_pci_tag()?;
    Some(MMAP_FIX_LUA.replace("@T2PCI@", &tag))
}

const MMAP_FIX_LUA: &str = r#"-- T2 Center: the t2bce_audio driver returns silence under MMAP access;
-- force RW_INTERLEAVED on all Apple T2 sound cards (WirePlumber 0.4 syntax).
alsa_monitor.rules = {
  {
    matches = {
      { { "node.name", "matches", "alsa_output.@T2PCI@.*" } },
      { { "node.name", "matches", "alsa_input.@T2PCI@.*" } },
    },
    apply_properties = {
      ["api.alsa.disable-mmap"] = true,
    },
  },
}
"#;

/// True when a T2 sound card exists (fix row is only meaningful then).
pub fn t2_sound_card() -> bool {
    std::fs::read_to_string("/proc/asound/cards")
        .map(|s| s.contains("AppleT2"))
        .unwrap_or(false)
}

/// True when the whole audio DSP chain is in place. This mirrors the seed
/// script's plugin gate EXACTLY (drift here means the row shows Ok while
/// the filter-chain would abort at load): an LV2-capable PipeWire (stock
/// Ubuntu 24.04 pipewire 1.0.5 ships NO filter-chain-lv2 module at all —
/// verified against the 1.0.5 .deb contents — the conf's lv2 nodes then
/// abort the chain), the LV2 bundles the profile's conf names, the FIR
/// impulse set the confs convolve through, the swh LADSPA plugins the mic
/// conf instantiates, and the seeded user confs themselves. Every half was
/// measured missing on a fresh second machine; each one alone means silent
/// speakers. Bundle/wav sets differ per profile: the measured 16_1 conf
/// names calf + the speakers161 package; generated upstream profiles name
/// bankstown + the swh LV2 limiter bundle and read their wavs from the
/// directory this deb ships.
pub fn audio_dsp_ready() -> bool {
    let lv2_mod = std::fs::read_dir("/usr/lib").ok().map_or(false, |rd| {
        rd.flatten().any(|e| {
            e.path()
                .join("pipewire-0.3/libpipewire-module-filter-chain-lv2.so")
                .is_file()
        })
    });
    let bundle = |b: &str| std::path::Path::new(&format!("/usr/lib/lv2/{b}/manifest.ttl")).is_file();
    let probe = crate::hwprobe::probe();
    let profile_ok = match crate::model::dsp_profile(&probe.product) {
        Some((_, true)) => {
            bundle("calf.lv2")
                && bundle("lsp-plugins.lv2")
                && std::path::Path::new("/usr/share/pipewire/devices/apple/macbook_pro_t2_16_1_tweeters_4-44k.wav").is_file()
        }
        Some((dir, false)) => {
            bundle("lsp-plugins.lv2")
                && bundle("bankstown.lv2")
                && bundle("fast_lookahead_limiter-swh.lv2")
                && std::fs::read_dir(crate::model::dsp_wav_dir(dir))
                    .map_or(false, |rd| rd.flatten().any(|e| e.path().extension().map_or(false, |x| x == "wav")))
        }
        None => false,
    };
    lv2_mod
        && profile_ok
        && ["/usr/lib/ladspa/amp_1181.so", "/usr/lib/ladspa/sc4_1882.so", "/usr/lib/ladspa/fast_lookahead_limiter_1913.so"]
            .iter()
            .all(|p| std::path::Path::new(p).is_file())
        && crate::ui::audio::conf_path().map_or(false, |p| {
            // both seeded confs as REGULAR files: a directory or dangling
            // entry at the speakers path must not read as ready
            p.is_file()
                && p.parent().map_or(false, |d| {
                    crate::model::dsp_conf_names(&probe.product)
                        .map_or(false, |(_, mic)| d.join(mic).is_file())
                })
        })
}

/// Restart the user's PipeWire stack after an audio-dsp apply, IN THE
/// USER'S OWN SESSION (this process is the user): from the root helper a
/// `systemctl --user` against a foreign runtime dir is rejected outright.
/// Best effort — the services also come up at the next login.
fn restart_user_pipewire() {
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "reset-failed", "pipewire.socket", "pipewire.service", "pipewire-pulse.service", "wireplumber.service"])
        .output();
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "restart", "pipewire.socket", "pipewire.service", "pipewire-pulse.service", "wireplumber.service"])
        .output();
}

/// True when some WirePlumber main.lua.d rule already disables MMAP for the
/// T2 card nodes (covers fixes applied by hand or by an earlier run).
pub fn mmap_fix_present() -> bool {
    let dir = match dirs::config_dir() {
        Some(d) => d.join("wireplumber/main.lua.d"),
        None => return false,
    };
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return false,
    };
// the rule is only real if it names THIS machine's PCI tag: a leftover
// rule written for a different card placement matches no node
    let tag = match crate::model::alsa_pci_tag() {
        Some(t) => t,
        None => return false,
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("lua") {
            continue;
        }
        if let Ok(s) = std::fs::read_to_string(&p) {
            if s.contains("api.alsa.disable-mmap") && s.contains(&tag) {
                return true;
            }
        }
    }
    false
}

/// Write the fix rule into ~/.config/wireplumber/main.lua.d/ and reload the
/// session session manager so the ALSA nodes are recreated with the property.
/// Entirely user-level: no pkexec, no confirm dialog needed.
pub fn apply_mmap_fix() -> Result<(), String> {
    let dir = match dirs::config_dir() {
        Some(d) => d.join("wireplumber/main.lua.d"),
        None => return Err("no XDG config dir".to_string()),
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let lua = mmap_fix_lua().ok_or_else(|| "no T2 audio PCI function visible".to_string())?;
    std::fs::write(dir.join("51-t2center-alsa.lua"), lua).map_err(|e| e.to_string())?;
// WirePlumber owns the ALSA nodes; a restart recreates them with
// RW_INTERLEAVED. PipeWire itself keeps running, streams relink.
    let r = std::process::Command::new("systemctl")
        .args(["--user", "restart", "wireplumber"])
        .output();
    match r {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// XKB layout the keyboard currently reports (first source, e.g. "de").
pub fn current_xkb_layout() -> Option<String> {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.input-sources", "sources"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
// output shape: [('xkb', 'de')] — take the FIRST source pair
    let tail = s.split("xkb', '").nth(1)?;
    tail.split("')").next().map(|l| l.trim().to_string())
}

/// True when the layout is already a Mac variant — then the Option/AltGr
/// key positions match the physical print and the row is OK.
pub fn atkey_fix_present() -> bool {
    let out = match std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.input-sources", "sources"])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return false,
    };
    let s = String::from_utf8_lossy(&out.stdout);
    s.contains("mac")
}

/// Switch the GNOME keyboard source to the Mac variant of the current
/// layout (e.g. de -> de mac_nodeadkeys), so @ sits on right-Alt+L and \\
/// on right-Alt+Shift+7 exactly like on macOS. Entirely user-level:
/// gsettings only, no pkexec, survives reboots.
pub fn apply_atkey_fix() -> Result<(), String> {
    let layout = current_xkb_layout().ok_or("cannot read current keyboard layout")?;
// mac_nodeadkeys exists for the layouts T2 Macs actually ship;
// anything else falls back to the plain mac variant.
    let known_mac_nodeadkeys = ["de", "dk", "no", "pt"];
    let variant = if known_mac_nodeadkeys.contains(&layout.as_str()) {
        "mac_nodeadkeys"
    } else {
        "mac"
    };
// first source is the active one: the mac variant leads, the
// plain layout stays second as a visible fallback the user can
// switch to with the input-source menu.
    let src = format!("[('xkb', '{layout}+{variant}'), ('xkb', '{layout}')]");
    let r = std::process::Command::new("gsettings")
        .args([
            "set",
            "org.gnome.desktop.input-sources",
            "sources",
            &src,
        ])
        .output();
    match r {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// dpkg's two-letter status: only 'ii' means the package is really in place.
fn status_is_installed(out: &str) -> bool {
    out.trim() == "ii"
}

fn pkg_status(name: &str) -> bool {
    std::process::Command::new("dpkg-query")
        .args(["-W", "-f=${db:Status-Abbrev}", name])
        .output()
        .map(|o| o.status.success() && status_is_installed(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false)
}

fn pkg_installed(name: &str) -> bool {
// 'rc' (removed, config files left behind) still answers a plain
// dpkg-query -W: such a row read as installed, the install verb was
// skipped and enable died with "Unit file tlp.service does not exist".
// Only the fully installed status counts.
    if name == "KERNEL" {
        return pkg_status("linux-t2") || pkg_status("linux-t2-lts");
    }
    pkg_status(name)
}

/// Repo feed file present.
fn repo_present() -> bool {
    std::path::Path::new("/etc/apt/sources.list.d/t2.list").exists()
}

/// Running kernel is a t2 flavour (e.g. 7.3.6-1-t2-noble)?
fn kernel_running_t2() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.contains("-t2"))
        .unwrap_or(false)
}

/// "active" | "inactive" | "enabled" | "static" | "disabled" | "unknown"
fn svc_state(name: &str) -> String {
    let code = std::process::Command::new("systemctl")
        .args(["is-enabled", name])
        .output()
        .map(|o| o.status.code().unwrap_or(2))
        .unwrap_or(2);
    let enabled = match code {
        0 => "enabled",
        1 => "disabled",
        _ => "static",
    };
    if enabled != "enabled" {
        return enabled.to_string();
    }
    let active = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", name])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if active { "active" } else { "inactive" }.to_string()
}

/// Per-component verdict used for pill + button state.
enum Verdict {
    Ok,
    Missing,
    Inactive,
    Reboot,
}

fn check(c: &Component) -> Verdict {
    if let Some(f) = c.fix {
        return match f {
            "audio-dsp" => {
// unreachable on models without a profile — the row itself is not
// shown there (components filters it). Kept as the second gate behind
// the helper's own product refusal.
                if !t2_sound_card() || !dsp_supported() || audio_dsp_ready() {
                    Verdict::Ok
                } else {
                    Verdict::Missing
                }
            }
            "mmap" => {
                if !t2_sound_card() || mmap_fix_present() {
                    Verdict::Ok
                } else {
                    Verdict::Inactive
                }
            }
            "atkey" => {
// no GNOME input-sources readable = nothing to fix here;
// a Mac-variant source already in the list = done.
                match current_xkb_layout() {
                    None => Verdict::Ok,
                    Some(_) if atkey_fix_present() => Verdict::Ok,
                    Some(_) => Verdict::Inactive,
                }
            }
            _ => Verdict::Ok,
        };
    }
    let pkg_ok = match c.pkg {
        None => repo_present(),
        Some(p) => pkg_installed(p),
    };
    let svc_ok = match c.svc {
        None => true,
        Some(s) => {
            let st = svc_state(s);
            st == "active" || (c.svc_static_ok && (st == "static" || st == "enabled"))
        }
    };
    if c.pkg == Some("KERNEL") && pkg_ok && !kernel_running_t2() {
        return Verdict::Reboot;
    }
    if pkg_ok && svc_ok {
        Verdict::Ok
    } else if !pkg_ok {
        Verdict::Missing
    } else {
        Verdict::Inactive
    }
}

/// True when at least one setup component is not fully OK drives the
/// sidebar "Einrichtung" status colour. Runs ~10 subprocesses: call off
/// the UI thread.
pub fn any_missing() -> bool {
    components().iter().any(|c| !matches!(check(c), Verdict::Ok))
}

fn concrete_pkg(c: &Component) -> Option<&'static str> {
    match c.pkg {
// Prefer whichever t2 kernel flavour is present; plain linux-t2 otherwise.
        Some("KERNEL") => {
            if pkg_installed("linux-t2-lts") {
                Some("linux-t2-lts")
            } else {
                Some("linux-t2")
            }
        }
        other => other,
    }
}

fn run_and_report(st: &AppState, args: &[&str]) -> bool {
    let r = privexec::run_helper("t2center-setup-apply.sh", args);
    if !r.ok {
        let detail = r.error.unwrap_or_else(|| r.stderr.trim().to_string());
        st.toast(&format!("{}: {}", tr("setup-failed"), detail));
    }
    r.ok
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let sub = gtk::Label::builder()
        .label(tr("setup-sub"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

    let group = adw::PreferencesGroup::builder()
        .title(tr("setup-group"))
        .description(tr("setup-group-body"))
        .build();

    let comps = Rc::new(components());
    struct RowRefs {
        pill: gtk::Label,
        btn: gtk::Button,
    }
    let rows: Rc<Vec<RowRefs>> = Rc::new(
        comps
            .iter()
            .map(|_| RowRefs { pill: gtk::Label::new(None), btn: gtk::Button::new() })
            .collect(),
    );

    let summary = gtk::Label::new(None);
    summary.add_css_class("dim-label");
    summary.set_halign(gtk::Align::Start);
    let all_btn = gtk::Button::builder().label(tr("setup-fix-all")).build();
    all_btn.add_css_class("suggested-action");

    for (i, c) in comps.iter().enumerate() {
        let row = adw::ActionRow::builder().title(tr(c.title_key)).build();
// unmeasured upstream profile: the row is real (the chain WILL run) but
// its tuning comes from the T2 audio project, not from a measurement of
// this app — say so where the user triggers the install.
        if c.fix == Some("audio-dsp") && !dsp_verified() {
            row.set_subtitle(&tr("setup-dsp-upstream"));
            row.set_subtitle_lines(2);
        }
        let r = &rows[i];
        r.pill.add_css_class("t2-pill");
        row.add_suffix(&r.pill);
        r.btn.set_valign(gtk::Align::Center);
        row.add_suffix(&r.btn);
        group.add(&row);
    }

    let fix_all_row = adw::ActionRow::builder()
        .title(tr("setup-fix-all"))
        .build();
    fix_all_row.add_suffix(&all_btn);
    fix_all_row.add_prefix(&summary);

    fn set_pill(pill: &gtk::Label, v: &Verdict) {
        for cls in ["t2-pill-ok", "t2-pill-warn", "t2-pill-accent", "t2-pill-off"] {
            pill.remove_css_class(cls);
        }
        let (key, cls) = match v {
            Verdict::Ok => ("setup-state-ok", "t2-pill-ok"),
            Verdict::Missing => ("setup-state-missing", "t2-pill-warn"),
            Verdict::Inactive => ("setup-state-inactive", "t2-pill-warn"),
            Verdict::Reboot => ("setup-state-reboot", "t2-pill-accent"),
        };
        pill.add_css_class(cls);
        pill.set_label(&tr(key));
    }

// reread live state into pills + buttons + summary.
    let refresh: Rc<dyn Fn()> = {
        let comps = comps.clone();
        let rows = rows.clone();
        let summary = summary.clone();
        let all_btn = all_btn.clone();
        Rc::new(move || {
            let mut missing = 0usize;
            for (i, c) in comps.iter().enumerate() {
                let v = check(c);
                let r = &rows[i];
                set_pill(&r.pill, &v);
                match &v {
                    Verdict::Ok => r.btn.set_visible(false),
                    Verdict::Reboot => {
                        missing += 1;
                        r.btn.set_visible(false);
                    }
                    Verdict::Missing => {
                        missing += 1;
                        r.btn.set_label(&tr("setup-fix-install"));
                        r.btn.set_visible(true);
                    }
                    Verdict::Inactive => {
                        missing += 1;
                        r.btn.set_label(&tr("setup-fix-enable"));
                        r.btn.set_visible(true);
                    }
                }
            }
            summary.set_label(&if missing == 0 {
                tr("setup-ok-all")
            } else {
                tr("setup-pending").replace("%n", &missing.to_string())
            });
            all_btn.set_visible(missing > 0);
        })
    };

// Per-row: confirm dialog -> helper -> refresh.
    for (i, c) in comps.iter().enumerate() {
        let btn = rows[i].btn.clone();
        let st = state.clone();
        let rf = refresh.clone();
        let comp = Component {
            pkg: c.pkg,
            svc: c.svc,
            svc_static_ok: c.svc_static_ok,
            title_key: c.title_key,
            fix: c.fix,
        };
        btn.connect_clicked(move |_| {
            if comp.fix.is_some() && comp.fix != Some("audio-dsp") {
// User-level fix: no pkexec, no root — apply directly.
                apply_component(&st, &comp);
                crate::app::spawn_setup_check_retry(st.clone());
                rf();
                return;
            }
            let st2 = st.clone();
            let rf2 = rf.clone();
            let c2 = comp;
// audio-dsp sits under fix too (it is not an apt pkg/service row) but
// runs PPA + apt work as root: it goes through the same confirm.
            show_confirm(&st, "setup-confirm-title", "setup-confirm-body", move || {
                apply_component(&st2, &c2);
                crate::app::spawn_setup_check_retry(st2.clone());
            });
            rf2();
        });
    }

// Fix everything that is missing/inactive, in list order.
    {
        let comps2 = comps.clone();
        let st = state.clone();
        let rf = refresh.clone();
        all_btn.connect_clicked(move |_| {
            let pending: Vec<Component> = comps2
                .iter()
                .filter(|c| !matches!(check(c), Verdict::Ok))
                .map(|c| Component {
                    pkg: c.pkg,
                    svc: c.svc,
                    svc_static_ok: c.svc_static_ok,
                    title_key: c.title_key,
                    fix: c.fix,
                })
                .collect();
            let st2 = st.clone();
            show_confirm(
                &st,
                "setup-confirm-all-title",
                "setup-confirm-body",
                move || {
                    for c in &pending {
                        apply_component(&st2, c);
                    }
// exactly ONE re-check after the whole batch
                    crate::app::spawn_setup_check_retry(st2.clone());
                },
            );
            rf();
        });
    }

    group.add(&fix_all_row);
    outer.append(&group);

    refresh();

// Quiet background refresh (catches apt/systemd changes made elsewhere)
// stops when the page widget is destroyed.
    let alive = Rc::new(std::cell::Cell::new(true));
    {
        let alive2 = alive.clone();
        outer.connect_destroy(move |_| alive2.set(false));
    }
    glib::timeout_add_local(std::time::Duration::from_secs(30), {
        let rf = refresh.clone();
        move || {
            if !alive.get() {
                return glib::ControlFlow::Break;
            }
            rf();
            glib::ControlFlow::Continue
        }
    });

    outer.upcast()
}

/// Install (if missing) then enable (if inactive) one component. Privileged
/// every call goes through the pkexec allowlist helper behind a confirm.
fn apply_component(st: &Rc<AppState>, c: &Component) -> bool {
    let done = run_apply_component(st, c);
// the re-check spawn moved to the CALLERS — Fix-all used to
// launch one ~10-probe storm per component right after the heavy
// installs, all guaranteed to return the same result.
    done
}

fn run_apply_component(st: &Rc<AppState>, c: &Component) -> bool {
    if let Some("audio-dsp") = c.fix {
// NOT a user-level fix: PPA add + apt installs need the root helper.
// The helper's own gate re-proves every plugin file before seeding.
// The DSP package comes from the t2 repo, so make sure that repo is in
// place first — the pkg rows below do the same; without it the verb's
// second apt call fails AFTER it already upgraded pipewire.
        let mut ok = true;
        if !repo_present() {
            ok &= run_and_report(st, &["add-repo"]);
        }
        if ok {
            ok &= run_and_report(st, &["audio-dsp"]);
        }
        if ok {
// the upgrade lands in the LIVE session only after the user's own
// services restart: the root helper cannot do this (measured
// "Operation not permitted"), this process can. The restart plus the
// live-sink probe take seconds on the first start (LV2 bundles + FIR
// convolvers), so they run on a worker — the GTK thread must never
// block on systemctl or wpctl.
            st.toast(&tr("setup-restarting-pw"));
// Rc<AppState> must not cross threads: the worker only does the
// blocking systemctl/wpctl work and sends the verdict through a
// one-shot channel; the main loop polls it non-blockingly (same
// pattern as spawn_setup_check) so a wedged worker never wedges the UI.
            let (tx, rx) = std::sync::mpsc::channel::<bool>();
            match std::thread::Builder::new().spawn(move || {
                restart_user_pipewire();
                let _ = tx.send(crate::ui::audio::ensure_dsp_default().unwrap_or(false));
            }) {
                Ok(_) => {
                    let started = std::time::Instant::now();
                    let rx_opt = Some(rx);
                    let _ = glib::timeout_add_local(std::time::Duration::from_millis(300), {
                        let st = st.clone();
                        move || {
                            let verdict = match rx_opt.as_ref().map(|rx| rx.try_recv()) {
                                Some(Ok(live)) => Some(live),
                                Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => Some(false),
                                Some(Err(std::sync::mpsc::TryRecvError::Empty)) => {
                                    if started.elapsed().as_secs() >= 60 {
                                        Some(false) // wedged worker: report, stop polling
                                    } else {
                                        return glib::ControlFlow::Continue;
                                    }
                                }
                                None => Some(false),
                            };
                            if verdict.unwrap_or(false) {
                                st.toast(&tr("setup-applied"));
                            } else {
                                st.toast(&format!("{}: DSP chain not live yet — log out and in", tr("setup-failed")));
                            }
                            crate::app::spawn_setup_check_retry(st.clone());
                            glib::ControlFlow::Break
                        }
                    });
                }
                Err(e) => {
                    eprintln!("t2center: dsp restart worker spawn failed: {e}");
                    st.toast(&format!("{}: DSP chain not live yet — log out and in", tr("setup-failed")));
                }
            }
        }
        return ok;
    }
    if let Some("mmap") = c.fix {
        return match apply_mmap_fix() {
            Ok(()) => {
                st.toast(&tr("setup-applied"));
                true
            }
            Err(e) => {
                st.toast(&format!("{}: {}", tr("setup-failed"), e));
                false
            }
        };
    }
    if let Some("atkey") = c.fix {
        return match apply_atkey_fix() {
            Ok(()) => {
                st.toast(&tr("setup-atkey-applied"));
                true
            }
            Err(e) => {
                st.toast(&format!("{}: {}", tr("setup-failed"), e));
                false
            }
        };
    }
    let mut ok = true;
    let pkg_ok = match c.pkg {
        None => repo_present(),
        Some(p) => pkg_installed(p),
    };
    if !pkg_ok {
        if c.pkg.is_none() {
            ok &= run_and_report(st, &["add-repo"]);
        } else if let Some(p) = concrete_pkg(c) {
            ok &= run_and_report(st, &["install", p]);
        }
    }
    let svc_ok = match c.svc {
        None => true,
        Some(s) => {
            let stt = svc_state(s);
            stt == "active" || (c.svc_static_ok && (stt == "static" || stt == "enabled"))
        }
    };
    if ok && !svc_ok {
        if let Some(s) = c.svc {
            ok &= run_and_report(st, &["enable", s]);
        }
    }
    if ok {
        st.toast(&tr("setup-applied"));
        if c.pkg == Some("KERNEL") && !kernel_running_t2() {
            st.toast(&tr("setup-reboot-need"));
        }
    }
    ok
}

/// Confirm dialog before any privileged action (same shape as fan/power).
fn show_confirm(
    st: &AppState,
    title_key: &'static str,
    body_key: &'static str,
    apply: impl Fn() + 'static,
) {
    let alert = adw::AlertDialog::builder()
        .title(tr(title_key))
        .body(tr(body_key))
        .build();
    alert.add_response("cancel", tr("fn-cancel").as_str());
    alert.add_response("apply", tr("fn-confirm-apply").as_str());
    alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("apply"));
    alert.set_close_response("cancel");
    alert.connect_response(None, move |_, resp| {
        if resp == "apply" {
            apply();
        }
    });
    if let Some(win) = st.window.borrow().as_ref() {
        alert.present(Some(win));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

/// Every package/service this page may touch must appear in the helper's
/// allowlists — otherwise the helper would refuse at runtime.
    #[test]
    fn names_match_helper_allowlists() {
        let helper = std::fs::read_to_string("helpers/t2center-setup-apply.sh").expect("helper");
        let pkgs = helper.lines().find(|l| l.starts_with("PKGS_OK=")).unwrap().split('"').nth(1).unwrap().to_string();
        let svcs = helper.lines().find(|l| l.starts_with("SVCS_OK=")).unwrap().split('"').nth(1).unwrap().to_string();
        for c in components() {
            if let Some(p) = c.pkg {
                if p == "KERNEL" {
                    assert!(pkgs.split_whitespace().any(|x| x == "linux-t2"));
                    assert!(pkgs.split_whitespace().any(|x| x == "linux-t2-lts"));
                } else {
                    assert!(pkgs.split_whitespace().any(|x| x == p), "pkg {p} not allowlisted");
                }
            }
            if let Some(s) = c.svc {
                assert!(svcs.split_whitespace().any(|x| x == s), "svc {s} not allowlisted");
            }
        }
    }

    #[test]
    fn removed_with_config_left_is_not_installed() {
// dpkg -W answers an 'rc' package (removed, config files kept) with a
// version string; treating any successful answer as installed skipped
// the install verb and enable then died on the missing unit file.
        assert!(status_is_installed("ii"));
        assert!(!status_is_installed("rc"));
        assert!(!status_is_installed("un"));
        assert!(!status_is_installed("iU"));
        assert!(!status_is_installed(""));
    }

    #[test]
    fn repo_component_has_no_pkg() {
        let c = &components()[0];
        assert!(c.pkg.is_none() && c.svc.is_none());
    }

    #[test]
    fn mmap_fix_rule_uses_wp04_syntax() {
// wp 0.4 crashes on the 0.5 'applies_to' shape; keep 0.4 'matches'.
        assert!(MMAP_FIX_LUA.contains("api.alsa.disable-mmap"));
        assert!(MMAP_FIX_LUA.contains("alsa_monitor.rules"));
        assert!(!MMAP_FIX_LUA.contains("applies_to"));
        let all = components();
        let mmap = all.iter().find(|c| c.fix == Some("mmap")).expect("mmap row");
        assert!(mmap.pkg.is_none() && mmap.svc.is_none());
    }

    #[test]
    fn dsp_row_only_shows_on_profiled_models() {
// models without a measured profile must not see the row at all —
// a green Ok on an unusable row reads as a lie.
        let with = components_for(true);
        let without = components_for(false);
        assert!(with.iter().any(|c| c.fix == Some("audio-dsp")));
        assert!(!without.iter().any(|c| c.fix == Some("audio-dsp")));
        assert_eq!(with.len(), without.len() + 1);
    }

    #[test]
    fn atkey_row_is_a_user_level_fix() {
// like the mmap row: no apt package, no systemd unit — the helper
// allowlists must never see it (names_match_helper_allowlists skips
// pkg-less rows, which only holds while this stays true).
        let all = components();
        let atk = all.iter().find(|c| c.fix == Some("atkey")).expect("atkey row");
        assert!(atk.pkg.is_none() && atk.svc.is_none());
        assert_eq!(atk.title_key, "setup-atkey");
    }
}
