// test bin: render the battery card texts offline.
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
            format!("{lbl} {}h {:02}min", m / 60, m % 60)
        })
        .unwrap_or_default();
    let pct_now = b.energy_full_wh.filter(|f| *f > 0.0)
        .map(|f| (b.energy_now_wh / f * 100.0).clamp(0.0, 100.0));
    println!("GROSS: {:.1} Wh", b.energy_now_wh);
    println!("HEADLINE: {} % (of today's max)", pct_now.map(|p| format!("{p:.0}")).unwrap_or_else(|| "-".into()));
    if let Some(pn) = pct_now {
        println!("HEAD NOW: {} {pn:.0} %", t2center::i18n::tr("chart-head-batt-now"));
    }
    if let (Some(d), Some(f)) = (b.design_wh, b.energy_full_wh) {
        println!("HEAD NOW-MAX: {} {:.1} Wh", t2center::i18n::tr("chart-head-batt-now-max"), f);
        println!("HEAD FACTORY-MAX: {} {:.1} Wh", t2center::i18n::tr("chart-head-batt-factory-max"), d);
    }
    if let Some(v) = b.soh_pct {
        let grade = t2center::i18n::tr(t2center::sensors::soh_grade(v));
        println!("HEAD GRADE: {grade} {v:.0} %");
    }
    println!("SUB: {est}");
}
