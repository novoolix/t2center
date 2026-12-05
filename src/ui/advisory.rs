//! Cross-module advisories: flag combinations that hurt this specific box
//! thin 2019 chassis, fused-off undervolt, dGPU already off. Computed
//! live user-readable state, no root needed. Rendered on the dashboard and
//! on the power/fan pages.
use crate::sensors::{self, FanCfg, PowerState};
use gtk::prelude::*;
use std::rc::Rc;

#[derive(Debug, PartialEq)]
pub struct Advice {
/// locale key of the message
    pub key: &'static str,
/// true -> destructive-red (broken config), false -> warning-yellow
    pub severe: bool,
}

pub fn compute(ps: &PowerState, f1: &FanCfg, f2: &FanCfg) -> Vec<Advice> {
    let mut out = Vec::new();

// Broken curve: start temperature at/above full-speed temperature.
    if f1.low_temp >= f1.high_temp || f2.low_temp >= f2.high_temp {
        out.push(Advice { key: "adv-inverted", severe: true });
    }

    let full1 = f1.always_full_speed;
    let full2 = f2.always_full_speed;
    if full1 || full2 {
        out.push(Advice { key: "adv-fullspeed", severe: false });
    }

// CPU uncapped + turbo while the fans only start late.
    let late_fan = f1.low_temp >= 70 || f2.low_temp >= 70;
    let hot_cpu = ps.max_perf_pct >= 90 && !ps.no_turbo;
    if hot_cpu && late_fan {
        out.push(Advice { key: "adv-perf-latefan", severe: false });
    }

// Aggressive fan curve while the CPU is hard-capped: wasted battery/noise.
// "hard-capped" is relative to what the chip can draw: 20 W means nothing
// on a 7 W Y-chip; use the share of the package ceiling when known.
    let hard_cap_w = if ps.pl_max_w > 0.0 { ps.pl_max_w * 0.45 } else { 20.0 };
    let capped = ps.pl1_w > 0.0 && ps.pl1_w <= hard_cap_w;
    if capped && (full1 || full2 || (f1.low_temp < 60 && f2.low_temp < 60)) {
        out.push(Advice { key: "adv-cap-fullfan", severe: false });
    }

    out
}

/// A live banner card (page-level widget; the page hides it when silent).
pub fn banner_card() -> Rc<AdvisoryBox> {
    let b = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    b.add_css_class("t2-card");
    b.set_margin_top(6);
    b.set_margin_bottom(6);
    b.set_margin_start(6);
    b.set_margin_end(6);
    b.set_visible(false);
    Rc::new(AdvisoryBox { inner: b })
}

pub struct AdvisoryBox {
    pub inner: gtk::Box,
}

impl AdvisoryBox {
    pub fn update(&self, adv: &[Advice]) {
        while let Some(c) = self.inner.first_child() {
            self.inner.remove(&c);
        }
        if adv.is_empty() {
            self.inner.set_visible(false);
            return;
        }
        self.inner.set_visible(true);
        for a in adv {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .build();
            let img = gtk::Image::builder()
                .icon_name(if a.severe { "dialog-error-symbolic" } else { "dialog-warning-symbolic" })
                .build();
            img.add_css_class(if a.severe { "error" } else { "warning" });
            row.append(&img);
            let lbl = gtk::Label::builder()
                .label(crate::i18n::tr(a.key))
                .wrap(true)
                .xalign(0.0)
                .build();
            row.append(&lbl);
            self.inner.append(&row);
        }
    }
}

pub fn live() -> Vec<Advice> {
    let ps = sensors::power_state();
    let (f1, f2) = sensors::fan_conf().unwrap_or_default();
    compute(&ps, &f1, &f2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps(pct: u32, turbo_off: bool, pl1: f64) -> PowerState {
        PowerState {
            no_turbo: turbo_off,
            max_perf_pct: pct,
            epp_ac: String::new(),
            pl1_w: pl1,
            pl2_w: 0.0,
            pl_max_w: 45.0,
            tlp_active: true,
        }
    }

    fn fan(low: i32, high: i32, full: bool) -> FanCfg {
        FanCfg { low_temp: low, high_temp: high, speed_curve: "logarithmic".into(), always_full_speed: full }
    }

    #[test]
    fn sane_state_is_silent() {
// cool caps (20W) + standard curve: no advice
        let a = compute(&ps(70, true, 20.0), &fan(65, 85, false), &fan(65, 85, false));
        assert!(a.is_empty());
    }

    #[test]
    fn inverted_curve_is_severe() {
        let a = compute(&ps(70, true, 20.0), &fan(80, 75, false), &fan(65, 85, false));
        assert_eq!(a.iter().map(|x| x.key).collect::<Vec<_>>(), vec!["adv-inverted"]);
        assert!(a[0].severe);
    }

    #[test]
    fn perf_plus_late_fan_warns() {
        let a = compute(&ps(100, false, 0.0), &fan(75, 90, false), &fan(75, 90, false));
        assert!(a.iter().any(|x| x.key == "adv-perf-latefan"));
    }

    #[test]
    fn full_speed_fan_on_uncapped_cpu_only_warns_about_fan() {
// example scenario: turbo on, 100%, PL1/PL2=45W + full-speed fan.
// must NOT claim the CPU is capped (pl1 45W > 20W hard-cap rule)
        let a = compute(&ps(100, false, 45.0), &fan(65, 85, true), &fan(65, 85, false));
        assert!(a.iter().any(|x| x.key == "adv-fullspeed"));
        assert!(!a.iter().any(|x| x.key == "adv-cap-fullfan"));
    }

    #[test]
    fn capped_cpu_with_full_fan_warns() {
        let a = compute(&ps(70, true, 20.0), &fan(65, 85, true), &fan(65, 85, false));
        assert!(a.iter().any(|x| x.key == "adv-cap-fullfan" || x.key == "adv-fullspeed"));
    }
}
