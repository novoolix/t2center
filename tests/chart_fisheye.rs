//! fisheye time axis: linear until one minute of samples, then the
//! newest minute occupies one third of the width
use t2center::ui::chart::{fisheye_frac, MINUTE_S};

#[test]
fn linear_until_one_minute() {
    // half a minute of data: plain linear map
    let n = 30;
    assert!((fisheye_frac(0, n) - 0.0).abs() < 1e-9);
    assert!((fisheye_frac(15, n) - 0.5).abs() < 0.05);
    assert!((fisheye_frac(n - 1, n) - 1.0).abs() < 1e-9);
    // exactly one minute still linear
    assert!((fisheye_frac(MINUTE_S - 1, MINUTE_S) - 1.0).abs() < 1e-9);
    // monotonic through the transition (no collapse to one edge)
    let a = fisheye_frac(20, MINUTE_S);
    let b = fisheye_frac(21, MINUTE_S);
    assert!(b > a, "samples must spread, not stack");
}

#[test]
fn newest_minute_gets_one_third() {
    let n = 5 * MINUTE_S;
    // the four older minutes share two thirds of the width
    let old_right = fisheye_frac(n - MINUTE_S - 1, n);
    assert!((old_right - (2.0 / 3.0)).abs() < 0.02, "older block ends at {old_right}");
    // the newest minute ends at the right edge and spans one third
    assert!((fisheye_frac(n - 1, n) - 1.0).abs() < 1e-9);
    // an older minute is compressed: its step is half the new minute step
    let step_old = fisheye_frac(2 * MINUTE_S, n) - fisheye_frac(MINUTE_S, n);
    let step_new = fisheye_frac(n - 1, n) - fisheye_frac(n - MINUTE_S, n);
    assert!(step_new > step_old * 1.9, "stretched newest minute: {step_new} vs {step_old}");
    // monotonic everywhere
    let mut last = f64::MIN;
    for i in 0..n {
        let f = fisheye_frac(i, n);
        assert!(f >= last, "non monotonic at {i}");
        last = f;
    }
}
