// QA bin: print the specs rows (i18n resolved) without opening a window.
fn main() {
    rust_i18n::set_locale("de");
    for (k, v, _) in t2center::ui::specs::gather() {
        println!("{k}: {v}");
    }
    let Some(b) = t2center::sensors::battery_info() else {
        println!("NO-BATTERY");
        return;
    };
    println!("SOH={:?} grade={:?} restlaufzeit-min={:?}",
        b.soh_pct.map(|v| format!("{v:.1}")), t2center::sensors::soh_grade(b.soh_pct.unwrap_or(0.0)), b.minutes_left);
    println!("cpufreq bounds GHz: {:?}", t2center::sensors::cpu_freq_bounds_ghz());
}
