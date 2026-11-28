// QA bin: print the specs rows (i18n resolved) without opening a window.
fn main() {
    rust_i18n::set_locale("de");
    for (k, v, _) in t2center::ui::specs::gather() {
        println!("{k}: {v}");
    }
    let b = t2center::sensors::battery_info().unwrap();
    println!("SOH={:.1}% grade={} restlaufzeit-min={:?} system_draw={:.1}W",
        b.soh_pct, t2center::sensors::soh_grade(b.soh_pct), b.minutes_left, t2center::sensors::system_draw_w());
    println!("cpufreq bounds GHz: {:?}", t2center::sensors::cpu_freq_bounds_ghz());
}
