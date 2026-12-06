//! demo page: exercises the design system cards, pills, switch/slider/
//! expander with captions + info popovers, apply-toast for the UI gate.
use crate::app::AppState;
use crate::ui::info;
use adw::prelude::*;
use crate::i18n::tr;
use std::rc::Rc;

fn pill(text_key: &str, cls: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(tr(text_key)).build();
    l.add_css_class("t2-pill");
    l.add_css_class(cls);
    l
}

/// One dashboard-style demo card with a value, pill and sparkline placeholder.
fn demo_card(state: &Rc<AppState>, title_key: &str, value: &str, unit: &str, pill_key: &str, pill_cls: &str) -> gtk::Widget {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.add_css_class("t2-card");
    card.add_css_class("card");
    if crate::test_hook("T2CENTER_TEST_FORCE_HOVER").is_ok() {
        card.add_css_class("t2-card-force-hover");
    }
    card.set_size_request(220, -1);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = gtk::Label::builder()
        .label(tr(title_key))
        .halign(gtk::Align::Start)
        .build();
    title.add_css_class("caption");
    top.append(&title);
    top.append(&gtk::Label::new(None::<&str>));
    let p = pill(pill_key, pill_cls);
    p.set_halign(gtk::Align::End);
    p.set_valign(gtk::Align::Start);
    top.append(&p);
    card.append(&top);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let val = gtk::Label::builder().label(value).build();
    val.add_css_class("t2-value");
    row.append(&val);
    let unit_l = gtk::Label::builder().label(unit).valign(gtk::Align::End).build();
    unit_l.add_css_class("t2-unit");
    row.append(&unit_l);
    card.append(&row);

// Sparkline: cairo DrawingArea.
    let area = gtk::DrawingArea::new();
    area.set_content_height(42);
    area.set_hexpand(true);
    area.set_draw_func(move |wgt, cr, w, h| {
        let pts: [f64; 12] = [0.42, 0.38, 0.5, 0.45, 0.6, 0.55, 0.72, 0.64, 0.58, 0.66, 0.61, 0.7];
        cr.set_line_width(2.0);
// Stroke uses the widget's resolved foreground so the sparkline follows
// light/dark. StyleContext sampling is deprecated in 4.10 but there is
// no replacement API for paint-time color resolution in GTK 4.14.
        #[allow(deprecated)]
        let rgba = {
            let style = wgt.style_context();
            style.color()
        };
        cr.set_source_rgba(rgba.red() as f64, rgba.green() as f64, rgba.blue() as f64, 0.8);
        for (i, p) in pts.iter().enumerate() {
            let wf = w as f64;
            let hf = h as f64;
            let x = (i as f64 / (pts.len() as f64 - 1.0)) * (wf - 4.0) + 2.0;
            let y = hf - 4.0 - p * (hf - 8.0);
            if i == 0 {
                cr.move_to(x, y);
            } else {
                cr.line_to(x, y);
            }
        }
        let _ = cr.stroke();
    });
    card.append(&area);

    let cap = info::caption("demo-hover-caption");
    cap.set_margin_top(4);
    card.append(&cap);

// Cards are activatable: clicking shows a toast (proof of the toast route).
    let card_ev = gtk::EventControllerMotion::new();
    let _ = card_ev;
    let gesture = gtk::GestureClick::new();
    {
        let st = state.clone();
        gesture.connect_released(move |_, _, _, _| {
            st.toast(&tr("demo-applied"));
        });
    }
    card.add_controller(gesture);
    card.upcast()
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

// Page title block
    let title = gtk::Label::builder()
        .label(tr("demo-title"))
        .halign(gtk::Align::Start)
        .build();
    title.add_css_class("title-2");
    title.add_css_class("heading");
    outer.append(&title);
    let sub = gtk::Label::builder()
        .label(tr("demo-subtitle"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

// Live pill
    let live = pill("demo-live", "t2-pill-ok");
    live.set_halign(gtk::Align::Start);
    outer.append(&live);

// card grid (FlowBox; AdwWrapBox is 1.6-only)
    let grid = gtk::FlowBox::new();
    grid.set_selection_mode(gtk::SelectionMode::None);
    grid.set_max_children_per_line(4);
    grid.set_min_children_per_line(1);
    grid.set_homogeneous(true);
    grid.set_column_spacing(12);
    grid.set_row_spacing(12);
    // the demo temperature sample is a Celsius reading like every
    // other: the value must convert with the unit, not only its label
    let temp_value = format!("{:.0}", crate::units::temp(70.0));
    for (key, value, unit, pill_key, pill_cls) in [
        ("demo-card-temp", temp_value.as_str(), crate::units::temp_unit(), "demo-pill-warn", "t2-pill-warn"),
        ("demo-card-fan", "2150", "rpm", "demo-pill-ok", "t2-pill-ok"),
        ("demo-card-cpu", "1.6", "GHz", "demo-pill-ok", "t2-pill-ok"),
        ("demo-card-batt", "86", "%", "demo-pill-off", "t2-pill-off"),
    ] {
        let child = gtk::FlowBoxChild::new();
        child.add_css_class("activatable");
        child.set_child(Some(&demo_card(state, key, value, unit, pill_key, pill_cls)));
        grid.append(&child);
    }
    outer.append(&grid);

// boxed list demonstrating rows + popover pattern
    let group = adw::PreferencesGroup::new();
    let switch_row = adw::ActionRow::builder()
        .title(tr("demo-switch"))
        .subtitle(tr("demo-switch-caption"))
        .build();
    let sw = gtk::Switch::new();
    sw.set_valign(gtk::Align::Center);
    let (info_btn, info_pop) = info::info_button_ex("demo-switch-body", false);
    switch_row.add_suffix(&info_btn);
    switch_row.add_suffix(&sw);
// test hook: pop the info popover open shortly after show (screenshot tests)
    if crate::test_hook("T2CENTER_TEST_OPEN_POPOVER").is_ok() {
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || {
            info_pop.popup();
        });
    }
    group.add(&switch_row);

    let slider_row = adw::ActionRow::builder()
        .title(tr("demo-slider"))
        .subtitle(tr("demo-slider-caption"))
        .build();
    let slider = gtk::Scale::builder()
        .orientation(gtk::Orientation::Horizontal)
        .digits(0)
        .valign(gtk::Align::Center)
        .build();
    slider.set_range(0.0, 100.0);
    slider.set_value(62.0);
    slider.set_hexpand(true);
    slider_row.add_suffix(&info::info_button("demo-slider-body", false));
    slider_row.add_suffix(&slider);
    group.add(&slider_row);

// Apply button -> toast (proof of Apply->Toast route).
    let apply_row = adw::ActionRow::builder().title(tr("demo-expander")).build();
    let apply_btn = gtk::Button::builder()
        .label(tr("demo-apply"))
        .css_classes(["suggested-action"])
        .valign(gtk::Align::Center)
        .build();
    {
        let st = state.clone();
        apply_btn.connect_clicked(move |_| {
            st.toast(&tr("demo-applied"));
        });
    }
    apply_row.add_suffix(&info::info_button("demo-expander-body", false));
    apply_row.add_suffix(&apply_btn);
    group.add(&apply_row);

    let expander = adw::ExpanderRow::builder()
        .title(tr("demo-expander"))
        .build();
    expander.add_row(&adw::ActionRow::builder()
        .title(tr("demo-expander-body"))
        .build());
    group.add(&expander);

    outer.append(&group);
    outer.upcast()
}
