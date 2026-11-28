// QA probe: does the icon theme find our custom symbolic icons?
fn main() {
    gtk::init().unwrap();
    let theme = gtk::IconTheme::for_display(&gtk::gdk::Display::default().unwrap());
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(4) {
            let dir = anc.join("assets");
            if dir.join("hicolor").is_dir() {
                theme.add_search_path(&dir);
                break;
            }
        }
    }
    for name in ["fan-symbolic", "gpu-symbolic", "touchbar-symbolic", "laptop-symbolic", "image-missing"] {
        let p = theme.lookup_icon(name, &[name], 16, 1, gtk::TextDirection::None, gtk::IconLookupFlags::empty());
        println!("{name} => file={:?} icon_name={:?}", p.file(), p.icon_name());
    }
}
