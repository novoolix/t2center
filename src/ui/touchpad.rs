//! M3: Touchpad module — pure gsettings (org.gnome.desktop.peripherals.touchpad),
//! no root. Changes apply instantly; every control has a caption + info popover.
use crate::app::AppState;
use crate::i18n::tr;
use crate::ui::info;
use adw::prelude::*;
use gtk::gio;
use std::rc::Rc;

const TP: &str = "org.gnome.desktop.peripherals.touchpad";

/// Detect an internal trackpad via /sys/class/input device names.
pub fn touchpad_present() -> bool {
    let Ok(rd) = std::fs::read_dir("/sys/class/input") else {
        return false;
    };
    for e in rd.flatten() {
        let name_path = e.path().join("device").join("name");
        if let Ok(name) = std::fs::read_to_string(&name_path) {
            let n = name.to_lowercase();
            if (n.contains("trackpad") || n.contains("touch pad") || n.contains("touchpad"))
                && !n.contains("touch bar")
            {
                return true;
            }
        }
    }
    false
}

fn settings() -> Option<gio::Settings> {
    // Settings::new panics on unknown schemas -> look the schema up first.
    let found = gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup(TP, true))
        .is_some();
    found.then(|| gio::Settings::new(TP))
}

/// Row: title + caption subtitle + info popover, control as suffix.
fn row_with_info(title_key: &str, caption_key: &str, body_key: &str, suffix: &impl IsA<gtk::Widget>) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(tr(title_key))
        .subtitle(tr(caption_key))
        .build();
    row.add_suffix(&info::info_button(body_key, false));
    suffix.set_valign(gtk::Align::Center);
    row.add_suffix(suffix);
    row
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let sub = gtk::Label::builder()
        .label(tr("tp-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

    if !touchpad_present() {
        let sp = adw::StatusPage::builder()
            .title(tr("tp-missing"))
            .description(tr("tp-missing-body"))
            .icon_name("input-touchpad-symbolic")
            .vexpand(true)
            .build();
        outer.append(&sp);
        return outer.upcast();
    }

    let Some(st) = settings() else {
        let sp = adw::StatusPage::builder()
            .title(tr("tp-nowrite"))
            .icon_name("dialog-warning-symbolic")
            .vexpand(true)
            .build();
        outer.append(&sp);
        return outer.upcast();
    };

    let st_for_reset = st.clone();
    // user report 01.12: the "defaults" button reset gsettings but the
    // sliders/switches kept showing the old positions (values only correct
    // after an app restart). The reset now snaps every widget; this flag
    // suppresses the write-back handlers while we sync widgets from conf,
    // so snapping cannot toast-spam or write stale values back.
    let sync = Rc::new(std::cell::Cell::new(false));

    // ---------- pointer speed ----------
    let speed_group = adw::PreferencesGroup::builder()
        .title(tr("tp-speed-group"))
        .description(tr("tp-speed-group-body"))
        .build();
    let speed = gtk::Scale::builder()
        .orientation(gtk::Orientation::Horizontal)
        .digits(1)
        .build();
    speed.set_range(-1.0, 1.0);
    speed.set_value(st.double("speed"));
    speed.set_hexpand(true);
    speed.set_size_request(220, -1);
    // always-visible readout: "slow <-o-> fast" plus percent offset
    let speed_val = gtk::Label::builder()
        .label(format!("{:+.0} %", st.double("speed") * 100.0))
        .build();
    speed_val.add_css_class("t2-slider-value");
    speed_val.set_width_chars(6);
    speed_val.set_xalign(1.0);
    {
        let sv = speed_val.clone();
        speed.connect_value_changed(move |s| {
            sv.set_text(&format!("{:+.0} %", s.value() * 100.0));
        });
    }
    let (speed_info_btn, speed_pop) = info::info_button_ex("tp-speed-body", false);
    let speed_row = {
        let r = adw::ActionRow::builder()
            .title(tr("tp-speed"))
            .subtitle(tr("tp-speed-caption"))
            .build();
        r.add_suffix(&speed_info_btn);
        r.add_suffix(&speed_val);
        speed.set_valign(gtk::Align::Center);
        r.add_suffix(&speed);
        r
    };
    if crate::qa_hook("T2CENTER_TEST_OPEN_POPOVER").is_ok() {
        let w_ref = speed_row.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(2500), move || {
            // bring the window on top first; Wayland only maps grabbing
            // popups for the topmost window (QA hook only).
            if let Some(root) = w_ref.root() {
                if let Some(win) = root.downcast_ref::<adw::Window>() {
                    win.present();
                }
            }
            speed_pop.popup();
        });
    }
    let st1 = st.clone();
    let stt = state.clone();
    let sync_sp = sync.clone();
    speed.connect_value_changed(move |s| {
        // during a programmatic snap (defaults button) do not write back
        if sync_sp.get() {
            return;
        }
        let _ = st1.set_double("speed", s.value());
        stt.toast(&tr("tp-applied"));
    });
    speed_group.add(&speed_row);
    outer.append(&speed_group);

    // ---------- acceleration profile ----------
    let profile_group = adw::PreferencesGroup::builder()
        .title(tr("tp-profile-group"))
        .description(tr("tp-profile-group-body"))
        .build();
    let profile = adw::ComboRow::builder()
        .title(tr("tp-profile"))
        .subtitle(tr("tp-profile-caption"))
        .build();
    // gsettings enum order: default, flat, adaptive
    profile.set_model(Some(&gtk::StringList::new(&[
        tr("tp-profile-default").as_str(),
        tr("tp-profile-flat").as_str(),
        tr("tp-profile-adaptive").as_str(),
    ])));
    profile.set_selected(match st.string("accel-profile").as_str() {
        "flat" => 1,
        "adaptive" => 2,
        _ => 0,
    });
    profile.add_suffix(&info::info_button("tp-profile-body", false));
    let st2 = st.clone();
    let stt2 = state.clone();
    let sync_pr = sync.clone();
    profile.connect_selected_notify(move |c| {
        if sync_pr.get() {
            return;
        }
        let v = match c.selected() {
            1 => "flat",
            2 => "adaptive",
            _ => "default",
        };
        let _ = st2.set_string("accel-profile", v);
        stt2.toast(&tr("tp-applied"));
    });
    profile_group.add(&profile);
    outer.append(&profile_group);

    // ---------- toggles ----------
    let toggles = adw::PreferencesGroup::builder()
        .title(tr("tp-toggles-group"))
        .description(tr("tp-toggles-group-body"))
        .build();

    let natural = gtk::Switch::new();
    natural.set_active(st.boolean("natural-scroll"));
    let stn = st.clone();
    let stt3 = state.clone();
    let sync_ns = sync.clone();
    natural.connect_active_notify(move |s| {
        if sync_ns.get() {
            return;
        }
        let _ = stn.set_boolean("natural-scroll", s.is_active());
        stt3.toast(&tr("tp-applied"));
    });
    toggles.add(&row_with_info("tp-natural", "tp-natural-caption", "tp-natural-body", &natural));

    let tapping = gtk::Switch::new();
    tapping.set_active(st.boolean("tap-to-click"));
    let stp = st.clone();
    let stt4 = state.clone();
    let sync_tp = sync.clone();
    tapping.connect_active_notify(move |s| {
        if sync_tp.get() {
            return;
        }
        let _ = stp.set_boolean("tap-to-click", s.is_active());
        stt4.toast(&tr("tp-applied"));
    });
    toggles.add(&row_with_info("tp-tapping", "tp-tapping-caption", "tp-tapping-body", &tapping));

    let dwt = gtk::Switch::new();
    dwt.set_active(st.boolean("disable-while-typing"));
    let std = st.clone();
    let stt5 = state.clone();
    let sync_dw = sync.clone();
    dwt.connect_active_notify(move |s| {
        if sync_dw.get() {
            return;
        }
        let _ = std.set_boolean("disable-while-typing", s.is_active());
        stt5.toast(&tr("tp-applied"));
    });
    toggles.add(&row_with_info("tp-dwt", "tp-dwt-caption", "tp-dwt-body", &dwt));

    outer.append(&toggles);

    // ---------- defaults ----------
    let defaults_group = adw::PreferencesGroup::new();
    let def_row = adw::ActionRow::builder()
        .title(tr("tp-defaults"))
        .subtitle(tr("tp-defaults-caption"))
        .build();
    let def_btn = gtk::Button::builder()
        .label(tr("tp-defaults-btn"))
        .valign(gtk::Align::Center)
        .build();
    let stt6 = state.clone();
    let sync_rst = sync.clone();
    def_btn.connect_clicked(move |_| {
        st_for_reset.reset("speed");
        st_for_reset.reset("accel-profile");
        st_for_reset.reset("natural-scroll");
        st_for_reset.reset("tap-to-click");
        st_for_reset.reset("disable-while-typing");
        // user report 01.12: snap the visible controls to the freshly
        // reset gsettings values so the user SEES the defaults loaded
        // (read-back after reset = schema defaults; the sync flag keeps
        // the write-back handlers from re-writing or toast-spamming).
        sync_rst.set(true);
        speed.set_value(st_for_reset.double("speed"));
        speed_val.set_text(&format!("{:+.0} %", st_for_reset.double("speed") * 100.0));
        profile.set_selected(match st_for_reset.string("accel-profile").as_str() {
            "flat" => 1,
            "adaptive" => 2,
            _ => 0,
        });
        natural.set_active(st_for_reset.boolean("natural-scroll"));
        tapping.set_active(st_for_reset.boolean("tap-to-click"));
        dwt.set_active(st_for_reset.boolean("disable-while-typing"));
        sync_rst.set(false);
        stt6.toast(&tr("tp-defaults-applied"));
    });
    def_row.add_suffix(&info::info_button("tp-defaults-body", false));
    def_row.add_suffix(&def_btn);
    defaults_group.add(&def_row);
    outer.append(&defaults_group);

    // QA hook: press the Reset button a moment after show to prove the
    // apply -> gsettings write -> toast path end to end (env-only).
    if crate::qa_hook("T2CENTER_TEST_APPLY").as_deref() == Ok("touchpad") {
        let btn = def_btn.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
            btn.emit_clicked();
        });
    }

    outer.upcast()
}
