//! Settings dialog (AdwPreferencesDialog, 1.5): theme, language, accent color.
use crate::app::AppState;
use crate::ui::info;
use adw::prelude::*;
use gtk::gdk;
use crate::i18n::tr;
use std::rc::Rc;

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
    crate::theme::apply_scheme(&cfg);
    crate::theme::apply_accent(&cfg);
    if crate::i18n::detect_language(&cfg.language) != rust_i18n::locale().to_string() {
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

    // ---------- Appearance page ----------
    let page = adw::PreferencesPage::new();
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
    group.add(&theme_row);
    group.add(&adw::ActionRow::builder()
        .title(tr("language"))
        .subtitle(tr("language-caption"))
        .build());

    let lang_row = adw::ComboRow::new();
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
    page.add(&group);

    // ---------- Accent group ----------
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
    reset_row.add_suffix(&info::info_button("accent-reset-caption", false));
    reset_row.add_suffix(&reset_btn);
    accent_group.add(&reset_row);
    accent_group.add(&info::caption("accent-caption"));
    page.add(&accent_group);

    dlg.add(&page);
    dlg
}
