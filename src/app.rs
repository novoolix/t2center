//! Application shell: AdwApplicationWindow + AdwToolbarView + AdwNavigationSplitView.
use crate::config::AppConfig;
use adw::prelude::*;
use adw::{NavigationSplitView, ToolbarView, Window};
use rust_i18n::t;

/// Build a sidebar row for the navigation split view.
fn nav_row(title: &str, icon_name: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    let box_ = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(16);
    box_.append(&img);
    box_.append(
        &gtk::Label::builder()
            .label(title)
            .halign(gtk::Align::Start)
            .hexpand(true)
            .build(),
    );
    row.set_child(Some(&box_));
    row
}

pub fn build_shell(app: &adw::Application) {
    let win = Window::builder().application(app).build();
    win.set_default_size(1000, 680);

    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&gtk::Label::builder().label(t!("app-title")).build()));

    let split = NavigationSplitView::new();

    let sidebar_list = gtk::ListBox::new();
    sidebar_list.set_selection_mode(gtk::SelectionMode::Single);
    sidebar_list.add_css_class("navigation-sidebar");
    for (title, icon) in [
        (t!("nav-overview"), "view-grid-symbolic"),
        (t!("nav-gpu"), "video-display-symbolic"),
        (t!("nav-fan"), "cpu-symbolic"),
        (t!("nav-power"), "battery-symbolic"),
        (t!("nav-touchbar"), "input-keyboard-symbolic"),
        (t!("nav-touchid"), "dialog-password-symbolic"),
        (t!("nav-touchpad"), "input-touchpad-symbolic"),
        (t!("nav-audio"), "audio-speakers-symbolic"),
    ] {
        sidebar_list.append(&nav_row(&title, icon));
    }
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_child(Some(&sidebar_list));
    let sidebar_toolbar = ToolbarView::new();
    sidebar_toolbar.add_top_bar(&adw::HeaderBar::new());
    sidebar_toolbar.set_content(Some(&scroller));
    let sidebar_page = adw::NavigationPage::new(&sidebar_toolbar, "Sidebar");
    split.set_sidebar(Some(&sidebar_page));

    let content_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content_page.append(
        &gtk::Label::builder()
            .label("Overview (placeholder)")
            .vexpand(true)
            .build(),
    );
    let content_toolbar = ToolbarView::new();
    content_toolbar.add_top_bar(&header);
    content_toolbar.set_content(Some(&content_page));
    let content_page_adw = adw::NavigationPage::new(&content_toolbar, "Content");
    split.set_content(Some(&content_page_adw));

    win.set_content(Some(&split));
    win.present();
}

pub fn run() {
    let app = adw::Application::builder()
        .application_id("de.t2center.App")
        .build();
    app.connect_activate(|app| {
        let cfg = AppConfig::load();
        let lang = crate::i18n::detect_language(&cfg.language);
        rust_i18n::set_locale(lang);
        build_shell(app);
    });
    let _ = app.run();
}
