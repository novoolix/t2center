// QA bin: render the battery card texts offline.
fn main() {
    rust_i18n::set_locale("de");
    let b = t2center::sensors::battery_info().unwrap();
    // mirror dashboard.rs exactly
    let draw = t2center::sensors::system_draw_w();
    let est = if draw > 0.5 {
        let mins = (b.energy_now_wh / draw * 60.0) as i64;
        format!(" · {} {}h {:02}min", t2center::i18n::tr("dash-batt-runtime"), mins / 60, mins % 60)
    } else { String::new() };
    let wear = b.wear_pct.map(|w| format!(" · {:.0}% {}", w, t2center::i18n::tr("sp-batt-wear"))).unwrap_or_default();
    println!("GROSS: {:.1} Wh", b.energy_now_wh);
    println!("SUB: {} {:.1} Wh{} · {:.0} % {}{}", t2center::i18n::tr("dash-batt-full-of"), b.energy_full_wh, wear, b.soh_pct, t2center::i18n::tr(t2center::sensors::soh_grade(b.soh_pct)), est);
}
