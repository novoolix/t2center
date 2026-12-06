//! Power dashboard. Shows live caps turbo, max_perf_pct, EPP, RAPL
//! PL1/PL2, TLP state) and applies one of three presets (cool/balanced/
//! performance that write TLP drop-in + intel_pstate + RAPL in one go
//! a pkexec helper. Applying shows a confirm dialog first (risk control).
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use crate::sensors;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;

fn kv_row(title_key: &str, caption_key: &str) -> (adw::ActionRow, gtk::Label) {
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(caption_key))
        .build();
    let v = gtk::Label::builder().label("-").build();
    v.add_css_class("t2-value-sm");
    v.set_valign(gtk::Align::Center);
    row.add_suffix(&v);
    (row, v)
}

fn preset_row(state: &Rc<AppState>, key: &str, preset: &'static str) -> (adw::ActionRow, gtk::Button) {
    let row = adw::ActionRow::builder()
        .title(tr(&format!("pw-preset-{key}")))
        .subtitle(tr(&format!("pw-preset-{key}-caption")))
        .build();
    row.add_suffix(&info::info_button(&format!("pw-preset-{key}-body"), false));
    let btn = gtk::Button::builder()
        .label(tr("pw-apply"))
        .valign(gtk::Align::Center)
        .build();
    if preset == "cool" {
        btn.add_css_class("suggested-action");
    }
    let st = state.clone();
    btn.connect_clicked(move |_| {
        let st2 = st.clone();
        let alert = adw::AlertDialog::builder()
            .title(tr("pw-confirm-title"))
            .body(tr(&format!("pw-confirm-{preset}")))
            .build();
        alert.add_response("cancel", tr("pw-cancel").as_str());
        alert.add_response("apply", tr("pw-confirm-apply").as_str());
        alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("apply"));
        alert.set_close_response("cancel");
        alert.connect_response(None, move |_, resp| {
            if resp != "apply" {
                return;
            }
            let res = privexec::run_helper("t2center-power-apply.sh", &[preset]);
            if res.ok {
                st2.toast(&tr(&format!("pw-applied-{preset}")));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
            st2.refresh_power_rows();
        });
        if let Some(win) = st.window.borrow().as_ref() {
            alert.present(Some(win));
// test hook: confirm automatically so the dialog -> helper -> toast
// route runs headless (path, no interactive polkit).
            if crate::test_hook("T2CENTER_TEST_APPLY").is_ok() {
// AlertDialog has no programmatic respond; click the
// suggested ("Apply") response button, retrying until the
// dialog's native surface has mapped its buttons.
                let a2 = alert.clone();
                let attempts = std::rc::Rc::new(std::cell::Cell::new(0u32));
                gtk::glib::timeout_add_local(
                    std::time::Duration::from_millis(300),
                    move || {
                        let n = attempts.get();
                        attempts.set(n + 1);
                        if crate::ui::fan::respond_alert(&a2, "apply") || n > 10 {
                            return glib::ControlFlow::Break;
                        }
                        glib::ControlFlow::Continue
                    },
                );
            }
        }
    });
    row.add_suffix(&btn);
    (row, btn)
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let sub = gtk::Label::builder()
        .label(tr("pw-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

// live status
    let status_group = adw::PreferencesGroup::builder()
        .title(tr("pw-status-group"))
        .description(tr("pw-status-group-body"))
        .build();
    let (r_turbo, v_turbo) = kv_row("pw-turbo", "pw-turbo-caption");
    let (r_cap, v_cap) = kv_row("pw-maxperf", "pw-maxperf-caption");
    let (r_epp, v_epp) = kv_row("pw-epp", "pw-epp-caption");
    let (r_pl1, v_pl1) = kv_row("pw-pl1", "pw-pl1-caption");
    let (r_pl2, v_pl2) = kv_row("pw-pl2", "pw-pl2-caption");
    for r in [&r_turbo, &r_cap, &r_epp, &r_pl1, &r_pl2] {
        status_group.add(r);
    }
    outer.append(&status_group);

// keep refs for refresh: store labels in the AppState power slot
    state.set_power_labels(&[
        ("turbo", &v_turbo),
        ("cap", &v_cap),
        ("epp", &v_epp),
        ("pl1", &v_pl1),
        ("pl2", &v_pl2),
    ]);

// advisories (contradictory power+fan combos)
    let adv_box = crate::ui::advisory::banner_card();
    outer.append(&adv_box.inner);
    adv_box.update(&crate::ui::advisory::live());

// presets
    let presets = adw::PreferencesGroup::builder()
        .title(tr("pw-presets-group"))
        .description(tr("pw-presets-group-body"))
        .build();
    let (r_cool, b_cool) = preset_row(state, "cool", "cool");
    let (r_bal, b_bal) = preset_row(state, "balanced", "balanced");
    let (r_perf, b_perf) = preset_row(state, "performance", "performance");
    presets.add(&r_cool);
    presets.add(&r_bal);
    presets.add(&r_perf);
// one-click factory reset: uncaps pstate+RAPL, removes the TLP drop-in
    let r_reset = adw::ActionRow::builder()
        .title(tr("pw-reset"))
        .subtitle(tr("pw-reset-caption"))
        .build();
    let b_reset = gtk::Button::builder().label(tr("pw-reset-btn")).valign(gtk::Align::Center).build();
    b_reset.add_css_class("destructive-action");
    {
        let st3 = state.clone();
        b_reset.connect_clicked(move |_| {
            let st4 = st3.clone();
            let alert = adw::AlertDialog::builder()
                .title(tr("pw-confirm-title"))
                .body(tr("pw-reset-confirm"))
                .build();
            alert.add_response("cancel", tr("pw-cancel").as_str());
            alert.add_response("apply", tr("pw-confirm-apply").as_str());
            alert.set_response_appearance("apply", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            alert.set_close_response("cancel");
            alert.connect_response(None, move |_, resp| {
                if resp != "apply" {
                    return;
                }
                let res = privexec::run_helper("t2center-power-apply.sh", &["reset"]);
                if res.ok {
                    st4.toast(&tr("pw-reset-applied"));
                } else {
                    let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                    st4.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
                }
                st4.refresh_power_rows();
            });
            if let Some(win) = st3.window.borrow().as_ref() {
                alert.present(Some(win));
            }
        });
    }
    r_reset.add_suffix(&b_reset);
    r_reset.add_suffix(&info::info_button("pw-reset-body", true));
    presets.add(&r_reset);
    outer.append(&presets);

// test hook: click the requested preset's Apply button after show.
    if let Ok(preset) = crate::test_hook("T2CENTER_TEST_APPLY") {
        let btn = match preset.as_str() {
            "cool" => b_cool.clone(),
            "balanced" => b_bal.clone(),
            "performance" => b_perf.clone(),
            _ => b_cool.clone(),
        };
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(2200), move || {
            btn.emit_clicked();
        });
    }

// per-source assignment: which profile the machine runs on the grid
// and which on battery, plus the battery turbo switch. The state file
// is root-only, so the current choice comes back through the status
// verb (a read the daemon answers without a prompt).
    let assign = adw::PreferencesGroup::builder()
        .title(tr("pw-assign-group"))
        .description(tr("pw-assign-group-body"))
        .build();
    let slot_names = gtk::StringList::new(&[
        &tr("pw-slot-factory"),
        &tr("pw-preset-cool"),
        &tr("pw-preset-balanced"),
        &tr("pw-preset-performance"),
    ]);
    let mk_slot = |key: &str| {
        let row = adw::ActionRow::builder().title(tr(key)).build();
        let dd = gtk::DropDown::builder().model(&slot_names).build();
        dd.set_selected(0);
        dd.set_valign(gtk::Align::Center);
        row.add_suffix(&dd);
        row.add_suffix(&info::info_button(&format!("{key}-body"), false));
        (row, dd)
    };
    let (r_ac, dd_ac) = mk_slot("pw-assign-ac");
    let (r_bat, dd_bat) = mk_slot("pw-assign-bat");
    let r_tb = adw::ActionRow::builder()
        .title(tr("pw-turbo-bat"))
        .subtitle(tr("pw-turbo-bat-caption"))
        .build();
// the real switch state lives in the root-only state file: the switch
// stays insensitive until the status read confirms it, so the widget
// never shows a guessed truth
    let sw_tb = gtk::Switch::builder().valign(gtk::Align::Center).sensitive(false).build();
    r_tb.add_suffix(&sw_tb);
    r_tb.add_suffix(&info::info_button("pw-turbo-bat-body", false));
    assign.add(&r_ac);
    assign.add(&r_bat);
    assign.add(&r_tb);
    let b_assign = gtk::Button::builder().label(tr("pw-assign-save-btn")).halign(gtk::Align::End).build();
    b_assign.add_css_class("suggested-action");
// until the saved state was read back, every widget value the Save
// would write is a guess (the switch in particular sits at its
// off default): Save stays disabled until the first successful read
// populates the widgets.
    b_assign.set_sensitive(false);
// current assignment into the widgets (0 = factory "-", 1..3 presets).
// daemon-only read: never a pkexec fallback during page build.
// true = the daemon answered and the widgets carry the saved truth.
    let assign_loaded: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
// selecting a slot is user intent: a later retry read must not clobber
// an unsaved edit, so each dropdown tracks its own selection and keeps
// it. The retry keeps running for the switch regardless: the switch is
// insensitive until the read lands, so the user can never have set it,
// and cancelling the retry on a dropdown edit would strand it disabled
// with a wrong value while Save writes it out.
    let dd_ac_touched: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
    let dd_bat_touched: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
    let load_assignment = {
        let dd_ac = dd_ac.clone();
        let dd_bat = dd_bat.clone();
        let sw_tb = sw_tb.clone();
        let b_save = b_assign.clone();
        let ac_t = dd_ac_touched.clone();
        let bat_t = dd_bat_touched.clone();
        move || match sensors::power_assignment() {
            None => false,
            Some((ac, bat, tb)) => {
                let slot = |v: &str| -> u32 {
                    match v {
                        "cool" => 1,
                        "balanced" => 2,
                        "performance" => 3,
                        _ => 0,
                    }
                };
                if !ac_t.get() {
                    dd_ac.set_selected(slot(&ac));
                }
                if !bat_t.get() {
                    dd_bat.set_selected(slot(&bat));
                }
                sw_tb.set_active(tb);
                sw_tb.set_sensitive(true);
                b_save.set_sensitive(true);
                true
            }
        }
    };
    {
        let t = dd_ac_touched.clone();
        dd_ac.connect_selected_notify(move |_| t.set(true));
    }
    {
        let t = dd_bat_touched.clone();
        dd_bat.connect_selected_notify(move |_| t.set(true));
    }
    assign_loaded.set(load_assignment());
    let load_assignment = Rc::new(load_assignment);
    let last_alert: Rc<RefCell<Option<adw::AlertDialog>>> = Rc::new(RefCell::new(None));
    {
        let st2 = state.clone();
        let dd_ac = dd_ac.clone();
        let dd_bat = dd_bat.clone();
        let la2 = last_alert.clone();
        let la4 = last_alert.clone();
        b_assign.connect_clicked(move |_| {
            let ac = match dd_ac.selected() {
                1 => "cool",
                2 => "balanced",
                3 => "performance",
                _ => "-",
            };
            let bat = match dd_bat.selected() {
                1 => "cool",
                2 => "balanced",
                3 => "performance",
                _ => "-",
            };
            let tb = if sw_tb.is_active() { "1" } else { "0" };
            let st3 = st2.clone();
            let la4 = la4.clone();
            let alert = adw::AlertDialog::builder()
                .title(tr("pw-confirm-title"))
                .body(tr("pw-assign-confirm"))
                .build();
            alert.add_response("cancel", tr("pw-cancel").as_str());
            alert.add_response("apply", tr("pw-confirm-apply").as_str());
            alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
            alert.set_default_response(Some("apply"));
            alert.set_close_response("cancel");
            alert.connect_response(None, move |_, resp| {
                // answered: drop the reference so the closed dialog is
                // not retained for the rest of the page's life. Before
                // any early return: cancel and Escape take this path too.
                *la4.borrow_mut() = None;
                if resp != "apply" {
                    return;
                }
                let res = privexec::run_helper(
                    "t2center-power-apply.sh",
                    &["standard", ac, bat, tb],
                );
                if res.ok {
                    st3.toast(&tr("pw-assign-applied"));
                } else {
                    let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                    st3.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
                }
                st3.refresh_power_rows();
            });
            if let Some(win) = st2.window.borrow().as_ref() {
                alert.present(Some(win));
            }
            *la2.borrow_mut() = Some(alert);
        });
    }
// own action row like every other action: title + caption + info,
// button as suffix; the group-add of a bare button sat glued to the
// row above
    let r_assign = adw::ActionRow::builder()
        .title(tr("pw-assign-apply"))
        .subtitle(tr("pw-assign-apply-caption"))
        .build();
    r_assign.add_suffix(&b_assign);
    r_assign.add_suffix(&info::info_button("pw-assign-apply-body", false));
    assign.add(&r_assign);
    outer.append(&assign);
// test hook: open the assignment alert after show and click its Apply
// response (same respond_alert retry loop as the fan hook)
    if crate::test_hook("T2CENTER_TEST_ASSIGN").is_ok() {
        let btn = b_assign.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(2200), move || {
            btn.emit_clicked();
        });
        let la = last_alert.clone();
        let attempts = std::rc::Rc::new(std::cell::Cell::new(0u32));
        glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
            let n = attempts.get();
            attempts.set(n + 1);
            // clone then drop the borrow: clicking the dialog button runs
            // the response handler synchronously, which takes the cell
            // mutably, and a held shared borrow there aborts the process
            let alert = la.borrow().clone();
            let hit = alert
                .as_ref()
                .map(|a| crate::ui::fan::respond_alert(a, "apply"))
                .unwrap_or(false);
            if hit || n > 12 {
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

// live package power draw row (helper-readable; energy_uj is root-only)
    let (r_draw, v_draw) = kv_row("pw-draw", "pw-draw-caption");
    let draw_group = adw::PreferencesGroup::new();
    draw_group.add(&r_draw);
    outer.append(&draw_group);
    state.set_power_draw_label(&v_draw);
    refresh_into(&v_turbo, &v_cap, &v_epp, &v_pl1, &v_pl2, &v_draw, state);

    let weak = v_turbo.downgrade();
    let st2 = state.clone();
    let la_tick = load_assignment.clone();
    let loaded_tick = assign_loaded.clone();
    let assign_retries: Rc<std::cell::Cell<u32>> = Rc::new(std::cell::Cell::new(0));
    glib::timeout_add_local(std::time::Duration::from_millis(4000), move || {
        if weak.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
// a daemon that was down (or not up yet) at page build stays silent
// until it answers: retry the assignment read on the following ticks
// instead of leaving the widgets frozen at their defaults forever.
// Capped: an unreachable daemon costs bounded time, not an 800 ms
// stall for the whole session. Per-widget touched flags (not a retry
// cancel) keep any unsaved dropdown edit from being overwritten.
        let n = assign_retries.get();
        if !loaded_tick.get() && n < 15 {
            assign_retries.set(n + 1);
            if la_tick() {
                loaded_tick.set(true);
            }
        }
        st2.refresh_power_rows();
        adv_box.update(&crate::ui::advisory::live());
        glib::ControlFlow::Continue
    });

    outer.upcast()
}

/// Pull sensor values into the cached labels (called on build + refresh).
pub(crate) fn refresh_from_state(state: &AppState) {
    if let (Some(t), Some(c), Some(e), Some(p1), Some(p2), Some(d)) = (
        state.power_label("turbo"),
        state.power_label("cap"),
        state.power_label("epp"),
        state.power_label("pl1"),
        state.power_label("pl2"),
        state.power_draw_label(),
    ) {
        refresh_into(&t, &c, &e, &p1, &p2, &d, state);
    }
}

fn refresh_into(
    v_turbo: &gtk::Label,
    v_cap: &gtk::Label,
    v_epp: &gtk::Label,
    v_pl1: &gtk::Label,
    v_pl2: &gtk::Label,
    v_draw: &gtk::Label,
    _state: &AppState,
) {
    let ps = sensors::power_state();
    let turbo_txt = if ps.no_turbo { tr("pw-turbo-off") } else { tr("pw-turbo-on") };
    v_turbo.set_text(&turbo_txt);
    v_cap.set_text(&format!("{} %", ps.max_perf_pct));
    v_epp.set_text(if ps.epp_ac.is_empty() { "-" } else { &ps.epp_ac });
    let fmt_pl = |w: f64| {
        if w >= f64::MAX / 2.0 {
            tr("pw-pl-unlimited")
        } else {
            format!("{w:.0} W")
        }
    };
    v_pl1.set_text(&fmt_pl(ps.pl1_w));
    v_pl2.set_text(&fmt_pl(ps.pl2_w));
// package draw: one daemon counter read per tick (energy_uj is
// root-only; NEVER shell out to a helper from the refresh loop, it
// would block the UI / pop a polkit dialog unattended). The delta
// against the previous sample lives in sensors, so this never sleeps.
    match sensors::package_power_w() {
        Some(w) => v_draw.set_text(&format!("{w:.1} W")),
        None => v_draw.set_text(&tr("pw-draw-na")),
    }
}
