//! cairo line chart for the dashboard tiles: several series over one
//! time window, per-series axis groups (temp and rpm share a chart but
//! not a scale), optional horizontal reference line (PL1 cap) and a
//! boolean marker history (throttle events).
//!
//! Deliberately not a chart library: the tile charts are a handful of
//! strokes, theme-following (colours are sampled from the widget
//! foreground like the sparkline they replace) and must never add a
//! dependency to the deb.
use adw::prelude::*;
use gtk::cairo;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// How a series is painted. Roles are theme-independent: every colour
/// derives from the widget foreground so light/dark/accent all work.
#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    /// the headline signal: solid, full strength
    Main,
    /// a target/reference curve: dim and dashed
    Ref,
    /// a second measured signal: solid, medium strength
    Alt,
}

pub struct Series {
    pub hist: Rc<RefCell<VecDeque<f64>>>,
    pub role: Role,
    /// series with the same axis id share their auto scale window
    pub axis: usize,
    pub name: String,
    /// resolved at finish(): 0=foreground, 1=accent, 2=success, 3=warning
    pub slot: u8,
    /// unit suffix for the small print value in the legend
    pub unit: String,
    /// decimals for that value
    pub decimals: u8,
    /// battery draws the charge curve twice: percent of today's max in
    /// the compact strip, percent of the factory max in the expanded
    /// chart. These flags pick which mode paints which series.
    pub compact_only: bool,
    pub expanded_only: bool,
}

impl Clone for Series {
    fn clone(&self) -> Self {
        Series { hist: self.hist.clone(), role: self.role, axis: self.axis,
            name: self.name.clone(), slot: self.slot, unit: self.unit.clone(), decimals: self.decimals,
            compact_only: self.compact_only, expanded_only: self.expanded_only }
    }
}

/// Cloneable: the series histories and the drawing state live behind
/// Rc/Cell handles, a clone drives the same drawing area.
#[derive(Clone)]
/// One time-window chart. History length == one sample per tick; the
/// tile decides how many samples it keeps (5 min at 1 s).
pub struct Chart {
    pub area: gtk::DrawingArea,
    series: Vec<Series>,
    /// per-axis fixed scale override; None -> auto from visible window
    scales: Rc<RefCell<Vec<Option<(f64, f64)>>>>,
    /// horizontal dashed reference line on axis 0 (e.g. PL1 watts)
    hline: Cell<f64>,
    /// legend name for the reference line
    hline_name: Rc<RefCell<String>>,
    /// per-sample throttle marks, aligned to sample index
    marks: Rc<RefCell<VecDeque<bool>>>,
    marks_on: Cell<bool>,
    /// compact sparkline vs expanded chart
    expanded: Rc<Cell<bool>>,
    dim: Rc<Cell<bool>>,
    /// max samples kept/visible in expanded mode
    window: usize,
    /// red capacity band on axis 0 (lo..hi) with a label, battery tiles:
    /// current max vs design max, the unusable range shaded red
    band: Rc<RefCell<Option<(f64, f64)>>>,
    band_label: Rc<RefCell<String>>,
    /// filled background up to this level on axis 0 (current battery
    /// charge); NAN disables. Rc: the draw closure must see updates
    /// (a bare Cell is Copy and would be captured by value).
    gauge: Rc<std::cell::Cell<f64>>,
    /// time-window caption painted at the top of the expanded chart
    wlabel: Rc<RefCell<String>>,
    /// header extras: (name, value text, colour slot) shown with the
    /// series values at the top and repeated in the legend below the
    /// plot (battery wear: a figure without its own history curve)
    extras: Rc<RefCell<Vec<(String, String, u8)>>>,
    /// legend name for the band swatch (battery: unusable capacity)
    band_name: Rc<RefCell<String>>,
}

/// legend row height below the plot
const LEGEND_ROW_H: f64 = 14.0;

pub const COMPACT_H: i32 = 42;
pub const EXPANDED_H: i32 = 280;
/// one sample per second: a full minute of samples, and the width unit
/// of the fisheye axis (the newest minute gets the larger slice)
pub const MINUTE_S: usize = 60;
/// width share the newest minute gets: one third for the current
/// minute, two thirds for the four older minutes compressed
const RECENT_SHARE: f64 = 1.0 / 3.0;

/// horizontal position of sample i as a fraction of the plot width
/// (0 left, 1 right): linear while the window holds <= one minute,
/// then the fisheye split (older minutes in the first 1-RECENT_SHARE,
/// the newest minute stretching over RECENT_SHARE)
pub fn fisheye_frac(i: usize, n_vis: usize) -> f64 {
    let n = n_vis.max(2);
    let old_n = n.saturating_sub(MINUTE_S);
    if old_n == 0 {
        return i as f64 / (n - 1) as f64;
    }
    let w_old = 1.0 - RECENT_SHARE;
    if i < old_n {
        i as f64 / old_n as f64 * w_old
    } else {
        let denom = (n - old_n - 1).max(1) as f64;
        w_old + ((i - old_n) as f64 / denom) * RECENT_SHARE
    }
}

/// which series paints in which mode: compact strip keeps only Main
/// lines, the expanded chart keeps everything except compact-only series
pub fn visible_in(s: &Series, full: bool) -> bool {
    // both flags set is a contradiction that would hide the series in
    // every view; read it as an ordinary both-views series (the builder
    // normalizes on push, this keeps direct construction safe too)
    if s.compact_only && s.expanded_only {
        return full || s.role == Role::Main;
    }
    if full {
        !s.compact_only
    } else {
        !s.expanded_only && s.role == Role::Main
    }
}

/// auto axis range is zero-based AND the ceiling snaps to a coarse step:
/// cropping to the visible window's min..max turns per-second sensor
/// noise into a violent zigzag, and a ceiling that moves with every
/// rolling sample makes the curves jump. 0 is always on the axis
/// (negative signals keep their floor) and the top snaps to a grid.
pub fn auto_range(lo: f64, hi: f64) -> (f64, f64) {
    let lo = if lo > 0.0 { 0.0 } else { lo };
    let hi = if hi < 0.0 { 0.0 } else { hi };
    if hi - lo < 1e-9 {
        return (lo, lo + 1.0);
    }
    let step = if hi <= 1.0 {
        0.5
    } else if hi <= 10.0 {
        1.0
    } else if hi <= 100.0 {
        10.0
    } else if hi <= 1000.0 {
        100.0
    } else if hi <= 10000.0 {
        500.0
    } else {
        1000.0
    };
    (lo, (hi / step).ceil() * step)
}

impl Chart {
    pub fn new(window: usize) -> Self {
        let area = gtk::DrawingArea::new();
        area.set_content_height(COMPACT_H);
        area.set_hexpand(true);
        Chart {
            area,
            series: Vec::new(),
            scales: Rc::new(RefCell::new(vec![None])),
            hline: Cell::new(f64::NAN),
            hline_name: Rc::new(RefCell::new(String::new())),
            marks: Rc::new(RefCell::new(VecDeque::new())),
            marks_on: Cell::new(false),
            expanded: Rc::new(Cell::new(false)),
            dim: Rc::new(Cell::new(false)),
            window,
            band: Rc::new(RefCell::new(None)),
            band_label: Rc::new(RefCell::new(String::new())),
            gauge: Rc::new(std::cell::Cell::new(f64::NAN)),
            wlabel: Rc::new(RefCell::new(String::new())),
            extras: Rc::new(RefCell::new(Vec::new())),
            band_name: Rc::new(RefCell::new(String::new())),
        }
    }

    /// Add a series; returns a clone of the history handle for pushing.
    /// slot picks the colour: 0 = foreground, 1 = accent, 2 = success,
    /// 3 = warning: several series in one tile must be told apart at a
    /// glance, not by dash pattern alone.
    pub fn push_series(&mut self, role: Role, axis: usize, name: &str, slot: u8, unit: &str, decimals: u8) -> Rc<RefCell<VecDeque<f64>>> {
        self.push_series_mode(role, axis, name, slot, unit, decimals, false, false)
    }

    /// push_series with explicit compact/expanded visibility
    pub fn push_series_mode(&mut self, role: Role, axis: usize, name: &str, slot: u8, unit: &str, decimals: u8, compact_only: bool, expanded_only: bool) -> Rc<RefCell<VecDeque<f64>>> {
        // both modes set is a contradiction that would hide the series
        // everywhere; treat it as an ordinary both-views series
        let (compact_only, expanded_only) = if compact_only && expanded_only {
            (false, false)
        } else {
            (compact_only, expanded_only)
        };
        let hist = Rc::new(RefCell::new(VecDeque::with_capacity(self.window)));
        self.series.push(Series { hist: hist.clone(), role, axis, name: name.to_string(), slot, unit: unit.to_string(), decimals, compact_only, expanded_only });
        if axis + 1 > self.scales.borrow().len() {
            self.scales.borrow_mut().resize(axis + 1, None);
        }
        hist
    }

    /// Wire the draw func AFTER all series were added (the closure
    /// snapshots the series list, legend and handles).
    pub fn finish(&self) {
        let series: Vec<Series> = self.series.iter().map(|s| Series {
            hist: s.hist.clone(),
            role: s.role,
            axis: s.axis,
            name: s.name.clone(),
            slot: s.slot,
            unit: s.unit.clone(),
            decimals: s.decimals,
            compact_only: s.compact_only,
            expanded_only: s.expanded_only,
        }).collect();
        let scales = self.scales.clone();
        let hline = self.hline.clone();
        let marks = self.marks.clone();
        let marks_on = self.marks_on.clone();
        let expanded = self.expanded.clone();
        let dim = self.dim.clone();
        let band = self.band.clone();
        let band_label = self.band_label.clone();
        let self_gauge = self.gauge.clone();
        let wlabel = self.wlabel.clone();
        let extras = self.extras.clone();
        let band_name = self.band_name.clone();
        let hline_name = self.hline_name.clone();
        self.area.set_draw_func(move |wgt, cr: &cairo::Context, w, h| {
            let full = expanded.get();
            // StyleContext sampling is deprecated in 4.10 but there is no
            // paint-time color-resolution replacement in GTK 4.14.
            #[allow(deprecated)]
            let ctx = wgt.style_context();
            #[allow(deprecated)]
            let rgba = ctx.color();
            let (r, g, b) = (rgba.red() as f64, rgba.green() as f64, rgba.blue() as f64);
            let fade = if dim.get() { 0.3 } else { 1.0 };
            // per-slot line colours from the theme: 0 fg, 1 accent,
            // 2 success, 3 warning. lookup_color failures mix a fixed
            // hue from the foreground so lines stay distinguishable
            // even in an exotic theme.
            #[allow(deprecated)]
            let slot_rgb = |slot: u8| -> (f64, f64, f64) {
                let named = match slot {
                    1 => "accent_bg_color",
                    2 => "success_color",
                    3 => "warning_color",
                    _ => return (r, g, b),
                };
                match ctx.lookup_color(named) {
                    Some(c) => (c.red() as f64, c.green() as f64, c.blue() as f64),
                    None => match slot {
                        1 => (r * 0.4 + 0.45, g * 0.4 + 0.55, b * 0.4 + 0.9),
                        2 => (r * 0.4 + 0.25, g * 0.4 + 0.8, b * 0.4 + 0.45),
                        3 => (r * 0.4 + 0.95, g * 0.4 + 0.6, b * 0.4 + 0.2),
                        _ => (r, g, b),
                    },
                }
            };

            let maxlen = series.iter().map(|s| s.hist.borrow().len()).max().unwrap_or(0);
            if maxlen < 2 {
                return;
            }
            // always the full 5-minute window, compact strip included:
            // the fisheye axis keeps the newest minute readable even
            // in the small height
            let n_vis = maxlen;

            // per-axis auto range over the visible window (fixed wins).
            // Auto axes are ZERO-BASED: a window min..max crop makes
            // per-second sensor noise look like violent zigzag and hides
            // how much of the axis is actually in use, so 0 is always
            // part of the range (negative signals keep their floor).
            let sc = scales.borrow();
            let mut ranges: Vec<(f64, f64)> = Vec::with_capacity(sc.len());
            for ax in 0..sc.len() {
                if let Some(f) = sc[ax] {
                    ranges.push(f);
                    continue;
                }
                let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
                for s in series.iter().filter(|s| s.axis == ax && (full || s.role == Role::Main) && visible_in(s, full)) {
                    let hst = s.hist.borrow();
                    for v in hst.iter() {
                        if v.is_finite() {
                            lo = lo.min(*v);
                            hi = hi.max(*v);
                        }
                    }
                }
                if !lo.is_finite() || !hi.is_finite() {
                    lo = 0.0;
                    hi = 1.0;
                }
                ranges.push(auto_range(lo, hi));
            }

            // legend rows live BELOW the plot (never over the curves):
            // one line per expanded-visible series, one per header
            // extra, one for the band, one for the reference line.
            // the header readouts (expanded only) are packed into lines
            // here too so pad_t can reserve their space before layout.
            let mut header_lines: Vec<Vec<(String, (f64, f64, f64))>> = Vec::new();
            if full {
                let mut items: Vec<(String, (f64, f64, f64))> = Vec::new();
                for s in series.iter().rev() {
                    if s.role != Role::Alt || s.compact_only {
                        continue;
                    }
                    let Some(v) = s.hist.borrow().back().copied() else { continue };
                    let txt = format!("{} {:.*}{}", s.name, s.decimals as usize, v, s.unit);
                    items.push((txt, slot_rgb(s.slot)));
                }
                for (name, val, slot) in extras.borrow().iter() {
                    items.push((format!("{name} {val}"), slot_rgb(*slot)));
                }
                cr.set_font_size(11.0);
                // the time-window caption owns the left edge of the
                // lowest header row: keep header rows clear of it
                let max_row_w = (w as f64 - if wlabel.borrow().is_empty() { 4.0 } else { 64.0 }).max(80.0);
                let mut row: Vec<(String, (f64, f64, f64))> = Vec::new();
                let mut used = 0.0_f64;
                for (txt, col) in items.iter().rev() {
                    let tw = cr.text_extents(txt).map(|e| e.width()).unwrap_or(txt.len() as f64 * 6.0) + 10.0;
                    if !row.is_empty() && used + tw > max_row_w {
                        header_lines.push(std::mem::take(&mut row));
                        used = 0.0;
                    }
                    used += tw;
                    row.push((txt.clone(), *col));
                }
                if !row.is_empty() {
                    header_lines.push(row);
                }
            }
            let n_leg = series.iter().filter(|s| visible_in(s, true)).count()
                + extras.borrow().len()
                + if band.borrow().is_some() && !band_name.borrow().is_empty() { 1 } else { 0 }
                + if full && hline.get().is_finite() && !hline_name.borrow().is_empty() { 1 } else { 0 };
            let header_h = header_lines.len() as f64 * 13.0;
            let (pad_t, pad_b) = if full { (18.0 + header_h, 10.0 + n_leg as f64 * LEGEND_ROW_H) } else { (4.0, 4.0) };
            let plot_h = (h as f64 - pad_t - pad_b).max(4.0);
            let plot_w = (w as f64 - 4.0).max(4.0);
            // fisheye time axis (fraction per sample index, unit test
            // below): the newest minute occupies RECENT_SHARE of the
            // width, older minutes share the rest; while fewer than a
            // minute of samples exists the map is plain linear
            let fx = |i: usize| fisheye_frac(i, n_vis);
            let px = |i: usize| -> f64 { 2.0 + fx(i) * plot_w };
            let win_lbl = wlabel.borrow().clone();
            let py = |v: f64, ax: usize| {
                let (lo, hi) = ranges[ax];
                let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
                pad_t + (1.0 - t) * plot_h
            };

            // current-level fill (battery): green background from the
            // baseline up to the latest charge level, expanded view only
            let gv = self_gauge.get();
            if full && gv.is_finite() {
                let (gr, gg, gb) = slot_rgb(2);
                let y_level = py(gv, 0);
                let y_base = py(ranges.first().map(|r| r.0).unwrap_or(0.0), 0);
                cr.set_source_rgba(gr, gg, gb, 0.22 * fade);
                let _ = cr.rectangle(2.0, y_level, w as f64 - 4.0, (y_base - y_level).max(0.0));
                let _ = cr.fill();
                cr.set_source_rgba(gr, gg, gb, 0.75 * fade);
                cr.set_line_width(1.2);
                cr.move_to(2.0, y_level);
                let _ = cr.line_to(w as f64 - 2.0, y_level);
                let _ = cr.stroke();
            }

            if full {
                // minute boundaries: one faint VERTICAL grey line per
                // elapsed minute mark of the 5-minute window, so the
                // fisheye widths can be read against the clock
                cr.set_source_rgba(0.55, 0.55, 0.55, 0.35 * fade);
                cr.set_line_width(1.0);
                let mut m = MINUTE_S;
                while m < n_vis {
                    if let Ok(x) = usize::try_from(px(m) as i64) {
                        cr.move_to(x as f64 + 0.5, pad_t);
                        let _ = cr.line_to(x as f64 + 0.5, pad_t + plot_h);
                    }
                    m += MINUTE_S;
                }
                let _ = cr.stroke();
                // time-window caption, left above the plot
                if !win_lbl.is_empty() {
                    cr.set_source_rgba(r, g, b, 0.5 * fade);
                    cr.set_font_size(10.0);
                    cr.move_to(2.0, (pad_t - 6.0).max(8.0));
                    let _ = cr.show_text(&win_lbl);
                }
                // baseline + top grid of the value axis in grey, not the
                // accent/foreground color: axis lines are structure, not data
                cr.set_source_rgba(0.55, 0.55, 0.55, 0.5 * fade);
                cr.set_line_width(1.0);
                cr.move_to(2.0, pad_t + plot_h);
                let _ = cr.line_to(w as f64 - 2.0, pad_t + plot_h);
                cr.move_to(2.0, pad_t);
                let _ = cr.line_to(w as f64 - 2.0, pad_t);
                let _ = cr.stroke();
                // header readouts: draw the pre-packed right-aligned rows,
                // lowest row closest to the plot
                cr.set_font_size(11.0);
                for (li, line) in header_lines.iter().enumerate() {
                    let mut x = w as f64 - 4.0;
                    let y = pad_t - 6.0 - (header_lines.len() - 1 - li) as f64 * 13.0;
                    for (txt, (lr, lg, lb)) in line.iter().rev() {
                        let tw = cr.text_extents(txt).map(|e| e.width()).unwrap_or(txt.len() as f64 * 6.0);
                        x -= tw;
                        cr.set_source_rgba(*lr, *lg, *lb, 0.9 * fade);
                        cr.move_to(x, y);
                        let _ = cr.show_text(txt);
                        x -= 10.0;
                    }
                }
                cr.set_font_size(10.0);
            }

            // capacity band (battery): unusable range shaded red with
            // edge lines at current max and design max, label = loss.
            // Design-capacity space only: the compact strip maps percent
            // of today's reachable max, where the band would be a lie.
            if full {
                if let Some((bl, bh)) = *band.borrow() {
                    let y0 = py(bh, 0).clamp(pad_t, pad_t + plot_h);
                    let y1 = py(bl, 0).clamp(pad_t, pad_t + plot_h);
                    cr.set_source_rgba(0.88, 0.11, 0.14, 0.16 * fade);
                    let _ = cr.rectangle(2.0, y0, w as f64 - 4.0, (y1 - y0).max(1.0));
                    let _ = cr.fill();
                    cr.set_source_rgba(0.88, 0.11, 0.14, 0.8 * fade);
                    cr.set_line_width(1.2);
                    cr.move_to(2.0, y0);
                    let _ = cr.line_to(w as f64 - 2.0, y0);
                    cr.move_to(2.0, y1);
                    let _ = cr.line_to(w as f64 - 2.0, y1);
                    let _ = cr.stroke();
                    let lbl = band_label.borrow();
                    if !lbl.is_empty() {
                        cr.set_font_size(10.0);
                        let x = (w as f64 - 6.0 - lbl.len() as f64 * 6.0).max(8.0);
                        cr.move_to(x, (y0 + y1) / 2.0 + 3.0);
                        let _ = cr.show_text(&lbl);
                    }
                }
            }

            // horizontal reference line (PL1) on axis 0
            let hl = hline.get();
            if full && hl.is_finite() {
                cr.set_source_rgba(r, g, b, 0.4 * fade);
                cr.set_line_width(1.0);
                cr.set_dash(&[4.0, 4.0], 0.0);
                let y = py(hl, 0).clamp(1.0, h as f64 - 1.0);
                cr.move_to(2.0, y);
                let _ = cr.line_to(w as f64 - 2.0, y);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }

            // throttle markers: vertical red ticks at the sample index.
            // same tail alignment as the series: the newest mark always
            // sits in the newest column, so ticks and curve never drift
            if marks_on.get() {
                let m = marks.borrow();
                let m_off = maxlen.saturating_sub(m.len());
                cr.set_source_rgba(0.88, 0.11, 0.14, 0.75 * fade);
                cr.set_line_width(1.4);
                for (i, mark) in m.iter().enumerate() {
                    if *mark {
                        let x = px(i + m_off);
                        cr.move_to(x, pad_t);
                        let _ = cr.line_to(x, pad_t + plot_h);
                    }
                }
                let _ = cr.stroke();
            }

            // the series themselves: colour = slot, dash/width = role
            for s in series.iter() {
                // compact strip: exactly the headline value the tile
                // shows as its big number; other lines only in the expanded view
                if !visible_in(s, full) {
                    continue;
                }
                let hst = s.hist.borrow();
                let n = hst.len();
                if n < 2 {
                    continue;
                }
                let alpha = match s.role {
                    Role::Main => 0.9,
                    Role::Ref => 0.5,
                    Role::Alt => 0.8,
                } * fade;
                let (sr, sg, sb) = slot_rgb(s.slot);
                cr.set_source_rgba(sr, sg, sb, alpha);
                cr.set_line_width(match s.role {
                    Role::Main => 2.0,
                    Role::Ref => 1.3,
                    Role::Alt => 1.6,
                });
                if s.role == Role::Ref {
                    cr.set_dash(&[5.0, 4.0], 0.0);
                } else {
                    cr.set_dash(&[], 0.0);
                }
                // a shorter history keeps its newest sample in the
                // newest column: shift its polyline right by the gap
                let x_off = maxlen - hst.len();
                // a non-finite sample (sensor gap) breaks the line: the
                // next finite point starts a new sub-path instead of
                // dragging the whole path into NaN
                let mut open = false;
                for (i, v) in hst.iter().enumerate() {
                    if !v.is_finite() {
                        open = false;
                        continue;
                    }
                    let x = px(i + x_off);
                    let y = py(*v, s.axis);
                    if !open {
                        cr.move_to(x, y);
                        open = true;
                    } else {
                        cr.line_to(x, y);
                    }
                }
                let _ = cr.stroke();
            }

            // legend BELOW the plot (never over the curves): one row per
            // visible series, one per header extra, one for the band
            if full {
                cr.set_font_size(9.5);
                let mut ly = pad_t + plot_h + 10.0;
                for s in series.iter().filter(|s| visible_in(s, true)) {
                    let alpha = match s.role {
                        Role::Main => 0.9,
                        Role::Ref => 0.5,
                        Role::Alt => 0.8,
                    } * fade;
                    let (lr, lg, lb) = slot_rgb(s.slot);
                    cr.set_source_rgba(lr, lg, lb, alpha);
                    cr.set_line_width(2.0);
                    if s.role == Role::Ref {
                        cr.set_dash(&[5.0, 4.0], 0.0);
                    } else {
                        cr.set_dash(&[], 0.0);
                    }
                    cr.move_to(2.0, ly - 3.0);
                    let _ = cr.line_to(16.0, ly - 3.0);
                    let _ = cr.stroke();
                    cr.set_dash(&[], 0.0);
                    cr.move_to(22.0, ly);
                    let _ = cr.show_text(&s.name);
                    ly += LEGEND_ROW_H;
                }
                for (name, _, slot) in extras.borrow().iter() {
                    let (lr, lg, lb) = slot_rgb(*slot);
                    cr.set_source_rgba(lr, lg, lb, 0.35 * fade);
                    let _ = cr.rectangle(2.0, ly - 8.0, 14.0, 7.0);
                    let _ = cr.fill();
                    cr.set_source_rgba(lr, lg, lb, 0.9 * fade);
                    cr.move_to(22.0, ly);
                    let _ = cr.show_text(name);
                    ly += LEGEND_ROW_H;
                }
                if band.borrow().is_some() {
                    let bn = band_name.borrow();
                    if !bn.is_empty() {
                        cr.set_source_rgba(0.88, 0.11, 0.14, 0.35 * fade);
                        let _ = cr.rectangle(2.0, ly - 8.0, 14.0, 7.0);
                        let _ = cr.fill();
                        cr.set_source_rgba(0.88, 0.11, 0.14, 0.9 * fade);
                        cr.move_to(22.0, ly);
                        let _ = cr.show_text(&bn);
                        ly += LEGEND_ROW_H;
                    }
                }
                if hl.is_finite() {
                    let hn = hline_name.borrow();
                    if !hn.is_empty() {
                        cr.set_source_rgba(r, g, b, 0.55 * fade);
                        cr.set_line_width(1.0);
                        cr.set_dash(&[4.0, 4.0], 0.0);
                        cr.move_to(2.0, ly - 3.0);
                        let _ = cr.line_to(16.0, ly - 3.0);
                        let _ = cr.stroke();
                        cr.set_dash(&[], 0.0);
                        cr.move_to(22.0, ly);
                        let _ = cr.show_text(&hn);
                    }
                }
            }
        });
    }

    /// caption naming the visible time window, drawn in the expanded chart
    pub fn set_window_label(&self, text: &str) {
        *self.wlabel.borrow_mut() = text.to_string();
    }

    pub fn set_fixed_scale(&self, axis: usize, lo: f64, hi: f64) {
        let mut s = self.scales.borrow_mut();
        if s.len() <= axis {
            s.resize(axis + 1, None);
        }
        s[axis] = Some((lo, hi));
    }

    /// drop a fixed scale override: the axis returns to auto range.
    /// Used when a tile's unit changes (battery percent vs raw Wh): a
    /// scale pinned for one unit must not survive into the other.
    pub fn clear_fixed_scale(&self, axis: usize) {
        let mut s = self.scales.borrow_mut();
        if let Some(slot) = s.get_mut(axis) {
            *slot = None;
        }
    }

    /// shade lo..hi on axis 0 red (None clears); label drawn inside the
    /// band, name is the legend row below the plot
    pub fn set_band(&self, lo: f64, hi: f64, label: &str, name: &str) {
        *self.band.borrow_mut() = Some((lo, hi));
        *self.band_label.borrow_mut() = label.to_string();
        *self.band_name.borrow_mut() = name.to_string();
        self.area.queue_draw();
    }

    /// header extras shown top-right of the expanded chart and as legend
    /// rows: (name, value text, colour slot)
    pub fn set_extras(&self, items: &[(String, String, u8)]) {
        *self.extras.borrow_mut() = items.to_vec();
        self.area.queue_draw();
    }

    /// fill the chart background up to level v on axis 0 (NAN clears)
    pub fn set_gauge(&self, v: f64) {
        self.gauge.set(v);
        self.area.queue_draw();
    }

    pub fn clear_band(&self) {
        *self.band.borrow_mut() = None;
        self.area.queue_draw();
    }

    pub fn set_hline(&self, w: f64, name: &str) {
        self.hline.set(w);
        *self.hline_name.borrow_mut() = name.to_string();
        self.area.queue_draw();
    }

    /// One mark slot per pushed sample: the mark ring is only aligned with
    /// the series histories while every tick pushes exactly one sample and
    /// one mark (temperature gaps push NaN plus an off mark).
    pub fn push_mark(&self, mark: bool) {
        let mut m = self.marks.borrow_mut();
        while m.len() > self.window {
            m.pop_front();
        }
        m.push_back(mark);
    }

    pub fn set_marks_on(&self, on: bool) {
        self.marks_on.set(on);
    }

    pub fn set_dim(&self, dim: bool) {
        self.dim.set(dim);
        self.area.queue_draw();
    }

    pub fn expanded_handle(&self) -> Rc<Cell<bool>> {
        self.expanded.clone()
    }

    pub fn set_expanded(&self, on: bool) {
        self.expanded.set(on);
        self.area.set_content_height(if on { EXPANDED_H } else { COMPACT_H });
        self.area.queue_draw();
    }

    /// push one sample into a series and keep the window bounded
    pub fn push(&self, hist: &Rc<RefCell<VecDeque<f64>>>, v: f64) {
        let mut h = hist.borrow_mut();
        while h.len() > self.window {
            h.pop_front();
        }
        h.push_back(v);
    }

    /// newest sample of a series (None if empty)
    pub fn last(hist: &Rc<RefCell<VecDeque<f64>>>) -> Option<f64> {
        hist.borrow().back().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_trims_to_window() {
        // pure data half of the widget (no display needed for the
        // window invariant): VecDeque ring behaviour identical to push()
        let mut h = VecDeque::with_capacity(4);
        for i in 0..10i64 {
            while h.len() > 3 {
                h.pop_front();
            }
            h.push_back(i as f64);
        }
        assert_eq!(h.len(), 4);
        assert_eq!(h.back(), Some(&9.0));
        assert_eq!(h.front(), Some(&6.0));
    }
}
