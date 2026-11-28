// QA bin: render the battery card texts offline.
fn main() {
    rust_i18n::set_locale("de");
    let b = t2center::sensors::battery_info().unwrap();
    // mirror dashboard.rs exactly
    let draw = t2center::sensors::system_draw_w();
    let est = b.minutes_left
        .map(|m| {
            let lbl = if b.status.eq_ignore_ascii_case("Charging") {
                t2center::i18n::tr("sp-batt-chargestime")
            } else {
                t2center::i18n::tr("dash-batt-runtime")
            };
            format!(" · {lbl} {}h {:02}min", m / 60, m % 60)
        })
        .unwrap_or_default();
    let _ = draw;
    let wear = b.wear_pct.map(|w| format!(" · {:.0}% {}", w, t2center::i18n::tr("sp-batt-wear"))).unwrap_or_default();
    println!("GROSS: {:.1} Wh", b.energy_now_wh);
    let soh = match b.soh_pct { Some(v) => format!("{:.0} % {}", v, t2center::i18n::tr(t2center::sensors::soh_grade(v))), None => t2center::i18n::tr("pill-na").to_string() };
    println!("SUB: {} {:.1} Wh{} · {}{}", t2center::i18n::tr("dash-batt-full-of"), b.energy_full_wh, wear, soh, est);
}
