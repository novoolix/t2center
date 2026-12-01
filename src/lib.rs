// T2 Center — control center for Linux on Apple T2 Macs (GTK4 / libadwaita).
rust_i18n::i18n!("locales", fallback = "en");

/// QA hooks (T2CENTER_TEST_APPLY=fan-reset etc.) were
/// live in the RELEASE binary — an env vector in the shipped app could click
/// the factory-reset confirm dialog without any user interaction. All 25 hook
/// reads now go through this gate: environment variables are only consulted
/// in debug builds; a release build treats every T2CENTER_TEST_* as absent.
#[inline]
pub fn qa_hook(name: &str) -> Result<String, std::env::VarError> {
    #[cfg(debug_assertions)]
    {
        std::env::var(name)
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = name;
        Err(std::env::VarError::NotPresent)
    }
}

pub mod app;
pub mod backlightd;
pub mod config;
pub mod diag;
pub mod hwprobe;
pub mod i18n;
pub mod privexec;
pub mod sensors;
pub mod theme;
pub mod update;
pub mod ui;

pub use app::run;
