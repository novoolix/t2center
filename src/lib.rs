// T2 Center: control center for Linux on Apple T2 Macs (GTK4 / libadwaita).
rust_i18n::i18n!("locales", fallback = "en");

/// the test hooks (T2CENTER_TEST_APPLY=fan-reset etc.) were
/// live in the RELEASE binary: an env vector in the shipped app could click
/// the factory-reset confirm dialog without any user interaction. All 25 hook
/// reads now go through this gate: environment variables are only consulted
/// in debug builds; a release build treats every T2CENTER_TEST_* as absent.
#[inline]
pub fn test_hook(name: &str) -> Result<String, std::env::VarError> {
// hooks live behind an explicit feature OR a debug build
// a lone `debug-assertions = true` profile edit can no longer be the whole
// story: the feature is the opt-in, the pin in Cargo.toml is defense.
// a bare `--features test-hooks` or
// all-features release build (routine in packaging pipelines) used to
// silently re-arm every T2CENTER_TEST_* hook. The feature stays, but now
// ALSO demands a runtime master switch: one stray cargo flag can no
// longer ship live hooks; test scripts set both.
    #[cfg(debug_assertions)]
    {
// the master switch guards EVERY branch: debug-assertions is a
// compile-time flag a profile edit or a plain `cargo build` flips, and a
// build carrying it would otherwise re-arm every T2CENTER_TEST_* hook
// (including the sudo-broker switch) on the env vector alone. The feature
// stays the release opt-in; the switch stays mandatory in every mode.
        if std::env::var("T2CENTER_TEST_ENABLE").map(|v| v == "1").unwrap_or(false) {
            std::env::var(name)
        } else {
            Err(std::env::VarError::NotPresent)
        }
    }
    #[cfg(all(feature = "test-hooks", not(debug_assertions)))]
    {
        if std::env::var("T2CENTER_TEST_ENABLE").map(|v| v == "1").unwrap_or(false) {
            std::env::var(name)
        } else {
            Err(std::env::VarError::NotPresent)
        }
    }
    #[cfg(all(not(feature = "test-hooks"), not(debug_assertions)))]
    {
        let _ = name;
        Err(std::env::VarError::NotPresent)
    }
}

pub mod app;

/// pages stage a 0600 config under /tmp, hand the path to
/// their privileged helper, and used to unlink it only on the success arm
/// every cancel/early-return leaked the staged file forever ~600 B
/// cancelled Apply, never reaped: the helper refuses to reap foreign
/// staging names. This Drop guard cleans the staged path on EVERY exit
/// path; remove_file unlinks a planted symlink itself instead of following
/// it, so a tampered staging path is also reaped, not chased.
pub struct StagedTmp(pub std::path::PathBuf);
impl Drop for StagedTmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
pub mod backlightd;
pub mod config;
pub mod ctl;
pub mod ctld;
pub mod diag;
pub mod hwprobe;
pub mod i18n;
pub mod model;
pub mod privexec;
pub mod sensors;
pub mod theme;
pub mod units;
pub mod update;
pub mod ui;

pub use app::run;
