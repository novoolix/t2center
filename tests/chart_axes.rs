//! zero-based auto axes and compact/expanded series visibility:
//! a min..max window crop amplifies per-second sensor noise into a
//! violent zigzag, so the floor is always 0 and the ceiling snaps to
//! a coarse grid that does not jitter with every sample

use t2center::ui::chart::{Role, Series, auto_range, visible_in};

fn series(compact_only: bool, expanded_only: bool, role: Role) -> Series {
    Series {
        hist: std::rc::Rc::new(std::cell::RefCell::new(Default::default())),
        role,
        axis: 0,
        name: String::new(),
        slot: 0,
        unit: String::new(),
        decimals: 0,
        compact_only,
        expanded_only,
    }
}

#[test]
fn auto_axis_is_zero_based() {
    // 30..90 deg of noise on a 30..90 crop is the zigzag: 0..90 is the truth
    assert_eq!(auto_range(30.0, 90.0), (0.0, 90.0));
    // a window near zero stays near zero
    assert_eq!(auto_range(0.1, 0.9), (0.0, 1.0));
    // negative signals keep their floor
    assert_eq!(auto_range(-3.0, 2.0), (-3.0, 2.0));
    // a flat signal stays zero-based; only an all-zero window gets the
    // one-unit fallback
    assert_eq!(auto_range(5.0, 5.0), (0.0, 5.0));
    let (lo, hi) = auto_range(0.0, 0.0);
    assert!((hi - lo - 1.0).abs() < 1e-9);
    // ceiling snap keeps the axis stable across ticks
    assert_eq!(auto_range(0.0, 41.3), (0.0, 50.0));
    assert_eq!(auto_range(0.0, 48.9), (0.0, 50.0));
    assert_eq!(auto_range(0.0, 3100.0), (0.0, 3500.0));
}

#[test]
fn compact_strip_shows_only_main_and_compact_series() {
    use t2center::ui::chart::visible_in;
    let main = series(false, false, Role::Main);
    let alt = series(false, false, Role::Alt);
    let only_compact = series(true, false, Role::Main);
    let only_expanded = series(false, true, Role::Main);
    assert!(visible_in(&main, true) && visible_in(&main, false));
    assert!(visible_in(&alt, true) && !visible_in(&alt, false));
    assert!(!visible_in(&only_compact, true) && visible_in(&only_compact, false));
    assert!(visible_in(&only_expanded, true) && !visible_in(&only_expanded, false));
}

#[test]
fn both_mode_flags_never_hide_a_series() {
    // an accidental (compact_only, expanded_only) = (true, true) must not
    // make the series invisible in both views
    let c = series(true, true, Role::Main);
    assert!(visible_in(&c, false));
    assert!(visible_in(&c, true));
}
