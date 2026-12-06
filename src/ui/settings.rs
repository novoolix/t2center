//! Settings dialog (AdwPreferencesDialog, 1.5): theme, language, accent color.
use crate::app::AppState;
use crate::ui::info;
use adw::prelude::*;
use gtk::gdk;
use crate::i18n::tr;
use gtk::glib;
use std::rc::Rc;

/// File name suggestion for the report save dialog: stamp with local
/// time so multiple reports from one machine stay distinguishable.
fn report_file_name() -> String {
    match glib::DateTime::now_local() {
        Ok(dt) => match dt.format("%Y%m%d-%H%M") {
            Ok(st) => format!("t2center-report-{st}.txt"),
            Err(_) => "t2center-report.txt".to_string(),
        },
        Err(_) => "t2center-report.txt".to_string(),
    }
}

/// Accent swatches offered in Settings. Name key is i18n-safe (color words kept).
pub const ACCENT_PRESETS: [(&str, &str); 7] = [
    ("GNOME Blue", "#3584e4"),
    ("Red", "#e01b24"),
    ("Orange", "#ff7800"),
    ("Green", "#3a944a"),
    ("Teal", "#2190a4"),
    ("Purple", "#9141ac"),
    ("Pink", "#d56199"),
];

pub const LANGUAGES: [(&str, &str); 17] = [
    ("", "language-system"),
    ("en", "English"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("pt", "Português"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("tr", "Türkçe"),
    ("hi", "हिन्दी"),
    ("ar", "العربية"),
    ("zh", "中文"),
    ("ko", "한국어"),
    ("ja", "日本語"),
];

fn apply_and_save(state: &Rc<AppState>, save: impl FnOnce(&mut crate::config::AppConfig)) {
    {
        let mut cfg = state.config.borrow_mut();
        save(&mut cfg);
        let _ = cfg.save();
    }
    let cfg = state.config.borrow();
    crate::diag::set_level(crate::diag::level_from_str(&cfg.log_level));
    crate::theme::apply_scheme(&cfg);
    crate::theme::apply_accent(&cfg);
    let fahr = crate::units::fahrenheit_from_cfg(&cfg.temp_unit);
    let unit_changed = fahr != crate::units::fahrenheit();
    crate::units::set_fahrenheit(fahr);
    // a unit change relabels axis units and chart value units, which are
    // written once per tile build: rebuild so they match the new unit
    if unit_changed
        || crate::i18n::detect_language(&cfg.language) != rust_i18n::locale().to_string()
    {
        drop(cfg);
        state.rebuild_ui();
    }
}

/// CSS for all swatch classes, installed once per display.
fn install_swatch_css() {
    use std::cell::OnceCell;
    thread_local! { static DONE: OnceCell<()> = const { OnceCell::new() }; }
    DONE.with(|d| {
        d.set(()).ok();
    });
// guard: only first call installs
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let mut css = String::new();
        for (_, hex) in ACCENT_PRESETS {
            css.push_str(&format!(
                "button.t2-sw-{} {{ background-color: {hex}; }}\n",
                hex.trim_start_matches('#')
            ));
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&css);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_SETTINGS,
            );
        }
    });
}

fn swatch_button(state: &Rc<AppState>, hex: &str) -> gtk::Button {
    install_swatch_css();
    let btn = gtk::Button::new();
    btn.add_css_class("t2-swatch");
    btn.add_css_class(&format!("t2-sw-{}", hex.trim_start_matches('#')));
    let hex = hex.to_string();
    let st = state.clone();
    btn.connect_clicked(move |_| {
        apply_and_save(&st, |cfg| cfg.accent = hex.clone());
        toast_accent(&st);
    });
    btn
}

fn toast_accent(state: &Rc<AppState>) {
    state.toast(&tr("accent-applied"));
}

pub fn build(state: &Rc<AppState>) -> adw::PreferencesDialog {
    let dlg = adw::PreferencesDialog::new();
    dlg.set_search_enabled(false);

// Appearance page
    let page = adw::PreferencesPage::new();
    page.set_name(Some("appearance"));
    page.set_visible(true);
    page.set_title(&tr("appearance"));
    page.set_icon_name(Some("preferences-desktop-appearance-symbolic"));

    let group = adw::PreferencesGroup::new();
    group.set_title(&tr("theme"));

    let theme_row = adw::ComboRow::new();
    theme_row.set_title(&tr("theme"));
    theme_row.set_subtitle(&tr("theme-caption"));
    let theme_txt = [tr("theme-auto"), tr("theme-light"), tr("theme-dark")];
    let themes = gtk::StringList::new(&theme_txt.iter().map(String::as_str).collect::<Vec<_>>());
    theme_row.set_model(Some(&themes));
    theme_row.set_selected(match state.config.borrow().theme.as_str() {
        "light" => 1,
        "dark" => 2,
        _ => 0,
    });
    {
        let st = state.clone();
        theme_row.connect_selected_notify(move |row| {
            let name = match row.selected() { 1 => "light", 2 => "dark", _ => "auto" };
            apply_and_save(&st, move |cfg| cfg.theme = name.to_string());
        });
    }
    theme_row.add_suffix(&info::info_button("theme-body", false));
    group.add(&theme_row);

    let lang_row = adw::ComboRow::new();
    lang_row.set_title(&tr("language"));
    lang_row.set_subtitle(&tr("language-caption"));
    let names: Vec<String> = LANGUAGES
        .iter()
        .map(|(_, n)| if n.starts_with("language-") { tr(n).to_string() } else { n.to_string() })
        .collect();
    lang_row.set_model(Some(&gtk::StringList::new(
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    )));
    let cur = state.config.borrow().language.clone();
    lang_row.set_selected(
        LANGUAGES
            .iter()
            .position(|(code, _)| *code == cur)
            .unwrap_or(0) as u32,
    );
    {
        let st = state.clone();
        lang_row.connect_selected_notify(move |row| {
            let idx = row.selected() as usize;
            let code = LANGUAGES.get(idx).map(|(c, _)| *c).unwrap_or("");
            apply_and_save(&st, move |cfg| cfg.language = code.to_string());
        });
    }
    lang_row.add_suffix(&info::info_button("language-body", false));
    group.add(&lang_row);

    let temp_row = adw::ComboRow::new();
    temp_row.set_title(&tr("temp-unit"));
    temp_row.set_subtitle(&tr("temp-unit-caption"));
    let temp_txt = [tr("temp-unit-c"), tr("temp-unit-f")];
    temp_row.set_model(Some(&gtk::StringList::new(
        &temp_txt.iter().map(String::as_str).collect::<Vec<_>>(),
    )));
    temp_row.set_selected(if crate::units::fahrenheit_from_cfg(&state.config.borrow().temp_unit) {
        1
    } else {
        0
    });
    {
        let st = state.clone();
        temp_row.connect_selected_notify(move |row| {
            let name = if row.selected() == 1 { "f" } else { "c" };
            apply_and_save(&st, move |cfg| cfg.temp_unit = name.to_string());
        });
    }
    temp_row.add_suffix(&info::info_button("temp-unit-body", false));
    group.add(&temp_row);
    page.add(&group);

// Accent group
    let accent_group = adw::PreferencesGroup::new();
    accent_group.set_title(&tr("accent"));
    accent_group.set_description(Some(&tr("accent-caption")));

// Swatch flow (FlowBox; AdwWrapBox would need 1.6)
    let flow = gtk::FlowBox::new();
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_max_children_per_line(10);
    flow.set_column_spacing(8);
    flow.set_row_spacing(8);
    for (_, hex) in ACCENT_PRESETS {
        let child = gtk::FlowBoxChild::new();
        child.set_child(Some(&swatch_button(state, hex)));
        flow.append(&child);
    }
// Custom color via GtkColorDialog (portal-safe, native).
    let custom = gtk::Button::builder()
        .label(tr("accent-custom"))
        .css_classes(["flat"])
        .build();
    {
        let st = state.clone();
        custom.connect_clicked(move |_| {
            let dlg2 = gtk::ColorDialog::new();
            let win = st.window.borrow().clone();
            let initial = st.config.borrow().accent.clone();
            let rgba = crate::theme::parse_hex(&initial).map(|(r, g, b)| {
                gdk::RGBA::new(r as f32, g as f32, b as f32, 1.0)
            });
            let st2 = st.clone();
            dlg2.choose_rgba(win.as_ref(), rgba.as_ref(), None::<&gtk::gio::Cancellable>, move |res| {
                let st = st2;
                if let Ok(c) = res {
                    let hex = format!(
                        "#{:02x}{:02x}{:02x}",
                        (c.red() * 255.0).round() as u8,
                        (c.green() * 255.0).round() as u8,
                        (c.blue() * 255.0).round() as u8
                    );
                    apply_and_save(&st, move |cfg| cfg.accent = hex);
                    toast_accent(&st);
                }
            });
        });
    }
    let custom_child = gtk::FlowBoxChild::new();
    custom_child.set_child(Some(&custom));
    flow.append(&custom_child);
    accent_group.add(&flow);

// Reset button row with inline caption + info popover (UI rule 3).
    let reset_row = adw::ActionRow::builder()
        .title(tr("accent-reset"))
        .subtitle(tr("accent-reset-caption"))
        .build();
    let reset_btn = gtk::Button::builder()
        .label(tr("accent-reset"))
        .valign(gtk::Align::Center)
        .build();
    {
        let st = state.clone();
        reset_btn.connect_clicked(move |_| {
            apply_and_save(&st, |cfg| cfg.accent = String::new());
            toast_accent(&st);
        });
    }
    reset_row.add_suffix(&reset_btn);
    reset_row.add_suffix(&info::info_button("accent-reset-caption", false));
    accent_group.add(&reset_row);
    accent_group.add(&info::caption("accent-caption"));
    page.add(&accent_group);

    dlg.add(&page);

// Diagnostics page (user-reportable app errors)
    let dpage = adw::PreferencesPage::new();
    dpage.set_visible(true);
    dpage.set_name(Some("diagnostics"));
    dpage.set_title(&tr("diag-page"));
    dpage.set_icon_name(Some("dialog-information-symbolic"));

    let dgroup = adw::PreferencesGroup::new();
    dgroup.set_title(&tr("diag-logging"));
    dgroup.set_description(Some(&tr("diag-logging-caption")));

    let lvl_row = adw::ComboRow::new();
    lvl_row.set_title(&tr("diag-level"));
    lvl_row.set_subtitle(&tr("diag-level-caption"));
    let lvl_txt = [tr("diag-level-off"), tr("diag-level-errors"), tr("diag-level-verbose")];
    lvl_row.set_model(Some(&gtk::StringList::new(
        &lvl_txt.iter().map(String::as_str).collect::<Vec<_>>(),
    )));
    lvl_row.set_selected(match state.config.borrow().log_level.as_str() {
        "off" => 0,
        "verbose" => 2,
        _ => 1,
    });
    {
        let st = state.clone();
        lvl_row.connect_selected_notify(move |row| {
            let name = match row.selected() { 0 => "off", 2 => "verbose", _ => "errors" };
            apply_and_save(&st, move |cfg| cfg.log_level = name.to_string());
        });
    }
    lvl_row.add_suffix(&info::info_button("diag-level-body", false));
    dgroup.add(&lvl_row);

    let rep_row = adw::ActionRow::builder()
        .title(tr("diag-report"))
        .subtitle(tr("diag-report-caption"))
        .build();
    let rep_btn = gtk::Button::builder().label(tr("diag-report-btn")).valign(gtk::Align::Center).build();
    rep_btn.add_css_class("suggested-action");
    {
        let st = state.clone();
        rep_btn.connect_clicked(move |btn| {
            let text = crate::diag::build_report();
            crate::diag::clipboard_copy(btn, &text);
            st.toast(&tr("diag-report-copied"));
        });
    }
// save to a file the user picks: a toast naming a fixed path is gone
// before it can be read, and a hidden path is useless in a bug report.
    let save_btn = gtk::Button::builder().label(tr("diag-report-save-btn")).valign(gtk::Align::Center).build();
    {
        let st = state.clone();
        save_btn.connect_clicked(move |btn| {
            let text = crate::diag::build_report();
            let dlg = gtk::FileDialog::new();
            dlg.set_title(&tr("diag-report-save-btn"));
            dlg.set_initial_name(Some(&report_file_name()));
            dlg.set_modal(true);
            let parent = btn.root().and_downcast::<gtk::Window>();
            let st2 = st.clone();
            dlg.save(parent.as_ref(), gtk::gio::Cancellable::NONE, move |res| match res {
                Ok(f) => {
                    let path = f.path().unwrap_or_default();
                    if std::fs::write(&path, &text).is_ok() {
                        st2.toast(&format!("{} · {}", tr("diag-report-saved"), path.display()));
                    } else {
                        st2.toast(&tr("diag-report-save-failed"));
                    }
                }
                Err(_) => {}
            });
        });
    }
    rep_row.add_suffix(&rep_btn);
    rep_row.add_suffix(&save_btn);
    rep_row.add_suffix(&info::info_button("diag-report-body", false));
    dgroup.add(&rep_row);

// one-click path from "the log I just made" to the bug form: the report
// is already on the clipboard when the browser tab opens. xdg-open only
// hands off; waiting on it froze the UI before (see the About-page
// launcher), so this is spawn-only with a logged failure.
    let issue_row = adw::ActionRow::builder()
        .title(tr("diag-issue"))
        .subtitle(tr("diag-issue-caption"))
        .build();
    let issue_btn = gtk::Button::builder().label(tr("diag-issue-btn")).valign(gtk::Align::Center).build();
    issue_btn.connect_clicked(|_| {
        // absolute path, not PATH lookup: a planted earlier entry could
        // shadow a bare xdg-open (same discipline as diag-open below)
        let ok = std::process::Command::new("/usr/bin/xdg-open")
            .arg(format!("{}/issues/new?template=bug_report.yml", crate::update::REPO))
            .stdin(std::process::Stdio::null())
            .spawn()
            .is_ok();
        if !ok {
            crate::diag::log_error("issue opener: xdg-open could not start");
        }
    });
    issue_row.add_suffix(&issue_btn);
    issue_row.add_suffix(&info::info_button("diag-issue-body", false));
    dgroup.add(&issue_row);

    let log_row = adw::ActionRow::builder()
        .title(tr("diag-logfile"))
        .subtitle(crate::diag::log_path().display().to_string())
        .build();
    let open_btn = gtk::Button::builder().label(tr("diag-open")).valign(gtk::Align::Center).build();
    open_btn.connect_clicked(move |_| {
        let p = crate::diag::log_path();
// absolute binary, same PATH-hijack discipline as the helpers.
// xdg-open only ever receives a path we built ourselves, but a PATH
// lookup could be shadowed by a planted earlier entry.
        let _ = std::process::Command::new("/usr/bin/xdg-open").arg(&p).spawn();
    });
    log_row.add_suffix(&open_btn);
    log_row.add_suffix(&info::info_button("diag-logfile-body", false));
    dgroup.add(&log_row);

    dpage.add(&dgroup);
    dlg.add(&dpage);

// About page (author, license, repo, updates)
    let apage = adw::PreferencesPage::new();
    apage.set_visible(true);
    apage.set_name(Some("about"));
    apage.set_title(&tr("about-page"));
    apage.set_icon_name(Some("help-about-symbolic"));

    let ugroup = adw::PreferencesGroup::new();
    ugroup.set_title(&tr("update-group"));

    let usw_row = adw::ActionRow::builder()
        .title(tr("update-on-start"))
        .subtitle(tr("update-on-start-body"))
        .build();
    let usw = gtk::Switch::builder().active(state.config.borrow().update_on_start).valign(gtk::Align::Center).build();
    {
        let st = state.clone();
        usw.connect_state_set(move |_sw, on| {
            let st2 = st.clone();
            apply_and_save(&st, move |cfg| cfg.update_on_start = on);
            if on {
                crate::app::spawn_update_check(st2, false);
            }
            glib::Propagation::Proceed
        });
    }
    usw_row.add_suffix(&usw);
    usw_row.add_suffix(&info::info_button("update-on-start-more", false));
    ugroup.add(&usw_row);

    let uc_row = adw::ActionRow::builder()
        .title(tr("update-check"))
        .subtitle(crate::update::current())
        .build();
    let uc_btn = gtk::Button::builder().label(tr("update-check-btn")).valign(gtk::Align::Center).build();
    {
        let st = state.clone();
        uc_btn.connect_clicked(move |_| crate::app::spawn_update_check(st.clone(), true));
    }
    uc_row.add_suffix(&uc_btn);
    uc_row.add_suffix(&info::info_button("update-check-body", false));
    ugroup.add(&uc_row);
    apage.add(&ugroup);

    let agroup = adw::PreferencesGroup::new();
    agroup.set_title(&tr("about-group"));
// one in-flight xdg-open per About page: a new click destroys
// the old poll timer and reaps the old launcher instead of stacking
// children+timers until each 2-min cap expires.
    let xdg_slot: std::rc::Rc<std::cell::RefCell<
        Option<(gtk::glib::SourceId,
                std::rc::Rc<std::cell::Cell<Option<std::process::Child>>>)>,
    >> = std::rc::Rc::new(std::cell::RefCell::new(None));
    let open_url = |url: &'static str| -> gtk::Button {
        let st_open = state.clone();
        let slot = xdg_slot.clone();
// clone the About group (GObject weak anchor) per button
        let ag_about = agroup.clone();
        let b = gtk::Button::builder().label(tr("about-open")).valign(gtk::Align::Center).build();
        b.connect_clicked(move |_| {
// absolute path + a failed spawn must not be silent
// a spawn that SUCCEEDS but exits non-zero no
// handler for the URL was still silent. status waits: xdg-open
// returns after handing off, so this never blocks the UI thread
// beyond the handoff.
// status BLOCKS the GTK main thread until the
// child exits: true hand-off only for DES handlers; browser or
// terminal handlers keep xdg-open alive and froze the whole UI.
// spawn + a non-blocking reap: failure only if the SPAWN itself
// fails; a slow handler must never freeze the page.
// teardown of the PREVIOUS in-flight launch.
// the "SourceId::destroy is not
// available" claim below was wrong: glib's SourceId::remove
// is used right here in audio.rs:514. Destroy the old timer
// EXPLICITLY instead of waiting for its next cooperative check.
// The launcher child is only a starter: killing it never closes
// the browser/terminal window it opened.
            if let Some((prev_id, prev_rx)) = slot.borrow_mut().take() {
                let _ = prev_id.remove(); // hard-cancel, no idle poll
                if let Some(mut c) = prev_rx.take() {
// wait BLOCKS the GTK thread, never block.
// kill could terminate a browser/
// terminal window the user is actively using handlers
// that exec the app in-place. Reap-if-already-dead only
// a still-running launcher is dropped and the ignored
// SIGCHLD reaps it whenever it exits on its own.
                    let _ = c.try_wait();
                }
            }
            match std::process::Command::new("/usr/bin/xdg-open").arg(url).spawn() {
                Ok(child) => {
                    let rx = std::rc::Rc::new(std::cell::Cell::new(Some(child)));
// bound the poll at ~2 min. std leaves SIGCHLD
// ignored, so an unreaped exited child cannot zombie
// NO kill is needed any more a handler the user still
// uses must not be executed away.
                    let polls = std::rc::Rc::new(std::cell::Cell::new(0u32));
                    let slot2 = slot.clone();
// closing the About dialog while a
// slow handler kept xdg-open alive left this timer
// polling a detached page for the full 2-min budget.
// slot_weak could never detect it the timer itself holds
// slot strong, so the anchor is the About group's GObject
// weak ref: it finalizes with the dialog. upgrade=None
// => page gone => Break now, not on budget exhaustion.
                    let group_weak = ag_about.downgrade();
                    let rx2 = rx.clone();
                    let to = gtk::glib::timeout_add_local(
                        std::time::Duration::from_millis(500),
                        move || {
// superseded by a newer click? stop quietly.
// distinguish "slot emptied" dialog
// torn down / no owner from "slot holds another
// run": both stop, but the comment documents why
// the teardown case must not idle on budget.
                            if group_weak.upgrade().is_none() {
                                return gtk::glib::ControlFlow::Break;
                            }
                            let mine = slot2
                                .borrow()
                                .as_ref()
                                .map(|(_, r)| std::rc::Rc::ptr_eq(r, &rx2))
                                .unwrap_or(false);
                            if !mine {
                                return gtk::glib::ControlFlow::Break;
                            }
                            let done = polls.get() >= 240;
                            polls.set(polls.get() + 1);
                            let mut keep = gtk::glib::ControlFlow::Continue;
                            if done {
                                keep = gtk::glib::ControlFlow::Break;
                                rx2.take();
                            } else if let Some(mut c) = rx2.take() {
                                match c.try_wait() {
                                    Ok(Some(_st)) => keep = gtk::glib::ControlFlow::Break,
                                    _ => rx2.set(Some(c)),
                                }
                            } else {
                                keep = gtk::glib::ControlFlow::Break;
                            }
                            if keep == gtk::glib::ControlFlow::Break {
// clear the slot when it still points at US
                                let cur = slot2.borrow_mut().take();
                                if let Some((id, r)) = cur {
                                    if !std::rc::Rc::ptr_eq(&r, &rx2) {
                                        *slot2.borrow_mut() = Some((id, r));
                                    }
                                }
                            }
                            keep
                        },
                    );
                    *slot.borrow_mut() = Some((to, rx));
                }
                Err(_) => st_open.toast(&tr("about-open-failed")),
            }
        });
        b
    };
    let a_ver = adw::ActionRow::builder().title(tr("about-version")).subtitle(crate::update::current()).build();
    agroup.add(&a_ver);
    let a_auth = adw::ActionRow::builder().title(tr("about-author")).subtitle("novoolix").build();
    a_auth.add_suffix(&open_url(crate::update::AUTHOR_URL));
    agroup.add(&a_auth);
    let a_lic = adw::ActionRow::builder().title(tr("about-license")).subtitle("MIT").build();
    agroup.add(&a_lic);
    let a_repo = adw::ActionRow::builder().title(tr("about-repo")).subtitle(crate::update::REPO).build();
    a_repo.add_suffix(&open_url(crate::update::REPO));
    agroup.add(&a_repo);
    let a_dl = adw::ActionRow::builder().title(tr("about-downloads")).subtitle(crate::update::RELEASES_URL).build();
    a_dl.add_suffix(&open_url(crate::update::RELEASES_URL));
    agroup.add(&a_dl);
    apage.add(&agroup);

    dlg.add(&apage);
    dlg
}
