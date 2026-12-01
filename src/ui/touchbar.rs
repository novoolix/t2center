//! M7: Touch Bar module (tiny-dfr). Full editor over /etc/tiny-dfr/config.toml:
//! per-button kind/label/action, add/remove/reorder rows, presets, guarded
//! apply (no empty layers — an empty layer panics tiny-dfr). Applying
//! regenerates the config, stages it in a world-readable temp file and lets
//! the pkexec helper install it (with backup) and `systemctl restart tiny-dfr`
//! (STATIC unit: restart, never enable). Reset loads the FACTORY layout into
//! /etc (copy, never delete).
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;

const KINDS: [&str; 4] = ["Text", "Icon", "Time", "Battery"];

/// Key codes tiny-dfr accepts (factory config vocabulary + modifier keys for
/// combos). Anything outside this list would make the daemon reject the
/// config — so the editor blocks it before applying.
const ACTION_KEYS: &[&str] = &[
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    "Print", "Sleep", "Time", "Battery", "Search",
    "PlayPause", "NextSong", "PreviousSong", "VolumeUp", "VolumeDown", "Mute", "MicMute",
    "BrightnessUp", "BrightnessDown", "IllumUp", "IllumDown",
    "Escape", "Enter", "Tab", "Space", "Backspace", "Delete", "Home", "End",
    "PageUp", "PageDown", "Up", "Down", "Left", "Right",
    "LeftCtrl", "LeftShift", "LeftAlt", "LeftMeta",
    "RightCtrl", "RightShift", "RightAlt", "RightMeta",
];

#[derive(Clone)]
struct Btn {
    kind: Rc<RefCell<&'static str>>, // "Text" | "Icon" | "Time" | "Battery"
    label: Rc<RefCell<String>>,
    action: Rc<RefCell<String>>,
    stretch: Rc<RefCell<i32>>,
}

fn mk_btn(kind: &'static str, label: &str, action: &str, stretch: i32) -> Btn {
    Btn {
        kind: Rc::new(RefCell::new(kind)),
        label: Rc::new(RefCell::new(label.to_string())),
        action: Rc::new(RefCell::new(action.to_string())),
        stretch: Rc::new(RefCell::new(stretch)),
    }
}

impl Btn {
    /// Text button with no label and no action = spacer slot.
    fn is_spacer(&self) -> bool {
        *self.kind.borrow() == "Text" && self.label.borrow().is_empty() && self.action.borrow().is_empty()
    }

    fn toml(&self) -> String {
        let stretch = self.stretch.borrow().max(1);
        if self.is_spacer() {
            return format!("{{ Stretch = {stretch} }}");
        }
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let act = {
            let a = self.action.borrow();
            if a.contains('+') {
                // combo -> array form, e.g. ["LeftCtrl", "LeftAlt", "F1"]
                let parts: Vec<String> = a
                    .split('+')
                    .map(|p| format!("\"{}\"", esc(p.trim())))
                    .collect();
                format!("[{}]", parts.join(", "))
            } else {
                format!("\"{}\"", esc(&a))
            }
        };
        let s = format!("{{ {} = \"{}\", Action = {}", *self.kind.borrow(), esc(&self.label.borrow()), act);
        if stretch > 1 {
            format!("{s}, Stretch = {stretch} }}")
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
            // split on commas that are neither inside quotes nor inside [..]
            let mut depth = 0i32;
            let mut bracket = 0i32;
            let mut cur = String::new();
            let mut parts: Vec<String> = Vec::new();
            for c in inner.chars() {
                if c == '"' {
                    depth = if depth == 0 { 1 } else { 0 };
                    cur.push(c);
                } else if c == '[' {
                    bracket += 1;
                    cur.push(c);
                } else if c == ']' {
                    bracket -= 1;
                    cur.push(c);
                } else if c == ',' && depth == 0 && bracket == 0 {
                    parts.push(std::mem::take(&mut cur));
                } else {
                    cur.push(c);
                }
            }
            parts.push(cur);
            for p in parts {
                let p = p.trim().to_string();
                if let Some((k, v)) = p.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    match k {
                        "Text" | "Icon" | "Time" | "Battery" => {
                            kind = if k == "Text" { "Text" } else { if k == "Icon" { "Icon" } else { if k == "Time" { "Time" } else { "Battery" } } };
                            label = v
                                .trim_matches('"')
                                .replace("\\\"", "\"")
                                .replace("\\\\", "\\");
                        }
                        "Action" => {
                            action = if v.starts_with('[') {
                                v.trim_matches(|c| c == '[' || c == ']')
                                    .split(',')
                                    .map(|q| q.trim().trim_matches('"').to_string())
                                    .filter(|q| !q.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" + ")
                            } else {
                                v.trim_matches('"').to_string()
                            };
                        }
                        "Stretch" => stretch = v.parse().unwrap_or(1),
                        _ => {}
                    }
                }
            }
            out.push(Btn {
                kind: Rc::new(RefCell::new(kind)),
                label: Rc::new(RefCell::new(label)),
                action: Rc::new(RefCell::new(action)),
                stretch: Rc::new(RefCell::new(stretch)),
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

fn factory_content() -> String {
    // T2 Center's OWN default layout (full set: F1-F12 + Print + Sleep + clock
    // + battery / 11 media icons + clock). The tiny-dfr package template only
    // has bare F-keys + 12 media icons — users consider THAT incomplete, so
    // the app ships and resets to its own factory file.
    for p in ["/usr/local/lib/t2center/factory/touchbar.toml", "factory/touchbar.toml"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            return s;
        }
    }
    std::fs::read_to_string("/usr/share/tiny-dfr/config.toml").unwrap_or_default()
}

fn factory_layers() -> (Vec<Btn>, Vec<Btn>) {
    let f = factory_content();
    (parse_layer(&f, "PrimaryLayerKeys"), parse_layer(&f, "MediaLayerKeys"))
}

/// Ready-made layouts (0 = factory, 1 = only F-keys, 2 = media-first).
fn preset_layers(which: usize) -> (Vec<Btn>, Vec<Btn>) {
    let (fac_p, fac_m) = factory_layers();
    match which {
        1 => {
            let fkeys: Vec<Btn> = (1..=12).map(|i| mk_btn("Text", &format!("F{i}"), &format!("F{i}"), 1)).collect();
            (fkeys, fac_m)
        }
        2 => (fac_m, fac_p),
        _ => (fac_p, fac_m),
    }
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

fn build_config(mld: bool, dp_ms: i32, primary: &[Btn], media: &[Btn]) -> String {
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

fn kind_help_key(kind: &str) -> &'static str {
    match kind {
        "Icon" => "tb-help-icon",
        "Time" => "tb-help-time",
        "Battery" => "tb-help-battery",
        _ => "tb-help-text",
    }
}

/// Icon names tiny-dfr can render: bundled SVGs + user SVGs in /etc.
fn icon_names() -> Vec<String> {
    let mut out = Vec::new();
    for dir in ["/etc/tiny-dfr", "/usr/share/tiny-dfr"] {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if let Some(n) = e.path().file_name().and_then(|n| n.to_str()) {
                    if let Some(stem) = n.strip_suffix(".svg") {
                        let stem = stem.to_string();
                        if !out.contains(&stem) {
                            out.push(stem);
                        }
                    }
                }
            }
        }
    }
    out.sort();
    if out.is_empty() {
        out = ["play_pause", "fast_forward", "fast_rewind", "volume_up", "volume_down", "volume_off", "mic_off", "search", "brightness_low", "brightness_high", "backlight_low", "backlight_high"]
            .iter().map(|s| s.to_string()).collect();
    }
    out
}

/// Dropdown choices for the display field, kind-dependent; always contains
/// the current value so parsed configs never "lose" their setting.
fn display_options(kind: &str, current: &str) -> Vec<String> {
    let mut opts: Vec<String> = match kind {
        "Icon" => icon_names(),
        "Time" => ["24hr", "12hr", "%H:%M", "%H:%M:%S", "%d.%m.%Y %H:%M"]
            .iter().map(|s| s.to_string()).collect(),
        "Battery" => ["percentage", "icon", "both"]
            .iter().map(|s| s.to_string()).collect(),
        _ => Vec::new(),
    };
    if !current.is_empty() && !opts.iter().any(|o| o == current) {
        opts.push(current.to_string());
    }
    opts
}

/// Dropdown choices for the action field: the full key vocabulary plus the
/// current value if it is a combo the editor cannot offer directly.
fn action_options(current: &str) -> Vec<String> {
    let mut opts: Vec<String> = ACTION_KEYS.iter().map(|s| s.to_string()).collect();
    if !current.is_empty() && !opts.iter().any(|o| o == current) {
        opts.push(current.to_string());
    }
    opts
}

/// One editable layer: model + group widget + the widgets currently shown.
/// Each row is a real GtkGrid (one fixed-width track per column) so GTK —
/// not guesswork — guarantees column alignment across all rows.
struct LayerCtl {
    model: Rc<RefCell<Vec<Btn>>>,
    group: adw::PreferencesGroup,
    title_key: &'static str,
    rows: RefCell<Vec<gtk::Widget>>,
}

impl LayerCtl {
    fn new(model: Vec<Btn>, group: &adw::PreferencesGroup, title_key: &'static str) -> Rc<Self> {
        let ctl = Rc::new(LayerCtl {
            model: Rc::new(RefCell::new(model)),
            group: group.clone(),
            title_key,
            rows: RefCell::new(Vec::new()),
        });
        ctl.redraw();
        ctl
    }

    fn redraw(self: &Rc<Self>) {
        for r in self.rows.borrow().iter() {
            self.group.remove(r);
        }
        self.rows.borrow_mut().clear();
        let model = self.model.borrow().clone();
        let used: i32 = model.iter().map(|b| b.stretch.borrow().max(1)).sum();
        self.group.set_title(&format!("{} — {used}/24", tr(self.title_key)));

        // ONE GtkGrid for header + all rows: GTK computes column widths from
        // all cells, so every column is perfectly aligned by construction.
        let grid = gtk::Grid::builder().column_homogeneous(false).column_spacing(6).row_spacing(6).build();
        grid.add_css_class("tb-grid");

        // ---- header (row 0) ----
        let hcell = |txt: &str, w: i32, col: i32| {
            let l = gtk::Label::builder().label(txt).xalign(0.0).build();
            l.add_css_class("caption");
            l.add_css_class("dim-label");
            l.set_size_request(w, -1);
            grid.attach(&l, col, 0, 1, 1);
        };
        hcell("#", 34, 0);
        hcell("", 30, 1);
        hcell(&tr("tb-col-type"), 86, 2);
        hcell(&tr("tb-field-display"), 110, 3);
        hcell(&tr("tb-col-act"), 112, 4);
        hcell(&tr("tb-col-stretch"), 92, 5);
        for c in 0..4 {
            hcell("", 24, 6 + c);
        }

        // ---- data rows (row 1..) ----
        for (i, b) in model.iter().enumerate() {
            self.place_cells(&grid, b.clone(), i, (i + 1) as i32);
        }

        // ---- trailing "+ add button" row ----
        let y = (model.len() + 1) as i32;
        let ab = gtk::Button::builder().label(tr("tb-add-btn")).valign(gtk::Align::Center).build();
        ab.add_css_class("suggested-action");
        {
            let weak = Rc::downgrade(self);
            ab.connect_clicked(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.add_btn();
                }
            });
        }
        grid.attach(&ab, 2, y, 3, 1);

        self.group.add(&grid);
        self.rows.borrow_mut().push(grid.upcast());
    }

    /// Attach one button's cells to `grid` at row `y`. Column layout:
    /// 0=# 1=ⓘ 2=kind 3=display 4=action 5=width 6..9=up/down/dup/delete.
    fn place_cells(self: &Rc<Self>, grid: &gtk::Grid, b: Btn, idx: usize, y: i32) {
        let num = gtk::Label::builder().label(format!("{}", idx + 1)).xalign(0.0).build();
        num.add_css_class("dim-label");
        grid.attach(&num, 0, y, 1, 1);
        // per-kind help popover (what this kind of button means / allows)
        let ib = info::info_button(kind_help_key(&b.kind.borrow()), false);
        ib.add_css_class("tb-col-info");
        grid.attach(&ib, 1, y, 1, 1);
        // kind dropdown
        let kl0 = tr("tb-kind-text");
        let kl1 = tr("tb-kind-icon");
        let kl2 = tr("tb-kind-time");
        let kl3 = tr("tb-kind-battery");
        let dd = gtk::DropDown::from_strings(&[kl0.as_str(), kl1.as_str(), kl2.as_str(), kl3.as_str()]);
        dd.set_valign(gtk::Align::Center);
        dd.add_css_class("tb-col-kind");
        if let Some(pos) = KINDS.iter().position(|k| *k == *b.kind.borrow()) {
            dd.set_selected(pos as u32);
        }
        {
            let kcell = b.kind.clone();
            let weak = Rc::downgrade(self);
            let dd2 = dd.clone();
            dd.connect_selected_notify(move |_| {
                let pos = dd2.selected() as usize % KINDS.len();
                *kcell.borrow_mut() = KINDS[pos];
                // defer so we never remove the widget that is emitting right now
                if let Some(c) = weak.upgrade() {
                    glib::timeout_add_local_once(std::time::Duration::from_millis(0), move || c.redraw());
                }
            });
        }
        grid.attach(&dd, 2, y, 1, 1);
        // display widget: free label for Text buttons; fixed vocabulary for
        // Icon/Time/Battery (an entry there would invite invalid values)
        let kind_now = *b.kind.borrow();
        if kind_now == "Text" {
            let lbl = gtk::Entry::builder()
                .text(b.label.borrow().as_str())
                .valign(gtk::Align::Center)
                .placeholder_text(tr("tb-ph-text"))
                .build();
            lbl.set_tooltip_text(Some(&tr("tb-field-display")));
            lbl.add_css_class("tb-col-disp");
            {
                let store = b.label.clone();
                lbl.connect_changed(move |e| {
                    *store.borrow_mut() = e.text().to_string();
                });
            }
            grid.attach(&lbl, 3, y, 1, 1);
        } else {
            let opts = display_options(kind_now, &b.label.borrow());
            let strs: Vec<&str> = opts.iter().map(|s| s.as_str()).collect();
            let dd_disp = gtk::DropDown::from_strings(&strs);
            dd_disp.set_valign(gtk::Align::Center);
            if let Some(pos) = opts.iter().position(|o| *o == *b.label.borrow()) {
                dd_disp.set_selected(pos as u32);
            }
            {
                let store = b.label.clone();
                let dd2 = dd_disp.clone();
                dd_disp.connect_selected_notify(move |_| {
                    if let Some(sel) = dd2.selected_item() {
                        if let Some(s) = sel.downcast_ref::<gtk::StringObject>() {
                            *store.borrow_mut() = s.string().to_string();
                        }
                    }
                });
            }
            dd_disp.set_tooltip_text(Some(&tr("tb-field-display")));
            dd_disp.add_css_class("tb-col-disp");
            grid.attach(&dd_disp, 3, y, 1, 1);
        }
        // action dropdown: every key code tiny-dfr accepts (searchable)
        let aopts = action_options(&b.action.borrow());
        let astrs: Vec<&str> = aopts.iter().map(|s| s.as_str()).collect();
        let dd_act = gtk::DropDown::from_strings(&astrs);
        dd_act.set_valign(gtk::Align::Center);
        dd_act.set_enable_search(true);
        if let Some(pos) = aopts.iter().position(|o| *o == *b.action.borrow()) {
            dd_act.set_selected(pos as u32);
        }
        {
            let store = b.action.clone();
            let dd2 = dd_act.clone();
            dd_act.connect_selected_notify(move |_| {
                if let Some(sel) = dd2.selected_item() {
                    if let Some(s) = sel.downcast_ref::<gtk::StringObject>() {
                        *store.borrow_mut() = s.string().to_string();
                    }
                }
            });
        }
        dd_act.set_tooltip_text(Some(&tr("tb-field-action")));
        dd_act.add_css_class("tb-col-act");
        grid.attach(&dd_act, 4, y, 1, 1);
        // stretch (button width): 1 = normal, 2 = wide, 3/4 = extra wide
        let s1 = tr("tb-stretch-1");
        let s2 = tr("tb-stretch-2");
        let s3 = tr("tb-stretch-3");
        let s4 = tr("tb-stretch-4");
        let dd_st = gtk::DropDown::from_strings(&[s1.as_str(), s2.as_str(), s3.as_str(), s4.as_str()]);
        dd_st.set_valign(gtk::Align::Center);
        let cur_st = b.stretch.borrow().clamp(1, 4);
        dd_st.set_selected((cur_st - 1) as u32);
        dd_st.set_tooltip_text(Some(&tr("tb-stretch-help")));
        dd_st.add_css_class("tb-col-str");
        {
            let store = b.stretch.clone();
            let dd2 = dd_st.clone();
            dd_st.connect_selected_notify(move |_| {
                *store.borrow_mut() = dd2.selected() as i32 + 1;
            });
        }
        grid.attach(&dd_st, 5, y, 1, 1);
        // reorder + delete
        for (i_col, (icon, delta)) in [("go-up-symbolic", -1isize), ("go-down-symbolic", 1isize)]
            .into_iter()
            .enumerate()
        {
            let mv = gtk::Button::builder().icon_name(icon).css_classes(["flat", "circle", "tb-col-ico"]).valign(gtk::Align::Center).build();
            {
                let weak = Rc::downgrade(self);
                mv.connect_clicked(move |_| {
                    if let Some(c) = weak.upgrade() {
                        c.move_btn(idx, delta);
                    }
                });
            }
            grid.attach(&mv, (6 + i_col) as i32, y, 1, 1);
        }
        let dup = gtk::Button::builder().icon_name("edit-copy-symbolic").css_classes(["flat", "circle", "tb-col-ico"]).valign(gtk::Align::Center).build();
        dup.set_tooltip_text(Some(&tr("tb-dup-btn")));
        {
            let weak = Rc::downgrade(self);
            dup.connect_clicked(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.dup_btn(idx);
                }
            });
        }
        grid.attach(&dup, 8, y, 1, 1);
        let del = gtk::Button::builder().icon_name("user-trash-symbolic").css_classes(["flat", "circle", "destructive", "tb-col-ico"]).valign(gtk::Align::Center).build();
        {
            let weak = Rc::downgrade(self);
            del.connect_clicked(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.remove_btn(idx);
                }
            });
        }
        grid.attach(&del, 9, y, 1, 1);
    }

    fn add_btn(self: &Rc<Self>) {
        self.model.borrow_mut().push(mk_btn("Text", &crate::i18n::tr("tb-new-label"), "F1", 1));
        self.redraw();
    }

    fn remove_btn(self: &Rc<Self>, idx: usize) {
        let mut m = self.model.borrow_mut();
        if idx < m.len() {
            m.remove(idx);
        }
        drop(m);
        self.redraw();
    }

    fn dup_btn(self: &Rc<Self>, idx: usize) {
        let mut m = self.model.borrow_mut();
        if idx < m.len() {
            let src = m[idx].clone();
            let copy = mk_btn(
                *src.kind.borrow(),
                &src.label.borrow(),
                &src.action.borrow(),
                *src.stretch.borrow(),
            );
            m.insert(idx + 1, copy);
        }
        drop(m);
        self.redraw();
    }

    fn move_btn(self: &Rc<Self>, idx: usize, delta: isize) {
        let mut m = self.model.borrow_mut();
        let target = idx as isize + delta;
        if target >= 0 && (target as usize) < m.len() {
            m.swap(idx, target as usize);
        }
        drop(m);
        self.redraw();
    }

    fn snapshot(&self) -> Vec<Btn> {
        self.model.borrow().clone()
    }

    fn replace(self: &Rc<Self>, new: Vec<Btn>) {
        *self.model.borrow_mut() = new;
        self.redraw();
    }
}

/// Guard the daemon against layouts that make it crash or render broken.
/// Empty layers panic tiny-dfr ("layer has 0 buttons"); >24 fields break
/// rendering; unknown actions make the config unloadable.
fn validate_layers(primary: &[Btn], media: &[Btn]) -> Result<(), String> {
    if primary.is_empty() || media.is_empty() {
        return Err(tr("tb-err-empty-layer"));
    }
    let used = |l: &[Btn]| -> i32 { l.iter().map(|b| b.stretch.borrow().max(1)).sum() };
    if used(primary) > 24 || used(media) > 24 {
        return Err(tr("tb-err-too-many"));
    }
    for l in [primary, media] {
        for (i, b) in l.iter().enumerate() {
            if b.is_spacer() {
                continue;
            }
            let kind = *b.kind.borrow();
            let label = b.label.borrow().clone();
            let action = b.action.borrow().trim().to_string();
            if action.is_empty() {
                return Err(format!("{} #{}", tr("tb-err-no-action"), i + 1));
            }
            let ok = action.split('+').map(|p| p.trim()).all(|p| !p.is_empty() && ACTION_KEYS.contains(&p));
            if !ok {
                return Err(format!("{}: \"{action}\"", tr("tb-err-bad-action")));
            }
            if kind == "Time" && label.is_empty() {
                return Err(format!("{} #{}", tr("tb-err-time-label"), i + 1));
            }
            if kind == "Battery" && !matches!(label.as_str(), "percentage" | "icon" | "both") {
                return Err(tr("tb-err-battery-mode"));
            }
        }
    }
    Ok(())
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).build();
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    let (_raw, pairs) = helper_status();
    let get = |k: &str| pairs.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let service = get("service");
    let conf_found = get("conf") == "found";

    // Editor model. An empty/missing personal conf must NOT show as an empty
    // editor: the daemon falls back to /usr/share, and so does the editor —
    // otherwise a careless Apply writes empty layers and panics tiny-dfr.
    let factory = factory_content();
    let content = std::fs::read_to_string("/etc/tiny-dfr/config.toml").unwrap_or_default();
    let mut primary = parse_layer(&content, "PrimaryLayerKeys");
    let mut media = parse_layer(&content, "MediaLayerKeys");
    if primary.is_empty() {
        primary = parse_layer(&factory, "PrimaryLayerKeys");
    }
    if media.is_empty() {
        media = parse_layer(&factory, "MediaLayerKeys");
    }
    // QA hook (env-only): patch the model before display, e.g.
    // T2CENTER_TB_PATCH="p:0:Text:HELLO:F1:2" (layer idx kind label action stretch)
    if let Ok(spec) = crate::qa_hook("T2CENTER_TB_PATCH") {
        let parts: Vec<String> = spec.split(':').map(String::from).collect();
        if parts.len() == 6 {
            let idx: usize = parts[1].parse().unwrap_or(0);
            let list = if parts[0] == "p" { &mut primary } else { &mut media };
            if idx < list.len() {
                let stretch: i32 = parts[5].parse().unwrap_or(1).clamp(1, 4);
                let kind: &'static str = match parts[2].as_str() {
                    "Icon" => "Icon",
                    "Time" => "Time",
                    "Battery" => "Battery",
                    _ => "Text",
                };
                list[idx] = mk_btn(kind, &parts[3], &parts[4], stretch);
            }
        }
    }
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
    r_dp.add_suffix(&dp_val);
    r_dp.add_suffix(&dp_scale);
    g_lay.add(&r_dp);
    outer.append(&g_lay);

    // ---- presets ----
    let g_pr = adw::PreferencesGroup::builder()
        .title(tr("tb-preset-group"))
        .description(tr("tb-preset-body"))
        .build();
    let r_pr = adw::ActionRow::builder().title(tr("tb-preset-load")).build();
    let p1 = tr("tb-preset-factory");
    let p2 = tr("tb-preset-fkeys");
    let p3 = tr("tb-preset-media");
    let pdd = gtk::DropDown::from_strings(&[p1.as_str(), p2.as_str(), p3.as_str()]);
    pdd.set_valign(gtk::Align::Center);
    let load = gtk::Button::builder().label(tr("tb-preset-load")).valign(gtk::Align::Center).build();
    r_pr.add_suffix(&load);
    r_pr.add_suffix(&pdd);
    g_pr.add(&r_pr);
    outer.append(&g_pr);

    // ---- button editors (full add/remove/reorder); each group carries its
    // own column-header row (LayerCtl::build_header) so captions stay visible
    let g_primary = adw::PreferencesGroup::builder().description(tr("tb-primary-body")).build();
    let g_media = adw::PreferencesGroup::builder().description(tr("tb-media-body")).build();
    let ctl_p = LayerCtl::new(primary, &g_primary, "tb-primary-group");
    let ctl_m = LayerCtl::new(media, &g_media, "tb-media-group");
    outer.append(&g_primary);
    outer.append(&g_media);

    // preset load applies to both editors
    {
        let (cp, cm) = (ctl_p.clone(), ctl_m.clone());
        let stp = state.clone();
        load.connect_clicked(move |_| {
            let (p, m) = preset_layers(pdd.selected() as usize);
            cp.replace(p);
            cm.replace(m);
            stp.toast(&tr("tb-preset-loaded"));
        });
    }

    // ---- apply ----
    let g_ap = adw::PreferencesGroup::builder().title(tr("tb-done-group")).build();
    let arow = adw::ActionRow::builder()
        .title(tr("tb-apply"))
        .subtitle(tr("tb-apply-body"))
        .build();
    let apply_btn = gtk::Button::builder().label(tr("pw-apply")).valign(gtk::Align::Center).build();
    apply_btn.add_css_class("suggested-action");
    let stc = state.clone();
    let (cp2, cm2) = (ctl_p.clone(), ctl_m.clone());
    let (mld_c, dp_c) = (mld_cell.clone(), dp_cell.clone());
    apply_btn.connect_clicked(move |_| {
        let st2 = stc.clone();
        let cp2 = cp2.clone();
        let cm2 = cm2.clone();
        let alert = adw::AlertDialog::builder()
            .title(tr("pw-confirm-title"))
            .body(tr("tb-confirm-body"))
            .build();
        alert.add_response("cancel", tr("pw-cancel").as_str());
        alert.add_response("apply", tr("pw-confirm-apply").as_str());
        alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("apply"));
        alert.set_close_response("cancel");
        // snapshot the switches now (Cell isn't Clone; values are Copy)
        let (mld_v, dp_v) = (mld_c.get(), dp_c.get());
        alert.connect_response(None, move |_, resp| {
            if resp != "apply" {
                return;
            }
            let p = cp2.snapshot();
            let m = cm2.snapshot();
            if let Err(msg) = validate_layers(&p, &m) {
                st2.toast(&msg);
                return;
            }
            let cfg = build_config(mld_v, dp_v, &p, &m);
            // QA hook (env-only): dump the generated config before the helper
            // so the model→config path is testable without root.
            if let Ok(d) = crate::qa_hook("T2CENTER_TB_DUMP") {
                let _ = std::fs::write(d, &cfg);
            }
            // at the fixed /tmp shape the helper accepts — never fs::write
            // (world-readable, follows pre-planted symlinks)
            // touchbar staged ONE create_new — an EEXIST at
            // the predicted name (planted or racing) killed the Apply, while
            // lighting.rs drew a fresh name up to 3x. Same bounded retry here
            // (nanos changes per attempt, helper glob accepts PID+nanos).
            let mut staged: Option<std::path::PathBuf> = None;
            let mut stage_err: Option<std::io::Error> = None;
            for _ in 0u8..3 {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos()) // parity: distinct name per retry attempt
                    .unwrap_or(0);
                let tmp = std::path::Path::new("/tmp")
                    .join(format!("t2center-touchbar-{}-{}.toml", std::process::id(), nanos));
                use std::fs::OpenOptions;
                use std::os::unix::fs::OpenOptionsExt;
                // no pre-open unlink (squat window)
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&tmp)
                {
                    Ok(mut f) => {
                        use std::io::Write;
                        match f.write_all(cfg.as_bytes()) {
                            Ok(()) => {
                                staged = Some(tmp);
                                break;
                            }
                            Err(e) => {
                                let _ = std::fs::remove_file(&tmp);
                                stage_err = Some(e);
                            }
                        }
                    }
                    Err(e) => stage_err = Some(e),
                }
            }
            let tmp = match staged {
                Some(t) => t,
                None => {
                    let e = stage_err.map(|e| e.to_string()).unwrap_or_else(|| "no attempt".into());
                    st2.toast(&format!("{}: {e}", tr("pw-apply-failed")));
                    return;
                }
            };
            // Drop guard reaps the staged file on EVERY exit
            // path between staging and helper completion (early returns
            // used to leak it; a planted symlink at the name is unlinked,
            // not followed).
            let _staged = crate::StagedTmp(tmp.clone());
            let res = privexec::run_helper(
                "t2center-touchbar-apply.sh",
                &["set", &tmp.to_string_lossy()],
            );
            if res.ok {
                st2.rebuild_ui();
                st2.toast(&tr("tb-applied"));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
        if let Some(win) = stc.window.borrow().as_ref() {
            alert.present(Some(win));
            if crate::qa_hook("T2CENTER_TEST_APPLY").as_deref() == Ok("touchbar") {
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
    arow.add_suffix(&apply_btn);
    g_ap.add(&arow);
    // factory reset: LOAD the factory layout into the editor (never a delete —
    // the helper's reset also copies instead of removing since 0.4.9)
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
                st2.rebuild_ui();
                st2.toast(&tr("pw-reset-applied"));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
    }
    r_reset.add_suffix(&info::info_button("pw-reset-body", true));
    r_reset.add_suffix(&b_reset);
    g_ap.add(&r_reset);
    // emergency: restart the tiny-dfr daemon without touching the config
    // (fixes a black/frozen bar after a bad layout or daemon hiccup)
    let r_rs = adw::ActionRow::builder()
        .title(tr("tb-restart-svc"))
        .subtitle(tr("tb-restart-svc-body"))
        .build();
    let b_rs = gtk::Button::builder().label(tr("tb-restart-svc-btn")).valign(gtk::Align::Center).build();
    {
        let st2 = state.clone();
        b_rs.connect_clicked(move |_| {
            let res = privexec::run_helper("t2center-touchbar-apply.sh", &["restart"]);
            if res.ok {
                st2.rebuild_ui();
                st2.toast(&tr("tb-restart-svc-done"));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
    }
    r_rs.add_suffix(&b_rs);
    g_ap.add(&r_rs);
    // deep repair: the OLED panel (USB) itself can wedge (kernel -110 errors);
    // restarting the daemon alone does not help there -> re-enumerate USB.
    let r_rp = adw::ActionRow::builder()
        .title(tr("tb-repair"))
        .subtitle(tr("tb-repair-body"))
        .build();
    let b_rp = gtk::Button::builder().label(tr("tb-repair-btn")).valign(gtk::Align::Center).build();
    {
        let st2 = state.clone();
        b_rp.connect_clicked(move |_| {
            let res = privexec::run_helper("t2center-touchbar-apply.sh", &["repair"]);
            if res.ok {
                st2.rebuild_ui();
                st2.toast(&tr("tb-repair-done"));
            } else {
                let detail = res.error.unwrap_or_else(|| res.stderr.trim().to_string());
                st2.toast(&format!("{}: {}", tr("pw-apply-failed"), detail));
            }
        });
    }
    r_rp.add_suffix(&b_rp);
    g_ap.add(&r_rp);
    outer.append(&g_ap);

    if crate::qa_hook("T2CENTER_TEST_APPLY").as_deref() == Ok("touchbar") {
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

    const SAMPLE: &str = "MediaLayerDefault = false\nDoublePressSwitchLayers = 200\n\nPrimaryLayerKeys = [\n    { Text = \"F1\",  Action = \"F1\"  },\n    { Text = \"SCEEN\", Action = \"Print\" },\n    { Text = \"TTY1\", Action = [ \"LeftCtrl\", \"LeftAlt\", \"F1\" ] },\n    { Stretch = 3 },\n    { Time = \"%H:%M\", Action = \"Time\", Stretch = 3 },\n]\n\nMediaLayerKeys = [\n    { Icon = \"play_pause\",      Action = \"PlayPause\"   },\n]\n";

    #[test]
    fn parse_layers_and_flags() {
        let p = parse_layer(SAMPLE, "PrimaryLayerKeys");
        assert_eq!(p.len(), 5);
        assert_eq!(*p[1].label.borrow(), "SCEEN");
        // combo array joined with " + " for the editor
        assert_eq!(*p[2].action.borrow(), "LeftCtrl + LeftAlt + F1");
        // pure Stretch entry = spacer (Text kind, empty label+action)
        assert!(p[3].is_spacer());
        assert_eq!(*p[3].stretch.borrow(), 3);
        assert_eq!(*p[4].action.borrow(), "Time");
        assert_eq!(*p[4].stretch.borrow(), 3);
        assert_eq!(*p[4].kind.borrow(), "Time");
        let m = parse_layer(SAMPLE, "MediaLayerKeys");
        assert_eq!(m.len(), 1);
        assert_eq!(*m[0].kind.borrow(), "Icon");
        assert_eq!(parse_flag(SAMPLE, "DoublePressSwitchLayers").as_deref(), Some("200"));
        assert_eq!(parse_flag(SAMPLE, "MediaLayerDefault").as_deref(), Some("false"));
    }

    #[test]
    fn toml_roundtrip() {
        let cfg = build_config(true, 250, &parse_layer(SAMPLE, "PrimaryLayerKeys"), &parse_layer(SAMPLE, "MediaLayerKeys"));
        let p = parse_layer(&cfg, "PrimaryLayerKeys");
        assert_eq!(p.len(), 5);
        assert_eq!(*p[1].action.borrow(), "Print");
        assert_eq!(*p[2].action.borrow(), "LeftCtrl + LeftAlt + F1");
        assert!(p[3].is_spacer());
        assert_eq!(parse_flag(&cfg, "DoublePressSwitchLayers").as_deref(), Some("250"));
        assert_eq!(parse_flag(&cfg, "MediaLayerDefault").as_deref(), Some("true"));
    }

    #[test]
    fn validate_blocks_empty_oversized_unknown_actions() {
        let ok_btn = || mk_btn("Text", "X", "F1", 1);
        let one = vec![ok_btn()];
        // empty layer panics tiny-dfr: must never leave the app
        assert!(validate_layers(&[], &one).is_err());
        assert!(validate_layers(&one, &[]).is_err());
        // 25 stretch-units break rendering (>24)
        let many = (0..25).map(|_| ok_btn()).collect::<Vec<_>>();
        assert!(validate_layers(&many, &one).is_err());
        let ok24 = (0..24).map(|_| ok_btn()).collect::<Vec<_>>();
        assert!(validate_layers(&ok24, &one).is_ok());
        // unknown action key rejected, valid combo accepted
        let bad = vec![mk_btn("Text", "X", "Nonsense", 1)];
        assert!(validate_layers(&bad, &one).is_err());
        let combo = vec![mk_btn("Text", "TTY1", "LeftCtrl + LeftAlt + F1", 1)];
        assert!(validate_layers(&combo, &one).is_ok());
        // battery mode must be one of the three words
        let bat = vec![mk_btn("Battery", "prozent", "Battery", 1)];
        assert!(validate_layers(&bat, &one).is_err());
        let bat2 = vec![mk_btn("Battery", "both", "Battery", 1)];
        assert!(validate_layers(&bat2, &one).is_ok());
        // spacer rows never need an action
        let sp = vec![mk_btn("Text", "", "", 3), ok_btn()];
        assert!(validate_layers(&sp, &one).is_ok());
    }

    #[test]
    fn spacer_toml_has_no_empty_strings() {
        // Text="" Action="" would render an empty button whose action is
        // undefined; the daemon form is a bare { Stretch = n }.
        let b = mk_btn("Text", "", "", 3);
        assert_eq!(b.toml(), "{ Stretch = 3 }");
    }
}