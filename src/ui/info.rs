//! Reusable UI bits: info popovers and info buttons (no GtkTooltip anywhere).
use gtk::prelude::*;
use crate::i18n::tr;

/// A label+body popover with explanatory text (i18n). `warning` styles body red.
pub fn info_popover_for(anchor: &impl IsA<gtk::Widget>, text_key: &str, warning: bool) -> gtk::Popover {
    let pop = gtk::Popover::new();
    pop.set_parent(anchor);
    pop.set_autohide(true);
    let lbl = gtk::Label::builder()
        .label(tr(text_key))
        .wrap(true)
        .max_width_chars(44)
        .xalign(0.0)
        .build();
    lbl.add_css_class("t2-popover-text");
    if warning {
        lbl.add_css_class("error");
    } else {
        lbl.add_css_class("dim-label");
    }
    pop.set_child(Some(&lbl));
    pop.set_size_request(320, -1);
    pop
}

/// Small "info" button that opens an explanatory popover on click.
/// Returns the button; every control in the app gets one of these.
pub fn info_button(text_key: &str, warning: bool) -> gtk::Button {
    info_button_ex(text_key, warning).0
}

/// Wrap a slider in a fixed-width box. An hexpanding slider in an
/// ActionRow shares the row with the (hexpanding) title, so its width
/// follows the length of the title text: two sliders in the same page
/// ended up differently wide. A fixed box makes every slider exactly
/// as wide as every other one, on every page.
pub fn fixed_width(w: &impl IsA<gtk::Widget>, px: i32) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    w.as_ref().set_hexpand(true);
    w.as_ref().set_valign(gtk::Align::Center);
    b.append(w.as_ref());
    b.set_size_request(px, -1);
    b.set_hexpand(false);
    b.set_valign(gtk::Align::Center);
    b
}

/// Fixed width every slider in the app is drawn at.
pub const SLIDER_W: i32 = 240;

/// Like `info_button` but also returns the popover.
pub fn info_button_ex(text_key: &str, warning: bool) -> (gtk::Button, gtk::Popover) {
    let btn = gtk::Button::builder()
        .icon_name("dialog-information-symbolic")
        .css_classes(["flat", "circle", "t2-info-btn"])
        .valign(gtk::Align::Center)
        .build();
    let pop = info_popover_for(&btn, text_key, warning);
    {
        let pop2 = pop.clone();
        btn.connect_clicked(move |_| {
            pop2.popup();
        });
    }
    {
// GtkPopover is parented to the button, so it IS a child widget in
// the tree. Page rebuilds (rebuild_ui after Apply) finalize the old
// button first and GTK warns: "Finalizing GtkButton... still has
// children left: GtkPopover". Unparent on destroy runs before
// finalize so the teardown is clean.
        let pop3 = pop.clone();
        btn.connect_destroy(move |_| {
            pop3.unparent();
        });
    }
    (btn, pop)
}

/// Inline caption line under a control: `.caption dim-label`.
pub fn caption(text_key: &str) -> gtk::Label {
    let lbl = gtk::Label::builder()
        .label(tr(text_key))
        .wrap(true)
        .xalign(0.0)
        .build();
    lbl.add_css_class("caption");
    lbl.add_css_class("dim-label");
    lbl
}

/// Test helper: depth-first search for a button with the given CSS class and
/// emit a click on it (used by the headless apply-path hooks).
pub fn click_button_by_class(root: &gtk::Widget, cls: &str) -> bool {
    if let Some(b) = root.downcast_ref::<gtk::Button>() {
        if b.has_css_class(cls) {
            b.emit_clicked();
            return true;
        }
    }
    let mut child = root.first_child();
    while let Some(w) = child {
        let next = w.next_sibling();
        if click_button_by_class(&w.upcast(), cls) {
            return true;
        }
        child = next;
    }
    false
}
