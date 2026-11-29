//! M9: dGPU module. Live AMD dGPU state (PCI presence/power, driver loaded,
//! blacklist file, EFI gpu-power-prefs mux, panel owner) + on/off toggle.
//! Toggle = pkexec helper flips /etc/modprobe.d/blacklist-amdgpu.conf +
//! update-initramfs; the real power change needs a reboot, which the app
//! NEVER performs — it only tells the user. Safety: the helper refuses to
//! disable the dGPU while the panel hangs on it (black-screen guard).
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use crate::sensors;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

struct Live {
    state: gtk::Label,
    driver: gtk::Label,
    panel: gtk::Label,
    mux: gtk::Label,
}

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

/// Fill the live labels. One quantity per row, pre-processed for humans.
fn refresh(l: &Live) {
    let (present, power, blacklisted) = sensors::dgpu_state();
    let loaded = sensors::amdgpu_loaded();
    // Effective state: blacklist wins at boot; runtime power_state only
    // matters while the driver is bound.
    let state_txt = if blacklisted {
        tr("dash-gpu-off")
    } else if !present {
        tr("sp-dgpu-none")
    } else if power.eq_ignore_ascii_case("D0") {
        tr("dash-gpu-on")
    } else {
        tr("dash-gpu-sleep")
    };
    l.state.set_text(&state_txt);
    let drv_txt = if loaded { tr("gpu-val-loaded") } else { tr("gpu-val-notloaded") };
    l.driver.set_text(&drv_txt);
    match sensors::panel_driver().as_deref() {
        Some("i915") => l.panel.set_text(&tr("gpu-val-panel-intel")),
        Some("amdgpu") => l.panel.set_text(&tr("gpu-val-panel-amd")),
        Some(other) => l.panel.set_text(other),
        None => l.panel.set_text("–"),
    }
    match sensors::gpu_mux() {
        Some(1) => l.mux.set_text(&tr("gpu-val-mux-intel")),
        Some(7) => l.mux.set_text(&tr("gpu-val-mux-amd")),
        Some(v) => l.mux.set_text(&format!("0x{v:02X}")),
        None => l.mux.set_text("–"),
    }
}

fn toggle_row(
    state: &Rc<AppState>,
    key: &'static str,
    target: &'static str,
    live: &Live,
    visible_off: bool,
) -> (adw::ActionRow, gtk::Button) {
    let row = adw::ActionRow::builder()
        .title(tr(&format!("gpu-{key}")))
        .subtitle(tr(&format!("gpu-{key}-caption")))
        .build();
    row.add_suffix(&info::info_button(&format!("gpu-{key}-body"), true));
    let btn = gtk::Button::builder()
        .label(tr("pw-apply"))
        .valign(gtk::Align::Center)
        .build();
    if target == "off" {
        btn.add_css_class("destructive-action");
    }
    let live = live.state.clone();
    let st = state.clone();
    btn.connect_clicked(move |b| {
        b.set_sensitive(false);
        let st2 = st.clone();
        let live2 = live.clone();
        let alert = adw::AlertDialog::builder()
            .title(tr("gpu-confirm-title"))
            .body(tr(&format!("gpu-confirm-{target}")))
            .build();
        alert.add_response("cancel", tr("pw-cancel").as_str());
        alert.add_response("apply", tr("gpu-confirm-reboot").as_str());
        alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        alert.connect_response(None, move |_, resp| {
            if resp != "apply" {
                return;
            }
            let res = privexec::run_helper("t2center-gpu-apply.sh", &[target]);
            if res.ok {
                st2.toast(&tr(&format!("gpu-applied-{target}")));
            } else {
                let detail = res
                    .error
                    .unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
            refresh_labels(&live2);
        });
        if let Some(win) = st.window.borrow().as_ref() {
            alert.present(Some(win));
            if std::env::var("T2CENTER_TEST_APPLY").is_ok() {
                let a2 = alert.clone();
                let attempts = Rc::new(std::cell::Cell::new(0u32));
                glib::timeout_add_local(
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
    // Only the direction that would change something is sensitive.
    let (_, _, blacklisted) = sensors::dgpu_state();
    let would_change = if visible_off { !blacklisted } else { blacklisted };
    btn.set_sensitive(would_change);
    row.add_suffix(&btn);
    (row, btn)
}

/// After an apply, refresh at least the state label (full page refresh comes
/// with the next UI rebuild).
fn refresh_labels(state_lbl: &gtk::Label) {
    let (present, power, blacklisted) = sensors::dgpu_state();
    let txt = if blacklisted {
        tr("dash-gpu-off")
    } else if !present {
        tr("sp-dgpu-none")
    } else if power.eq_ignore_ascii_case("D0") {
        tr("dash-gpu-on")
    } else {
        tr("dash-gpu-sleep")
    };
    state_lbl.set_text(&txt);
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    outer.append(&crate::ui::page_head("nav-gpu", "t2-gpu-symbolic"));
    let sub = gtk::Label::builder()
        .label(tr("gpu-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

    // ---------- live status ----------
    let live_group = adw::PreferencesGroup::builder()
        .title(tr("gpu-live-group"))
        .description(tr("gpu-live-group-body"))
        .build();
    let (r_state, v_state) = kv_row("gpu-live-state", "gpu-live-state-caption");
    let (r_drv, v_drv) = kv_row("gpu-live-driver", "gpu-live-driver-caption");
    let (r_panel, v_panel) = kv_row("gpu-live-panel", "gpu-live-panel-caption");
    let (r_mux, v_mux) = kv_row("gpu-live-mux", "gpu-live-mux-caption");
    live_group.add(&r_state);
    live_group.add(&r_drv);
    live_group.add(&r_panel);
    live_group.add(&r_mux);
    outer.append(&live_group);

    let live = Live {
        state: v_state.clone(),
        driver: v_drv,
        panel: v_panel,
        mux: v_mux,
    };
    refresh(&live);

    // live tick while the page is alive (same guard as the dashboard)
    {
        let weak = v_state.downgrade();
        let l2 = Live {
            state: v_state,
            driver: live.driver.clone(),
            panel: live.panel.clone(),
            mux: live.mux.clone(),
        };
        glib::timeout_add_local(std::time::Duration::from_millis(2000), move || {
            if weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            refresh(&l2);
            glib::ControlFlow::Continue
        });
    }

    // ---------- reboot note ----------
    let note = adw::PreferencesGroup::new();
    let reboot_row = adw::ActionRow::builder()
        .title(tr("gpu-reboot-title"))
        .subtitle(tr("gpu-reboot-caption"))
        .build();
    reboot_row.add_suffix(&info::info_button("gpu-reboot-body", true));
    note.add(&reboot_row);
    outer.append(&note);

    // ---------- toggles ----------
    let actions = adw::PreferencesGroup::builder()
        .title(tr("gpu-actions-group"))
        .description(tr("gpu-actions-group-body"))
        .build();
    let (r_off, _b1) = toggle_row(state, "off", "off", &live, true);
    let (r_on, _b2) = toggle_row(state, "on", "on", &live, false);
    actions.add(&r_off);
    actions.add(&r_on);
    outer.append(&actions);

    outer.upcast()
}
