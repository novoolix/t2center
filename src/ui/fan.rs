//! Fan curve module. Live RPM + CPU temp, per-fan editor for
//! etc/t2fand.conf (low_temp/high_temp/speed_curve/always_full_speed) and
//! presets (quiet/standard/full). Apply runs the pkexec helper which rewrites
//! the conf and restarts t2fanrd.
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use crate::sensors::{self, FanCfg};
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;

/// What an action row applies.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Preset(&'static str),
    Custom,
}

struct Editor {
    cfg: Rc<RefCell<FanCfg>>,
    low: gtk::Scale,
    high: gtk::Scale,
    curve: adw::ComboRow,
    full: gtk::Switch,
}

fn new_editor(cfg: FanCfg) -> Editor {
    Editor {
        cfg: Rc::new(RefCell::new(cfg)),
        low: gtk::Scale::builder()
            .orientation(gtk::Orientation::Horizontal)
            .valign(gtk::Align::Center)
            .build(),
        high: gtk::Scale::builder()
            .orientation(gtk::Orientation::Horizontal)
            .valign(gtk::Align::Center)
            .build(),
        curve: adw::ComboRow::new(),
        full: gtk::Switch::new(),
    }
}

fn value_label(slider_value: f64, unit: &str) -> gtk::Label {
// small fixed-width readout so the unit is always visible next to a slider
    let l = gtk::Label::builder()
        .label(format!("{slider_value:.0} {unit}"))
        .build();
    l.add_css_class("t2-slider-value");
    l.set_width_chars(6);
    l.set_xalign(1.0);
    l
}

fn fan_editor(ed: &Editor, label_key: &str) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::builder().title(tr(label_key)).build();

    let r_low = adw::ActionRow::builder()
        .title(tr("fn-low"))
        .subtitle(tr("fn-low-caption"))
        .build();
    // the slider carries the display unit: in Fahrenheit mode its range
    // and value are Fahrenheit and the stored Celsius is converted back
    // on every change, so config.json stays Celsius-only
    let fahr = crate::units::fahrenheit();
    let (lo_lo, lo_hi) = if fahr { (104.0, 194.0) } else { (40.0, 90.0) };
    ed.low.set_range(lo_lo, lo_hi);
    ed.low.set_digits(0);
    ed.low.set_value(crate::units::temp(ed.cfg.borrow().low_temp as f64));
    ed.low.set_hexpand(true);
    ed.low.set_size_request(200, -1);
    let low_val = value_label(ed.low.value(), crate::units::temp_unit());
    let (low_info_btn, low_pop) = info::info_button_ex("fn-low-body", false);
    r_low.add_suffix(&low_info_btn);
    r_low.add_suffix(&low_val);
    r_low.add_suffix(&ed.low);
    if crate::test_hook("T2CENTER_TEST_OPEN_POPOVER").is_ok() {
        let roww = r_low.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(1500), move || {
            if let Some(root) = roww.root() {
                if let Some(win) = root.downcast_ref::<adw::Window>() {
                    win.present();
                }
            }
            low_pop.popup();
            glib::ControlFlow::Break
        });
    }
    g.add(&r_low);

    let r_high = adw::ActionRow::builder()
        .title(tr("fn-high"))
        .subtitle(tr("fn-high-caption"))
        .build();
    let (hi_lo, hi_hi) = if fahr { (122.0, 212.0) } else { (50.0, 100.0) };
    ed.high.set_range(hi_lo, hi_hi);
    ed.high.set_digits(0);
    ed.high.set_value(crate::units::temp(ed.cfg.borrow().high_temp as f64));
    ed.high.set_hexpand(true);
    ed.high.set_size_request(200, -1);
    let high_val = value_label(ed.high.value(), crate::units::temp_unit());
    r_high.add_suffix(&info::info_button("fn-high-body", false));
    r_high.add_suffix(&high_val);
    r_high.add_suffix(&ed.high);
    g.add(&r_high);

    ed.curve.set_model(Some(&gtk::StringList::new(&[
        tr("fn-curve-linear").as_str(),
        tr("fn-curve-exponential").as_str(),
        tr("fn-curve-logarithmic").as_str(),
    ])));
    ed.curve.set_title(&tr("fn-curve"));
    ed.curve.set_subtitle(&tr("fn-curve-caption"));
    ed.curve.set_selected(match ed.cfg.borrow().speed_curve.as_str() {
        "linear" => 0,
        "exponential" => 1,
        _ => 2,
    });
    ed.curve.add_suffix(&info::info_button("fn-curve-body", false));
    g.add(&ed.curve);

    let r_full = adw::ActionRow::builder()
        .title(tr("fn-full"))
        .subtitle(tr("fn-full-caption"))
        .build();
    ed.full.set_active(ed.cfg.borrow().always_full_speed);
    ed.full.set_valign(gtk::Align::Center);
    r_full.add_suffix(&info::info_button("fn-full-body", false));
    r_full.add_suffix(&ed.full);
    g.add(&r_full);

// bind widget state back into the cfg cell (single source of truth)
    {
        let low = ed.low.clone();
        let cfg = ed.cfg.clone();
        let lv = low_val.clone();
        low.connect_value_changed(move |w| {
            cfg.borrow_mut().low_temp = crate::units::to_celsius(w.value()).round() as i32;
            lv.set_text(&format!("{:.0} {}", w.value(), crate::units::temp_unit()));
        });
        let high = ed.high.clone();
        let cfg2 = ed.cfg.clone();
        let hv = high_val.clone();
        high.connect_value_changed(move |w| {
            cfg2.borrow_mut().high_temp = crate::units::to_celsius(w.value()).round() as i32;
            hv.set_text(&format!("{:.0} {}", w.value(), crate::units::temp_unit()));
        });
        let curve = ed.curve.clone();
        let cfg3 = ed.cfg.clone();
        curve.connect_selected_notify(move |c| {
            cfg3.borrow_mut().speed_curve = match c.selected() {
                0 => "linear",
                1 => "exponential",
                _ => "logarithmic",
            }
            .to_string();
        });
        let full = ed.full.clone();
        let cfg4 = ed.cfg.clone();
        full.connect_active_notify(move |s| {
            cfg4.borrow_mut().always_full_speed = s.is_active();
        });
    }
    g
}

fn args_for(f1: &FanCfg, f2: &FanCfg) -> Vec<String> {
    vec![
        f1.low_temp.to_string(),
        f1.high_temp.to_string(),
        f1.speed_curve.clone(),
        f1.always_full_speed.to_string(),
        f2.low_temp.to_string(),
        f2.high_temp.to_string(),
        f2.speed_curve.clone(),
        f2.always_full_speed.to_string(),
    ]
}

/// Answer an AlertDialog programmatically. libadwaita 1.5 exposes no
/// respond() and installs no widget-level response action (verified
/// against 1.5.0: both "dialog.response" and "alertdialog.response"
/// report Action does not exist), so the reliable route is clicking
/// the response's own button. The walk MUST start at the alert widget:
/// starting at the window root also matches unrelated buttons (the
/// power page's preset rows carry the same "Apply" label) and clicks
/// those instead. Falls back to the action name for older builds.
pub(crate) fn respond_alert(alert: &adw::AlertDialog, response: &str) -> bool {
    use gtk::prelude::WidgetExt;
    fn walk(w: gtk::Widget, out: &mut Vec<gtk::Widget>) {
        out.push(w.clone());
        if let Some(c) = w.first_child() {
            walk(c, out);
        }
        if let Some(s) = w.next_sibling() {
            walk(s, out);
        }
    }
    let label = alert.response_label(response);
    let mut all = Vec::new();
    walk(alert.clone().upcast(), &mut all);
    for w in &all {
        if let Some(b) = w.downcast_ref::<gtk::Button>() {
            if b.label().as_deref() == Some(label.as_str()) {
                b.emit_clicked();
                return true;
            }
        }
    }
    use gtk::glib::prelude::*;
    alert
        .activate_action("dialog.response", Some(&response.to_variant()))
        .is_ok()
}

/// Refresh the three live labels from sensors.
fn update_live(f1: &gtk::Label, f2: &gtk::Label, cpu: &gtk::Label) {
    let fans = sensors::fan_rpms();
    let bounds = sensors::fan_bounds();
    for (i, (lbl, val)) in [(f1, fans.first()), (f2, fans.get(1))].into_iter().enumerate() {
        if let Some(v) = val {
            let extra = bounds
                .get(i)
                .map(|(mn, mx)| format!("  ·  {mn}-{mx}"))
                .unwrap_or_default();
            lbl.set_text(&format!("{v} rpm{extra}"));
        } else {
            lbl.set_text("-");
        }
    }
    match sensors::cpu_package_temp() {
        Some(t) => cpu.set_text(&format!("{:.0} {}", crate::units::temp(t), crate::units::temp_unit())),
        None => cpu.set_text("-"),
    }
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let sub = gtk::Label::builder()
        .label(tr("fn-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

// live status
    let live = adw::PreferencesGroup::builder()
        .title(tr("fn-live-group"))
        .description(tr("fn-live-group-body"))
        .build();
    let mk_live = |key: &str| -> (adw::ActionRow, gtk::Label) {
        let row = adw::ActionRow::builder()
            .title(tr(key))
            .subtitle(tr(&format!("{key}-caption")))
            .build();
        let v = gtk::Label::builder().label("-").build();
        v.add_css_class("t2-value-sm");
        v.set_valign(gtk::Align::Center);
        row.add_suffix(&v);
        (row, v)
    };
    let (r_f1, v_f1) = mk_live("fn-live-f1");
    let (r_f2, v_f2) = mk_live("fn-live-f2");
    let (r_cpu, v_cpu) = mk_live("fn-live-cpu");
    live.add(&r_f1);
    live.add(&r_f2);
    live.add(&r_cpu);
    outer.append(&live);
    update_live(&v_f1, &v_f2, &v_cpu);

// advisories (inverted curves, full-speed, power/fan contradictions)
    let adv_box = crate::ui::advisory::banner_card();
    outer.append(&adv_box.inner);
    adv_box.update(&crate::ui::advisory::live());

// per-fan editors
    let cfgs = sensors::fan_conf().unwrap_or_default();
    let e1 = Rc::new(new_editor(cfgs.0));
    let e2 = Rc::new(new_editor(cfgs.1));
    outer.append(&fan_editor(&e1, "fn-fan1-group"));
    outer.append(&fan_editor(&e2, "fn-fan2-group"));

// presets + apply
    let actions = adw::PreferencesGroup::builder()
        .title(tr("fn-actions-group"))
        .description(tr("fn-actions-group-body"))
        .build();

// last confirmation dialog, so the test hook can walk it
    let last_alert: Rc<RefCell<Option<adw::AlertDialog>>> = Rc::new(RefCell::new(None));

    let mk_action_row = |title_key: &str,
                         caption_key: &str,
                         body_key: &'static str,
                         btn_label_key: &str,
                         action: Action,
                         suggested: bool|
     -> (adw::ActionRow, gtk::Button) {
        let row = adw::ActionRow::builder()
            .title(tr(title_key))
            .subtitle(tr(caption_key))
            .build();
        row.add_suffix(&info::info_button(body_key, false));
        let btn = gtk::Button::builder()
            .label(tr(btn_label_key))
            .valign(gtk::Align::Center)
            .build();
        if suggested {
            btn.add_css_class("suggested-action");
        }
        {
            let st = state.clone();
            let (c1, c2) = (e1.cfg.clone(), e2.cfg.clone());
            let la = last_alert.clone();
            btn.connect_clicked(move |_| {
                let st = st.clone();
                let (args, body) = match action {
                    Action::Preset(name) => (
                        vec!["preset".to_string(), name.to_string()],
                        format!("fn-confirm-{name}"),
                    ),
                    Action::Custom => {
                        let mut a = vec!["set".to_string()];
                        a.extend(args_for(&c1.borrow(), &c2.borrow()));
                        (a, body_key.to_string())
                    }
                };
                let alert = adw::AlertDialog::builder()
                    .title(tr("fn-confirm-title"))
                    .body(tr(&body))
                    .build();
                alert.add_response("cancel", tr("fn-cancel").as_str());
                alert.add_response("apply", tr("fn-confirm-apply").as_str());
                alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
                alert.set_default_response(Some("apply"));
                alert.set_close_response("cancel");
                {
                    let st2 = st.clone();
                    alert.connect_response(None, move |_, resp| {
                        if resp != "apply" {
                            return;
                        }
                        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        let res = privexec::run_helper("t2center-fan-apply.sh", &refs);
                        if res.ok {
// ALL pages: after a
// preset/set lands, the sliders/switches must
// show the APPLIED values immediately. Rebuild
// re-reads /etc/t2fand.conf from disk fan
// pages are cheap; the once-per-process gates
// in build_content keep this from spawning
// workers and the current_page pin keeps the
// user ON the fan page instead of overview.
// rebuild REPLACES the
// toast_overlay: a toast queued before it lands
// on the detached old overlay and never shows.
// Rebuild first, toast second (all apply sites).
                            st2.rebuild_ui();
                            st2.toast(&tr("fn-applied"));
                        } else {
                            let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                            st2.toast(&format!("{}: {}", tr("fn-apply-failed"), detail));
                        }
                    });
                }
                if let Some(win) = st.window.borrow().as_ref() {
                    alert.present(Some(win));
                }
                *la.borrow_mut() = Some(alert);
            });
        }
        row.add_suffix(&btn);
        (row, btn)
    };

// test hook: keep refs to the standard-preset and reset buttons
    let mut btn_preset_std: Option<gtk::Button> = None;
    for (key, suggested) in [("quiet", true), ("standard", false), ("full", false)] {
        let (row, b) = mk_action_row(
            &format!("fn-preset-{key}"),
            &format!("fn-preset-{key}-caption"),
            if key == "quiet" { "fn-preset-quiet-body" } else if key == "standard" { "fn-preset-standard-body" } else { "fn-preset-full-body" },
            "fn-preset-btn",
            Action::Preset(if key == "quiet" { "quiet" } else if key == "standard" { "standard" } else { "full" }),
            suggested,
        );
        actions.add(&row);
        if key == "standard" {
            btn_preset_std = Some(b);
        }
    }

// one-click factory reset (t2fanrd defaults 55/75 linear false)
    let b_reset: gtk::Button;
    {
        let r_reset = adw::ActionRow::builder()
            .title(tr("pw-reset"))
            .subtitle(tr("pw-reset-caption"))
            .build();
        b_reset = gtk::Button::builder().label(tr("pw-reset-btn")).valign(gtk::Align::Center).build();
        b_reset.add_css_class("destructive-action");
        let st = state.clone();
        let (c1, c2) = (e1.cfg.clone(), e2.cfg.clone());
        let la_r = last_alert.clone();
        b_reset.connect_clicked(move |_| {
            let st2 = st.clone();
            let (c1, c2) = (c1.clone(), c2.clone());
            let la2 = la_r.clone();
            let alert = adw::AlertDialog::builder()
                .title(tr("fn-confirm-title"))
                .body(tr("pw-reset-confirm"))
                .build();
            alert.add_response("cancel", tr("fn-cancel").as_str());
            alert.add_response("apply", tr("fn-confirm-apply").as_str());
            alert.set_response_appearance("apply", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            alert.set_close_response("cancel");
            {
                alert.connect_response(None, move |_, resp| {
                    if resp != "apply" {
                        return;
                    }
                    let res = privexec::run_helper("t2center-fan-apply.sh", &["reset"]);
                    if res.ok {
                        let d = sensors::FanCfg { low_temp: 55, high_temp: 75, speed_curve: "linear".into(), always_full_speed: false };
                        *c1.borrow_mut() = d.clone();
                        *c2.borrow_mut() = d;
                        st2.rebuild_ui();
                        st2.toast(&tr("pw-reset-applied"));
                    } else {
                        let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                        st2.toast(&format!("{}: {}", tr("fn-apply-failed"), detail));
                    }
                });
            }
            if let Some(win) = st.window.borrow().as_ref() {
                alert.present(Some(win));
            }
// test hook (fan-reset mode) needs the reset dialog too
            *la2.borrow_mut() = Some(alert);
        });
        r_reset.add_suffix(&info::info_button("pw-reset-body", true));
        r_reset.add_suffix(&b_reset);
        actions.add(&r_reset);
    }

    let warn = e1.cfg.borrow().always_full_speed || e2.cfg.borrow().always_full_speed;
    let (row_apply, btn_apply) = mk_action_row(
        "fn-apply",
        "fn-apply-caption",
        if warn { "fn-apply-body-warn" } else { "fn-apply-body" },
        "fn-apply-btn",
        Action::Custom,
        true,
    );
    actions.add(&row_apply);
    outer.append(&actions);

// live refresher
    let (w_f1, w_f2, w_cpu) = (v_f1.downgrade(), v_f2.downgrade(), v_cpu.downgrade());
    glib::timeout_add_local(std::time::Duration::from_millis(1500), move || {
        if let (Some(f1), Some(f2), Some(c)) = (w_f1.upgrade(), w_f2.upgrade(), w_cpu.upgrade()) {
            update_live(&f1, &f2, &c);
        } else {
            return glib::ControlFlow::Break;
        }
        adv_box.update(&crate::ui::advisory::live());
        glib::ControlFlow::Continue
    });

// test hook: click the custom-Apply button, then confirm the dialog
// clicking its suggested response button (AlertDialog has no respond).
// T2CENTER_TEST_APPLY=fan -> custom Apply; fan-reset -> factory Reset
// button; fan-preset -> "standard" preset row. All three walk the real
// button -> alert -> helper -> rebuild route .
    {
        let mode = crate::test_hook("T2CENTER_TEST_APPLY").unwrap_or_default();
        if mode == "fan" || mode == "fan-reset" || mode == "fan-preset" {
            eprintln!("fan apply test hook armed ({mode})");
            let b = if mode == "fan" {
                btn_apply.clone()
            } else if mode == "fan-reset" {
                b_reset.clone()
            } else {
                btn_preset_std.clone().unwrap_or_else(|| btn_apply.clone())
            };
            glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
                b.emit_clicked();
            });
            let la = last_alert.clone();
            let attempts = std::rc::Rc::new(std::cell::Cell::new(0u32));
            glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
                let n = attempts.get();
                attempts.set(n + 1);
                let hit = la.borrow().as_ref().map(|a| respond_alert(a, "apply")).unwrap_or(false);
                if hit || n > 10 {
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
        }
    }

    outer.upcast()
}
