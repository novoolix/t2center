//! dGPU module. Live AMD dGPU state: PCI presence/power, driver loaded,
//! blacklist file, EFI gpu-power-prefs mux, panel owner. The only action
//! is repair: verify every kernel's initrd carries the storage driver,
//! restore the Intel-first display routing when firmware reset the mux
//! back to the AMD card, restore the dGPU driver config from the
//! pre-tweak backups and regenerate the boot menu when it is damaged.
//! The old on/off toggle is gone — an interrupted initramfs rebuild from
//! it bricked this machine, and with the panel on the dGPU the
//! "disable" lever never saved power anyway; it blacked the screen or
//! left the card in D0.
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

/// After a successful apply: modal "reboot now?" dialog user explicitly
/// asked for a real window, not a toast. "Jetzt neu starten" goes through
/// systemd-logind over D-Bus with interactive auth — GNOME shows its native
/// polkit prompt; no helper script or custom policy file needed.
fn offer_reboot(state: &Rc<AppState>) {
    let st = state.clone();
    let alert = adw::AlertDialog::builder()
        .title(tr("gpu-reboot-now-title"))
        .body(tr("gpu-reboot-now-body"))
        .build();
    alert.add_response("later", tr("gpu-reboot-later").as_str());
    alert.add_response("reboot", tr("gpu-reboot-now-btn").as_str());
    alert.set_response_appearance("reboot", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("reboot"));
    alert.set_close_response("later");
    {
        let st = st.clone();
        alert.connect_response(None, move |_, resp| {
        eprintln!("[T2R] reboot-dialog response={resp}");
        if resp != "reboot" {
            return;
        }
        reboot_via_logind(&st);
    });
    }
    if let Some(win) = state.window.borrow().as_ref() {
        eprintln!("[T2R] reboot dialog presented");
        alert.present(Some(win));
    } else {
        eprintln!("[T2R] ERROR: no window ref for reboot dialog");
    }
}

fn reboot_via_logind(st: &Rc<AppState>) {
    let conn = match gtk::gio::bus_get_sync(gtk::gio::BusType::System, gtk::gio::Cancellable::NONE) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[T2R] system bus connect failed: {e}");
            st.toast(&format!("{}: {}", tr("gpu-reboot-failed"), e));
            return;
        }
    };
// logind honours InteractiveAuth=true by popping the desktop auth agent.
    match conn.call_sync(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "Reboot",
        Some(&true.to_variant()),
        None,
        gtk::gio::DBusCallFlags::NONE,
        -1,
        gtk::gio::Cancellable::NONE,
    ) {
        Ok(_) => {} // system goes down; app goes with it
        Err(e) => st.toast(&format!("{}: {}", tr("gpu-reboot-failed"), e)),
    }
}
/// The repair lever: verify the boot chain (every installed kernel's
/// initrd carries the nvme storage driver), restore the dGPU driver
/// config from the pre-tweak backups, regenerate the boot menu when it
/// is damaged, and rebuild any initrd that lacks the driver. This is
/// the escape hatch for a GPU setup broken by an earlier change — the
/// state where the machine drops to an initramfs shell with
/// "ALERT! UUID=... does not exist" after a half-written initrd.
fn repair_row(state: &Rc<AppState>) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(tr("gpu-repair"))
        .subtitle(tr("gpu-repair-caption"))
        .build();
    row.add_suffix(&info::info_button("gpu-repair-body", true));
    let btn = gtk::Button::builder()
        .label(tr("pw-apply"))
        .valign(gtk::Align::Center)
        .build();
    let st = state.clone();
    btn.connect_clicked(move |b| {
        b.set_sensitive(false);
        let st2 = st.clone();
        let btn2 = b.clone();
        let alert = adw::AlertDialog::builder()
            .title(tr("gpu-repair-confirm-title"))
            .body(tr("gpu-repair-confirm-body"))
            .build();
        alert.add_response("cancel", tr("pw-cancel").as_str());
        alert.add_response("apply", tr("gpu-repair-confirm-btn").as_str());
        alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        alert.connect_response(None, move |_, resp| {
            if resp != "apply" {
                btn2.set_sensitive(true);
                return;
            }
            // The helper does the whole repair: grub recovery, backup
            // restore, update-grub (snapshot-guarded) and a verified
            // per-kernel initrd rebuild. Worst case is a minute of
            // rebuild work — the same budget the daemon grants gpu.
            // The button stays dead across the run: a second click
            // mid-repair would only queue a duplicate apply behind the
            // flock and flash two verdicts for one operation.
            let res = privexec::run_helper("t2center-gpu-apply.sh", &["repair"]);
            btn2.set_sensitive(true);
            if res.ok {
                let reboot_needed = res.stdout.contains("reboot_required=1");
                let msg = if reboot_needed {
                    tr("gpu-repair-applied-reboot")
                } else {
                    tr("gpu-repair-applied")
                };
                st2.toast(&msg);
                if reboot_needed {
                    offer_reboot(&st2);
                }
            } else {
                let detail = res.error.unwrap_or_else(|| {
                    // same shape as the fan/power apply paths: the
                    // helper's own diagnostics, trimmed to one block
                    res.stderr.trim().to_string()
                });
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
        let win_slot = st.window.borrow().clone();
        let Some(win) = win_slot.as_ref() else {
            // No window to show the confirmation on: the response
            // closure would never run, so put the button back up
            // right here instead of leaving it dead for the page's
            // lifetime.
            b.set_sensitive(true);
            return;
        };
        alert.present(Some(win));
        if crate::qa_hook("T2CENTER_TEST_APPLY").is_ok() {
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
    });
    row.add_suffix(&btn);
    row
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let sub = gtk::Label::builder()
        .label(tr("gpu-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

// live status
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

// repair
    let actions = adw::PreferencesGroup::builder()
        .title(tr("gpu-actions-group"))
        .description(tr("gpu-actions-group-body"))
        .build();
    actions.add(&repair_row(state));
    outer.append(&actions);

    outer.upcast()
}
