//! M4: Power dashboard. Shows live caps (turbo, max_perf_pct, EPP, RAPL
//! PL1/PL2, TLP state) and applies one of three presets (cool/balanced/
//! performance) that write TLP drop-in + intel_pstate + RAPL in one go via
//! a pkexec helper. Applying shows a confirm dialog first (risk control).
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use crate::sensors;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

fn kv_row(title_key: &str, caption_key: &str) -> (adw::ActionRow, gtk::Label) {
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(caption_key))
        .build();
    let v = gtk::Label::builder().label("–").build();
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
            // QA hook: confirm automatically so the dialog -> helper -> toast
            // route runs headless (headless, no interactive polkit)
            if std::env::var("T2CENTER_TEST_APPLY").is_ok() {
                // AlertDialog has no programmatic respond(); click the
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

    let title = gtk::Label::builder()
        .label(tr("pw-title"))
        .halign(gtk::Align::Start)
        .build();
    title.add_css_class("title-2");
    title.add_css_class("heading");
    outer.append(&title);
    let sub = gtk::Label::builder()
        .label(tr("pw-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

    // ---------- live status ----------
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

    // ---------- advisories (contradictory power+fan combos) ----------
    let adv_box = crate::ui::advisory::banner_card();
    outer.append(&adv_box.inner);
    adv_box.update(&crate::ui::advisory::live());

    // ---------- presets ----------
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
    r_reset.add_suffix(&info::info_button("pw-reset-body", true));
    r_reset.add_suffix(&b_reset);
    presets.add(&r_reset);
    outer.append(&presets);

    // QA hook: click the requested preset's Apply button after show.
    if let Ok(preset) = std::env::var("T2CENTER_TEST_APPLY") {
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

    // live package power draw row (helper-readable; energy_uj is root-only)
    let (r_draw, v_draw) = kv_row("pw-draw", "pw-draw-caption");
    let draw_group = adw::PreferencesGroup::new();
    draw_group.add(&r_draw);
    outer.append(&draw_group);
    state.set_power_draw_label(&v_draw);
    refresh_into(&v_turbo, &v_cap, &v_epp, &v_pl1, &v_pl2, &v_draw, state);

    let weak = v_turbo.downgrade();
    let st2 = state.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(4000), move || {
        if weak.upgrade().is_none() {
            return glib::ControlFlow::Break;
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
    v_epp.set_text(if ps.epp_ac.is_empty() { "–" } else { &ps.epp_ac });
    let fmt_pl = |w: f64| {
        if w >= f64::MAX / 2.0 {
            tr("pw-pl-unlimited")
        } else {
            format!("{w:.0} W")
        }
    };
    v_pl1.set_text(&fmt_pl(ps.pl1_w));
    v_pl2.set_text(&fmt_pl(ps.pl2_w));
    // package draw requires reading root-only energy_uj -> helper status
    // energy_uj is root-readable only; NEVER shell out to a helper from the
    // refresh loop (it would block the UI / pop a polkit dialog unattended).
    match sensors::package_power_w() {
        Some(w) => v_draw.set_text(&format!("{w:.1} W")),
        None => v_draw.set_text(&tr("pw-draw-na")),
    }
}
