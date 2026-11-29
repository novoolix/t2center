pub mod advisory;
pub mod dashboard;
pub mod demo;
pub mod info;
pub mod gpu;
pub mod audio;
pub mod power;
pub mod fan;
pub mod specs;
pub mod touchid;
pub mod settings;
pub mod setup;
pub mod touchbar;
pub mod lighting;
pub mod touchpad;

use crate::i18n::tr;
use gtk::prelude::*;

/// Content page header: the sidebar icon, then the exact sidebar row text
/// (user: heading must always equal the menu item, with its icon in front).
pub fn page_head(title_key: &str, icon: &str) -> gtk::Box {
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    head.set_halign(gtk::Align::Start);
    let img = gtk::Image::from_icon_name(icon);
    img.add_css_class("t2-head-icon");
    img.set_valign(gtk::Align::Center);
    head.append(&img);
    let title = gtk::Label::builder().label(tr(title_key)).halign(gtk::Align::Start).build();
    title.add_css_class("title-2");
    title.add_css_class("heading");
    head.append(&title);
    head
}
