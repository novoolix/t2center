// T2 Center — control center for Linux on Apple T2 Macs (GTK4 / libadwaita).
rust_i18n::i18n!("locales", fallback = "en");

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
