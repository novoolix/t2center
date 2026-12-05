// test/debug binary: measures the per-tick cost of every sensor call the
// dashboard hot loop performs. Run: cargo run --bin perfprobe
use std::time::Instant;

fn bench(name: &str, f: impl Fn() -> String, n: u32) {
// warmup
    let _ = f();
    let t = Instant::now();
    for _ in 0..n {
        let _ = f();
    }
    let us = t.elapsed().as_micros() as f64 / n as f64;
    println!("{name:28} {us:>10.1} us/call");
}

fn main() {
    bench("cpu_package_temp", || format!("{:?}", t2center::sensors::cpu_package_temp()), 200);
    bench("fan_rpms", || format!("{:?}", t2center::sensors::fan_rpms()), 200);
    bench("battery_info", || format!("{:?}", t2center::sensors::battery_info()), 200);
    bench("cpu_freq_bounds_ghz", || format!("{:?}", t2center::sensors::cpu_freq_bounds_ghz()), 200);
    bench("cpu_avg_freq_mhz", || format!("{:?}", t2center::sensors::cpu_avg_freq_mhz()), 200);
    bench("dgpu_state", || format!("{:?}", t2center::sensors::dgpu_state()), 200);
    bench("power_state(sysctl!)", || format!("{}", t2center::sensors::power_state().max_perf_pct), 50);
    bench("advisory::live(sysctl!)", || format!("{:?}", t2center::ui::advisory::live()), 50);
    bench("fan_conf", || format!("{:?}", t2center::sensors::fan_conf()), 200);
    bench("package_power_w(delta!)", || {
        // the delta path needs >0.25 s between samples, same cadence
        // as the real 4 s refresh, just shorter
        std::thread::sleep(std::time::Duration::from_millis(300));
        format!("{:?}", t2center::sensors::package_power_w())
    }, 10);
}
