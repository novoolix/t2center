//! live dashboard: six tile types, each with a 5-minute chart, 1 s
//! refresh, click-to-module, click-chevron to expand, pencil edit mode
//! to pick which tiles show (persisted in config dash_tiles).
//! Read-only: no pkexec needed for any source (the RAPL energy counter
//! is root-only 0400, so that one value goes through the control
//! daemon). Missing hardware -> the tile does not exist at all, in the
//! grid and in the picker. Charts pause while the page is not visible.
use crate::config::AppConfig;
use crate::i18n::tr;
use crate::sensors;
use crate::ui::chart::{Chart, Role};
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// samples kept per series: 5 min at one sample per second
const WIN: usize = 300;

fn pill(label: &str, cls: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(label).build();
    l.add_css_class("t2-pill");
    l.add_css_class(cls);
    l
}

/// One tile: title + status pill, big value (with unit), optional
/// context subtitle, chart strip (compact) / chart (expanded).
struct Tile {
    id: &'static str,
    root: gtk::Box,
    flow: gtk::FlowBoxChild,
    value: gtk::Label,
    unit: gtk::Label,
    subtitle: gtk::Label,
    status: gtk::Label,
    chart: Chart,
    /// series handles in push_series order (tile-specific meaning)
    s: Vec<Rc<RefCell<VecDeque<f64>>>>,
    page: &'static str,
    last_text: RefCell<String>,
    last_cls: RefCell<String>,
/// per-tick throttled milliseconds, ring of the visible minute
    throttle_ms: RefCell<VecDeque<u64>>,
    /// current power-axis ceiling (30 W steps) plus how many ticks the
    /// window stayed one step below it
    power_ref: std::cell::Cell<f64>,
    power_low: std::cell::Cell<u32>,
    /// battery unit mode: -1 unset, 0 percent (capacity known), 1 raw Wh.
    /// a unit flip must clear the histories so percent and Wh never share
    /// one curve within the visible window.
    batt_mode: std::cell::Cell<i8>,
}

impl Tile {
    fn new(id: &'static str, title_key: &str, unit: &str, page: &'static str, window: usize) -> Self {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.add_css_class("t2-card");
        card.add_css_class("card");
        card.set_size_request(230, -1);

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::builder()
            .label(tr(title_key))
            .halign(gtk::Align::Start)
            .build();
        title.add_css_class("caption");
        top.append(&title);
        let spacer = gtk::Label::new(None::<&str>);
        spacer.set_hexpand(true);
        top.append(&spacer);
        let status = pill("", "t2-pill-off");
        status.set_halign(gtk::Align::End);
        status.set_valign(gtk::Align::Start);
        top.append(&status);
        card.append(&top);

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let value = gtk::Label::builder().label("-").build();
        value.add_css_class("t2-value");
        row.append(&value);
        let unit_l = gtk::Label::builder().label(unit).valign(gtk::Align::End).build();
        unit_l.add_css_class("t2-unit");
        row.append(&unit_l);
        card.append(&row);

        let subtitle = gtk::Label::builder().label("").halign(gtk::Align::Start).wrap(true).xalign(0.0).build();
        // HARD cap: an uncapped wrap-label (battery: capacity + wear +
        // grade + runtime) blows the card's natural width so the FlowBox
        // fits only ONE card per line.
        subtitle.set_max_width_chars(22);
        subtitle.set_width_chars(-1);
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");
        card.append(&subtitle);

        let mut chart = Chart::new(window);
        let s = Self::add_series(&mut chart, id);
        chart.finish();
        card.append(&chart.area);

        let root = card;
        let flow = gtk::FlowBoxChild::new();
        flow.add_css_class("activatable");
        // NOTE: the flow child gets its child only after the overlay
        // wrap exists (a parented root adopted by an Overlay trips
        // gtk_overlay_set_child assertions).
        Tile {
            id,
            root,
            flow,
            value,
            unit: unit_l,
            subtitle,
            status,
            chart,
            s,
            page,
            last_text: RefCell::new(String::new()),
            last_cls: RefCell::new(String::new()),
            throttle_ms: RefCell::new(VecDeque::with_capacity(60)),
            power_ref: std::cell::Cell::new(30.0),
            power_low: std::cell::Cell::new(0),
            batt_mode: std::cell::Cell::new(-1),
        }
    }

    /// the approved series set per tile type (chart spec 1..6)
    fn add_series(c: &mut Chart, id: &str) -> Vec<Rc<RefCell<VecDeque<f64>>>> {
        let mut v = Vec::new();
        match id {
            // temperature + every installed fan
            "temp" => {
                v.push(c.push_series(Role::Main, 0, &tr("chart-leg-temp"), 1, &temp_unit_lbl(), 1));
                for i in 0..crate::sensors::fan_rpms().len().max(1) {
                    v.push(c.push_series(Role::Alt, 1, &tr(&format!("fn-live-f{}", i + 1)), if i == 0 { 0 } else { 2 }, " rpm", 0));
                }
            }
            // fan rpm(s): the headline curve (compact strip) is the
            // MEAN of both fans (the card number says "(1 & 2)"); every
            // fan gets its own line and value once the chart is expanded
            "fan" => {
                v.push(c.push_series(Role::Main, 0, "", 1, " rpm", 0));
                for i in 0..crate::sensors::fan_rpms().len().max(1) {
                    v.push(c.push_series(Role::Alt, 0, &tr(&format!("fn-live-f{}", i + 1)), if i == 0 { 0 } else { 2 }, " rpm", 0));
                }
            }
            // package watts + PL1 reference line; the expanded chart
            // adds the whole-CPU load curve (own 0..100 % axis) with its
            // value in the header above the plot
            "power" => {
                v.push(c.push_series(Role::Main, 0, &tr("chart-leg-watts"), 1, " W", 1));
                v.push(c.push_series(Role::Alt, 1, &tr("chart-leg-load"), 3, " %", 0));
            }
            // clock (main) + whole-cpu load (alt)
            "cpu" => {
                v.push(c.push_series(Role::Main, 0, &tr("chart-leg-clock"), 1, " MHz", 0));
                v.push(c.push_series(Role::Alt, 1, &tr("chart-leg-load"), 0, " %", 0));
            }
            // battery: collapsed strip = charge relative to today's
            // reachable max; expanded = same charge curve drawn against
            // the factory design max, so the red band (permanent loss
            // between today's max and factory max) becomes visible.
            // Both variants keep their own history so each mode maps its
            // own percent space; the green gauge follows the mode.
            "batt" => {
                v.push(c.push_series_mode(Role::Main, 0, &tr("chart-leg-battery"), 2, " %", 0, true, false));
                v.push(c.push_series_mode(Role::Main, 0, &tr("chart-leg-batt-factory"), 2, " %", 0, false, true));
                v.push(c.push_series(Role::Alt, 1, &tr("chart-leg-discharge"), 3, " W", 1));
            }
            // throttle milliseconds per tick (Main: this is the curve
            // the collapsed strip shows, matching the big ms number) +
            // the temperature curve (Alt, own axis) with its value in
            // the header and the event markers over the plot
            "throttle" => {
                v.push(c.push_series(Role::Main, 0, &tr("chart-leg-throttle-ms"), 3, " ms", 0));
                v.push(c.push_series(Role::Alt, 1, &tr("chart-leg-temp"), 1, &temp_unit_lbl(), 1));
            }
            // dGPU busy percent
            "gpu" => {
                v.push(c.push_series(Role::Main, 0, &tr("chart-leg-busy"), 1, " %", 0));
            }
            _ => {}
        }
        // fan: the headline curve IS the card number, no legend row for it
        if id == "fan" {
            c.legend_skip_main();
        }
        // battery: the header readouts above the plot already name every
        // value, a legend below only repeats them
        if id == "batt" {
            c.hide_legend();
        }
        v
    }

    fn push(&self, i: usize, v: f64) {
        if let Some(h) = self.s.get(i) {
            self.chart.push(h, v);
            // the history grew: repaint on the next frame. Without this
            // the chart only refreshed when something else invalidated
            // the card (hover, resize), so an expanded chart looked
            // frozen at whatever it last drew.
            self.chart.area.queue_draw();
        }
    }

    /// drop a series history entirely. Used when a tile changes unit
    /// (battery percent vs raw Wh): a history holding samples of the old
    /// unit would render as a unit-mixed curve for the whole window.
    fn clear_hist(&self, i: usize) {
        if let Some(h) = self.s.get(i) {
            h.borrow_mut().clear();
            self.chart.area.queue_draw();
        }
    }

    /// Power-axis ceiling in 30 W steps. It covers a new peak on the spot,
    /// but steps down (one step per settle) only after the window dropped
    /// below the ceiling's step for LOW_TICKS consecutive ticks. An axis
    /// that follows every sample flaps across a step boundary (29.9 vs
    /// 30.1 W); an axis that only ever grows stays pinned to a spike that
    /// already scrolled out.
    fn power_ceiling(prev: f64, low_ticks: u32, window_hi: f64) -> (f64, u32) {
        const STEP: f64 = 30.0;
        const LOW_TICKS: u32 = 20;
        let need = (window_hi / STEP).ceil().max(1.0) * STEP;
        if need > prev {
            return (need, 0);
        }
        // Counting runs while the window no longer needs this ceiling. The
        // window is the five minute max, so a window still filling the
        // ceiling's own step (need == prev) means that step is genuinely
        // correct and the settle restarts: LOW_TICKS then counts real
        // CONSECUTIVE low seconds and noise cannot settle through a band.
        if need < prev {
            let n = low_ticks + 1;
            if n >= LOW_TICKS {
                // one step per settle, never a multi-step collapse
                return ((prev - STEP).max(STEP), 0);
            }
            return (prev, n);
        }
        (prev, 0)
    }

    /// Largest discharge watt value inside the visible window.
    fn window_power_w(&self, latest_w: f64) -> f64 {
        let mut hi = if latest_w.is_finite() { latest_w.abs() } else { 0.0 };
        if let Some(h) = self.s.get(2) {
            for &v in h.borrow().iter() {
                if v.is_finite() {
                    hi = hi.max(v.abs());
                }
            }
        }
        hi
    }

    fn set(&self, value_text: &str, unit: &str, status_key: &str, cls: &str) {
        // unchanged display (the common case: idle machine) => skip text/CSS churn
        let key = format!("{value_text}\u{1}{unit}\u{1}{status_key}");
        if *self.last_text.borrow() != key {
            *self.last_text.borrow_mut() = key;
            self.value.set_text(value_text);
            self.unit.set_text(unit);
            self.status.set_text(&tr(status_key));
        }
        if *self.last_cls.borrow() != cls {
            *self.last_cls.borrow_mut() = cls.to_string();
            for old in ["t2-pill-ok", "t2-pill-warn", "t2-pill-off", "t2-pill-accent"] {
                self.status.remove_css_class(old);
            }
            self.status.add_css_class(cls);
            // the status class drives whole-card dimming: a disabled
            // device is grey EVERYWHERE (pill, big value, unit, curve)
            let off = cls == "t2-pill-off";
            self.chart.set_dim(off);
            if off {
                self.root.add_css_class("t2-card-dim");
            } else {
                self.root.remove_css_class("t2-card-dim");
            }
        }
    }

    fn set_na(&self, unit: &str) {
        self.set("-", unit, "pill-na", "t2-pill-off");
    }
}

/// The tile catalogue. Every id here is pickable; availability follows
/// the hardware, so a 13" machine never sees dGPU or the second fan.
/// UI-Regel: keine Kachel fuer fehlende Hardware.
const TILE_ORDER: [&str; 7] = ["temp", "fan", "power", "cpu", "batt", "throttle", "gpu"];

fn tile_title(id: &str) -> &'static str {
    match id {
        "temp" => "dash-card-temp",
        // a dual-fan machine spells it out in the title: the number is
        // the mean of both fans; a single-fan machine has nothing to
        // average and stays on the plain name
        "fan" if crate::sensors::fan_rpms().len() > 1 => "dash-card-fan-dual",
        "fan" => "dash-card-fan",
        "power" => "dash-card-power",
        "cpu" => "dash-card-cpu",
        "batt" => "dash-card-batt",
        "throttle" => "dash-card-throttle",
        "gpu" => "dash-card-gpu",
        _ => "dash-card-cpu",
    }
}

fn tile_page(id: &str) -> &'static str {
    match id {
        "temp" | "throttle" => "specs",
        "fan" => "fan",
        "power" | "cpu" | "batt" => "power",
        "gpu" => "gpu",
        _ => "overview",
    }
}

/// hardware gate: does this machine have the data source at all?
fn tile_available(id: &str) -> bool {
    match id {
        "gpu" => crate::hwprobe::probe().has(crate::hwprobe::Feature::Dgpu),
        "batt" => std::path::Path::new("/sys/class/power_supply/macsmc-battery").exists(),
        "throttle" => std::path::Path::new("/sys/devices/system/cpu/cpu0/thermal_throttle").exists(),
        "fan" => crate::hwprobe::probe().has(crate::hwprobe::Feature::Fans),
        _ => true,
    }
}

/// default selection when the config is empty: the four values that
/// matter on every machine; gpu joins on machines that have one.
fn default_tiles() -> Vec<String> {
    let mut d: Vec<String> = ["temp", "fan", "power", "batt"]
        .into_iter()
        .filter(|id| tile_available(id))
        .map(String::from)
        .collect();
    if tile_available("gpu") {
        d.push("gpu".into());
    }
    d
}

/// the selected tiles, filtered to what this machine can show. An
/// unset selection (old configs) falls back to the hardware default;
/// an explicit empty selection stays empty.
fn active_tiles(cfg: &AppConfig) -> Vec<String> {
    let sel: Vec<String> = match &cfg.dash_tiles {
        None => default_tiles(),
        Some(v) => v.clone(),
    };
    sel.into_iter().filter(|id| TILE_ORDER.contains(&id.as_str()) && tile_available(id)).collect()
}

// ---- edit-mode mouse reorder (drag and drop) ---------------------------
// GTK4 dropped FlowBox's set_reorderable: the order is maintained by
// hand, one DragSource per tile child plus a single DropTarget on the
// grid. Outside edit mode prepare yields no provider, so no drag can
// ever start and single click (navigate / show-hide toggle) stays
// exactly as it was.

/// Tile ids in display order: the saved drag order first (unknown ids
/// dropped, duplicates ignored), then every catalogue id it does not
/// mention in catalogue order.
fn merged_order(saved: Option<&Vec<String>>) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    if let Some(list) = saved {
        for id in list.iter().map(String::as_str) {
            // keep the catalogue's static strings, never the borrowed ones
            if let Some(s) = TILE_ORDER.iter().copied().find(|s| *s == id) {
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    for id in TILE_ORDER {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Position of a grid child (-1 when the widget is not in this grid).
/// GTK4 keeps no public child-index lookup, so the child list is
/// walked: at most 7 tiles, the bound only guards a runaway loop.
fn child_index(grid: &gtk::FlowBox, child: &gtk::FlowBoxChild) -> i32 {
    for i in 0..64 {
        match grid.child_at_index(i) {
            Some(c) => {
                if c.as_ptr() == child.as_ptr() {
                    return i;
                }
            }
            None => break,
        }
    }
    -1
}

/// Tile ids of the grid children in current visual order.
fn grid_id_order(grid: &gtk::FlowBox, tiles: &[Rc<Tile>]) -> Vec<String> {
    let mut ids = Vec::new();
    for i in 0..64 {
        match grid.child_at_index(i) {
            Some(c) => {
                if let Some(t) = tiles.iter().find(|t| t.flow.as_ptr() == c.as_ptr()) {
                    ids.push(t.id.to_string());
                }
            }
            None => break,
        }
    }
    ids
}

/// Persist the visual order. dash_order holds every available tile id
/// (hidden ones keep their slot), so build and drag see one model.
/// An unchanged order does not rewrite the config file.
fn persist_grid_order(grid: &gtk::FlowBox, tiles: &[Rc<Tile>]) {
    let ids = grid_id_order(grid, tiles);
    let mut cfg = AppConfig::load();
    if cfg.dash_order.as_deref() == Some(ids.as_slice()) {
        return;
    }
    cfg.dash_order = Some(ids);
    if let Err(e) = cfg.save() {
        eprintln!("t2center: dashboard order not saved: {e}");
    }
}

/// Land the dragged child in the hovered slot. The hovered index comes
/// from the pre-removal list: dragging right, the remove shifts the
/// hovered child left and inserting at the hovered index puts the
/// dragged child into the slot it started in; dragging left, inserting
/// at that index takes the hovered slot directly. Either way the
/// dragged child ends under the pointer and the crossed tiles shift
/// into the vacated gap.
fn move_grid_child(grid: &gtk::FlowBox, dragged: &gtk::FlowBoxChild, target: i32) {
    let from = child_index(grid, dragged);
    if from < 0 || target < 0 || target == from {
        return;
    }
    grid.remove(dragged);
    grid.insert(dragged, target);
}

/// Ring the tile under the pointer while an internal drag is in flight
/// (the reorder target). Exactly one child carries the ring at a time.
fn set_drop_highlight(
    grid: &gtk::FlowBox,
    hl: &RefCell<Option<gtk::FlowBoxChild>>,
    dragged: &gtk::FlowBoxChild,
    x: f64,
    y: f64,
) {
    let over = match grid.child_at_pos(x as i32, y as i32) {
        Some(c) if c.as_ptr() != dragged.as_ptr() => Some(c),
        _ => None,
    };
    let same = match (hl.borrow().as_ref(), over.as_ref()) {
        (Some(a), Some(b)) => a.as_ptr() == b.as_ptr(),
        (None, None) => true,
        _ => false,
    };
    if same {
        return;
    }
    if let Some(prev) = hl.borrow_mut().take() {
        prev.remove_css_class("t2-card-drop-target");
    }
    if let Some(c) = over {
        c.add_css_class("t2-card-drop-target");
        *hl.borrow_mut() = Some(c);
    }
}

/// Rebuild the child order from a saved id list (undo of a cancelled
/// drag; ids missing from the list are appended).
fn apply_id_order(grid: &gtk::FlowBox, tiles: &[Rc<Tile>], order: &[String]) {
    grid.remove_all();
    let mut rest: Vec<&Rc<Tile>> = tiles.iter().collect();
    for id in order {
        if let Some(pos) = rest.iter().position(|t| t.id == id) {
            grid.append(&rest[pos].flow);
            rest.remove(pos);
        }
    }
    for t in rest {
        grid.append(&t.flow);
    }
}

/// `nav` switches the stack to the given page id (card click -> module).
pub fn build(nav: Box<dyn Fn(&str)>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    // one single "live" concept: green pill INLINE in front of the
    // caption text on the SAME row, no second badge. Pencil button on
    // the right edge toggles the tile picker (edit mode).
    let head_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    head_row.set_valign(gtk::Align::Center);
    head_row.append(&pill(&tr("dash-live"), "t2-pill-ok"));
    let sub = gtk::Label::builder()
        .label(tr("dash-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    head_row.append(&sub);
    let edit_hint = gtk::Label::builder().label(tr("dash-edit-hint")).halign(gtk::Align::Start).build();
    edit_hint.add_css_class("dim-label");
    edit_hint.set_visible(false);
    head_row.append(&edit_hint);
    let spacer = gtk::Label::new(None::<&str>);
    spacer.set_hexpand(true);
    head_row.append(&spacer);
    let edit_btn = gtk::ToggleButton::builder()
        .icon_name("document-edit-symbolic")
        .tooltip_text(tr("dash-edit"))
        .build();
    edit_btn.add_css_class("flat");
    head_row.append(&edit_btn);
    outer.append(&head_row);

    // card grid
    let grid = gtk::FlowBox::new();
    // single-click activatable (cards are links to their module page)
    grid.set_selection_mode(gtk::SelectionMode::Single);
    grid.set_activate_on_single_click(true);
    // three tiles per row at most: six made every chart too narrow to
    // read a single value off it
    grid.set_max_children_per_line(3);
    grid.set_min_children_per_line(1);
    // NOT homogeneous: homogeneous cells share one height across ALL
    // rows, so expanding the chart in row 2 punched the same hole into
    // row 1. Equal width comes from a width SizeGroup over the children
    // instead; each row then only grows as tall as its own content.
    grid.set_homogeneous(false);
    grid.set_column_spacing(12);
    grid.set_row_spacing(12);
    let tile_widths = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);

    let cfg = AppConfig::load();
    let mut tiles: Vec<Rc<Tile>> = Vec::new();
    for id in merged_order(cfg.dash_order.as_ref()) {
        if !tile_available(id) {
            continue;
        }
        let t = Rc::new(Tile::new(id, tile_title(id), "", tile_page(id), WIN));
        tile_widths.add_widget(&t.flow);
        grid.append(&t.flow);
        tiles.push(t);
    }

    // expand chevron per tile (bottom right): toggles the big chart.
    // The tile body itself stays a link to the module page.
    let mut chevs: Vec<(String, gtk::Button, crate::ui::chart::Chart)> = Vec::new();
    for t in tiles.iter() {
        // the window never changes: both modes show the full five
        // minutes, only the time axis is fisheye-scaled
        t.chart.set_window_label(&tr("dash-window-5m"));
        // translated minute labels under the plot: right edge = now,
        // then one per elapsed minute
        let now = tr("dash-time-now");
        let unit_min = tr("dash-time-min");
        let labels: Vec<String> = (0..(WIN / crate::ui::chart::MINUTE_S))
            .map(|k| {
                if k == 0 {
                    now.clone()
                } else {
                    format!("{k} {unit_min}")
                }
            })
            .collect();
        t.chart.set_time_labels(&labels);
        // value-axis end labels: temperature always on the RIGHT edge,
        // the primary signal on the left, a secondary signal on the right
        match t.id {
            "temp" => {
                t.chart.set_axis_unit(0, crate::units::temp_unit());
                t.chart.set_axis_right(0, true);
                t.chart.set_axis_unit(1, "rpm");
            }
            "fan" => t.chart.set_axis_unit(0, "rpm"),
            "power" => {
                t.chart.set_axis_unit(0, "W");
                t.chart.set_axis_unit(1, "%");
                t.chart.set_axis_right(1, true);
            }
            "cpu" => {
                t.chart.set_axis_unit(0, "GHz");
                t.chart.set_axis_unit(1, "%");
                t.chart.set_axis_right(1, true);
            }
            "batt" => {
                t.chart.set_axis_unit(0, "%");
                t.chart.set_axis_unit(1, "W");
                t.chart.set_axis_right(1, true);
            }
            "throttle" => {
                t.chart.set_axis_unit(0, "ms");
                t.chart.set_axis_unit(1, crate::units::temp_unit());
                t.chart.set_axis_right(1, true);
            }
            "gpu" => t.chart.set_axis_unit(0, "%"),
            _ => {}
        }
        let chev = gtk::Button::builder()
            .icon_name("pan-down-symbolic")
            .css_classes(["flat", "t2-chart-expand"])
            .build();
        let exp = t.chart.expanded_handle();
        let chart = t.chart.clone();
        chev.connect_clicked(move |b| {
            let on = !exp.get();
            exp.set(on);
            chart.area.set_content_height(if on {
                crate::ui::chart::EXPANDED_H
            } else {
                crate::ui::chart::COMPACT_H
            });
            b.set_icon_name(if on { "pan-up-symbolic" } else { "pan-down-symbolic" });
            chart.area.queue_draw();
        });
        // expanded charts grow one tile only: without this the FlowBox
        // stretches every child in the row to the tallest one
        t.flow.set_valign(gtk::Align::Start);
        let ov = gtk::Overlay::new();
        ov.set_child(Some(&t.root));
        ov.add_overlay(&chev);
        chev.set_halign(gtk::Align::End);
        chev.set_valign(gtk::Align::End);
        chevs.push((t.id.to_string(), chev.clone(), t.chart.clone()));
        t.flow.set_child(Some(&ov));
    }

    // test hook: expand the named tiles (comma separated ids) shortly
    // after show, deterministic proof of the expanded chart layout
    if let Ok(ids) = crate::test_hook("T2CENTER_TEST_EXPAND") {
        let ids: Vec<String> = ids.split(',').map(|x| x.trim().to_string()).collect();
        let snaps: Vec<(String, gtk::Button, crate::ui::chart::Chart)> = chevs
            .into_iter()
            .filter(|(id, _, _)| ids.iter().any(|i| i == id))
            .collect();
        glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
            for (_id, b, chart) in snaps {
                chart.set_expanded(true);
                chart.set_window_label(&tr("dash-window-5m"));
                b.set_icon_name("pan-up-symbolic");
            }
        });
    }

    // per-tile "shown" mark for edit mode (object-select badge)
    let marks: Vec<gtk::Image> = tiles
        .iter()
        .map(|t| {
            let img = gtk::Image::from_icon_name("object-select-symbolic");
            img.add_css_class("t2-edit-mark");
            img.set_halign(gtk::Align::Start);
            img.set_valign(gtk::Align::Start);
            if let Some(ov) = t.flow.child().and_downcast::<gtk::Overlay>() {
                ov.add_overlay(&img);
            }
            img
        })
        .collect();

    let nav: Rc<dyn Fn(&str)> = Rc::new(nav);
    let editing = Rc::new(Cell::new(false));
    let active: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(active_tiles(&cfg)));

    // apply mode + selection: edit mode shows EVERY available tile and
    // marks the selected ones; normal mode shows only the selection.
    let apply: Rc<dyn Fn(bool)> = {
        let tiles = tiles.clone();
        let marks = marks.clone();
        let grid = grid.clone();
        let editing = editing.clone();
        let active = active.clone();
        let edit_hint = edit_hint.clone();
        Rc::new(move |edit: bool| {
            let act = active.borrow();
            for (i, t) in tiles.iter().enumerate() {
                let on = act.iter().any(|id| id == t.id);
                t.flow.set_visible(edit || on);
                marks[i].set_visible(edit && on);
                // in BOTH modes the dim class only ever marks "off":
                // tick refresh re-adds it for genuinely disabled devices
                if on {
                    t.root.remove_css_class("t2-card-dim");
                } else if edit {
                    t.root.add_css_class("t2-card-dim");
                }
            }
            editing.set(edit);
            edit_hint.set_visible(edit);
            grid.unselect_all();
        })
    };
    apply(false);
    // test hook: open the tile picker shortly after show (the hook
    // puts the page in edit mode without a real pencil click)
    if crate::test_hook("T2CENTER_TEST_EDIT_OPEN").is_ok() {
        let b = edit_btn.clone();
        let ap = apply.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
            b.set_active(true);
            // emit_clicked() on a ToggleButton toggles the state it just
            // set and lands back in normal mode; drive the mode directly.
            ap(true);
        });
    }
    edit_btn.connect_clicked({
        let apply = apply.clone();
        move |b| apply(b.is_active())
    });
    {
        let apply = apply.clone();
        let tiles = tiles.clone();
        let active = active.clone();
        let editing = editing.clone();
        let gridc = grid.clone();
        grid.connect_child_activated(move |_g, child| {
            // GTK wrapper objects are not identity-stable: compare the
            // widgets themselves (ptr::eq here silently matched nothing
            // and edit mode clicks did nothing at all).
            let hit = tiles.iter().find(|t| t.flow.as_ptr() == child.as_ptr()).cloned();
            if editing.get() {
                if let Some(t) = hit {
                    let mut act = active.borrow_mut();
                    if let Some(pos) = act.iter().position(|id| id == t.id) {
                        act.remove(pos);
                    } else {
                        act.push(t.id.to_string());
                    }
                    let mut newcfg = AppConfig::load();
                    newcfg.dash_tiles = Some(act.clone());
                    let _ = newcfg.save();
                }
                apply(true);
            } else if let Some(t) = hit {
                (nav)(t.page);
            }
            gridc.unselect_child(child);
        });
    }

    // ---- edit-mode mouse reorder -------------------------------------
    // DragSource per tile: prepare only hands out a provider while the
    // pencil toggle is on, so a normal-mode press never becomes a drag.
    // A press WITHOUT movement still fires child-activated (edit toggle
    // / navigate); only crossing the DnD threshold starts the reorder.
    {
        let drag_state: Rc<RefCell<Option<gtk::FlowBoxChild>>> = Rc::new(RefCell::new(None));
        // child order when the drag began: a cancelled drag restores it
        let order_at_start: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        // ring on the tile under the pointer during the flight
        let hl: Rc<RefCell<Option<gtk::FlowBoxChild>>> = Rc::new(RefCell::new(None));
        let grid_dt = grid.clone();
        let tiles_dnd: Vec<Rc<Tile>> = tiles.clone();
        for t in tiles.iter() {
            let child = t.flow.clone();
            let id = t.id.to_string();
            let ds = gtk::DragSource::builder()
                .actions(gtk::gdk::DragAction::MOVE)
                .build();
            {
                let editing = editing.clone();
                ds.connect_prepare(move |_, _, _| {
                    if !editing.get() {
                        return None;
                    }
                    Some(gtk::gdk::ContentProvider::for_value(&id.to_value()))
                });
            }
            {
                let state = drag_state.clone();
                let start = order_at_start.clone();
                let grid = grid_dt.clone();
                let tiles = tiles_dnd.clone();
                let child = child.clone();
                ds.connect_drag_begin(move |src, _| {
                    *state.borrow_mut() = Some(child.clone());
                    *start.borrow_mut() = grid_id_order(&grid, &tiles);
                    child.add_css_class("t2-card-dragging");
                    src.set_icon(Some(&gtk::WidgetPaintable::new(Some(&child))), 0, 0);
                });
            }
            {
                // cancelled (escape, dropped nowhere): put every child
                // back where the drag found it, save nothing
                let state = drag_state.clone();
                let start = order_at_start.clone();
                let grid = grid_dt.clone();
                let tiles = tiles_dnd.clone();
                let child = child.clone();
                let hl = hl.clone();
                ds.connect_drag_cancel(move |_, _, _| {
                    *state.borrow_mut() = None;
                    child.remove_css_class("t2-card-dragging");
                    if let Some(prev) = hl.borrow_mut().take() {
                        prev.remove_css_class("t2-card-drop-target");
                    }
                    let list = start.borrow().clone();
                    apply_id_order(&grid, &tiles, &list);
                    true
                });
            }
            {
                let state = drag_state.clone();
                let child = child.clone();
                let grid = grid_dt.clone();
                let tiles = tiles_dnd.clone();
                let hl = hl.clone();
                ds.connect_drag_end(move |_, _, success| {
                    *state.borrow_mut() = None;
                    child.remove_css_class("t2-card-dragging");
                    if let Some(prev) = hl.borrow_mut().take() {
                        prev.remove_css_class("t2-card-drop-target");
                    }
                    if success {
                        persist_grid_order(&grid, &tiles);
                    }
                });
            }
            child.add_controller(ds);
        }
        // one DropTarget for the whole grid: motion only rings the tile
        // under the pointer, the reorder itself happens on drop, so the
        // drag gesture never loses its source widget mid-flight
        let dt = gtk::DropTarget::new(glib::Type::STRING, gtk::gdk::DragAction::MOVE);
        dt.set_preload(true);
        {
            let state = drag_state.clone();
            let hl = hl.clone();
            let grid = grid_dt.clone();
            dt.connect_motion(move |_, x, y| {
                let dragged = match state.borrow().as_ref() {
                    Some(c) => c.clone(),
                    // no internal drag in flight: refuse everything else
                    None => return gtk::gdk::DragAction::empty(),
                };
                set_drop_highlight(&grid, &hl, &dragged, x, y);
                gtk::gdk::DragAction::MOVE
            });
        }
        {
            let state = drag_state.clone();
            let hl = hl.clone();
            let grid = grid_dt.clone();
            dt.connect_drop(move |_, _, x, y| {
                let dragged = match state.borrow().as_ref() {
                    Some(c) => c.clone(),
                    None => return false,
                };
                if let Some(prev) = hl.borrow_mut().take() {
                    prev.remove_css_class("t2-card-drop-target");
                }
                if let Some(target) = grid.child_at_pos(x as i32, y as i32) {
                    if target.as_ptr() != dragged.as_ptr() {
                        move_grid_child(&grid, &dragged, child_index(&grid, &target));
                    }
                }
                true
            });
        }
        grid.add_controller(dt);
    }

    outer.append(&grid);

    // Footer: where the data comes from (info popover, never a tooltip).
    // Plus the machine uptime in the same caption line style: a figure
    // every dashboard reader expects but no tile is worth for it. It gets
    // its own row: sharing the source row squeezed it off-screen once the
    // caption wrapped.
    let note = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    note.append(&info::caption("dash-graph-caption"));
    outer.append(&note);
    let up_lbl = gtk::Label::builder().label("").halign(gtk::Align::Start).build();
    up_lbl.add_css_class("caption");
    up_lbl.add_css_class("dim-label");
    if let Some(s) = sensors::uptime_secs() {
        up_lbl.set_text(&format!("{} {}", tr("dash-uptime-caption"), format_uptime(s)));
    }
    outer.append(&up_lbl);
    let note = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    note.append(&info::caption("dash-source-caption"));
    let (info_btn, info_pop) = info::info_button_ex("dash-source-body", false);
    note.append(&info_btn);
    // test hook: open the popover shortly after show (screenshot tests)
    if crate::test_hook("T2CENTER_TEST_OPEN_POPOVER").is_ok() {
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || {
            info_pop.popup();
        });
    }
    note.set_margin_top(6);
    outer.append(&note);

    // cross-module advisories (contradictory settings)
    let adv_box = crate::ui::advisory::banner_card();
    outer.append(&adv_box.inner);
    adv_box.update(&crate::ui::advisory::live());

    // untested OS/kernel combo -> persistent red hint right up top
    let hw = crate::hwprobe::probe();
    if !hw.os_supported || !hw.kernel_t2 {
        let warn = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
        warn.add_css_class("t2-card");
        warn.set_margin_top(6);
        warn.set_margin_bottom(6);
        let img = gtk::Image::builder().icon_name("dialog-warning-symbolic").build();
        img.add_css_class("error");
        warn.append(&img);
        // an unsupported OS AND a non-t2 kernel showed only the OS
        // message: the actionable kernel hint install linux-t2 was
        // silently dropped exactly on the machines that need it most.
        for key in [
            if !hw.os_supported { Some("hw-os-unsupported") } else { None },
            if !hw.kernel_t2 { Some("hw-kernel-unsupported") } else { None },
        ]
        .into_iter()
        .flatten()
        {
            let lbl = gtk::Label::builder().label(tr(key)).wrap(true).xalign(0.0).build();
            warn.append(&lbl);
        }
        let dev = gtk::Label::builder().label(tr("hw-dev-hint")).wrap(true).xalign(0.0).build();
        dev.add_css_class("caption");
        dev.add_css_class("dim-label");
        warn.append(&dev);
        outer.insert_child_after(&warn, Some(&head_row));
    }

    // refresh: every active tile, one sample per second. Inactive tiles
    // cost nothing. Charts pause while the page is not visible: a hidden page must not sample, store or repaint.
    let tick = Tiles { tiles: tiles.clone(), active: active.clone(), last_energy: Cell::new(None), prev_throttle: Cell::new(None) };
    refresh_tick(&tick, true);
    let weak = outer.downgrade();
    let was_hidden = Cell::new(false);
    glib::timeout_add_local(std::time::Duration::from_millis(1000), move || {
        // After a UI rebuild the old page's widgets are gone -> stop ticking.
        let Some(outer) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        // charts pause while the page is not visible: no
        // sensor reads, no history growth, no redraws on a hidden page.
        if !outer.is_visible() {
            was_hidden.set(true);
            return glib::ControlFlow::Continue;
        }
        // returning from a hidden gap: re-seed every cumulative baseline
        // so the first visible tick never averages or accumulates over
        // the paused interval (watts, cpu load, throttle ms).
        if was_hidden.replace(false) {
            tick.last_energy.set(None);
            tick.prev_throttle.set(None);
            sensors::cpu_load_rebaseline();
        }
        refresh_tick(&tick, false);
        adv_box.update(&crate::ui::advisory::live());
        // uptime line below the tiles: recomputed per tick (cheap read),
        // repainted only when the rendered text actually changes
        if let Some(s) = sensors::uptime_secs() {
            let txt = format!("{} {}", tr("dash-uptime-caption"), format_uptime(s));
            if up_lbl.label().as_str() != txt.as_str() {
                up_lbl.set_text(&txt);
            }
        }
        glib::ControlFlow::Continue
    });

    outer.upcast()
}

/// Tick body: all live tiles plus the throttle/energy bookkeeping the
/// delta math needs between ticks.
struct Tiles {
    tiles: Vec<Rc<Tile>>,
    active: Rc<RefCell<Vec<String>>>,
    /// last raw RAPL energy counter (microjoules), for the watts delta
    last_energy: Cell<Option<(u64, std::time::Instant)>>,
    /// last cumulative throttle counters (count, ms)
    prev_throttle: Cell<Option<(u64, u64)>>,
}

impl Tiles {
    fn on(&self, id: &str) -> bool {
        self.active.borrow().iter().any(|t| t == id)
    }
    fn tile(&self, id: &str) -> Option<Rc<Tile>> {
        self.tiles.iter().find(|t| t.id == id).cloned()
    }
}

/// Fixed rpm axis from the hardware: 0 up to the highest fan ceiling
/// the machine reports. Falls back to a sane desktop maximum when the
/// sensor has no limits (then the curve simply looks low).
/// ms axis ceiling for the throttle tile: a stepped scale. A quiet run
/// must NOT be blown up (a few milliseconds against a 250 ms window
/// would look like violent throttling), but a real event must be
/// readable the second it happens.
fn ms_axis_ceil(hi_ms: f64) -> f64 {
    if !(hi_ms.is_finite()) || hi_ms <= 0.0 {
        return 50.0;
    }
    if hi_ms <= 10.0 {
        10.0
    } else if hi_ms <= 50.0 {
        50.0
    } else if hi_ms <= 250.0 {
        250.0
    } else {
        (hi_ms / 250.0).ceil() * 250.0
    }
}

/// Series unit suffix for a temperature curve (leading space kept for
/// the small print next to the value).
fn temp_unit_lbl() -> String {
    format!(" {}", crate::units::temp_unit())
}

fn fan_axis() -> (f64, f64) {
    (0.0, sensors::fan_max_rpm().unwrap_or(6000) as f64)
}

fn refresh_tick(t: &Tiles, first: bool) {
    let rpms = sensors::fan_rpms();
    let temp = sensors::cpu_package_temp();
    // /proc/stat deltas re-seed their baseline on every call, so the
    // load percent is sampled exactly once per tick and shared by the
    // tiles that show it
    let load_pct = sensors::cpu_load_pct();

    // fan target curve needs the daemon's config + the rpm bounds
    if let Some(tile) = t.tile("temp").filter(|_| t.on("temp")) {
        match temp {
            Some(tv) => {
                let (pk, pc) = temp_pill(tv);
                {
                    // fixed full-scale axis: 0 at the bottom, 110 at the
                    // top (in the chosen display unit), always the whole
                    // span, so the axis never zooms into a window
                    let (flo, fhi) = (crate::units::temp(0.0), crate::units::temp(110.0));
                    tile.chart.set_fixed_scale(0, flo, fhi);
                    // fan curves inside this tile share the hardware rpm
                    // ceiling, not an auto window
                    let (flo2, fhi2) = fan_axis();
                    tile.chart.set_fixed_scale(1, flo2, fhi2);
                }
                tile.push(0, crate::units::temp(tv));
                for (i, r) in rpms.iter().enumerate() {
                    tile.push(1 + i, *r as f64);
                }
                tile.set(&format!("{:.0}", crate::units::temp(tv)), crate::units::temp_unit(), pk, pc);
            }
            None => tile.set_na(crate::units::temp_unit()),
        }
    }

    if let Some(tile) = t.tile("fan").filter(|_| t.on("fan")) {
        match rpms.first() {
            Some(_) => {
                let top = rpms.iter().copied().max().unwrap_or(0);
                let (pk, pc) = if top == 0 { ("pill-off", "t2-pill-off") } else { ("pill-ok", "t2-pill-ok") };
                // headline curve and big number: the MEAN of all fans
                // (the card title says "(1 & 2)" with the mean marker)
                let mean = rpms.iter().copied().sum::<u32>() as f64 / rpms.len() as f64;
                tile.push(0, mean);
                for (i, rv) in rpms.iter().enumerate() {
                    tile.push(1 + i, *rv as f64);
                }
                let (flo, fhi) = fan_axis();
                tile.chart.set_fixed_scale(0, flo, fhi);
                tile.set(&format!("{mean:.0}"), "rpm", pk, pc);
            }
            None => tile.set_na("rpm"),
        }
    }

            // package watts: the RAPL counter is root-only, so the sample comes
    // from the control daemon; watts = counter delta over the tick gap.
    if t.on("power") {
        if let Some(tile) = t.tile("power") {
            let pl1 = sensors::pl1_limit_w();
            if pl1 < f64::MAX {
                tile.chart.set_hline(pl1, &tr("chart-leg-pl1"));
            } else {
                // no (or removed) PL1 cap: drop any stale reference line
                tile.chart.set_hline(f64::NAN, "");
            }
            match sensors::package_energy_uj() {
                Some(e) => {
                    let now = std::time::Instant::now();
                    let prev = t.last_energy.replace(Some((e, now)));
                    if let Some((pe, pt)) = prev {
                        let dt = (now - pt).as_secs_f64();
                        if let Some(w) = sensors::watts_between(pe, e, dt) {
                            tile.push(0, w);
                            let cls = if w > pl1 { "t2-pill-warn" } else { "t2-pill-ok" };
                            let pk = if w > pl1 { "pill-warm" } else { "pill-ok" };
                            tile.set(&format!("{w:.1}"), "W", pk, cls);
                        }
                    } else if first {
                        tile.set_na("W");
                    }
                    // CPU load percent rides its own 0..100 axis; its
                    // value shows up automatically as the small header
                    // readout above the expanded plot (Alt series rule)
                    if let Some(l) = load_pct {
                        tile.push(1, l);
                    }
                    tile.chart.set_fixed_scale(1, 0.0, 100.0);
                }
                None => tile.set_na("W"),
            }
        }
    }

    if let Some(tile) = t.tile("cpu").filter(|_| t.on("cpu")) {
        if let Some((_lo, hi)) = sensors::cpu_freq_bounds_ghz() {
            // zero-based axis with a snapped ceiling (the governor
            // ceiling moves with battery/TDP; samples can only raise
            // hi). A min..max window crop amplifies per-second clock
            // noise into zigzag.
            let mut hi = hi.clamp(0.4, 6.0);
            {
                let h = tile.s[0].borrow();
                for &v in h.iter() {
                    if v > hi && v < 6.5 {
                        hi = v;
                    }
                }
            }
            tile.chart.set_fixed_scale(0, 0.0, (hi * 2.0).ceil() / 2.0);
        }
        match sensors::cpu_avg_freq_mhz() {
            Some(m) => {
                tile.push(0, m / 1000.0);
                match load_pct {
                    Some(l) => tile.push(1, l),
                    None => {}
                }
                tile.chart.set_fixed_scale(1, 0.0, 100.0);
                tile.set(&format!("{:.1}", m / 1000.0), "GHz", "pill-ok", "t2-pill-ok");
            }
            None => tile.set_na("GHz"),
        }
    }

    if let Some(tile) = t.tile("batt").filter(|_| t.on("batt")) {
        match sensors::battery_info() {
            Some(b) => {
                let (pk, cls) = match b.status.as_str() {
                    "Charging" => ("pill-charging", "t2-pill-accent"),
                    "Full" | "Not charging" => ("pill-full", "t2-pill-ok"),
                    "Discharging" => ("pill-discharging", "t2-pill-warn"),
                    _ => ("pill-na", "t2-pill-off"),
                };
                // headline and green header value = charge relative to the
                // still reachable max (what "how full is it now" means on a
                // worn pack); the expanded chart draws the same charge in
                // design-capacity space so the red band shows what the pack
                // permanently lost between factory-new and today's max.
                let design = b.design_wh;
                let cap_now = b.energy_full_wh;
                let pct_now = cap_now
                    .filter(|f| *f > 0.0)
                    .map(|f| (b.energy_now_wh / f * 100.0).clamp(0.0, 100.0));
                let pct_design = design
                    .filter(|f| *f > 0.0)
                    .map(|f| (b.energy_now_wh / f * 100.0).clamp(0.0, 100.0));
                let est = b
                    .minutes_left
                    .map(|m| {
                        let lbl = if b.status.eq_ignore_ascii_case("Charging") {
                            tr("sp-batt-chargestime")
                        } else {
                            tr("dash-batt-runtime")
                        };
                        format!("{lbl} {}h {:02}min", m / 60, m % 60)
                    })
                    .unwrap_or_default();
                // subtitle: only what the header cannot show (runtime left)
                tile.subtitle.set_text(&est);
                match (pct_now, pct_design) {
                    (Some(pn), Some(pd)) => {
                        // unit flip (Wh -> percent): series 0/1 carry the
                        // capacity quantity, so their history would mix
                        // percent and Wh samples for a full window and must
                        // go. series 2 is discharge W in BOTH modes and its
                        // window-derived ceiling survives the switch:
                        // nothing here may touch it, or a capacity value
                        // that flickers Some/None would empty the whole
                        // tile every second.
                        if tile.batt_mode.get() != 0 {
                            tile.batt_mode.set(0);
                            tile.clear_hist(0);
                            tile.clear_hist(1);
                        }
                        tile.chart.set_fixed_scale(0, 0.0, 100.0);
                        tile.chart.set_axis_unit(0, "%");
                        // green fill up to the charge in design space (the
                        // axis the expanded chart is drawn on)
                        tile.chart.set_gauge(pd);
                        tile.push(0, pn);
                        tile.push(1, pd);
                        tile.push(2, b.power_w.abs());
                        let (ceil, low) = Tile::power_ceiling(
                            tile.power_ref.get(),
                            tile.power_low.get(),
                            tile.window_power_w(b.power_w.abs()),
                        );
                        tile.power_ref.set(ceil);
                        tile.power_low.set(low);
                        tile.chart.set_fixed_scale(1, 0.0, ceil);
                        // header values (expanded chart top, larger font):
                        // green current charge (same number as collapsed),
                        // today's max vs factory max, wear with its grade
                        let mut extras: Vec<(String, String, u8)> = Vec::new();
                        extras.push((tr("chart-head-batt-now"), format!("{pn:.0} %"), 2));
                        if let (Some(d), Some(f)) = (design, cap_now) {
                            extras.push((tr("chart-head-batt-now-max"), format!("{f:.1} Wh"), 1));
                            extras.push((tr("chart-head-batt-factory-max"), format!("{d:.1} Wh"), 0));
                        }
                        if let Some(v) = b.soh_pct {
                            // grade text is the name (legend: "Zustand gut"),
                            // the value is the state of health percent
                            extras.push((tr(sensors::soh_grade(v)), format!("{v:.0} %"), 3));
                        }
                        tile.chart.set_extras(&extras);
                        // capacity band (expanded only): today's max ..
                        // factory max shaded red, loss labelled
                        match (design, cap_now, b.soh_pct) {
                            (Some(d), Some(f), Some(soh)) if d > 0.0 && f > 0.0 && soh < 99.5 => {
                                let top = (f / d * 100.0).clamp(0.0, 100.0);
                                tile.chart.set_band(top, 100.0, &format!("-{:.0} %", 100.0 - soh), &tr("chart-leg-batt-lost"));
                            }
                            _ => {
                                // no measurable capacity loss (or SoH
                                // unknown): only the red band goes, the
                                // green charge gauge stays at the valid
                                // percent painted above
                                tile.chart.clear_band();
                            }
                        }
                        tile.set(&format!("{pn:.0}"), "%", pk, cls);
                    }
                    _ => {
                        tile.chart.clear_band();
                        tile.chart.set_extras(&[]);
                        tile.chart.set_gauge(f64::NAN);
                        // capacity unknown: the tile switches from percent
                        // to raw Wh. Only the percent series (0/1) and the
                        // percent scale must go: axis 1 carries discharge W
                        // in both modes, so its history and ceiling survive
                        // the switch.
                        if tile.batt_mode.get() != 1 {
                            tile.batt_mode.set(1);
                            tile.clear_hist(0);
                            tile.clear_hist(1);
                        }
                        tile.chart.clear_fixed_scale(0);
                        // the axis label must follow the unit being drawn
                        tile.chart.set_axis_unit(0, "Wh");
                        tile.push(0, b.energy_now_wh);
                        tile.push(1, b.energy_now_wh);
                        tile.push(2, b.power_w.abs());
                        let (ceil, low) = Tile::power_ceiling(
                            tile.power_ref.get(),
                            tile.power_low.get(),
                            tile.window_power_w(b.power_w.abs()),
                        );
                        tile.power_ref.set(ceil);
                        tile.power_low.set(low);
                        tile.chart.set_fixed_scale(1, 0.0, ceil);
                        tile.set(&format!("{:.1}", b.energy_now_wh), "Wh", pk, cls);
                    }
                }
            }
            None => {
                tile.subtitle.set_text("");
                tile.chart.clear_band();
                tile.chart.set_extras(&[]);
                tile.chart.set_gauge(f64::NAN);
                tile.set_na("%");
            }
        }
    }

    if let Some(tile) = t.tile("throttle").filter(|_| t.on("throttle")) {
        // marks and series are pushed in lockstep: the mark ring and the
        // series history are only ever aligned if BOTH branches push a
        // sample every tick. a temperature gap pushes NaN (the polyline
        // and the auto range both ignore non-finite values) so the red
        // ticks never drift out of their columns.
        //
        // a missing throttle sensor keeps the previous counter: the
        // accumulated throttle time across the gap is real, and dropping
        // the baseline would report the next event as 0 ms.
        let throttle_sample = match sensors::package_throttle() {
            Some((c, ms)) => {
                let prev = t.prev_throttle.replace(Some((c, ms)));
                match prev {
                    // both counters must keep rising: a sysfs re-creation
                    // resets them and the delta across it is meaningless
                    Some((pc, pms)) if ms >= pms && c >= pc => ms - pms,
                    _ => 0,
                }
            }
            None => 0,
        };
        // a tick annotates the curve: without a temperature sample there
        // is nothing to annotate, so the mark stays off (the ms ring below
        // still counts the throttled time)
        tile.chart.push_mark(throttle_sample > 0 && temp.is_some());
        tile.chart.set_marks_on(true);
        {
            let mut m = tile.throttle_ms.borrow_mut();
            while m.len() >= 60 {
                m.pop_front();
            }
            m.push_back(throttle_sample);
        }
        // series 0 = throttled ms (the collapsed strip shows this curve,
        // matching the big ms number), series 1 = temperature on its own
        // full-scale axis, only visible once the chart is expanded
        tile.push(0, throttle_sample as f64);
        tile.push(1, temp.map(crate::units::temp).unwrap_or(f64::NAN));
        {
            let mut hi = throttle_sample as f64;
            for &v in tile.s[0].borrow().iter() {
                if v.is_finite() {
                    hi = hi.max(v);
                }
            }
            let (flo, fhi) = (crate::units::temp(0.0), crate::units::temp(110.0));
            tile.chart.set_fixed_scale(0, 0.0, ms_axis_ceil(hi));
            tile.chart.set_fixed_scale(1, flo, fhi);
        }
        // big value = throttled ms inside the visible minute
        let window_ms = tile.throttle_ms.borrow().iter().sum::<u64>();
        tile.subtitle.set_text(&tr("dash-throttle-caption"));
        if temp.is_some() {
            let cls = if window_ms > 0 { "t2-pill-warn" } else { "t2-pill-ok" };
            let pk = if window_ms > 0 { "pill-warm" } else { "pill-ok" };
            tile.set(&format!("{window_ms}"), "ms", pk, cls);
        } else {
            tile.set_na("ms");
        }
    }

    if let Some(tile) = t.tile("gpu").filter(|_| t.on("gpu")) {
        let (present, power, blacklisted) = sensors::dgpu_state();
        if blacklisted || !present {
            tile.set_na("%");
        } else {
            match sensors::gpu_busy_percent() {
                Some(b) => {
                    tile.chart.set_fixed_scale(0, 0.0, 100.0);
                    tile.push(0, b as f64);
                    let cls = if power.eq_ignore_ascii_case("D0") { "t2-pill-warn" } else { "t2-pill-ok" };
                    let pk = if power.eq_ignore_ascii_case("D0") { "dash-gpu-on" } else { "dash-gpu-sleep" };
                    tile.set(&format!("{b}"), "%", pk, cls);
                }
                None => {
                    let pk = if power.eq_ignore_ascii_case("D0") { "dash-gpu-on" } else { "dash-gpu-sleep" };
                    tile.set("-", "%", pk, if power.eq_ignore_ascii_case("D0") { "t2-pill-warn" } else { "t2-pill-ok" });
                }
            }
        }
    }
}

/// uptime as "Xd HHh MMm" (days only once present); locale-neutral digits
pub fn format_uptime(secs: u64) -> String {
    let d = secs / 86400;
    let h = (secs % 86400) / 3600;
    let m = (secs % 3600) / 60;
    if d > 0 {
        format!("{d}d {h:02}h {m:02}m")
    } else {
        format!("{h:02}h {m:02}m")
    }
}

fn temp_pill(t: f64) -> (&'static str, &'static str) {
    if t >= 90.0 {
        ("pill-hot", "t2-pill-warn")
    } else if t >= 65.0 {
        ("pill-warm", "t2-pill-warn")
    } else {
        ("pill-ok", "t2-pill-ok")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_order_keeps_saved_first_and_appends_the_rest() {
        let saved = vec!["gpu".to_string(), "nonsense".to_string(), "temp".to_string(), "gpu".to_string()];
        let o = merged_order(Some(&saved));
        assert_eq!(&o[..2], &["gpu", "temp"][..]);
        assert_eq!(o.len(), TILE_ORDER.len());
        for id in TILE_ORDER {
            assert!(o.contains(&id), "{id} missing");
        }
        // no saved order: the catalogue order verbatim
        assert_eq!(merged_order(None), TILE_ORDER.to_vec());
        assert_eq!(merged_order(Some(&Vec::new())), TILE_ORDER.to_vec());
    }

    #[test]
    fn power_ceiling_jumps_up_at_once_and_only_drifts_down() {
        // a new peak is covered immediately
        assert_eq!(Tile::power_ceiling(30.0, 0, 145.0).0, 150.0);
        // a value near a step boundary does not flap the axis
        assert_eq!(Tile::power_ceiling(60.0, 0, 31.0).0, 60.0);
        assert_eq!(Tile::power_ceiling(60.0, 0, 29.0).0, 60.0);
        // a spike that scrolled out steps down only after the window's own
        // step stayed below the ceiling, one step per settle, never at once
        let mut ceil = 150.0;
        let mut low = 0;
        for _ in 0..19 {
            (ceil, low) = Tile::power_ceiling(ceil, low, 5.0);
        }
        assert_eq!((ceil, low), (150.0, 19));
        (ceil, low) = Tile::power_ceiling(ceil, low, 5.0);
        // settled: exactly one step down, never a multi-step collapse
        assert_eq!((ceil, low), (120.0, 0));
        for _ in 0..20 {
            (ceil, low) = Tile::power_ceiling(ceil, low, 5.0);
        }
        assert_eq!(ceil, 90.0);
        // the floor stays at one step
        for _ in 0..200 {
            (ceil, low) = Tile::power_ceiling(ceil, low, 0.0);
        }
        assert_eq!(ceil, 30.0);
    }

    #[test]
    fn power_ceiling_does_not_settle_through_a_boundary_hover() {
        // load flickering around the step boundary (118..122 W under a
        // 150 W ceiling) must not accumulate a settle: the ticks inside
        // the ceiling's own step reset the counter, so 20 CONSECUTIVE
        // low seconds stay the price of a step down
        let mut ceil = 150.0;
        let mut low = 0;
        for _ in 0..400 {
            for w in [118.0, 122.0] {
                (ceil, low) = Tile::power_ceiling(ceil, low, w);
            }
        }
        assert_eq!((ceil, low), (150.0, 0));
    }

    #[test]
    fn tile_selection_filters_unavailable_and_unknown() {
        let mut cfg = AppConfig::default();
        cfg.dash_tiles = Some(vec!["temp".into(), "nonsense".into()]);
        let sel = active_tiles(&cfg);
        assert!(sel.contains(&"temp".to_string()));
        assert!(!sel.iter().any(|t| t == "nonsense"));
        // gpu only when the machine has one; never duplicate
        if !tile_available("gpu") {
            cfg.dash_tiles = Some(vec!["gpu".into()]);
            assert!(!active_tiles(&cfg).iter().any(|t| t == "gpu"));
        }
        // an explicit empty selection stays empty (the user hid all tiles)
        cfg.dash_tiles = Some(vec![]);
        assert!(active_tiles(&cfg).is_empty());
        // an unset selection falls back to the hardware default
        cfg.dash_tiles = None;
        let d = active_tiles(&cfg);
        assert!(d.iter().any(|t| t == "temp"));
    }

    #[test]
    fn throttle_ms_axis_steps_stay_coarse_when_quiet() {
        // quiet: nothing throttled, the axis must not zoom into jitter
        assert_eq!(ms_axis_ceil(0.0), 50.0);
        assert_eq!(ms_axis_ceil(-3.0), 50.0);
        assert_eq!(ms_axis_ceil(f64::NAN), 50.0);
        // a small event snaps one step up, never to the sample itself
        assert_eq!(ms_axis_ceil(4.0), 10.0);
        assert_eq!(ms_axis_ceil(12.0), 50.0);
        assert_eq!(ms_axis_ceil(240.0), 250.0);
        // big events keep the 250 ms ladder
        assert_eq!(ms_axis_ceil(251.0), 500.0);
        assert_eq!(ms_axis_ceil(1400.0), 1500.0);
    }
}
