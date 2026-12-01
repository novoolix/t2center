//! Theme + accent-color handling.
//! Accent is applied by re-defining libadwaita's *named colors*
//! (@accent_bg_color, @accent_color, @accent_fg_color) through an
//! app-priority GtkCssProvider. GTK 4.14 has no var()/--css-variable support
//! (parser errors); libadwaita 1.5 itself is built entirely on
//! @define-color/@name, so overriding the named colors propagates into
//! switches, sliders, suggested-action buttons and focus rings — in light AND
//! dark (libadwaita re-defines them per scheme).
use crate::config::AppConfig;
use gtk::gdk;

/// Relative luminance of an sRGB color (0..1).
pub fn luminance(r: f64, g: f64, b: f64) -> f64 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Parse "#rrggbb" to (r,g,b) in 0..1.
pub fn parse_hex(hex: &str) -> Option<(f64, f64, f64)> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 || !h.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some((
        ((v >> 16) & 0xFF) as f64 / 255.0,
        ((v >> 8) & 0xFF) as f64 / 255.0,
        (v & 0xFF) as f64 / 255.0,
    ))
}

/// CSS overriding libadwaita's accent named colors. Empty string = default.
pub fn accent_css(hex: &str) -> String {
    let Some((r, g, b)) = parse_hex(hex) else {
        return String::new();
    };
    // Contrast text color for accent-background widgets.
    let fg = if luminance(r, g, b) > 0.55 {
        "#242424"
    } else {
        "#ffffff"
    };
    let h = hex.trim().to_ascii_lowercase();
    let h = if h.starts_with('#') {
        h
    } else {
        format!("#{h}")
    };
    format!(
        "@define-color accent_bg_color {h};
@define-color accent_color {h};
@define-color accent_fg_color {fg};
"
    )
}

/// Apply light/dark/auto to the libadwaita style manager.
pub fn apply_scheme(cfg: &AppConfig) {
    let mgr = adw::StyleManager::default();
    let scheme = match cfg.theme.as_str() {
        "light" => adw::ColorScheme::ForceLight,
        "dark" => adw::ColorScheme::ForceDark,
        _ => adw::ColorScheme::Default,
    };
    mgr.set_color_scheme(scheme);
}

/// Install/replace the app-wide accent CSS provider.
pub fn apply_accent(cfg: &AppConfig) {
    // v0.8.5 user report, Settings -> accent reset
    // did nothing. Every call STACKED a new CssProvider on the display and
    // never removed the previous one, so the previous accent's
    // @define-color block stayed registered at APPLICATION priority; an
    // empty (default) re-apply added an empty provider that could not undo
    // the stale one — reset was structurally impossible, and every accent
    // click leaked a provider for the process lifetime. One provider now:
    // registered once, CSS replaced in place on every apply.
    thread_local! {
        static PROVIDER: std::cell::RefCell<Option<gtk::CssProvider>> =
            const { std::cell::RefCell::new(None) };
    }
    // documented invariant, now asserted: the slot
    // thread-local but the registration is DISPLAY-wide — a second thread
    // calling this would stack a second provider and resurrect the v0.8.5
    // leak. Every call site is GTK signal code (main thread); the assert
    // makes any future off-thread call fail loudly in debug instead.
    // release sets debug-assertions=false, so
    // debug-only assert compiled the invariant away — an off-thread call in
    // production would silently stack a second provider (the v0.8.5 leak).
    // Hard runtime guard instead: bail out (accent just does not re-apply).
    if !gtk::glib::MainContext::default().is_owner() {
        eprintln!("t2center: apply_accent called off the GTK main thread — skipped");
        return;
    }
    // hard guard above already returns off-thread
    // so a debug_assert! of the same predicate was dead code — removed;
    // the runtime bail is the single authoritative check.
    // pub fn must not panic on a headless/early
    // call — bail like the off-thread guard above (accent just stays).
    let display = match gdk::Display::default() {
        Some(d) => d,
        None => {
            eprintln!("t2center: apply_accent without a GDK display — skipped");
            return;
        }
    };
    PROVIDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(p) = slot.as_ref() {
            // replace the CSS of the ALREADY registered provider: empty CSS
            // removes every rule it contributed, so libadwaita's own accent
            // definitions show through again = true reset.
            let css = accent_css(&cfg.accent);
            p.load_from_string(if css.is_empty() { "/* default */" } else { &css });
            return;
        }
        let provider = gtk::CssProvider::new();
        let css = accent_css(&cfg.accent);
        provider.load_from_string(if css.is_empty() { "/* default */" } else { &css });
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        *slot = Some(provider);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hex_works() {
        assert_eq!(parse_hex("#3584e4"), Some((0x35 as f64 / 255.0, 0x84 as f64 / 255.0, 0xe4 as f64 / 255.0)));
        assert_eq!(parse_hex("ff8800"), Some((1.0, 0x88 as f64 / 255.0, 0.0)));
        assert_eq!(parse_hex("bad"), None);
        assert_eq!(parse_hex("#gggggg"), None);
        assert_eq!(parse_hex(""), None);
    }

    #[test]
    fn accent_css_empty_for_default() {
        assert_eq!(accent_css(""), "");
        assert_eq!(accent_css("not-a-color"), "");
    }

    #[test]
    fn accent_css_dark_text_on_light_accent() {
        let css = accent_css("#ffee00"); // bright yellow
        assert!(css.contains("@define-color accent_fg_color #242424"));
        let css = accent_css("#3584e4"); // gnome blue
        assert!(css.contains("@define-color accent_fg_color #ffffff"));
        assert!(css.contains("@define-color accent_bg_color #3584e4"));
    }

    #[test]
    fn luminance_extremes() {
        assert!((luminance(0.0, 0.0, 0.0) - 0.0).abs() < 1e-9);
        assert!((luminance(1.0, 1.0, 1.0) - 1.0).abs() < 1e-9);
    }
}
