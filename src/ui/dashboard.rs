//! M2 live dashboard: real sensor values, 60 s sparklines, 1 s refresh.
//! Read-only: no pkexec needed for any source. Missing hardware -> card
//! shows an "n/a" pill instead of crashing.
use crate::i18n::tr;
use crate::sensors;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

const HIST: usize = 60;

fn pill(label: &str, cls: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(label).build();
    l.add_css_class("t2-pill");
    l.add_css_class(cls);
    l
}

/// One live card: title + status pill on top, big value, 60 s sparkline.
struct LiveCard {
    root: gtk::Box,
    value: gtk::Label,
    unit: gtk::Label,
    /// small context line under the big value (Wh, wear, runtime est.)
    subtitle: gtk::Label,
    status: gtk::Label,
    area: gtk::DrawingArea,
    history: Rc<RefCell<VecDeque<f64>>>,
    /// Some((lo, hi)): draw with a fixed scale (e.g. battery 0..100) so a
    /// flat signal still sits at its real position instead of auto-range
    /// pinning a constant value to the bottom.
    fixed_scale: Rc<RefCell<Option<(f64, f64)>>>,
    /// grey out the whole card (incl. the curve) while the device is off
    dim: Rc<Cell<bool>>,
    /// last rendered text/classes — unchanged values skip CSS/text churn
    last_text: Rc<RefCell<String>>,
    last_cls: Rc<RefCell<String>>,
}

impl LiveCard {
    fn new(title_key: &str, unit: &str) -> Self {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.add_css_class("t2-card");
        card.add_css_class("card");
        card.set_size_request(210, -1);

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
        let value = gtk::Label::builder().label("–").build();
        value.add_css_class("t2-value");
        row.append(&value);
        let unit_l = gtk::Label::builder().label(unit).valign(gtk::Align::End).build();
        unit_l.add_css_class("t2-unit");
        row.append(&unit_l);
        card.append(&row);

        let subtitle = gtk::Label::builder().label("").halign(gtk::Align::Start).wrap(true).xalign(0.0).build();
        // HARD cap: an uncapped wrap-label (battery: capacity + wear + grade
        // + runtime) blows the card's natural width so the FlowBox fits only
        // ONE card per line -> 6 tall rows (user: "riesig, einer pro zeile").
        // 20 chars keeps >=3 columns at normal window widths.
        subtitle.set_max_width_chars(20);
        subtitle.set_width_chars(-1);
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");
        card.append(&subtitle);

        let history = Rc::new(RefCell::new(VecDeque::with_capacity(HIST)));
        let fixed_scale: Rc<RefCell<Option<(f64, f64)>>> = Rc::new(RefCell::new(None));
        let area = gtk::DrawingArea::new();
        area.set_content_height(42);
        area.set_hexpand(true);
        let dim = Rc::new(Cell::new(false));
        {
            let hist = history.clone();
            let fs = fixed_scale.clone();
            let dim = dim.clone();
            area.set_draw_func(move |wgt, cr, w, h| {
                let hist = hist.borrow();
                if hist.len() < 2 {
                    return;
                }
                // StyleContext sampling is deprecated in 4.10 but there is no
                // paint-time color-resolution replacement in GTK 4.14.
                #[allow(deprecated)]
                let rgba = wgt.style_context().color();
                let fixed = *fs.borrow();
                let (mut lo, mut hi) = fixed.unwrap_or((f64::INFINITY, f64::NEG_INFINITY));
                if fixed.is_none() {
                    for v in hist.iter() {
                        lo = lo.min(*v);
                        hi = hi.max(*v);
                    }
                }
                let span = if hi - lo < 1e-6 { 1.0 } else { hi - lo };
                let n = hist.len();
                cr.set_source_rgba(
                    rgba.red() as f64,
                    rgba.green() as f64,
                    rgba.blue() as f64,
                    if dim.get() { 0.3 } else { 0.85 },
                );
                cr.set_line_width(2.0);
                for (i, v) in hist.iter().enumerate() {
                    let x = (i as f64 / (n as f64 - 1.0)) * (w as f64 - 4.0) + 2.0;
                    // clamp to the axis band: guard-band overshoots (energy_now
                    // > energy_full) and >100C samples must not leave the card
                    let t = ((v - lo) / span).clamp(0.0, 1.0);
                    let y = h as f64 - 4.0 - t * (h as f64 - 8.0);
                    if i == 0 {
                        cr.move_to(x, y);
                    } else {
                        cr.line_to(x, y);
                    }
                }
                let _ = cr.stroke();
            });
        }
        card.append(&area);

        LiveCard {
            root: card,
            value,
            unit: unit_l,
            subtitle,
            status,
            area,
            history,
            fixed_scale,
            dim,
            last_text: Rc::new(RefCell::new(String::new())),
            last_cls: Rc::new(RefCell::new(String::new())),
        }
    }

    fn set(&self, value_text: &str, unit: &str, status_key: &str, cls: &str, sample: Option<f64>) {
        // unchanged display (the common case: idle machine) => skip text/CSS
        // churn entirely; the sparkline still scrolls with the new sample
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
            // the status class drives whole-card dimming: a disabled device is
            // grey EVERYWHERE (pill, big value, unit, curve) — colour says "off"
            let off = cls == "t2-pill-off";
            self.dim.set(off);
            if off {
                self.root.add_css_class("t2-card-dim");
            } else {
                self.root.remove_css_class("t2-card-dim");
            }
        }
        if let Some(v) = sample {
            let mut h = self.history.borrow_mut();
            if h.len() >= HIST {
                h.pop_front();
            }
            h.push_back(v);
        }
        self.area.queue_draw();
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

/// `nav` switches the stack to the given page id (card click -> module).
pub fn build(nav: Box<dyn Fn(&str)>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    // one single "live" concept: green pill INLINE in front of the caption
    // text on the SAME row (user: "(live) Sensorwerte ..."), no second badge
    let head_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    head_row.set_halign(gtk::Align::Start);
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
    outer.append(&head_row);

    // ---------- card grid ----------
    let grid = gtk::FlowBox::new();
    // single-click activatable (cards are links to their module page)
    grid.set_selection_mode(gtk::SelectionMode::Single);
    grid.set_activate_on_single_click(true);
    grid.set_max_children_per_line(6);
    grid.set_min_children_per_line(1);
    grid.set_homogeneous(true);
    grid.set_column_spacing(12);
    grid.set_row_spacing(12);

    let temp = Rc::new(LiveCard::new("dash-card-temp", "°C"));
    // fixed axes: auto-range stretched 1 °C jitter / idle freq noise across
    // the whole chart (user: "curve jumps but the value is constant").
    temp.fixed_scale.replace(Some((20.0, 100.0)));
    let cpu = Rc::new(LiveCard::new("dash-card-cpu", "GHz"));
    // NOTE: no floor() — 0.8 GHz floored to 0 squashed the curve upward.
    // scaling_max moves with battery/TDP, so refresh_tick re-reads the
    // bounds; a frozen build-time axis re-created the "curve sticks" bug.
    if let Some((lo, hi)) = sensors::cpu_freq_bounds_ghz() {
        cpu.fixed_scale.replace(Some((lo, hi)));
    }
    let batt = Rc::new(LiveCard::new("dash-card-batt", "Wh"));
    // axis is set from capacity at first tick (0..full Wh) so the curve
    // shows the same quantity as the big Wh label
    // capacity axis arrives with the first real tick (None -> auto range)
    let gpu = Rc::new(LiveCard::new("dash-card-gpu", ""));

    // Fan cards follow the HARDWARE: the T2 hwmon exposes one fanN_input per
    // installed fan (16" models: two, 13"/mini: one). Build as many live
    // cards as there are tachometers — no hardcoded single fan.
    let n_fans = sensors::fan_rpms().len().max(1);
    let fan_cards: Vec<Rc<LiveCard>> = (1..=n_fans)
        .map(|i| Rc::new(LiveCard::new(&format!("fn-live-f{i}"), "rpm")))
        .collect();

    // every card links to its module page (user: "alle graphen klickbar ...
    // zu dem passenden menuepunkt verlinken"): temp->specs (sensors live in
    // the specs detail), cpu/batt->power, gpu->gpu, fan cards->fan.
    let mut dests: Vec<(&Rc<LiveCard>, &'static str)> =
        vec![(&temp, "specs"), (&cpu, "power"), (&batt, "power"), (&gpu, "gpu")];
    for c in fan_cards.iter() {
        dests.push((c, "fan"));
    }
    for (c, _page) in &dests {
        // small chevron = visual affordance that the card is a link
        let chevron = gtk::Image::from_icon_name("pan-end-symbolic");
        chevron.add_css_class("t2-card-link");
        // inert so it never steals the card's click (no pass-through API
        // before GTK 4.16)
        chevron.set_can_target(false);
        let ov = gtk::Overlay::new();
        ov.set_child(Some(&c.root));
        ov.add_overlay(&chevron);
        chevron.set_halign(gtk::Align::End);
        chevron.set_valign(gtk::Align::End);
        let child = gtk::FlowBoxChild::new();
        child.add_css_class("activatable");
        child.set_child(Some(&ov));
        grid.append(&child);
    }
    let nav: Rc<dyn Fn(&str)> = Rc::new(nav);
    {
        let nav = nav.clone();
        let g = grid.clone();
        let pages: Vec<&'static str> = dests.iter().map(|(_, p)| *p).collect();
        grid.connect_child_activated(move |_g, child| {
            // append order == dests order: resolve by child index
            let idx = child.index();
            let page = if idx >= 0 {
                pages.get(idx as usize).copied().unwrap_or("")
            } else {
                ""
            };
            if !page.is_empty() {
                (nav)(page);
            }
            // this is a link, not a selectable list — never keep a selection
            g.unselect_child(child);
        });
    }
    outer.append(&grid);

    // Footer: where the data comes from (info popover, never a tooltip).
    let note = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    note.append(&info::caption("dash-graph-caption"));
    outer.append(&note);
    let note = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    note.append(&info::caption("dash-source-caption"));
    let (info_btn, info_pop) = info::info_button_ex("dash-source-body", false);
    note.append(&info_btn);
    // test hook: open the popover shortly after show (screenshot QA)
    if crate::qa_hook("T2CENTER_TEST_OPEN_POPOVER").is_ok() {
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || {
            info_pop.popup();
        });
    }
    note.set_margin_top(6);
    outer.append(&note);

    // ---------- cross-module advisories (contradictory settings) ----------
    let adv_box = crate::ui::advisory::banner_card();
    outer.append(&adv_box.inner);
    adv_box.update(&crate::ui::advisory::live());

    // M17: untested OS/kernel combo -> persistent red hint right up top
    let hw = crate::hwprobe::probe();
    if !hw.os_supported || !hw.kernel_t2 {
        let warn = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(8).build();
        warn.add_css_class("t2-card");
        warn.set_margin_top(6);
        warn.set_margin_bottom(6);
        let img = gtk::Image::builder().icon_name("dialog-warning-symbolic").build();
        img.add_css_class("error");
        warn.append(&img);
        // bug, an unsupported OS AND a non-t2 kernel showed
        // only the OS message — the actionable kernel hint (install
        // linux-t2) was silently dropped exactly on the machines that need
        // it most. Both hints now render.
        for key in [
            if !hw.os_supported { Some("hw-os-unsupported") } else { None },
            if !hw.kernel_t2 { Some("hw-kernel-unsupported") } else { None },
        ].into_iter().flatten() {
            let lbl = gtk::Label::builder().label(tr(key)).wrap(true).xalign(0.0).build();
            warn.append(&lbl);
        }
        let dev = gtk::Label::builder().label(tr("hw-dev-hint")).wrap(true).xalign(0.0).build();
        dev.add_css_class("caption");
        dev.add_css_class("dim-label");
        warn.append(&dev);
        outer.insert_child_after(&warn, Some(&head_row));
    }

    // ---------- refresh: re-derive all values every second ----------
    let cards = Cards { temp, cpu, batt, gpu, fans: fan_cards };
    refresh_tick(&cards);
    let weak_temp = cards.temp.root.downgrade();
    let weak_gpu = cards.gpu.root.downgrade();
    glib::timeout_add_local(std::time::Duration::from_millis(1000), move || {
        // After a UI rebuild the old page's widgets are gone -> stop ticking.
        if weak_temp.upgrade().is_none() || weak_gpu.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        refresh_tick(&cards);
        adv_box.update(&crate::ui::advisory::live());
        glib::ControlFlow::Continue
    });

    outer.upcast()
}

/// Tick body (same logic as the initial refresh; kept as a free fn so the
/// timeout closure can call it without moving the original closure out).
struct Cards {
    temp: Rc<LiveCard>,
    cpu: Rc<LiveCard>,
    batt: Rc<LiveCard>,
    gpu: Rc<LiveCard>,
    /// one card per physical fan detected at build time
    fans: Vec<Rc<LiveCard>>,
}

fn refresh_tick(cards: &Cards) {
    let Cards { temp, cpu, batt, gpu, fans } = cards;

    match sensors::cpu_package_temp() {
        Some(t) => {
            let (pk, pc) = temp_pill(t);
            // axis follows the VISIBLE window (last minute): recomputed
            // from the history each tick, so an outlier only stretches the
            // axis while it is on screen and the axis rebases once it ages
            // out. Fixed sanity clamp: no macsmc glitch sample (0/150 deg)
            {
                // glitch samples (macsmc can emit 0/150 deg) never take
                // part in the axis, or one tick warps the whole chart
                let sane = |v: f64| (5.0..=120.0).contains(&v);
                let h = temp.history.borrow();
                let (mut lo, mut hi) = (t, t);
                if !sane(lo) { lo = 20.0; hi = 100.0; }
                for &v in h.iter() {
                    if sane(v) {
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                }
                drop(h);
                let hi = hi.max(lo + 5.0);
                temp.fixed_scale.replace(Some((lo, hi)));
            }
            temp.set(&format!("{t:.0}"), "°C", pk, pc, Some(t));
        }
        None => temp.set("–", "°C", "pill-na", "t2-pill-off", None),
    }
    let rpms = sensors::fan_rpms();
    for (i, card) in fans.iter().enumerate() {
        match rpms.get(i) {
            Some(&v) => {
                let (pk, pc) = if v == 0 { ("pill-off", "t2-pill-off") } else { ("pill-ok", "t2-pill-ok") };
                card.set(&format!("{v}"), "rpm", pk, pc, Some(v as f64));
            }
            None => card.set("–", "rpm", "pill-na", "t2-pill-off", None),
        }
    }
    // governor ceiling moves (battery/TDP) — axis = the REAL bounds, set
    // fresh each tick with a sanity clamp. NOT hysteresis: bounds are not
    // samples, and an expand-only ratchet re-creates the "curve sticks at
    // // bottom" bug after one AC spike
    if let Some((lo, hi)) = sensors::cpu_freq_bounds_ghz() {
        // axis covers bounds AND the visible samples (cur_freq can briefly
        // exceed scaling_max) so the curve never glues itself to an edge;
        // // recomputed fresh each tick — no ratchet
        let lo = lo.clamp(0.4, 6.0);
        let mut hi = hi.clamp(0.4, 6.0);
        {
            let h = cpu.history.borrow();
            for &v in h.iter() {
                // bounds carry the low end; visible samples can only raise hi
                if v > hi && v < 6.5 { hi = v; }
            }
        }
        let hi = hi.max(lo + 0.2);
        cpu.fixed_scale.replace(Some((lo, hi)));
    }
    match sensors::cpu_avg_freq_mhz() {
        // sample in GHz — the fixed axis is GHz (raw MHz would pin the
        // line far above the chart)
        Some(m) => cpu.set(
            &format!("{:.1}", m / 1000.0),
            "GHz",
            "pill-ok",
            "t2-pill-ok",
            Some(m / 1000.0),
        ),
        None => cpu.set("–", "GHz", "pill-na", "t2-pill-off", None),
    }
    match sensors::battery_info() {
        Some(b) => {
            let (pk, cls) = match b.status.as_str() {
                "Charging" => ("pill-charging", "t2-pill-accent"),
                "Full" | "Not charging" => ("pill-full", "t2-pill-ok"),
                "Discharging" => ("pill-discharging", "t2-pill-warn"),
                _ => ("pill-na", "t2-pill-off"),
            };
            // big value = current charge in Wh, ONE decimal, shown ONCE.
            // subtitle = the NOT-yet-shown extras only (capacity, wear,
            // grade, runtime) — no value repeated twice (user 20:58).
            // minutes_left already picks the status-correct source
            // (time_to_empty/time_to_full, else power_now per status) —
            // a second estimate from AC draw showed nonsense while charging.
            let est = b
                .minutes_left
                .map(|m| {
                    let lbl = if b.status.eq_ignore_ascii_case("Charging") {
                        tr("sp-batt-chargestime")
                    } else {
                        tr("dash-batt-runtime")
                    };
                    format!(" · {lbl} {}h {:02}min", m / 60, m % 60)
                })
                .unwrap_or_default();
            let soh = match b.soh_pct {
                Some(v) => format!("{:.0} % {}", v, tr(sensors::soh_grade(v))),
                None => tr("pill-na").to_string(),
            };
            // unknown capacity -> "–", never fake "full = current level"
            let full_txt = match b.energy_full_wh {
                Some(f) => format!("{} {:.1} Wh", tr("dash-batt-full-of"), f),
                // unknown capacity -> omit the segment entirely; a bare
                // preposition ("von") reads broken in all 16 languages
                None => String::new(),
            };
            // one fact once: wear% is the complement of SoH% -> the card
            // shows SoH only (user: no doubled values). The specs page
            // intentionally lists both as separate detail rows.
            let head = if full_txt.is_empty() {
                String::new()
            } else {
                format!("{full_txt} · ")
            };
            batt.subtitle.set_text(&format!("{head}{soh}{est}"));
            match b.energy_full_wh {
                Some(f) => batt.fixed_scale.replace(Some((0.0, f.max(1.0)))),
                None => batt.fixed_scale.replace(None),
            };
            batt.set(&format!("{:.1}", b.energy_now_wh), "Wh", pk, cls, Some(b.energy_now_wh));
        }
        None => {
            batt.subtitle.set_text("");
            batt.set("–", "Wh", "pill-na", "t2-pill-off", None);
        }
    }
    let (present, power, blacklisted) = sensors::dgpu_state();
    if blacklisted || (!present && !blacklisted) {
        gpu.set(&tr("dash-gpu-off"), "", "pill-off", "t2-pill-off", None);
    } else if present {
        if power.eq_ignore_ascii_case("D0") {
            gpu.set(&tr("dash-gpu-on"), "", "pill-on", "t2-pill-warn", None);
        } else {
            gpu.set(&tr("dash-gpu-sleep"), "", "pill-sleep", "t2-pill-ok", None);
        }
    }
}
