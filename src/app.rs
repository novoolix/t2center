//! Application shell: AdwApplicationWindow + AdwToolbarView + AdwNavigationSplitView.
use crate::config::AppConfig;
use crate::ui::{audio, dashboard, fan, gpu, lighting, power, settings, setup, specs, touchbar, touchid, touchpad};
use adw::prelude::*;
use adw::{NavigationSplitView, ToolbarView, Window};
use gtk::gdk;
use crate::i18n::tr;
use std::cell::RefCell;
use std::rc::Rc;

/// Shared mutable UI state (single window, main thread only).
/// last setup self-check result: 0 ok, 1 missing, 255 unknown
static LAST_SETUP_MISSING: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

#[derive(Default)]
pub struct AppState {
    pub config: RefCell<AppConfig>,
    pub window: RefCell<Option<Window>>,
    pub toast_overlay: RefCell<Option<adw::ToastOverlay>>,
    /// Live labels of the power page (weak: die on page rebuild).
    power_labels: RefCell<Vec<(String, gtk::glib::WeakRef<gtk::Label>)>>,
    power_draw: RefCell<Option<gtk::glib::WeakRef<gtk::Label>>>,
    /// Setup nav icon+label (weak): recoloured by the async setup self-check.
    setup_refs: RefCell<Option<(gtk::glib::WeakRef<gtk::Image>, gtk::glib::WeakRef<gtk::Label>)>>,
    /// Stack id of the page the user is currently on. rebuild_ui() re-enters
    /// build_content() after every Apply/Reset — without this the fresh stack
    /// always lands on "overview" and the user never sees the refreshed
    /// sliders on the page they just reset (user report 01.12: fan values only
    /// visible after app restart).
    pub current_page: RefCell<String>,
}

impl AppState {
    /// Re-create window content after a locale change (full i18n refresh).
    pub fn rebuild_ui(self: &Rc<Self>) {
        if let Some(win) = self.window.borrow().as_ref() {
            let lang = crate::i18n::detect_language(&self.config.borrow().language);
            rust_i18n::set_locale(lang);
            build_content(self, win);
        }
    }

    /// Register the power page's live labels.
    pub fn set_power_labels(&self, pairs: &[(&str, &gtk::Label)]) {
        self.power_labels.replace(
            pairs
                .iter()
                .map(|(k, l)| (k.to_string(), l.downgrade()))
                .collect(),
        );
    }

    pub fn power_label(&self, key: &str) -> Option<gtk::Label> {
        self.power_labels
            .borrow()
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, w)| w.upgrade())
    }

    pub fn set_power_draw_label(&self, l: &gtk::Label) {
        self.power_draw.replace(Some(l.downgrade()));
    }

    pub fn power_draw_label(&self) -> Option<gtk::Label> {
        self.power_draw.borrow().as_ref().and_then(|w| w.upgrade())
    }

    /// Register the sidebar "Einrichtung" icon+label for the setup self-check.
    pub fn set_setup_refs(&self, img: &gtk::Image, lbl: &gtk::Label) {
        self.setup_refs.replace(Some((img.downgrade(), lbl.downgrade())));
        // AUTO_CHECKS spawns once per process: re-apply the last known status
        // freshly rebuilt nav rows keep ok/missing colour
        let last = LAST_SETUP_MISSING.load(std::sync::atomic::Ordering::SeqCst);
        if last != u8::MAX {
            self.set_setup_status(last == 1);
        }
    }

    /// Recolour the setup nav entry: red = something missing, grey = all ok.
    pub fn set_setup_status(&self, missing: bool) {
        LAST_SETUP_MISSING.store(if missing { 1 } else { 0 }, std::sync::atomic::Ordering::SeqCst);
        let refs = match self.setup_refs.borrow().as_ref() {
            Some((a, b)) => (a.upgrade(), b.upgrade()),
            None => return,
        };
        let (take, give) = if missing { ("t2-nav-ok", "t2-nav-missing") } else { ("t2-nav-missing", "t2-nav-ok") };
        if let Some(img) = refs.0 {
            img.remove_css_class(take);
            img.add_css_class(give);
        }
        if let Some(lbl) = refs.1 {
            lbl.remove_css_class(take);
            lbl.add_css_class(give);
        }
    }

    pub fn refresh_power_rows(self: &Rc<Self>) {
        power::refresh_from_state(self);
    }

    /// Show a toast on the content ToastOverlay.
    pub fn toast(&self, text: &str) {
        if let Some(ov) = self.toast_overlay.borrow().as_ref() {
            ov.add_toast(adw::Toast::new(text));
        }
    }
}

/// Embed a widget into a scrollable page.
fn page_wrap(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let sc = gtk::ScrolledWindow::new();
    sc.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sc.set_child(Some(child));
    sc
}

/// (row, label, inner box, icon): rail mode hides the label and centres the icon.
fn nav_row(title: &str, icon_name: &str) -> (gtk::ListBoxRow, gtk::Label, gtk::Box, gtk::Image) {
    let row = gtk::ListBoxRow::new();
    let box_ = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    box_.set_margin_start(4);
    box_.set_margin_end(4);
    box_.set_margin_top(4);
    box_.set_margin_bottom(4);
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(16);
    img.add_css_class("t2-nav-icon");
    box_.append(&img);
    let lbl = gtk::Label::builder()
        .label(title)
        .halign(gtk::Align::Start)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    box_.append(&lbl);
    row.set_child(Some(&box_));
    (row, lbl, box_, img)
}

/// (re)build the window content: header, sidebar, stacked pages.
fn build_content(state: &Rc<AppState>, win: &Window) {
    let header = adw::HeaderBar::new();
    // content header shows the CURRENT PAGE title icon (user ask); the app
    // name moved to the sidebar title (orange, collapses to "T2C")
    // user regression 30.11 adw,HeaderBar AUTO-BINDS the title
    // the nearest AdwNavigationPage ancestor — giving the content page
    // app-title (to silence the empty-title warning,) made a white
    // centered "T2 Center" reappear in the content header. An explicit empty
    // title widget kills the auto title for good; nothing else consumes the
    // content page title (no sub-navigation under it).
    header.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
    let head_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let head_icon = gtk::Image::from_icon_name("view-grid-symbolic");
    head_icon.add_css_class("t2-head-icon");
    head_icon.set_valign(gtk::Align::Center);
    let page_title_lbl = gtk::Label::builder().label(tr("nav-overview")).build();
    page_title_lbl.add_css_class("title-4");
    head_box.append(&head_icon);
    head_box.append(&page_title_lbl);
    header.pack_start(&head_box);

    // Quick light/dark/auto button (cycles) + settings button.
    let theme_btn = gtk::Button::builder()
        .icon_name("preferences-desktop-appearance-symbolic")
        .css_classes(["flat", "t2-theme-btn"])
        .build();
    {
        let st = state.clone();
        theme_btn.connect_clicked(move |_| {
            {
                let mut cfg = st.config.borrow_mut();
                cfg.theme = match cfg.theme.as_str() {
                    "auto" => "light".to_string(),
                    "light" => "dark".to_string(),
                    _ => "auto".to_string(),
                };
                let _ = cfg.save();
            }
            let cfg = st.config.borrow();
            crate::diag::set_level(crate::diag::level_from_str(&cfg.log_level));
            crate::theme::apply_scheme(&cfg);
        });
    }
    header.pack_end(&theme_btn);

    let settings_btn = gtk::Button::builder()
        .icon_name("emblem-system-symbolic")
        .css_classes(["flat"])
        .build();
    {
        let st = state.clone();
        let win2 = win.clone();
        settings_btn.connect_clicked(move |_| {
            let dlg = settings::build(&st);
            dlg.present(Some(&win2));
        });
    }
    header.pack_end(&settings_btn);

    // ---------- pages stack ----------
    let stack = gtk::Stack::new();
    let nav_ref = stack.clone();
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    let mut stack_pages: Vec<(String, String, String)> = Vec::new(); // (name,title,icon)
    let p0 = stack.add_titled(
        &page_wrap(&dashboard::build(Box::new(move |page: &str| {
            // M17: cards may target a page the hw gate hid
            // (gpu/fan on 13" models) — only switch to real pages.
            if nav_ref.child_by_name(page).is_some() {
                nav_ref.set_visible_child_name(page);
            }
        }))),
        Some("overview"),
        tr("nav-overview").as_str(),
    );
    p0.set_icon_name("view-grid-symbolic");
    stack_pages.push(("overview".into(), tr("nav-overview"), "view-grid-symbolic".into()));

    // Modules in sidebar order. Implemented ones build their real page;
    // the rest are placeholders until their milestone (M4..M9).
    // M17: a page only shows when its hardware exists on THIS T2 mac
    // (feature probe), so 13"/non-Touch-Bar models never see dead pages.
    let hw = crate::hwprobe::probe();
    for (id, key, icon) in [
        ("gpu", "nav-gpu", "t2-gpu-symbolic"),
        ("specs", "nav-specs", "computer-symbolic"),
        ("fan", "nav-fan", "t2-fan-symbolic"),
        ("power", "nav-power", "battery-symbolic"),
        ("touchbar", "nav-touchbar", "t2-laptop-symbolic"),
        ("lighting", "nav-lighting", "display-brightness-symbolic"),
        ("touchid", "nav-touchid", "dialog-password-symbolic"),
        ("touchpad", "nav-touchpad", "input-touchpad-symbolic"),
        ("audio", "nav-audio", "audio-speakers-symbolic"),
        ("setup", "nav-setup", "selection-mode-symbolic"),
    ] {
        let needed: Option<crate::hwprobe::Feature> = match id {
            "gpu" => Some(crate::hwprobe::Feature::Dgpu),
            "touchbar" => Some(crate::hwprobe::Feature::TouchBar),
            "touchid" => Some(crate::hwprobe::Feature::TouchId),
            "lighting" => Some(crate::hwprobe::Feature::KbdBacklight),
            "audio" => Some(crate::hwprobe::Feature::BridgeAudio),
            "fan" => Some(crate::hwprobe::Feature::Fans),
            _ => None,
        };
        if let Some(f) = needed {
            if !hw.has(f) {
                continue;
            }
        }
        let page: gtk::Widget = match id {
            // M3: real touchpad page (gsettings only, no root).
            "touchpad" => page_wrap(&touchpad::build(state)).upcast(),
            // M4: power dashboard (status live; presets via pkexec helper).
            "power" => page_wrap(&power::build(state)).upcast(),
            // M5: fan curve editor (pkexec helper writes t2fand.conf).
            "fan" => page_wrap(&fan::build(state)).upcast(),
            // M6: audio DSP editor (user-level pipewire conf, no root).
            "audio" => page_wrap(&audio::build(state)).upcast(),
            // M7: touch bar editor (tiny-dfr conf via pkexec helper).
            "touchbar" => page_wrap(&touchbar::build(state)).upcast(),
            // M15: keyboard/touchbar auto-dim + ALS daemon front-end.
            "lighting" => page_wrap(&lighting::build(state)).upcast(),
            // M8: Touch ID front-end (fprintd/kait2en, user-level).
            "touchid" => page_wrap(&touchid::build(state)).upcast(),
            // M13 (user wish): hardware specs detail page.
            "specs" => page_wrap(&specs::build(state)).upcast(),
            // M9: dGPU status + on/off toggle (pkexec helper, reboot manual).
            "gpu" => page_wrap(&gpu::build(state)).upcast(),
            // M14: setup assistant (detect + install missing T2 stack).
            "setup" => page_wrap(&setup::build(state)).upcast(),
            _ => {
                let sp = adw::StatusPage::builder()
                    .title(tr(key))
                    .description(tr("placeholder-caption"))
                    .icon_name(icon)
                    .build();
                let pill = gtk::Label::builder().label(tr("placeholder-soon")).build();
                pill.add_css_class("t2-pill");
                pill.add_css_class("t2-pill-off");
                pill.set_halign(gtk::Align::Center);
                sp.set_child(Some(&pill));
                page_wrap(&sp).upcast()
            }
        };
        let pg = stack.add_titled(&page, Some(id), tr(key).as_str());
        pg.set_icon_name(icon);
        stack_pages.push((id.to_string(), tr(key), icon.to_string()));
    }

    // ---------- sidebar ----------
    let sidebar_list = gtk::ListBox::new();
    sidebar_list.set_selection_mode(gtk::SelectionMode::Single);
    sidebar_list.add_css_class("navigation-sidebar");
    let page_names: Vec<String> = stack_pages.iter().map(|(_, t, _)| t.clone()).collect();
    let icon_names: Vec<String> = stack_pages.iter().map(|(_, _, i)| i.clone()).collect();
    // keep label/box refs so the <840sp rail breakpoint can collapse to icons
    let mut nav_widgets: Vec<(gtk::Label, gtk::Box)> = Vec::new();

    for (sp, (title, icon)) in stack_pages.iter().zip(page_names.iter().zip(icon_names.iter())) {
        let (row, lbl, box_, img) = nav_row(title, icon);
        // rail mode hides labels; the title stays available as hover info
        row.set_tooltip_text(Some(title));
        // setup entry: remember icon+label for the async self-check colouring
        if sp.0 == "setup" {
            state.set_setup_refs(&img, &lbl);
        }
        nav_widgets.push((lbl, box_));
        sidebar_list.append(&row);
    }
    let stack_names: Vec<String> = stack_pages.iter().map(|(n, _, _)| n.clone()).collect();
    // dev/QA hook T2CENTER_PAGE=<stack-id> opens that page directly
    // so single pages can be screenshot-verified without GUI clicking.
    // compile-gated to debug — QA drives DEBUG builds
    // release artifact must not carry a debug navigation behaviour at all.
    // wave: routed through qa_hook like every other T2CENTER_* read
    // the release binary must not consult ANY T2CENTER_* env name (the
    // cfg attribute and qa_hook's gate are the same fact, but one
    // // greppable choke point is the invariant )
    if let Ok(pg) = crate::qa_hook("T2CENTER_PAGE") {
        if let Some(i) = stack_names.iter().position(|n| n == &pg) {
            // select the NAV ROW, not just the stack child: the initial
            // row-selected event fires after build and would flip a bare
            // stack switch back to overview (verified 30.11 screenshot test).
            if let Some(row) = sidebar_list.row_at_index(i as i32) {
                sidebar_list.select_row(Some(&row));
            }
            stack.set_visible_child_name(&pg);
        }
    }
    {
        let st = stack.clone();
        let stack_names = stack_names.clone();
        sidebar_list.connect_row_selected(move |_list, row| {
            if let Some(row) = row {
                let idx = row.index();
                if let Some(name) = stack_names.get(idx as usize) {
                    st.set_visible_child_name(name);
                }
            }
        });
    }
    // mirror: stack -> sidebar selection AND the content-header title/icon
    {
        let list = sidebar_list.clone();
        let names = stack_names.clone();
        let pages2 = stack_pages.clone();
        let tl = page_title_lbl.clone();
        let ic = head_icon.clone();
        let st_cp = state.clone();
        stack.connect_visible_child_notify(move |st| {
            let cur = st.visible_child_name().unwrap_or_default();
            // user report 01.12: remember where the user was — rebuild_ui()
            // re-enters build_content after every Apply/Reset and a fresh
            // stack would otherwise land on "overview", hiding the very
            // refreshed sliders/inputs the user clicked Reset to see.
            if !cur.is_empty() {
                *st_cp.current_page.borrow_mut() = cur.to_string();
            }
            if let Some(i) = names.iter().position(|n| *n == cur) {
                if let Some(row) = list.row_at_index(i as i32) {
                    if !row.is_selected() {
                        list.select_row(Some(&row));
                    }
                }
                if let Some((_, title, icon)) = pages2.get(i) {
                    tl.set_label(title);
                    ic.set_icon_name(Some(icon));
                }
            }
        });
    }
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_child(Some(&sidebar_list));
    // user report 01.12: after an Apply/Reset triggered rebuild_ui(), jump
    // the fresh stack back to the page the user was on — select the NAV ROW
    // (not just the stack child: the initial row-selected event fires after
    // build and would flip a bare stack switch back to overview, same lesson
    // as the T2CENTER_PAGE hook). Without this the rebuilt sliders/inputs sit
    // invisibly on e.g. the fan page while the user stares at the overview.
    {
        let cur = state.current_page.borrow().clone();
        if !cur.is_empty() && stack.child_by_name(&cur).is_some() {
            if let Some(i) = stack_names.iter().position(|n| n == &cur) {
                if let Some(row) = sidebar_list.row_at_index(i as i32) {
                    sidebar_list.select_row(Some(&row));
                }
                stack.set_visible_child_name(&cur);
            }
        }
    }
    // App logo pinned at the bottom of the sidebar (user pick): icon +
    // version, centered, below the scrolling nav list. The logo image
    // vanishes under a low-height breakpoint; the version line stays.
    let logo_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    logo_box.set_halign(gtk::Align::Center);
    logo_box.set_margin_top(8);
    logo_box.set_margin_bottom(10);
    let logo_img = gtk::Image::from_icon_name("de.t2center.App");
    logo_img.set_pixel_size(48);
    logo_box.append(&logo_img);
    let ver_lbl = gtk::Label::builder()
        .label(concat!("v", env!("CARGO_PKG_VERSION")))
        .build();
    ver_lbl.add_css_class("dim-label");
    ver_lbl.add_css_class("caption");
    logo_box.append(&ver_lbl);
    let sidebar_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scroller.set_vexpand(true);
    sidebar_body.append(&scroller);
    sidebar_body.append(&logo_box);
    let sidebar_toolbar = ToolbarView::new();
    // sidebar header = the orange wordmark (user ask): full size when
    // menu is open; in icon-rail mode a separate compact "T2C" label takes
    // over (breakpoint setters swap visibility, sizes stay independent)
    let sidebar_header = adw::HeaderBar::new();
    let brand_lbl = gtk::Label::builder().label(tr("app-title")).build();
    brand_lbl.add_css_class("title-3");
    brand_lbl.add_css_class("t2-app-title");
    let t2c_lbl = gtk::Label::builder().label("T2C").build();
    t2c_lbl.add_css_class("title-4");
    t2c_lbl.add_css_class("t2-app-title");
    t2c_lbl.set_visible(false);
    let brand_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    brand_box.append(&brand_lbl);
    brand_box.append(&t2c_lbl);
    sidebar_header.set_title_widget(Some(&brand_box));
    sidebar_toolbar.add_top_bar(&sidebar_header);
    sidebar_toolbar.set_content(Some(&sidebar_body));

    // ---------- content ----------
    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&stack));
    let content_toolbar = ToolbarView::new();
    content_toolbar.add_top_bar(&header);
    content_toolbar.set_content(Some(&toast_overlay));

    let split = NavigationSplitView::new();
    let bpbin = adw::BreakpointBin::builder()
        .width_request(360)
        .height_request(360)
        .build();
    // empty page titles: "Sidebar"/"Content" showed as header title in
    // narrow mode — user wants them gone
    // user journal: an EMPTY NavigationPage title warns on every
    // start ("AdwNavigationPage ... is missing a title"). The page title can
    // never leak into the header here: sidebar_header carries the brand
    // label as its title widget, and the narrow-mode back button is the
    // only other consumer — "T2 Center" beats an empty back label.
    split.set_sidebar(Some(&adw::NavigationPage::new(
        &sidebar_toolbar,
        tr("app-title").as_str(),
    )));
    // journal fix: an empty NavigationPage title warns on every start
    split.set_content(Some(&adw::NavigationPage::new(&content_toolbar, tr("app-title").as_str())));
    // Sidebar hugs its content: widest nav label + icon + chrome. No fixed
    // 220 px reservation (user: wasted space, esp. German; long languages
    // ellipsize instead of stretching the rail).
    // label.measure returns LOGICAL px (GtkSnapshot measures without
    // device scale; the old division by scale_factor halved German labels
    // and clipped them — user report 2026-11-28 20:00). CHROME covers
    // row margins 4+4, box spacing 10, icon 16, listbox/page padding.
    const CHROME: i32 = 64;
    let natural = nav_widgets
        .iter()
        .map(|(lbl, _)| lbl.measure(gtk::Orientation::Horizontal, -1).1)
        .max()
        .unwrap_or(120)
        + CHROME;
    if crate::qa_hook("T2CENTER_SIDEBAR_DEBUG").is_ok() {
        let per: Vec<i32> = nav_widgets
            .iter()
            .map(|(lbl, _)| lbl.measure(gtk::Orientation::Horizontal, -1).1)
            .collect();
        eprintln!(
            "SIDEBAR-DEBUG label_logical={per:?} natural={natural} w_full={}",
            natural.clamp(150, 260)
        );
    }
    let w_full = natural.clamp(150, 260) as f64;
    // fraction 0 + min = natural: sidebar never reserves more than its text
    split.set_sidebar_width_fraction(0.0);
    split.set_min_sidebar_width(w_full);

    // <840px: sidebar shrinks to an icon rail (content wins over menu):
    // label texts and the sidebar title get hidden via Breakpoint setters
    // (libadwaita 1.4/1.5 API; breakpoint SIGNALS would be 1.6). The nav
    // rows carry tooltips so the text stays available on hover.
    let bp_rail = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        840.0,
        adw::LengthUnit::Sp,
    ));
    bp_rail.add_setter(&split, "collapsed", Some(&false.to_value()));
    bp_rail.add_setter(&split, "min-sidebar-width", Some(&64.0f64.to_value()));
    bp_rail.add_setter(&split, "sidebar-width-fraction", Some(&0.0f64.to_value()));
    for (lbl, box_) in &nav_widgets {
        bp_rail.add_setter(lbl, "visible", Some(&false.to_value()));
        bp_rail.add_setter(box_, "halign", Some(&gtk::Align::Center.to_value()));
    }
    // narrow rail: swap the big wordmark for the compact "T2C" (user:
    // T2C size is right, only the full wordmark grows)
    bp_rail.add_setter(&brand_lbl, "visible", Some(&false.to_value()));
    bp_rail.add_setter(&t2c_lbl, "visible", Some(&true.to_value()));
    bpbin.add_breakpoint(bp_rail);

    // low window height: drop the logo image, keep logo box (version line)
    let bp_short = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxHeight,
        540.0,
        adw::LengthUnit::Sp,
    ));
    bp_short.add_setter(&logo_img, "visible", Some(&false.to_value()));
    bpbin.add_breakpoint(bp_short);

    bpbin.set_child(Some(&split));
    win.set_content(Some(&bpbin));
    *state.toast_overlay.borrow_mut() = Some(toast_overlay);

    // async setup self-check -> recolour the sidebar "Einrichtung" entry.
    // once per process: rebuild_ui() re-enters build_content() after every
    // Apply, and re-spawning worker+timer each time leaks
    // single-flight gate moved INTO spawn_setup_check so
    // every caller (setup.rs apply/confirm/fix-all) is covered, not just
    // this startup path. Returns true when THIS call owns the check; setup.rs
    // callers use spawn_setup_check_retry so a busy gate re-queues .
    // rebuild_ui re-enters build_content after EVERY Apply
    // so this startup probe fired ~10 dpkg/apt/gsettings subprocesses per
    // lighting apply. Once per process; setup.rs keeps its EXPLICIT
    // re-checks after user actions (apply/confirm/fix-all) untouched.
    static STARTUP_CHECK_DONE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if !STARTUP_CHECK_DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        spawn_setup_check(state.clone());
    }
    // chaining this through the setup-check return fired
    // update curl on EVERY rebuild (once the setup gate was free again) and
    // SKIPPED it whenever a setup check happened to be running. Its own
    // once-per-process flag matches the locale promise "beim App-Start".
    static UPDATE_STARTED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if state.config.borrow().update_on_start
        && !UPDATE_STARTED.swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        spawn_update_check(state.clone(), false);
    }
}

/// Check the setup components off the UI thread and recolour the nav entry
/// (red = something missing, grey = complete). mpsc + poll: glib 0.20 has
/// no MainContext::channel anymore.
// module scope so a TIMED-OUT check can un-arm itself
// the flag local to build_content a wedged dpkg lock left the nav colour
// unset for the entire session (AUTO_CHECKS stayed true, retries impossible).
static AUTO_CHECKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// module-level so BOTH the poll arms in spawn_setup_check
// retry chain in spawn_setup_check_retry can coordinate: the chain re-arms
// only when a worker ACTUALLY landed, not when the 30 s gate un-armed.
// plumbing: the orphan thread cannot hold Rc<AppState> not
// Send), so a late worker result parks here and the MAIN thread's poller
// applies the repaint. u8::MAX = nothing pending.
static LATE_SETUP_STATUS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);
// timed-out check's orphan parks its result minutes
// later; if a FRESH check landed meanwhile, that stale verdict must not
// overwrite the fresh one. Every spawn stamps an epoch; an orphan parks ONLY
// while its own epoch is still the newest, and the poller only accepts a
// parked value carrying the epoch its orphan would have written.
static LATE_SETUP_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
// epoch above guards the POLLER, not the parked VALUE.
// A value parked by orphan A can be swapped up by check C's poller (C's epoch
// is current then) and painted as C's verdict. Every parked value now carries
// the epoch of the check that WROTE it; the poller accepts only its own.
static LATE_SETUP_VALUE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static RETRY_ARMED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
// generation stamp so a retry chain can tell when the global
// gate was re-armed by ANOTHER chain after an orphan released it.
static RETRY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// pi_r45b the generation-CAS release loop was pasted
// THREE times inside spawn_update_check (worker DoneGuard, spawn-error
// path, timeout arm) — three copies that can drift. One claim + one
// release helper now; the generation rule (release only ever moves the
// caller's own ODD value up by one, so a stale releaser no-ops) is
// stated once. Moved to module scope to make that possible.
static INFLIGHT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Claim the update-check slot; returns 0 when held (even=free, odd=held).
fn inflight_claim() -> u64 {
    loop {
        let cur = INFLIGHT.load(std::sync::atomic::Ordering::SeqCst);
        if cur % 2 == 1 {
            return 0; // held
        }
        match INFLIGHT.compare_exchange_weak(
            cur,
            cur + 1,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        ) {
            Ok(_) => return cur + 1,
            Err(_) => continue,
        }
    }
}

/// Release OUR generation (odd -> even); a no-op once a newer check owns
/// an odd (newer) generation.
fn inflight_release(my_gen: u64) {
    loop {
        let cur = INFLIGHT.load(std::sync::atomic::Ordering::SeqCst);
        if cur != my_gen {
            break; // slot already released or owned by a NEWER check
        }
        match INFLIGHT.compare_exchange_weak(
            cur,
            cur + 1,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        ) {
            Ok(_) => break,
            Err(_) => continue,
        }
    }
}

pub fn spawn_setup_check(state: Rc<AppState>) -> bool {
    // rapid Apply/confirm/fix-all clicks used to stack
    // function's callers (each ~10 dpkg/apt/gsettings subprocesses) and two
    // running checks raced LAST_SETUP_MISSING (the slower stale one won).
    if AUTO_CHECKS.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    // on the 30 s timeout we stopped LISTENING but the worker
    // and its ~10 dpkg/apt subprocesses kept running; every rebuild stacked
    // another frozen batch (unbounded accumulation). Keep the receiving end
    // alive on timeout: the orphan finally sends into it and dies. The
    // single-flight gate stays armed meanwhile, so at most ONE such worker
    // exists per process; the next explicit check runs once it lands.
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    let started = std::time::Instant::now();
    // stamp this check's epoch (see LATE_SETUP_EPOCH).
    let my_epoch = LATE_SETUP_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    // panicking spawn variant. On thread/PID
    // exhaustion this aborted on the MAIN THREAD (spawn_setup_check runs
    // from build_content/setup actions) and left AUTO_CHECKS armed
    // forever with no worker and no timer to release it — exactly the
    // failure the orphan path already guards . Builder,spawn
    // returns the error: release the gate and report "not started" so the
    // retry chain / next rebuild_ui re-arms instead.
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        let missing = crate::ui::setup::any_missing();
        let _ = tx.send(missing);
    }) {
        eprintln!("t2center: setup check worker spawn failed: {e}");
        AUTO_CHECKS.store(false, std::sync::atomic::Ordering::SeqCst);
        // pi_r45b no worker and no orphan exist on this path
        // yet an armed retry chain only got RETRY_ARMED back after its full
        // 4-try exhaustion (~3 min dead). Nobody else can ever release it
        // for a worker that never started -> release here. The token rule
        // in spawn_setup_check_retry makes a racing second chain retire the
        // old one safely (the old chain never touches the gate without its
        // own token match).
        RETRY_ARMED.store(false, std::sync::atomic::Ordering::SeqCst);
        return false;
    }
    // FnMut closure cannot MOVE rx into the orphan thread
    // so hold it in an Option and .take() it exactly once (timeout branch).
    let mut rx_opt = Some(rx);
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(300), {
        let st = state.clone();
        move || match rx_opt.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(missing)) => {
                st.set_setup_status(missing);
                // success path must un-arm too — with the gate
                // inside spawn_setup_check, leaving it armed blocked every
                // later re-check from setup.rs (apply/confirm/fix-all).
                AUTO_CHECKS.store(false, std::sync::atomic::Ordering::SeqCst);
                // waiting retry chain re-arms exactly when
                // worker lands — not merely when the 30 s gate un-arms.
                RETRY_ARMED.store(false, std::sync::atomic::Ordering::SeqCst);
                gtk::glib::ControlFlow::Break
            }
            // panicking worker used to leave AUTO_CHECKS true
            // forever (nav colour never recomputed again) — un-arm exactly
            // like the timeout branch below so the next rebuild_ui() retries.
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                AUTO_CHECKS.store(false, std::sync::atomic::Ordering::SeqCst);
                // worker dead = landed; release any retry chain.
                RETRY_ARMED.store(false, std::sync::atomic::Ordering::SeqCst);
                gtk::glib::ControlFlow::Break
            }
            // a wedged dpkg/apt lock must not keep this timer alive forever
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) if started.elapsed().as_secs() > 30 => {
                // wanted un-arm here so the next rebuild_ui
                // retries — BUT caught the fallout: un-arming at
                // 30 s while the worker is STILL wedged let every setup-page
                // action (apply/confirm/fix-all) spawn a FRESH worker onto
                // the same locked dpkg; workers stacked until the orphan cap.
                // worker is NOT abandoned
                // hand its receiver to an orphan thread so the eventual
                // result lands and the worker ends instead of leaking per
                // rebuild. The orphan self-caps at 5 min. The gate is now
                // released by the ORPHAN (worker landed or cap hit), never
                // by the timeout itself: at most one wedged dpkg probe at a
                // time, and is still served — the gate DOES
                // open again, just only once the old probe is really done.
                if let Some(rx) = rx_opt.take() {
                    // thread,spawn panics when the OS
                    // refuses a thread; the orphan is the SOLE releaser of
                    // AUTO_CHECKS, so a failed spawn would keep the
                    // single-flight gate armed forever with no recovery.
                    // Builder::spawn returns the error -> release the gate.
                    if let Err(e) = std::thread::Builder::new().spawn(move || {
                        // bare recv never returns
                        // for a fully wedged worker, so the deadline was
                        // never re-evaluated and the orphan became permanent.
                        // Poll with recv_timeout so the 5 min cap actually
                        // terminates this thread.
                        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
                        while std::time::Instant::now() < deadline {
                            match rx.recv_timeout(std::time::Duration::from_secs(5)) {
                                // received and DISCARDED — the nav colour
                                // never recoloured for the slow-dpkg case
                                // this orphan was built for. Hand it to the
                                // main thread via LATE_SETUP_STATUS (Rc is
                                // not Send, the orphan must not touch it).
                                // park ONLY while no newer check
                                // was started — minutes-old verdicts must
                                // never overwrite a fresh landed one.
                                Ok(missing) => {
                                    if LATE_SETUP_EPOCH.load(std::sync::atomic::Ordering::SeqCst) == my_epoch {
                                        // stamp WHICH check wrote
                                        // the value, right before parking it
                                        LATE_SETUP_VALUE_EPOCH.store(my_epoch, std::sync::atomic::Ordering::SeqCst);
                                        LATE_SETUP_STATUS.store(missing as u8, std::sync::atomic::Ordering::SeqCst);
                                    }
                                    break;
                                }
                                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            }
                        }
                        // worker finally ended or the 5-min cap
                        // hit): release the retry chain either way — leaving
                        // it armed forever would kill every future re-check.
                        RETRY_ARMED.store(false, std::sync::atomic::Ordering::SeqCst);
                        // release the single-flight gate
                        // HERE (the timeout arm deliberately no longer does)
                        // — from this moment exactly one fresh probe may
                        // start; the retry chain picks it up on its next
                        // 45 s tick, or the next rebuild_ui() does.
                        AUTO_CHECKS.store(false, std::sync::atomic::Ordering::SeqCst);
                    }) {
                        eprintln!("t2center: setup orphan spawn failed: {e}");
                        AUTO_CHECKS.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                // pick the parked late result back up
                // main thread and repaint. Bounded to the orphan's own cap
                // (5 min / 2 s = 150 polls) so nothing can leak a timer.
                // the orphan's cap is exactly 300 s — a dpkg that lands at
                // the last moment parks its verdict after the poller's 150th
                // budget tick consumed the deadline. 165 polls (330 s) keep
                // a 30 s margin so a verdict parked at the cap is still read.
                let poll_state = st.clone();
                let mut poll_budget: u32 = 165;
                gtk::glib::timeout_add_local(std::time::Duration::from_secs(2), move || {
                    // check got SUPERSEDED must die immediately. It used to
                    // swap-consume parked verdicts and `Continue` on the
                    // epoch mismatch — destroying the author's verdict and
                    // then idling for the whole 150-tick budget.
                    if LATE_SETUP_EPOCH.load(std::sync::atomic::Ordering::SeqCst) != my_epoch {
                        return gtk::glib::ControlFlow::Break;
                    }
                    match LATE_SETUP_STATUS.swap(u8::MAX, std::sync::atomic::Ordering::SeqCst) {
                        u8::MAX => {
                            poll_budget -= 1;
                            if poll_budget == 0 {
                                return gtk::glib::ControlFlow::Break;
                            }
                            gtk::glib::ControlFlow::Continue
                        }
                        v => {
                            // paint a value THIS check wrote.
                            if LATE_SETUP_VALUE_EPOCH.load(std::sync::atomic::Ordering::SeqCst) == my_epoch {
                                poll_state.set_setup_status(v == 1);
                                return gtk::glib::ControlFlow::Break;
                            }
                            // epoch gate ABOVE, a value
                            // of foreign stamp here can only be a park whose
                            // author got superseded AFTER its own poller died
                            // — nobody can ever consume it, so dropping is
                            // correct (restoring would poison later checks).
                            poll_budget -= 1;
                            if poll_budget == 0 {
                                return gtk::glib::ControlFlow::Break;
                            }
                            gtk::glib::ControlFlow::Continue
                        }
                    }
                });
                gtk::glib::ControlFlow::Break
            }
            // rx already taken cannot happen (we Break in that same arm),
            // but keep the arm total: treat it like the empty-continue.
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) | None => gtk::glib::ControlFlow::Continue,
        }
    });
    true
}

/// app.rs:492: every caller of spawn_setup_check ignored
/// single-flight return — when a check started BEFORE the user fixed
/// something held the gate, the re-check after "Repair"/confirm silently
/// no-oped and the nav colour kept the stale pre-fix verdict. Requeue a
/// bounded number of retries until this call owns a fresh check.
pub fn spawn_setup_check_retry(state: Rc<AppState>) {
    if spawn_setup_check(state.clone()) {
        return;
    }
    if RETRY_ARMED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return; // one retry chain per process at a time
    }
    let attempts = std::cell::Cell::new(0u8);
    // orphan thread (or a landing worker) releases
    // RETRY_ARMED while THIS closure may still be ticking; the next tick
    // would then let a second chain arm in parallel. Every chain carries
    // its own token: the moment the global gate is held by a different
    // arm, this chain retires WITHOUT touching the gate.
    // of the fix: fetch_add returns
    // PRE-increment value — the raw return could never equal the subsequent
    // load(), so the chain retired on its very first tick AND left
    // RETRY_ARMED=true forever (every later retry dead). token must be the
    // POST-increment generation this chain owns.
    let token = RETRY_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    gtk::glib::timeout_add_local(std::time::Duration::from_secs(45), move || {
        // 45 s > the 30 s worker timeout: the wedged holder has un-armed.
        // Bounded: 4 tries (~3 min), then the next explicit action re-arms.
        if RETRY_GEN.load(std::sync::atomic::Ordering::SeqCst) != token {
            return gtk::glib::ControlFlow::Break; // superseded: another chain owns the gate
        }
        // ending ORPHAN clears RETRY_ARMED
        // while this closure may still tick, so another caller can arm chain
        // B (bumping RETRY_GEN => this chain retires via the token check and
        // never releases). But if this chain's own success/exhaustion release
        // lands while B holds the gate, it clears B's arm and a chain C can
        // double-arm. Release ONLY while we are still the current generation.
        let release = |token: u64| {
            if RETRY_GEN.load(std::sync::atomic::Ordering::SeqCst) == token {
                RETRY_ARMED.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        };
        if spawn_setup_check(state.clone()) {
            release(token);
            return gtk::glib::ControlFlow::Break;
        }
        if attempts.get() >= 4 {
            release(token);
            return gtk::glib::ControlFlow::Break;
        }
        attempts.set(attempts.get() + 1);
        gtk::glib::ControlFlow::Continue
    });
}

/// Fetch the repo VERSION off the UI thread; toast result. manual=true always
/// toasts, automatic mode only announces when an update exists.
pub fn spawn_update_check(state: Rc<AppState>, manual: bool) {
    // single-flight — stacked checks pile up curl timers
    // plain bool the 15-s timeout arm released
    // gate, a NEW check claimed it, and the old wedged worker then cleared
    // the flag AGAIN (double-clear) -> stacked curl+threads. Generation-
    // based single-flight: even = free, odd = held, release only ever moves
    // an ODD value up by one, so a dis-armed stale worker's release is a
    // no-op once a newer check holds an odd (newer) generation.
    // static claim loop moved to module scope inflight_claim
    // inflight_release) — the release CAS was pasted three times below.
    let my_gen = inflight_claim();
    if my_gen == 0 {
        // dropped manual click must not look dead
        if manual {
            state.toast(&tr("update-inflight"));
        }
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    let started = std::time::Instant::now();
    // same class as the setup worker above
    // spawn panic escapes BEFORE the 300 ms poller below is installed, and
    // that poller is the only other releaser of our INFLIGHT generation:
    // every later update check would silently no-op (my_gen == 0) for the
    // rest of the process. Builder::spawn hands us the error instead.
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        // panicking worker used to strand INFLIGHT=true forever
        // (auto-checks dead until restart); guard resets it on any exit path
        // panicking worker used to strand the gate forever
        // guard resets on any exit path. release is generation
        // guarded: odd->odd+1 (even) only while the value is still odd and
        // >= OUR generation; after a timeout release the value is even and
        // this becomes a no-op, so we never dis-arm a newer check.
        struct DoneGuard {
            rel: Option<Box<dyn FnOnce() + Send>>,
        }
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                if let Some(f) = self.rel.take() {
                    f();
                }
            }
        }
        let release = move || {
            inflight_release(my_gen);
        };
        let _guard = DoneGuard {
            rel: Some(Box::new(release)),
        };
        // claimed: the closure captures
        // only Copy data (my_gen: u64 + a static), so it is Copy itself —
        // Box::new(release) COPIES it, the later release() call is legal
        // (proven: the tree builds, 67/67). It is nevertheless redundant:
        // the guard's Drop releases on every path immediately after send,
        // and the generation rule makes a double release a no-op anyway.
        // Removed for clarity.
        let res = crate::update::fetch_latest();
        let _ = tx.send(res);
    }) {
        eprintln!("t2center: update check worker spawn failed: {e}");
        // release our generation (odd -> even) with the same rule the
        // worker and the timeout arm use, so no newer check is dis-armed.
        inflight_release(my_gen);
        // pi_r45b NO network attempt happened
        // thread/PID/resource failure of OUR process. "Update source
        // unreachable" sent operators to check their network while the
        // box was out of threads. Honest diagnosis instead.
        if manual {
            state.toast(&tr("update-spawn-failed"));
        }
        return;
    }
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(300), {
        let st = state.clone();
        move || match rx.try_recv() {
            Ok(res) => {
                match res {
                    None => {
                        if manual {
                            st.toast(&tr("update-unreachable"));
                        }
                    }
                    Some(latest) => match crate::update::is_update(crate::update::current(), &latest) {
                        Some(true) => st.toast(&format!("{}: v{}", tr("update-found"), latest)),
                        _ => {
                            if manual {
                                st.toast(&format!("{}: v{}", tr("update-current"), crate::update::current()));
                            }
                        }
                    },
                }
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => gtk::glib::ControlFlow::Break,
            Err(std::sync::mpsc::TryRecvError::Empty) if started.elapsed().as_secs() > 15 => {
                // un-arm on EVERY exit path so a wedged worker
                // cannot strand the gate. generation-aware release
                // (odd->even); the late worker's own release then no-ops.
                // consolidated into inflight_release.
                inflight_release(my_gen);
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
        }
    });
}

/// Make the app icon findable: dev = assets/ next to the binary,
/// installed = hicolor theme (installed by M10).
fn register_icon_theme() {
    let theme = gtk::IconTheme::for_display(&gdk::Display::default().unwrap());
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(4) {
            let dir = anc.join("assets");
            if dir.join("hicolor").is_dir() {
                theme.add_search_path(&dir);
                break;
            }
        }
    }
}

/// Load assets/styles.css at application CSS priority (design system).
fn load_styles_css() {
    let css = include_str!("../assets/styles.css");
    let provider = gtk::CssProvider::new();
    provider.load_from_string(css);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

// QA-only handle to the live AppState (main thread). Set once in
// build_shell; read by the T2CENTER_TEST_REBUILD_MS timer.
thread_local! {
    static LAST_STATE: std::cell::RefCell<Option<Rc<AppState>>> = const { std::cell::RefCell::new(None) };
}

pub fn build_shell(app: &adw::Application, fullscreen: bool) {
    let state = Rc::new(AppState {
        config: RefCell::new(AppConfig::load()),
        ..Default::default()
    });
    // QA hook (user report 01.12): a single handle so the test timer can
    // fire rebuild_ui() exactly like an Apply/Reset would. Harmless in prod.
    LAST_STATE.with(|s| *s.borrow_mut() = Some(state.clone()));

    let win = Window::builder().application(app).build();
    win.set_icon_name(Some("de.t2center.App"));
    // QA hook: T2CENTER_TEST_SIZE=700x600 exercises narrow layouts (icon rail)
    let (dw, dh) = crate::qa_hook("T2CENTER_TEST_SIZE")
        .ok()
        .and_then(|s| {
            let mut it = s.split('x');
            Some((it.next()?.parse::<i32>().ok()?, it.next()?.parse::<i32>().ok()?))
        })
        .unwrap_or((1050, 700));
    win.set_default_size(dw, dh);
    *state.window.borrow_mut() = Some(win.clone());

    build_content(&state, &win);
    if fullscreen {
        win.fullscreen();
    }
    win.present();
    // AppState intentionally shares a refcycle with window callbacks; the app
    // quits on window destroy (GTK destroys the window regardless of the ref).
    let _ = state;
}

pub fn run() {
    let app = adw::Application::builder()
        .application_id("de.t2center.App")
        .build();
    app.connect_activate(|app| {
        let mut cfg = AppConfig::load();
        // Test hooks for screenshot QA (env-only; never touch user config).
        if let Ok(t) = crate::qa_hook("T2CENTER_TEST_THEME") {
            cfg.theme = t;
        }
        if let Ok(l) = crate::qa_hook("T2CENTER_TEST_LANG") {
            cfg.language = l;
        }
        let fullscreen = crate::qa_hook("T2CENTER_TEST_FULLSCREEN").is_ok();
        let test_accent = crate::qa_hook("T2CENTER_TEST_ACCENT").ok();
        let open_settings = crate::qa_hook("T2CENTER_TEST_OPEN_SETTINGS").is_ok();
        let lang = crate::i18n::detect_language(&cfg.language);
        rust_i18n::set_locale(lang);
        let test_page = crate::qa_hook("T2CENTER_TEST_PAGE").ok();
        crate::diag::set_level(crate::diag::level_from_str(&cfg.log_level));
        crate::diag::install_gtk_capture();
        crate::theme::apply_scheme(&cfg);
        crate::theme::apply_accent(&cfg);
        load_styles_css();
        register_icon_theme();
        build_shell(app, fullscreen);
        if let Some(page) = test_page {
            // QA hook: switch the stack to a named page shortly after show.
            let app3 = app.clone();
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
                for w in app3.windows() {
                    if let Some(win) = w.downcast_ref::<adw::Window>() {
                        if let Some(split) = win.content().and_then(|c| c.downcast::<adw::BreakpointBin>().ok()).and_then(|b| b.child()).and_then(|c| c.downcast::<NavigationSplitView>().ok()) {
                            if let Some(content_page) = split.content() {
                                if let Some(tv) = content_page.child().and_then(|c| c.downcast::<ToolbarView>().ok()) {
                                    if let Some(ov) = tv.content().and_then(|c| c.downcast::<adw::ToastOverlay>().ok()) {
                                        if let Some(st) = ov.child().and_then(|c| c.downcast::<gtk::Stack>().ok()) {
                                            if st.child_by_name(&page).is_some() {
                                                st.set_visible_child_name(&page);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
        if let Some(hex) = test_accent {
            // test-only accent override, never persisted
            let cfg2 = AppConfig { accent: hex, ..Default::default() };
            crate::theme::apply_accent(&cfg2);
        }
        // QA hook (v0.8.5 accent-Reset bug,): re-apply the DEFAULT accent
        // after a delay through the very same apply_accent() the Settings
        // button calls, so a screenshot pair can pixel-prove that a reset
        // actually removes the previously registered provider. Test-only.
        if let Some(ms) = crate::qa_hook("T2CENTER_TEST_ACCENT_RESET_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
        {
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || {
                crate::theme::apply_accent(&AppConfig::default());
            });
        }
        // QA hook (user report 01.12): fire the exact rebuild_ui() an Apply/
        // Reset triggers, after a delay, so a screenshot pair can prove the
        // user STAYS on the page whose sliders were refreshed. Test-only.
        if let Some(ms) = crate::qa_hook("T2CENTER_TEST_REBUILD_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
        {
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || {
                LAST_STATE.with(|s| {
                    if let Some(st) = s.borrow().as_ref() {
                        st.rebuild_ui();
                    }
                });
            });
        }
        if open_settings {
            let app2 = app.clone();
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || {
                // open via the app's settings button path: find window
                for w in app2.windows() {
                    if let Some(win) = w.downcast_ref::<adw::Window>() {
                        let st = std::rc::Rc::new(crate::app::AppState {
                            config: std::cell::RefCell::new(AppConfig::load()),
                            ..Default::default()
                        });
                        let dlg = crate::ui::settings::build(&st);
                        if let Ok(p) = crate::qa_hook("T2CENTER_TEST_SETTINGS_PAGE") {
                            dlg.set_visible_page_name(&p);
                        }
                        dlg.present(Some(win));
                        break;
                    }
                }
            });
        }
    });
    let _ = app.run();
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    // Mirror of spawn_update_check's generation lock (double-clear fix).
    struct Gen(AtomicU64);
    impl Gen {
        fn claim(&self) -> u64 {
            loop {
                let cur = self.0.load(Ordering::SeqCst);
                if cur % 2 == 1 { return 0; }
                match self.0.compare_exchange_weak(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(_) => return cur + 1,
                    Err(_) => continue,
                }
            }
        }
        fn release(&self, my_gen: u64) {
            loop {
                let cur = self.0.load(Ordering::SeqCst);
                if cur != my_gen { return; }
                match self.0.compare_exchange_weak(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(_) => return,
                    Err(_) => continue,
                }
            }
        }
    }

    #[test]
    fn generation_single_flight() {
        // timeout release late worker must not open
        // newer check's gate (the plain-bool double-clear stacked curls).
        let g = Gen(AtomicU64::new(0));
        let a = g.claim();
        assert!(a > 0 && a % 2 == 1);
        assert_eq!(g.claim(), 0, "second claim while held");
        g.release(a); // timeout path releases worker A
        let b = g.claim();
        assert!(b > a && b % 2 == 1);
        g.release(a); // LATE worker A: must be a no-op under B
        assert_eq!(g.claim(), 0, "late worker A dis-armed B's gate!");
        g.release(b);
        let c = g.claim();
        assert!(c > b && c % 2 == 1);
        g.release(c);
    }
}
