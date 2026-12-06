//! fisheye time axis: driven by sample AGE inside a fixed window, so
//! the newest minute always occupies one third of the width and the
//! grid stands at its final positions from the very first sample.
use t2center::ui::chart::{axis_label, fisheye_age_frac, MINUTE_S};

const WIN: usize = 5 * MINUTE_S;

#[test]
fn grid_is_final_from_the_first_sample() {
    // age based map: the shape never depends on how many samples exist,
    // so a chart seconds after start draws the same grid as an old one
    assert!((fisheye_age_frac(0, WIN) - 1.0).abs() < 1e-9, "now = right edge");
    let one_min = fisheye_age_frac(MINUTE_S, WIN);
    assert!((one_min - (2.0 / 3.0)).abs() < 1e-9, "one minute back at {one_min}");
    assert!(fisheye_age_frac(WIN, WIN).abs() < 1e-9, "window back = left edge");
    // a window shorter than the newest minute keeps that minute at one
    // third of the width and puts the oldest visible tick at the left
    assert!((fisheye_age_frac(0, 90) - 1.0).abs() < 1e-9);
    assert!((fisheye_age_frac(60, 90) - 2.0 / 3.0).abs() < 1e-9);
    let narrow = fisheye_age_frac(89, 90);
    assert!(narrow > 0.0 && narrow < 0.1, "narrow window oldest tick: {narrow}");
}

#[test]
fn newest_minute_gets_one_third() {
    // the four older minutes share two thirds of the width
    let old_right = fisheye_age_frac(MINUTE_S, WIN);
    assert!((old_right - (2.0 / 3.0)).abs() < 0.02, "older block ends at {old_right}");
    // an older minute is compressed: four minutes share two thirds, so
    // one old minute covers 1/6 of the width against 1/3 for the newest
    let step_old = fisheye_age_frac(MINUTE_S, WIN) - fisheye_age_frac(2 * MINUTE_S, WIN);
    let step_new = fisheye_age_frac(0, WIN) - fisheye_age_frac(MINUTE_S, WIN);
    assert!((step_old - 1.0 / 6.0).abs() < 1e-9, "old minute step {step_old}");
    assert!(step_new > step_old * 1.9, "stretched newest minute: {step_new} vs {step_old}");
    // monotonic towards the right edge everywhere
    let mut last = f64::MAX;
    for age in 0..=WIN {
        let f = fisheye_age_frac(age, WIN);
        assert!(f <= last, "non monotonic at age {age}");
        last = f;
    }
}

#[test]
fn axis_end_labels_use_whole_numbers() {
    // an rpm or watt axis with a whole ceiling must not print decimals
    assert_eq!(axis_label(0.0), "0");
    assert_eq!(axis_label(5616.0), "5616");
    assert_eq!(axis_label(2.5), "2.5");
}
