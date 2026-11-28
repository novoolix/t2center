// QA bin: render the battery card texts offline.
fn main() {
    rust_i18n::set_locale("de");
    let Some(b) = t2center::sensors::battery_info() else {
        println!("NO-BATTERY");
        return;
    };
    // mirror dashboard.rs exactly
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
    let _wear = b.wear_pct.map(|w| format!(" · {:.0}% {}", w, t2center::i18n::tr("sp-batt-wear"))).unwrap_or_default();
    println!("GROSS: {:.1} Wh", b.energy_now_wh);
    let soh = match b.soh_pct { Some(v) => format!("{:.0} % {}", v, t2center::i18n::tr(t2center::sensors::soh_grade(v))), None => t2center::i18n::tr("pill-na").to_string() };
    let full_txt = match b.energy_full_wh {
        Some(f) => format!("{} {:.1} Wh", t2center::i18n::tr("dash-batt-full-of"), f),
        None => String::new(),
    };
    let head = if full_txt.is_empty() { String::new() } else { format!("{full_txt} · ") };
    println!("SUB: {head}{soh}{est}");
}
