//! Beleuchtung (keyboard + touch bar auto-dim / ambient light).
//! Front-end for the t2center-backlightd daemon: per-power-source profiles
//! Akku/Netz with idle dim time, keyboard link, screen-off blanking and
//! ALS level coupling. Config JSON is streamed to the pkexec helper which
//! installs /etc/t2center/backlight.json and (re)starts the service.
use crate::app::AppState;
use crate::backlightd::{Config, Profile};
use crate::i18n::tr;
use crate::privexec;
use crate::ui::info;
use adw::prelude::*;
use std::rc::Rc;

const TIMES: [(u64, &str); 6] = [
    (15, "lig-time-15s"),
    (30, "lig-time-30s"),
    (60, "lig-time-1m"),
    (120, "lig-time-2m"),
    (300, "lig-time-5m"),
    (0, "lig-time-never"),
];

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

/// GNOME's own ambient brightness (user-level, no root needed)
fn set_gnome_ambient(enable: bool) -> bool {
// absolute path, consistent with update.rs rule
    let r = std::process::Command::new("/usr/bin/gsettings")
        .args([
            "set",
            "org.gnome.settings-daemon.plugins.power",
            "ambient-enabled",
            if enable { "true" } else { "false" },
        ])
        .status();
// a failed flip means GNOME keeps its own ambient control and
// can fight ALS: surface it (non-GNOME sessions, locked schema)
    let ok = matches!(r, Ok(s) if s.success());
    if !ok {
        eprintln!("t2center: gsettings ambient-enabled={enable} failed (not a GNOME session?)");
    }
    ok
}

/// current GNOME ambient state; None if gsettings/schema unavailable
fn gnome_ambient_get() -> Option<bool> {
    let o = std::process::Command::new("/usr/bin/gsettings")
        .args([
            "get",
            "org.gnome.settings-daemon.plugins.power",
            "ambient-enabled",
        ])
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    match String::from_utf8_lossy(&o.stdout).trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// parse helper `status` output: kv lines + optional trailing config JSON
fn read_status() -> (Vec<(String, String)>, Option<(Profile, Profile)>) {
    let res = privexec::run_plain("t2center-backlight-apply.sh", &["status"]);
    let mut kv = Vec::new();
    let mut profs = None;
    if res.ok {
        if let Some(idx) = res.stdout.find("---config---") {
            let json = res.stdout[idx + "---config---".len()..].trim();
// a pre-0.7.4 file (link_kbd/als ABSENT) failed
// this parse: the page pre-filled FACTORY defaults and the next
// Apply overwrote the user's tuned profile. Same migration the
// daemon boot, hot reload and helper gate all perform.
// Config carries serde(default), so
// {"ac":{},"battery":{}} parsed to FACTORY defaults -> corrupt
// never fired, Apply re-armed, the next write flattened the
// user's tuned profile. Prefill must pass the daemon's own raw
// gate (migrate + raw_profile_complete): the same gate the
// boot wait-loop and helper enforce.
            let parsed = serde_json::from_str::<serde_json::Value>(json)
                .map(crate::backlightd::migrate_legacy_profile)
                .ok()
                .filter(|v| crate::backlightd::raw_profile_complete(v))
                .and_then(|v| serde_json::from_value::<Config>(v).ok());
            if let Some(c) = parsed {
                profs = Some((c.ac, c.battery));
            }
        }
        for line in res.stdout.lines() {
            if line.starts_with("---config---") {
                break;
            }
            if let Some((k, v)) = line.split_once('=') {
                kv.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
    }
    (kv, profs)
}

/// live value readout next to a slider every value exactly
/// once, integer where the control is integer, no float noise, no dupes
fn scale_readout(sc: &gtk::Scale, unit: &'static str) -> gtk::Label {
    let lbl = gtk::Label::builder().label("").build();
// same readout class as every other page: the shared min-width in CSS
// keeps the slider start identical across rows and pages
    lbl.add_css_class("t2-slider-value");
    lbl.set_valign(gtk::Align::Center);
    lbl.set_halign(gtk::Align::End);
    lbl.set_xalign(1.0);
    let upd: Rc<dyn Fn()> = {
        let (sc, lbl) = (sc.clone(), lbl.clone());
        Rc::new(move || {
            lbl.set_text(&format!("{}{}", sc.value() as i64, unit));
        })
    };
    upd();
    {
        let u = upd.clone();
        sc.connect_value_changed(move |_| u());
    }
    lbl
}

/// reset one profile block's widgets to the factory default_profile.
/// The ALS calibration (als_dark/mid/full) is deliberately NOT touched
/// it has no widget here and wiping invisible state is its own bug class.
fn reset_cap(c: &Cap) {
    let d = default_profile();
// dropdown first (BY VALUE): its selected_notify syncs the switch
// the switch's state_set must not then fight the dd back off Never.
    if let Some(i) = TIMES.iter().position(|(v, _)| *v == d.dim_after) {
        c.dd.set_selected(i as u32);
    }
    c.dd_touched.set(true);
    c.sw_dim.set_active(d.dim_after > 0);
    c.sw_kbd.set_active(d.link_kbd);
    c.sw_screen.set_active(d.screen_off_blanks);
    c.sw_als.set_active(d.als);
    c.sc_kbd.set_value(d.kbd_max as f64);
    c.sc_tb.set_value(d.tb_max as f64);
    c.sw_disp.set_active(d.als_display);
    c.sc_cap.set_value(d.disp_cap as f64);
    c.sc_floor.set_value(d.disp_floor as f64);
    c.sc_night.set_value(d.night_cap as f64);
    c.dd_nfrom.set_selected(d.night_from.min(23));
    c.dd_nto.set_selected(d.night_to.min(23));
}

/// live capture of the widgets of one profile (applied on Apply click)
#[derive(Clone)]
struct Cap {
    sw_dim: gtk::Switch,
    dd: gtk::DropDown,
    sw_kbd: gtk::Switch,
    sw_screen: gtk::Switch,
    sw_als: gtk::Switch,
    sc_kbd: gtk::Scale,
    sc_tb: gtk::Scale,
    sw_disp: gtk::Switch,
    sc_cap: gtk::Scale,
    sc_floor: gtk::Scale,
    sc_night: gtk::Scale,
    dd_nfrom: gtk::DropDown,
    dd_nto: gtk::DropDown,
// preserve an off-TIMES dim_after until the user touches the dd
    raw_dim: u64,
    dd_touched: Rc<std::cell::Cell<bool>>,
// this page has NO widgets for the ALS curve
// snapshot used to rebuild from default_profile and wiped a curve the
// user tuned directly in /etc/t2center/backlight.json on every Apply.
    als_dark: i64,
    als_mid: i64,
    als_full: i64,
}

impl Cap {
    fn snapshot(&self) -> Profile {
// every field is read from the widgets: the old
// RefCell<Profile> base was dead weight that only looked meaningful
        let mut p = default_profile();
// carry the calibration this page cannot edit (see Cap fields)
        p.als_dark = self.als_dark;
        p.als_mid = self.als_mid;
        p.als_full = self.als_full;
        p.dim_after = if self.sw_dim.is_active() {
            if !self.dd_touched.get() && !TIMES.iter().any(|(v, _)| *v == self.raw_dim) {
                self.raw_dim
            } else {
// a hand-edited off-TIMES value gets its own
// dropdown row (see build): selecting that row must re-apply
// the shown value, not silently 0.
                match TIMES.get(self.dd.selected() as usize) {
                    Some((v, _)) => *v,
                    None => self.raw_dim,
                }
            }
        } else {
            0
        };
// switch ON but dropdown "Nie" (0) applied dim_after=0
// the switch promised dimming the profile would never deliver. The
// switch is the intent: an active switch with a never-selection gets
// the factory default (60 s) instead of silently never-dimming.
// opening the dropdown must not arm the change handler:
// selected_notify only
// fires on an ACTUAL selection change, opening does not set it.
        if self.sw_dim.is_active() && p.dim_after == 0 {
            p.dim_after = 60;
        }
        p.link_kbd = self.sw_kbd.is_active();
        p.screen_off_blanks = self.sw_screen.is_active();
        p.als = self.sw_als.is_active();
        p.kbd_max = self.sc_kbd.value() as u32;
        p.tb_max = self.sc_tb.value() as u32;
        p.als_display = self.sw_disp.is_active();
        p.disp_cap = self.sc_cap.value() as u32;
        p.disp_floor = self.sc_floor.value() as u32;
        p.night_cap = self.sc_night.value() as u32;
        p.night_from = self.dd_nfrom.selected();
        p.night_to = self.dd_nto.selected();
        p
    }
}

fn hour_dd(sel: u32) -> gtk::DropDown {
    let labels: Vec<String> = (0..24).map(|h| format!("{h:02}:00")).collect();
    let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
    let dd = gtk::DropDown::from_strings(&refs);
    dd.set_selected(sel.min(23));
    dd.set_valign(gtk::Align::Center);
    dd
}

/// one profile block: switches + dim time + level sliders
fn profile_group(title_key: &str, body_key: &str, p: Profile, has_tb: bool) -> (adw::PreferencesGroup, Cap) {
    let g = adw::PreferencesGroup::builder().title(tr(title_key)).description(tr(body_key)).build();

    let r1 = adw::ActionRow::builder().title(tr("lig-autodim")).build();
    let sw1 = gtk::Switch::builder().active(p.dim_after > 0).valign(gtk::Align::Center).build();
    r1.add_suffix(&sw1);
    r1.add_suffix(&info::info_button("lig-autodim-body", false));

    let r2 = adw::ActionRow::builder().title(tr("lig-dim-after")).build();
// a hand-edited dim_after (45 s) used to display "1 Min"
// while Apply wrote 45: the page now shows exactly what it applies
// off-TIMES values get one extra row labelled with the raw seconds.
    let mut labels: Vec<String> = TIMES.iter().map(|(_, k)| tr(k)).collect();
    if !TIMES.iter().any(|(v, _)| *v == p.dim_after) {
// raw_dim is clamped to the helper
// gate (3600 s); a hand-edited 4000 showed "4000 s" but applied
// 3600. The row shows EXACTLY what snapshot/gate will write.
        labels.push(format!("{} s", p.dim_after.min(3600)));
    }
    let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
    let dd = gtk::DropDown::from_strings(&refs);
    let sel = match TIMES.iter().position(|(v, _)| *v == p.dim_after) {
        Some(i) => i as u32,
        None => (labels.len() - 1) as u32,
    };
    dd.set_selected(sel);
    dd.set_valign(gtk::Align::Center);
// any real user interaction with the dd unlocks the raw value
    let dd_touched = Rc::new(std::cell::Cell::new(false));
    {
        let t = dd_touched.clone();
        dd.connect_selected_notify(move |_| t.set(true));
    }
// toggling the switch off/on used to re-apply the stale
// page-load raw_dim instead of the value the dropdown shows. Any switch
// toggle counts as interaction; afterwards the dropdown rules.
    {
        let t = dd_touched.clone();
        let dd2 = dd.clone();
        sw1.connect_state_set(move |_, on| {
            t.set(true);
// switch ON while the dd shows "Never" used to apply
// 60 s behind the page's own label. Switching on moves the dd
// off Never; no interactive state can contradict the 60-s
// fallback anymore.
            if on && TIMES.get(dd2.selected() as usize).map(|(v, _)| *v) == Some(0) {
// resolve the 60 s fallback BY VALUE: a hard-wired
// index silently follows any future TIMES edit.
                if let Some(i) = TIMES.iter().position(|(v, _)| *v == 60) {
                    dd2.set_selected(i as u32);
                }
            }
            gtk::glib::Propagation::Proceed
        });
    }
// an explicit "Never" selection now turns the auto-dim
// switch OFF in the UI: what the page shows is what gets applied
// dim_after=0, instead of the page showing Never while dimming at 60.
    {
        let sw = sw1.clone();
        let raw_never = p.dim_after;
        dd.connect_selected_notify(move |d| {
// off-TIMES row -> the raw value, not 0 ("Never")
            let v = TIMES
                .get(d.selected() as usize)
                .map(|(v, _)| *v)
                .unwrap_or(raw_never);
            if v == 0 {
                sw.set_active(false);
            } else if !sw.is_active() {
                sw.set_active(true);
            }
        });
    }
    r2.add_suffix(&dd);
    r2.add_suffix(&info::info_button("lig-dim-after-body", false));

    let r3 = adw::ActionRow::builder().title(tr("lig-kbd-link")).subtitle(tr("lig-kbd-link-body")).build();
    let sw3 = gtk::Switch::builder().active(p.link_kbd).valign(gtk::Align::Center).build();
    r3.add_suffix(&sw3);
    r3.add_suffix(&info::info_button("lig-kbd-link-more", false));

    let r4 = adw::ActionRow::builder().title(tr("lig-screen")).subtitle(tr("lig-screen-body")).build();
    let sw4 = gtk::Switch::builder().active(p.screen_off_blanks).valign(gtk::Align::Center).build();
    r4.add_suffix(&sw4);
    r4.add_suffix(&info::info_button("lig-screen-more", false));

    let r5 = adw::ActionRow::builder().title(tr("lig-als")).subtitle(tr("lig-als-body")).build();
    let sw5 = gtk::Switch::builder().active(p.als).valign(gtk::Align::Center).build();
    r5.add_suffix(&sw5);
    r5.add_suffix(&info::info_button("lig-als-more", false));

    let r6 = adw::ActionRow::builder().title(tr("lig-kbd-level")).build();
    let sc6 = gtk::Scale::builder().orientation(gtk::Orientation::Horizontal).digits(0).round_digits(0).build();
    sc6.set_range(0.0, 100.0);
    sc6.set_value(p.kbd_max as f64);
    sc6.set_hexpand(true);
    r6.add_suffix(&scale_readout(&sc6, "%"));
    r6.add_suffix(&info::fixed_width(&sc6, info::SLIDER_W));
    r6.add_suffix(&info::info_button("lig-kbd-level-body", false));

    let r7 = adw::ActionRow::builder().title(tr("lig-tb-level")).build();
    let sc7 = gtk::Scale::builder().orientation(gtk::Orientation::Horizontal).digits(0).round_digits(0).build();
    sc7.set_range(0.0, 255.0);
    sc7.set_value(p.tb_max as f64);
    sc7.set_hexpand(true);
    r7.add_suffix(&scale_readout(&sc7, ""));
    r7.add_suffix(&info::fixed_width(&sc7, info::SLIDER_W));
    r7.add_suffix(&info::info_button("lig-tb-level-body", false));

// display block (als_display)
    let r8 = adw::ActionRow::builder().title(tr("lig-disp")).subtitle(tr("lig-disp-body")).build();
    let sw8 = gtk::Switch::builder().active(p.als_display).valign(gtk::Align::Center).build();
    r8.add_suffix(&sw8);
    r8.add_suffix(&info::info_button("lig-disp-more", false));

    let r9 = adw::ActionRow::builder().title(tr("lig-disp-cap")).build();
    let sc9 = gtk::Scale::builder().orientation(gtk::Orientation::Horizontal).digits(0).round_digits(0).build();
    sc9.set_range(20.0, 100.0);
    sc9.set_value(p.disp_cap as f64);
    sc9.set_hexpand(true);
    r9.add_suffix(&scale_readout(&sc9, "%"));
    r9.add_suffix(&info::fixed_width(&sc9, info::SLIDER_W));
    r9.add_suffix(&info::info_button("lig-disp-cap-body", false));

    let r10 = adw::ActionRow::builder().title(tr("lig-disp-floor")).build();
    let sc10 = gtk::Scale::builder().orientation(gtk::Orientation::Horizontal).digits(0).round_digits(0).build();
    sc10.set_range(0.0, 50.0);
    sc10.set_value(p.disp_floor as f64);
    sc10.set_hexpand(true);
    r10.add_suffix(&scale_readout(&sc10, "%"));
    r10.add_suffix(&info::fixed_width(&sc10, info::SLIDER_W));
    r10.add_suffix(&info::info_button("lig-disp-floor-body", false));

    let r11 = adw::ActionRow::builder().title(tr("lig-night-cap")).subtitle(tr("lig-night-cap-body")).build();
    let sc11 = gtk::Scale::builder().orientation(gtk::Orientation::Horizontal).digits(0).round_digits(0).build();
    sc11.set_range(0.0, 100.0);
    sc11.set_value(p.night_cap as f64);
    sc11.set_hexpand(true);
    r11.add_suffix(&scale_readout(&sc11, "%"));
    r11.add_suffix(&info::fixed_width(&sc11, info::SLIDER_W));
    r11.add_suffix(&info::info_button("lig-night-cap-more", false));

    let r12 = adw::ActionRow::builder().title(tr("lig-night-window")).build();
    let dnf = hour_dd(p.night_from);
    let dnt = hour_dd(p.night_to);
// from==to means "no window at all": a user who
// turned the night cap on and picked equal hours used to get silence.
// Semantics stay, but say so instead of nothing.
// the warning was evaluated ONCE from the page-load profile
// picking equal hours during the session stayed silent. Wire it live to
// both dropdowns AND the cap slider (cap 0 means no warning anyway).
    let warn = tr("lig-night-equal-warn");
    let upd: Rc<dyn Fn()> = {
        let (dnf, dnt, sc11, r12, warn) = (dnf.clone(), dnt.clone(), sc11.clone(), r12.clone(), warn.clone());
        Rc::new(move || {
            let from = dnf.selected().min(23);
            let to = dnt.selected().min(23);
            let cap = sc11.value() as u32;
            if cap > 0 && from == to {
                r12.set_subtitle(warn.as_str());
            } else {
                r12.set_subtitle("");
            }
        })
    };
    upd();
    {
        let u = upd.clone();
        dnf.connect_selected_notify(move |_| u());
        let u = upd.clone();
        dnt.connect_selected_notify(move |_| u());
        let u = upd.clone();
        sc11.connect_value_changed(move |_| u());
    }
    r12.add_suffix(&dnf);
    r12.add_suffix(&dnt);
    r12.add_suffix(&info::info_button("lig-night-window-body", false));

    for r in [&r1, &r2, &r3, &r4, &r5, &r6, &r8, &r9, &r10, &r11, &r12] {
        g.add(r);
    }
// models without a Touch Bar MacBookPro15,x, kbd LED
// present must not get a slider that writes a non-existent appletb
// node: same dead-widget class was built to prevent.
    if has_tb {
        g.add(&r7);
    }
    (
        g,
        Cap {
            sw_dim: sw1,
            dd,
            sw_kbd: sw3,
            sw_screen: sw4,
            sw_als: sw5,
            sc_kbd: sc6,
            sc_tb: sc7,
            sw_disp: sw8,
            sc_cap: sc9,
            sc_floor: sc10,
            sc_night: sc11,
            dd_nfrom: dnf,
            dd_nto: dnt,
// a hand-edited dim_after above the helper gate
// 3600 s showed "4200 s" and Apply failed forever with an
// opaque "invalid json". raw_dim is clamped to the gate bound
// what the row shows is exactly what the gate accepts.
            raw_dim: p.dim_after.min(3600),
            dd_touched,
// last non-normalized roundtrip path: the
// status-JSON scalars go through the same bounds the sliders
// enforce (daemon clamps regardless; belt and braces).
            als_dark: p.als_dark.clamp(0, 1_000_000),
            als_mid: p.als_mid.clamp(0, 1_000_000),
            als_full: p.als_full.clamp(0, 1_000_000),

        },
    )
}

// fixed staging dir: TMPDIR (user-influenced) must NEVER shape the path the
// root helper later reads
fn tmp_path() -> std::path::PathBuf {
// one shared definition (ctl::staged_tmp_name): the daemon's flat-name
// whitelist must accept exactly what the GUI stages, or every daemon-
// routed set dies at the whitelist
    crate::ctl::staged_tmp_name("t2center-backlight", "json")
}

/// Write the staged JSON exclusive (O_EXCL) and owner-only (0600): a
/// pre-planted symlink at the predictable name is refused instead of
/// followed, and neighbours in /tmp cannot read the payload.
fn write_private_json(json: &str) -> std::io::Result<std::path::PathBuf> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
// no remove_file before create_new: the unlink
// opens a squat window and a planted name must not kill the Apply; on
// EEXIST just draw a fresh name (bounded).
    let mut last_err = std::io::Error::other("no attempt");
    for _ in 0..3u8 {
        let p = tmp_path();
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&p)
        {
            Ok(mut f) => {
                use std::io::Write;
                match f.write_all(json.as_bytes()) {
                    Ok(()) => return Ok(p),
                    Err(e) => {
                        let _ = std::fs::remove_file(&p);
                        last_err = e;
                    }
                }
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn prof_json(c: &Config) -> String {
    serde_json::to_string(c).unwrap_or_default()
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
//  lighting was the ONLY page without the
// 18px frame: content glued to the sidebar and window edges.
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let (kv, profs) = read_status();
// showing defaults after a failed read and letting Apply write
// them back over the real config is a data-loss path: disable Apply
// absent config must stay bootstrappable (set creates it)
// only an unparseable EXISTING config gates Apply
    let config_absent = kv.iter().any(|(k, _)| k == "config_absent");
// config PRESENT but unparseable used to leave Apply dead
// forever with no recovery path. The data is already unusable: let the
// user overwrite it, but SAY so (subtitle swap below).
    let corrupt_config = kv.iter().any(|(k, _)| k == "config_present") && profs.is_none();
    let status_readable = profs.is_some() || config_absent || corrupt_config;
    let (ac, batt) = profs.unwrap_or((default_profile(), default_profile()));

// service status row
    let g_st = adw::PreferencesGroup::builder().title(tr("lig-status-group")).build();
    let running = kv.iter().find(|(k, _)| k == "service").map(|(_, v)| v == "active").unwrap_or(false);
// a schema- profile parks the daemon in the
// boot wait-loop while systemctl still says active: the page showed a
// healthy green switch for a service doing NOTHING. config_ok=1/0
// the helper tells the two apart.
// a helper too old to emit config_ok
// defaulted the WARN indicator to healthy (fail-open): a wedged daemon
// behind a version-skewed helper rendered green. Fail closed like the
// `service` key above does config_absent keeps the legit no-profile
// bootstrap case from warning, below.
    let config_ok = kv.iter().find(|(k, _)| k == "config_ok").map(|(_, v)| v == "1").unwrap_or(false);
// config_ok=0 has THREE causes and the page must not accuse a profile
// nobody examined: proven schema defect, untestable (python3 absent /
// IO), or absent (bootstrap). The helper emits config_untestable=1 for
// the middle class; only its absence makes 'corrupt' an honest claim.
    let config_untestable = kv.iter().any(|(k, _)| k == "config_untestable");
// honorable mention, became the DEFAULT state with the
// first-install autostart: no profile file yet -> helper says config_ok=0
// while the daemon runs perfectly fine on built-in defaults. Only a
// PRESENT-but-schema- file wedges; an absent one must render
// the normal green "on" pill, not the corrupt-profile warning.
    let wedged = running && !config_ok && !config_absent;
    let r_st = adw::ActionRow::builder().title(tr("lig-service")).build();
    let (t_wait, t_on, t_off) = (tr("lig-service-wait"), tr("lig-service-on"), tr("lig-service-off"));
    let pill = gtk::Label::builder()
        .label(if wedged {
            t_wait.as_str()
        } else if running {
            t_on.as_str()
        } else {
            t_off.as_str()
        })
        .build();
    pill.add_css_class("t2-pill");
// "t2-pill-on" never existed in styles.css: the running
// pill rendered colorless on every visit. The palette name is t2-pill-ok.
    pill.add_css_class(if wedged {
        "t2-pill-warn"
    } else if running {
        "t2-pill-ok"
    } else {
        "t2-pill-off"
    });
    pill.set_valign(gtk::Align::Center);
    r_st.add_suffix(&pill);
    if let Some((_, l)) = kv.iter().find(|(k, _)| k == "als") {
// raw bridge units, NOT lux, no unit label
        if wedged {
// pill already carries lig-service-wait: the
// subtitle repeats only the CAUSE (no duplicate label). A profile
// nobody could examine must NOT be called corrupt.
            let sub = if config_untestable {
                tr("lig-config-untestable")
            } else {
                tr("lig-config-corrupt")
            };
            r_st.set_subtitle(&sub);
        } else {
            r_st.set_subtitle(&format!("{}: {}", tr("lig-als-value"), l));
        }
    }
// service self-service controls (same pkexec path as Apply)
    for (label_key, verb, css) in [
        ("lig-svc-start", "start", ""),
        ("lig-svc-restart", "restart", ""),
        ("lig-svc-repair", "repair", ""),
    ] {
        let b = gtk::Button::builder().label(tr(label_key)).valign(gtk::Align::Center).build();
        if !css.is_empty() {
            b.add_css_class(css);
        }
        let st2 = state.clone();
        let verb = verb.to_string();
        b.connect_clicked(move |_| {
            let res = privexec::run_helper("t2center-backlight-apply.sh", &[&verb]);
            if res.ok {
                st2.rebuild_ui();
                st2.toast(&tr("lig-svc-done"));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
        r_st.add_suffix(&b);
    }
    g_st.add(&r_st);
    outer.append(&g_st);

// how the two-stage dimming works
    let g_info = adw::PreferencesGroup::new();
    let r_info = adw::ActionRow::builder().title(tr("lig-how")).build();
    r_info.add_suffix(&info::info_button("lig-how-body", false));
    g_info.add(&r_info);
    outer.append(&g_info);

    let has_tb = crate::hwprobe::probe().has(crate::hwprobe::Feature::TouchBar);
    let (g_ac, cap_ac) = profile_group("lig-profile-ac", "lig-profile-ac-body", ac, has_tb);
    let (g_batt, cap_batt) = profile_group("lig-profile-batt", "lig-profile-batt-body", batt, has_tb);
// Cap is Clone (widgets + Rc cells are handles): snapshot clones BEFORE
// the Apply closure consumes the originals, for the default-reset row.
    let cap_ac_r = cap_ac.clone();
    let cap_batt_r = cap_batt.clone();
// display ALS is ONE shared resource (the gmux panel): the
// daemon rule (AND over both profiles) and the GNOME-ambient handover
// are joint, yet the page offered INDEPENDENT switches -> a user could
// save a switch that was never effective silent demotion at
// hot-reload/repair. Link the two switches: flipping one mirrors the
// other (identical value re-entry is a no-op), and a legacy mixed
// config is displayed as what the daemon actually applies (AND).
    {
        let (sa, sb) = (cap_ac.sw_disp.clone(), cap_batt.sw_disp.clone());
        let mixed = ac.als_display != batt.als_display;
        for (src, dst) in [(sa.clone(), sb.clone()), (sb.clone(), sa.clone())] {
            src.connect_state_set(move |_sw, on| {
                dst.set_active(on);
                gtk::glib::Propagation::Proceed // do not block the user's own toggle
            });
        }
        if mixed {
            let eff = ac.als_display && batt.als_display;
            sa.set_active(eff);
            sb.set_active(eff);
        }
    }
    outer.append(&g_ac);
    outer.append(&g_batt);

// apply / disable
    let g_ap = adw::PreferencesGroup::builder().title(tr("lig-actions-group")).build();
    let r_ap = adw::ActionRow::builder().title(tr("lig-apply")).subtitle(tr("lig-apply-body")).build();
    if corrupt_config {
        r_ap.set_subtitle(&tr("lig-config-corrupt"));
    }
    let b_ap = gtk::Button::builder().label(tr("lig-apply-btn")).valign(gtk::Align::Center).build();
    b_ap.add_css_class("suggested-action");
    if !status_readable {
        b_ap.set_sensitive(false);
    }
    {
        let st2 = state.clone();
        b_ap.connect_clicked(move |_| {
            let cfg = Config { ac: cap_ac.snapshot(), battery: cap_batt.snapshot() };
// a dead night window (cap>0, from==to) is rejected by the
// helper's apply-time schema gate with an opaque "invalid json" AFTER
// the pkexec prompt. Refuse here, before any auth: the row already
// warns live: the button must not silently contradict that gate.
            let dead = |pr: &Profile| pr.night_cap > 0 && pr.night_from == pr.night_to;
            if dead(&cfg.ac) || dead(&cfg.battery) {
                st2.toast(&tr("lig-night-equal-warn"));
                return;
            }
            let json = prof_json(&cfg);
// create exclusive+private (O_EXCL|O_NOFOLLOW, 0600) so a local
// attacker cannot pre-plant a symlink at the predictable name
            let tmp = match write_private_json(&json) {
                Ok(p) => p,
                Err(_) => {
                    st2.toast(&format!("{}: tmp write", tr("pw-apply-failed")));
                    return;
                }
            };
// capture the USER's GNOME ambient BEFORE the
// apply: the on-disk config read below would already carry the
// NEW profile a disabling apply wrote als_display=false into
// it, which read as "no takeover", skipped the capture and
// lost the pref. Page-build ac/batt are the LIVE pre-apply
// profile; the service state is queried now. Same race window
// as the old working page-build capture, one step earlier.
// `running` is the PAGE-BUILD state; the
// service can have started/stopped since. The capture decision
// uses a fresh is-active readback (cheap, no pkexec).
// the ALS side must come from the SAME
// live cfg snapshot that the apply sent and that take_over
// below evaluates: with the page-build ac/batt, a display-ALS
// toggle between page build and Apply made take_over=false while
// pre_takeover stayed true: the USER pref was never captured and
// a stale one got written back on disable the self-poisoning
// class this block exists to prevent.
            let svc_now = std::process::Command::new("/usr/bin/systemctl")
                .args(["is-active", "--quiet", "t2center-backlightd"])
                .status()
                .map(|s| s.success())
                .unwrap_or(running);
// "is gsettings OURS right now" can only be answered from the
// profile that was LIVE before this click (page-build ac/batt), never
// from the freshly built cfg: a DISABLING apply carries als_display=false
// in the new profile, pre_takeover would read false, and the capture
// would store the false WE forced into gsettings as the USER pref.
// The claimed opposite case (enabling apply, take_over=false while
// pre_takeover=true) cannot happen: take_over=true exactly when the new
// profile wants ALS, so an enabling apply never needs a capture at all.
            let pre_takeover = ac.als_display && batt.als_display && svc_now;
            if !pre_takeover {
                if let Some(cur) = gnome_ambient_get() {
                    let mut acf = st2.config.borrow_mut();
                    if acf.ambient_user_pref != cur {
                        acf.ambient_user_pref = cur;
                        let _ = acf.save();
                    }
                }
            }
// guard cleans the staged tmp on EVERY exit path
// the cancel arms returned early and leaked it before.
            let _staged = crate::StagedTmp(tmp.clone());
            let res = privexec::run_helper("t2center-backlight-apply.sh", &["set", tmp.to_str().unwrap_or("")]);
            if res.ok {
// T2 owns display ALS -> GNOME ambient must step aside; only
// flip AFTER the privileged apply succeeded (cancel-safe)
// remember the USER's ambient state so
// Disable later restores THAT, never a forced ON. The old
// !svc_was_enabled gate missed every restart the unit is
// enabled across reboots -> pref stayed at its default.
// Capture on EVERY successful Apply: the current gsettings
// value is what the user lived with before this takeover
// including deliberate manual toggles between Applies.
// capturing on EVERY apply self-poisoned the
// pref: after a takeover apply gsettings reads false we
// wrote it, so the next apply stored pref=false and Disable
// later handed back OFF. Only capture when the CURRENT live
// ambient state is user-controlled: the daemon is stopped
// or the previously LIVE config the `ac`/`batt` this page
// was built was not a full ALS takeover.
// the pref capture now runs
// BEFORE the privileged apply (pre_takeover above): an
// after-the-rename config read sees the NEW profile and
// re-opens the poisoning hole for disabling applies.
// the daemon only regulates the ACTIVE
// profile; disabling GNOME ambient on an OR of both profiles
// left the other profile with NO auto-brightness. Only take
// over when BOTH profiles want ALS display.
// NOT taking over must restore the USER's
// stored preference, never force ON: the old `!(both)` wrote
// ambient-enabled=true even for a user who had it off
// default=true masquerading as a restore target.
                let take_over = cfg.ac.als_display && cfg.battery.als_display;
                let ambient_target = if take_over {
                    false
                } else {
                    st2.config.borrow().ambient_user_pref
                };
                let ambient_ok = set_gnome_ambient(ambient_target);
// rebuild first: toasts on the old overlay die
                st2.rebuild_ui();
                // display-ALS switches are force-linked in build() (set_active mirrors
                // both), so snapshot() can never produce ac.als_display !=
                // battery.als_display. The mixed-state toast was unreachable dead code
                // implying a state the page cannot create - removed.
// a GUI has no stderr: show the failed ambient flip
                if ambient_ok {
                    st2.toast(&tr("lig-applied"));
                } else if take_over {
// apply succeeded but GNOME ambient stayed on
// > TWO controllers fight over the panel; a bare
// "⚠ gsettings" hides that the daemon is now live
                    st2.toast(&tr("lig-ambient-conflict"));
                } else {
                    st2.toast(&format!("{} ⚠ gsettings", tr("lig-applied")));
                }
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
    }
    r_ap.add_suffix(&b_ap);
    r_ap.add_suffix(&info::info_button("lig-apply-more", false));
    g_ap.add(&r_ap);

// user request: one button that puts BOTH profile blocks
// back to factory default_profile: widget state only; saving
// stays an explicit "Anwenden" (no hidden root write behind a label).
    let r_def = adw::ActionRow::builder()
        .title(tr("lig-reset-default"))
        .subtitle(tr("lig-reset-default-body"))
        .build();
    let b_def = gtk::Button::builder().label(tr("lig-reset-btn")).valign(gtk::Align::Center).build();
    {
        let (a, bat) = (cap_ac_r, cap_batt_r);
        let st2 = state.clone();
        b_def.connect_clicked(move |_| {
            reset_cap(&a);
            reset_cap(&bat);
            st2.toast(&tr("lig-reset-toast"));
        });
    }
    r_def.add_suffix(&b_def);
    r_def.add_suffix(&info::info_button("lig-reset-default-more", false));
    g_ap.add(&r_def);

    let r_off = adw::ActionRow::builder().title(tr("lig-disable")).subtitle(tr("lig-disable-body")).build();
    let b_off = gtk::Button::builder().label(tr("lig-disable-btn")).valign(gtk::Align::Center).build();
    b_off.add_css_class("destructive-action");
    {
        let st2 = state.clone();
        b_off.connect_clicked(move |_| {
// a user who NEVER applied pref never captured
// gsettings deliberately OFF used to get GNOME ambient forced
// to the default pref (true) by Disable. Capture the live state
// first whenever we are NOT in a takeover: same rule as Apply.
// same live readback as Apply (see above)
            let in_takeover = std::process::Command::new("/usr/bin/systemctl")
                .args(["is-active", "--quiet", "t2center-backlightd"])
                .status()
                .map(|s| s.success())
                .unwrap_or(running)
                && ac.als_display && batt.als_display;
            if !in_takeover {
                if let Some(cur) = gnome_ambient_get() {
                    let mut acf = st2.config.borrow_mut();
                    if acf.ambient_user_pref != cur {
                        acf.ambient_user_pref = cur;
                        let _ = acf.save();
                    }
                }
            }
            let res = privexec::run_helper("t2center-backlight-apply.sh", &["stop"]);
            if res.ok {
// hand back what the user actually had before the
// feature took over, not a forced ON
                let pref = st2.config.borrow().ambient_user_pref;
                let _ = set_gnome_ambient(pref);
                st2.rebuild_ui();
                st2.toast(&tr("lig-disabled"));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
// revert leg may fail AFTER the daemon was
// stopped: then GNOME ambient must still step back in
                if res.stdout.contains("daemon_stopped=1") {
// partial success: the daemon IS stopped; only
// a revert leg failed. Telling the user "Apply failed"
// claims a running daemon that no longer exists.
                    let pref = st2.config.borrow().ambient_user_pref;
// rebuild first, toast lands on the new overlay
                    st2.rebuild_ui();
                    if set_gnome_ambient(pref) {
// daemon down + ambient handed back = disabled as far
// as the GUI can observe; helper stderr carries detail
                        st2.toast(&tr("lig-disabled"));
                    } else {
                        st2.toast(&tr("lig-disable-partial"));
                    }
                    return;
                }
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
    }
    r_off.add_suffix(&b_off);
    r_off.add_suffix(&info::info_button("lig-disable-more", false));
    g_ap.add(&r_off);
    outer.append(&g_ap);

    outer.upcast()
}
