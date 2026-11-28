//! M7: Touch Bar module (tiny-dfr). GUI over /etc/tiny-dfr/config.toml:
//! layer flags + per-button Text/Icon + Action + Stretch editor. Applying
//! regenerates the config, stages it in a world-readable temp file and lets
//! the pkexec helper install it (with backup) and `systemctl restart tiny-dfr`
//! (STATIC unit: restart, never enable).
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone)]
struct Btn {
    kind: &'static str, // "Text" | "Icon" | "Time" | "Battery"
    label: Rc<RefCell<String>>,
    action: Rc<RefCell<String>>,
    stretch: i32,
}

impl Btn {
    fn toml(&self) -> String {
        let s = format!(
            "{{ {} = \"{}\", Action = \"{}\"",
            self.kind,
            self.label.borrow().replace('\\', "\\\\").replace('"', "\\\""),
            self.action.borrow()
        );
        if self.stretch > 1 {
            format!("{s}, Stretch = {} }}", self.stretch)
        } else {
            format!("{s} }}")
        }
    }
}

/// Extract the `{ ... }` button lines between `Key = [` and `]`.
fn parse_layer(content: &str, key: &str) -> Vec<Btn> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with(&format!("{key} = [")) {
            inside = true;
            continue;
        }
        if inside {
            if t.starts_with(']') {
                break;
            }
            if !t.starts_with('{') {
                continue;
            }
            let inner = t.trim_start_matches('{').trim_end_matches(',').trim_end_matches('}');
            let mut kind = "Text";
            let mut label = String::new();
            let mut action = String::new();
            let mut stretch = 1;
            // split on commas that are not inside quotes
            let mut depth = 0i32;
            let mut cur = String::new();
            let mut parts: Vec<String> = Vec::new();
            for c in inner.chars() {
                if c == '"' {
                    depth = if depth == 0 { 1 } else { 0 };
                    cur.push(c);
                } else if c == ',' && depth == 0 {
                    parts.push(std::mem::take(&mut cur));
                } else {
                    cur.push(c);
                }
            }
            parts.push(cur);
            for p in parts {
                let p = p.trim();
                if let Some((k, v)) = p.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    match k {
                        "Text" | "Icon" | "Time" | "Battery" => {
                            kind = if k == "Icon" {
                                "Icon"
                            } else if k == "Time" {
                                "Time"
                            } else if k == "Battery" {
                                "Battery"
                            } else {
                                "Text"
                            };
                            label = v
                                .trim_matches('"')
                                .replace("\\\"", "\"")
                                .replace("\\\\", "\\");
                        }
                        "Action" => action = v.trim_matches('"').to_string(),
                        "Stretch" => stretch = v.parse().unwrap_or(1),
                        _ => {}
                    }
                }
            }
            out.push(Btn {
                kind,
                label: Rc::new(RefCell::new(label)),
                action: Rc::new(RefCell::new(action)),
                stretch,
            });
        }
    }
    out
}

fn parse_flag(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let t = line.trim();
        if let Some((k, v)) = t.split_once('=') {
            if k.trim() == key {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn helper_status() -> (String, Vec<(String, String)>) {
    let res = privexec::run_plain("t2center-touchbar-apply.sh", &["status"]);
    let mut pairs = Vec::new();
    if res.ok {
        for line in res.stdout.lines() {
            if let Some((k, v)) = line.split_once('=') {
                pairs.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
    }
    (res.stdout, pairs)
}

fn build_config(
    mld: bool,
    dp_ms: i32,
    primary: &[Btn],
    media: &[Btn],
) -> String {
    let mut s = String::new();
    s.push_str("# T2 Center — Touch-Bar-Belegung (merged ueber /usr/share/tiny-dfr/config.toml)\n\n");
    s.push_str(&format!("MediaLayerDefault = {}\n", if mld { "true" } else { "false" }));
    s.push_str(&format!("DoublePressSwitchLayers = {dp_ms}\n"));
    s.push_str("ShowButtonOutlines = true\nAdaptiveBrightness = true\n\n");
    s.push_str("PrimaryLayerKeys = [\n");
    for b in primary {
        s.push_str(&format!("    {},\n", b.toml()));
    }
    s.push_str("]\n\nMediaLayerKeys = [\n");
    for b in media {
        s.push_str(&format!("    {},\n", b.toml()));
    }
    s.push_str("]\n");
    s
}

fn btn_row(b: &Btn, idx: usize) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(format!("{} · {}", idx + 1, b.kind))
        .build();
    let lbl = gtk::Entry::builder()
        .text(b.label.borrow().as_str())
        .width_chars(10)
        .valign(gtk::Align::Center)
        .build();
    {
        let store = b.label.clone();
        lbl.connect_changed(move |e| *store.borrow_mut() = e.text().to_string());
    }
    let act = gtk::Entry::builder()
        .text(b.action.borrow().as_str())
        .width_chars(14)
        .valign(gtk::Align::Center)
        .build();
    {
        let store = b.action.clone();
        act.connect_changed(move |e| *store.borrow_mut() = e.text().to_string());
    }
    row.add_suffix(&info::info_button("tb-button-body", false));
    row.add_suffix(&lbl);
    row.add_suffix(&act);
    row
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).build();
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);
    outer.append(&crate::ui::page_head("nav-touchbar", "t2-laptop-symbolic"));

    let (_raw, pairs) = helper_status();
    let get = |k: &str| pairs.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let service = get("service");
    let conf_found = get("conf") == "found";

    // read the config directly (world-readable) for the editor model
    let content = std::fs::read_to_string("/etc/tiny-dfr/config.toml").unwrap_or_default();
    let primary = parse_layer(&content, "PrimaryLayerKeys");
    let media = parse_layer(&content, "MediaLayerKeys");
    let mld = parse_flag(&content, "MediaLayerDefault").as_deref() == Some("true");
    let dp = parse_flag(&content, "DoublePressSwitchLayers")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(200);

    // ---- status ----
    // no group title — the page heading already names this page (user ask)
    let g_st = adw::PreferencesGroup::builder().build();
    for (key, _body, val) in [
        ("tb-service", tr("tb-service-body"), service),
        ("tb-conf", tr("tb-conf-body"), if conf_found { tr("ad-conf-ok") } else { tr("ad-conf-missing") }),
        (
            "tb-buttons",
            tr("tb-buttons-body"),
            format!(
                "{} / {}",
                primary.len(),
                media.len()
            ),
        ),
    ] {
        let row = adw::ActionRow::builder().title(tr(key)).subtitle(tr(&format!("{key}-body"))).build();
        let v = gtk::Label::builder().label(val).build();
        v.add_css_class("t2-value-sm");
        v.set_valign(gtk::Align::Center);
        row.add_suffix(&v);
        g_st.add(&row);
    }
    outer.append(&g_st);

    // ---- layer flags ----
    let mld_cell = Rc::new(std::cell::Cell::new(mld));
    let dp_cell = Rc::new(std::cell::Cell::new(dp));
    let g_lay = adw::PreferencesGroup::builder()
        .title(tr("tb-layer-group"))
        .description(tr("tb-layer-group-body"))
        .build();
    let r_mld = adw::ActionRow::builder()
        .title(tr("tb-media-default"))
        .subtitle(tr("tb-media-default-body"))
        .build();
    let sw = gtk::Switch::builder().active(mld).valign(gtk::Align::Center).build();
    {
        let c = mld_cell.clone();
        sw.connect_state_set(move |_, on| {
            c.set(on);
            glib::Propagation::Proceed
        });
    }
    r_mld.add_suffix(&info::info_button("tb-media-default-body", false));
    r_mld.add_suffix(&sw);
    g_lay.add(&r_mld);

    let r_dp = adw::ActionRow::builder()
        .title(tr("tb-double-press"))
        .subtitle(tr("tb-double-press-body"))
        .build();
    let dp_val = gtk::Label::builder().label(format!("{dp} ms")).build();
    dp_val.add_css_class("t2-slider-value");
    dp_val.set_width_chars(7);
    dp_val.set_xalign(1.0);
    let dp_scale = gtk::Scale::builder().draw_value(false).hexpand(true).build();
    dp_scale.set_range(0.0, 500.0);
    dp_scale.set_value(dp as f64);
    {
        let c = dp_cell.clone();
        let v = dp_val.clone();
        dp_scale.connect_value_changed(move |s| {
            let ms = (s.value() / 50.0).round() as i32 * 50;
            c.set(ms);
            v.set_text(&format!("{ms} ms"));
        });
    }
    r_dp.add_suffix(&info::info_button("tb-double-press-body", false));
    r_dp.add_suffix(&dp_val);
    r_dp.add_suffix(&dp_scale);
    g_lay.add(&r_dp);
    outer.append(&g_lay);

    // ---- button editors ----
    for (title_key, list, body) in [("tb-primary-group", &primary, "tb-primary-body"), ("tb-media-group", &media, "tb-media-body")] {
        let g = adw::PreferencesGroup::builder()
            .title(tr(title_key))
            .description(tr(body))
            .build();
        for (i, b) in list.iter().enumerate() {
            g.add(&btn_row(b, i));
        }
        outer.append(&g);
    }

    // ---- apply ----
    let g_ap = adw::PreferencesGroup::builder().title(tr("pw-presets-group")).build();
    let arow = adw::ActionRow::builder()
        .title(tr("tb-apply"))
        .subtitle(tr("tb-apply-body"))
        .build();
    let apply_btn = gtk::Button::builder().label(tr("pw-apply")).valign(gtk::Align::Center).build();
    apply_btn.add_css_class("suggested-action");
    let stc = state.clone();
    let (primary_c, media_c) = (primary.clone(), media.clone());
    let (mld_c, dp_c) = (mld_cell.clone(), dp_cell.clone());
    apply_btn.connect_clicked(move |_| {
        let st2 = stc.clone();
        let alert = adw::AlertDialog::builder()
            .title(tr("pw-confirm-title"))
            .body(tr("tb-confirm-body"))
            .build();
        alert.add_response("cancel", tr("pw-cancel").as_str());
        alert.add_response("apply", tr("pw-confirm-apply").as_str());
        alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("apply"));
        alert.set_close_response("cancel");
        let (p, m) = (primary_c.clone(), media_c.clone());
        // snapshot the switches now (Cell isn't Clone; values are Copy)
        let (mld_v, dp_v) = (mld_c.get(), dp_c.get());
        alert.connect_response(None, move |_, resp| {
            if resp != "apply" {
                return;
            }
            let cfg = build_config(mld_v, dp_v, &p, &m);
            let tmp = match std::env::temp_dir().canonicalize() {
                Ok(d) => d.join(format!("t2center-touchbar-{}.toml", std::process::id())),
                Err(_) => std::env::temp_dir().join(format!("t2center-touchbar-{}.toml", std::process::id())),
            };
            if let Err(e) = std::fs::write(&tmp, &cfg) {
                st2.toast(&format!("{}: {e}", tr("pw-apply-failed")));
                return;
            }
            let res = privexec::run_helper(
                "t2center-touchbar-apply.sh",
                &["set", &tmp.to_string_lossy()],
            );
            let _ = std::fs::remove_file(&tmp);
            if res.ok {
                st2.toast(&tr("tb-applied"));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
        if let Some(win) = stc.window.borrow().as_ref() {
            alert.present(Some(win));
            if std::env::var("T2CENTER_TEST_APPLY").as_deref() == Ok("touchbar") {
                let a2 = alert.clone();
                let attempts = Rc::new(std::cell::Cell::new(0u32));
                glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
                    let n = attempts.get();
                    attempts.set(n + 1);
                    if crate::ui::fan::respond_alert(&a2, "apply") || n > 10 {
                        return glib::ControlFlow::Break;
                    }
                    glib::ControlFlow::Continue
                });
            }
        }
    });
    arow.add_suffix(&info::info_button("tb-apply-body", false));
    arow.add_suffix(&apply_btn);
    g_ap.add(&arow);
    // factory reset: drop the personal conf -> factory layout (/usr/share)
    let r_reset = adw::ActionRow::builder()
        .title(tr("pw-reset"))
        .subtitle(tr("tb-reset-caption"))
        .build();
    let b_reset = gtk::Button::builder().label(tr("pw-reset-btn")).valign(gtk::Align::Center).build();
    b_reset.add_css_class("destructive-action");
    {
        let st2 = state.clone();
        b_reset.connect_clicked(move |_| {
            let res = privexec::run_helper("t2center-touchbar-apply.sh", &["reset"]);
            if res.ok {
                st2.toast(&tr("pw-reset-applied"));
                st2.rebuild_ui();
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
    }
    r_reset.add_suffix(&info::info_button("pw-reset-body", true));
    r_reset.add_suffix(&b_reset);
    g_ap.add(&r_reset);
    outer.append(&g_ap);

    if std::env::var("T2CENTER_TEST_APPLY").as_deref() == Ok("touchbar") {
        let b = apply_btn.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            b.emit_clicked();
        });
    }

    outer.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "MediaLayerDefault = false\nDoublePressSwitchLayers = 200\n\nPrimaryLayerKeys = [\n    { Text = \"F1\",  Action = \"F1\"  },\n    { Text = \"SCEEN\", Action = \"Print\" },\n    { Time = \"%H:%M\", Action = \"Time\", Stretch = 3 },\n]\n\nMediaLayerKeys = [\n    { Icon = \"play_pause\",      Action = \"PlayPause\"   },\n]\n";

    #[test]
    fn parse_layers_and_flags() {
        let p = parse_layer(SAMPLE, "PrimaryLayerKeys");
        assert_eq!(p.len(), 3);
        assert_eq!(*p[1].label.borrow(), "SCEEN");
        assert_eq!(*p[2].action.borrow(), "Time");
        assert_eq!(p[2].stretch, 3);
        assert_eq!(p[2].kind, "Time");
        let m = parse_layer(SAMPLE, "MediaLayerKeys");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].kind, "Icon");
        assert_eq!(parse_flag(SAMPLE, "DoublePressSwitchLayers").as_deref(), Some("200"));
        assert_eq!(parse_flag(SAMPLE, "MediaLayerDefault").as_deref(), Some("false"));
    }

    #[test]
    fn toml_roundtrip() {
        let cfg = build_config(true, 250, &parse_layer(SAMPLE, "PrimaryLayerKeys"), &parse_layer(SAMPLE, "MediaLayerKeys"));
        let p = parse_layer(&cfg, "PrimaryLayerKeys");
        assert_eq!(p.len(), 3);
        assert_eq!(*p[1].action.borrow(), "Print");
        assert_eq!(parse_flag(&cfg, "DoublePressSwitchLayers").as_deref(), Some("250"));
        assert_eq!(parse_flag(&cfg, "MediaLayerDefault").as_deref(), Some("true"));
    }
}
