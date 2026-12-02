//! App-side diagnostic log: capture the app's own
//! errors/warnings so users can file them together with their hardware
//! details — helping support other T2 configurations. Level is a user
//! setting ("off" | "errors" | "verbose"); default "errors". The log lives at
//! ~/.local/state/t2center/app.log (rotated at ~256 KB) and the report
//! composer bundles log tail + spec sheet into one text the user can paste
//! into a bug report (GitHub/Matrix — no telemetry, nothing is auto-sent).
use gtk::glib;
use std::cell::RefCell;
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

pub const LEVEL_OFF: u8 = 0;
pub const LEVEL_ERRORS: u8 = 1;
pub const LEVEL_VERBOSE: u8 = 2;

pub fn level_from_str(s: &str) -> u8 {
    match s {
        "off" => LEVEL_OFF,
        "verbose" => LEVEL_VERBOSE,
        _ => LEVEL_ERRORS,
    }
}

pub fn level_to_str(l: u8) -> &'static str {
    match l {
        LEVEL_OFF => "off",
        LEVEL_VERBOSE => "verbose",
        _ => "errors",
    }
}

static LEVEL: AtomicU8 = AtomicU8::new(LEVEL_ERRORS);

pub fn set_level(l: u8) {
    LEVEL.store(l, Ordering::Relaxed);
}

pub fn log_path() -> PathBuf {
    dirs::state_dir()
        .unwrap_or_else(|| dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")))
        .join("t2center")
        .join("app.log")
}

static LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Append one line if the current level allows it. Never panics on I/O error.
/// Serialised: the daemon reaches this from the accept loop and up to
/// MAX_CONC worker threads at once, and the rotation below is a
/// check-then-rename pair — two threads rotating together make the
/// second rename fail silently and both then append to a fresh file,
/// which loses exactly the audit records this exists to keep.
pub fn log(kind: &str, msg: &str) {
    let level = LEVEL.load(Ordering::Relaxed);
    if level == LEVEL_OFF {
        return;
    }
    if level == LEVEL_ERRORS && kind == "info" {
        return;
    }
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
// the cross-process flock is taken BEFORE the in-process mutex, and
// its retry sleeps never happen while the mutex is held: holding
// LOG_LOCK across sleep(5ms) would let one EBUSY sidecar stall every
// OTHER thread's log() in this process — the mutex is far cheaper to
// wait for when the expensive wait happens outside it. Lock order is
// always sidecar -> mutex, so no cycle is possible.
// the mutex only serialises THIS process: the daemon and the GUI both
// append to the same path, and their rotation check-then-rename pairs
// can still interleave across processes (second rename fails, both
// append to a fresh file — the exact audit loss the mutex exists to
// stop). flock on a sidecar file serialises across processes;
// flock failure is non-fatal, the write itself never blocks on it.
    // 0600, not the umask default: the sidecar is world-WRITABLE under
    // a 022 umask and any local user can open it and hold LOCK_EX,
    // parking every log() writer's retry budget for 100 ms per call.
    // Permissions cost nothing here and remove the cheap stall.
    use std::os::unix::fs::OpenOptionsExt;
    let sidecar_path = path.with_file_name("app.log.lock");
    let sidecar_open = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&sidecar_path);
    // mode() only applies to a NEW file: a sidecar created by an older
    // build (umask default, world-openable) would keep letting any
    // local user park every log writer for the retry budget. fchmod
    // closes that regardless of who created the file; a failed chmod
    // on a foreign-owned sidecar must not stop logging.
    // sidecar_absent is only true on ENOENT: an absent sidecar means
    // no other process can hold the flock (it lives on that very
    // file), so rotation is safe unguarded and skipping it would let
    // the log grow unboundedly on a read-only-home early boot. Any
    // OTHER open failure (foreign-owned sidecar, unwritable dir)
    // leaves the file present and lockable by its owner — rotation
    // then waits for the lock like always.
    let mut sidecar_absent = false;
    let mut lock_held = false;
    // the Option binding is what keeps the flocking descriptor alive
    // until the rename below; the gate itself reads lock_held.
    let _sidecar = match sidecar_open
    {
        Ok(f) => {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            // LOCK_NB with a bounded retry: this runs on the GTK main
            // thread via the log-capture hook, and a blocking LOCK_EX
            // would hang the whole UI for as long as another process
            // (a wedged daemon mid-rotation) holds the sidecar. EINTR
            // is retried inside the budget; a persistent EBUSY gives
            // up the CROSS-process guarantee for this one call only.
            let deadline = std::time::Instant::now()
                + std::time::Duration::from_millis(100);
            loop {
                let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if rc == 0 {
                    lock_held = true;
                    break Some(f);
                }
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR)
                    || e.raw_os_error() == Some(libc::EAGAIN)
                {
                    // BOTH interrupt kinds stay inside the budget: a
                    // signal storm would otherwise spin this loop on the
                    // GTK main thread forever while holding LOG_LOCK —
                    // the freeze the non-blocking contract prevents.
                    if std::time::Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                }
                break None;
            }
        }
        // the sidecar could not be opened: rotation may only proceed
        // when it is PROVABLY absent (ENOENT) — a foreign-owned or
        // unwritable-directory sidecar EXISTS, and its owner can hold
        // LOCK_EX there; renaming the log past that holder is the
        // audit loss the sidecar lock exists to prevent.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            sidecar_absent = true;
            None
        }
        Err(_) => None,
    };
    // poisoned is fine here: nothing in this critical section can
    // corrupt state worth refusing over
    let _guard = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
// crude rotation: restart the file when it grew past ~256 KB.
// Skipped when the cross-process lock was not taken: the holder is
// almost certainly rotating right now, and racing its rename is the
// audit-loss this lock exists to prevent. The append below stays safe
// either way (O_APPEND writes are single atomic appends).
    if (lock_held || sidecar_absent)
        && path.metadata().map(|m| m.len() > 256 * 1024).unwrap_or(false)
    {
        let _ = std::fs::rename(&path, path.with_file_name("app.log.old"));
    } else if !lock_held
        && !sidecar_absent
        && path.metadata().map(|m| m.len() > 512 * 1024).unwrap_or(false)
    {
        // the sidecar exists but its lock could not be taken (another
        // process holds it, or it is openable only by its owner):
        // rotating past a live holder risks one interleaved rename,
        // but refusing FOREVER lets a holder that never releases grow
        // app.log without any bound — the audit file must stay bounded
        // even under a stuck or hostile holder. Past the doubled
        // ceiling the growth bound wins; the normal path (lock held)
        // still rotates at the normal ceiling without the race.
        let _ = std::fs::rename(&path, path.with_file_name("app.log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "{now} [{kind}] {msg}");
    }
}

pub fn log_error(msg: &str) {
    log("error", msg);
}

pub fn tail(max_lines: usize) -> String {
    match std::fs::read_to_string(log_path()) {
        Ok(s) => {
            let lines: Vec<&str> = s.lines().collect();
            let start = lines.len().saturating_sub(max_lines);
            lines[start..].join("\n")
        }
        Err(_) => String::new(),
    }
}

/// The full diagnostic text for a bug report: version, spec sheet, log tail.
pub fn build_report() -> String {
    let mut s = String::new();
    s.push_str(&format!("T2 Center v{}\n", env!("CARGO_PKG_VERSION")));
    for (key, value, _body) in crate::ui::specs::gather() {
        s.push_str(&format!("{key}: {value}\n"));
    }
    s.push_str("\n--- app log (tail) ---\n");
    let t = tail(120);
    if t.is_empty() {
        s.push_str("(log empty or logging off)\n");
    } else {
        s.push_str(&t);
        s.push('\n');
    }
    s
}

/// Copy text to the clipboard through a live widget's clipboard (GTK4/Wayland).
pub fn clipboard_copy<W: gtk::prelude::IsA<gtk::Widget>>(widget: &W, text: &str) {
    use gtk::prelude::WidgetExt;
    let cb = widget.clipboard();
    cb.set(&glib::GString::from(text));
}

thread_local! {
    static _INIT: RefCell<bool> = const { RefCell::new(false) };
}

/// Route GTK/GLib warnings+errors into log (once). GTK messages go to
/// stderr otherwise; we hook the GLib log handler so they also land in app.log.
pub fn install_gtk_capture() {
    _INIT.with(|i| {
        if *i.borrow() {
            return;
        }
        *i.borrow_mut() = true;
        glib::log_set_writer_func(|level, fields| {
            let captured = matches!(
                level,
                glib::LogLevel::Message | glib::LogLevel::Warning | glib::LogLevel::Critical | glib::LogLevel::Error
            );
// Semantics of "off": NO app.log entries at all; GLib's own stderr
// output stays untouched (as if this app were not instrumented).
// GLib's default writer does not abort on criticals only g_error
// itself is fatal, writer or not, so passing through is safe.
            if !captured || LEVEL.load(Ordering::Relaxed) == LEVEL_OFF {
                return glib::LogWriterOutput::Unhandled;
            }
            let msg = fields
                .iter()
                .filter(|fd| fd.key() == "MESSAGE")
                .filter_map(|fd| fd.value_str())
                .collect::<Vec<_>>()
                .join(" ");
            if msg.is_empty() {
                return glib::LogWriterOutput::Unhandled;
            }
            let kind = match level {
                glib::LogLevel::Critical => "gtk-critical",
                glib::LogLevel::Warning => "gtk-warning",
                glib::LogLevel::Error => "gtk-error",
                _ => "gtk-message",
            };
            log(kind, &msg);
// mirror to stderr so console runs stay loud
            eprintln!("[{kind}] {msg}");
            glib::LogWriterOutput::Handled
        });
    });

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_mapping() {
        assert_eq!(level_from_str("off"), LEVEL_OFF);
        assert_eq!(level_from_str("verbose"), LEVEL_VERBOSE);
        assert_eq!(level_from_str("garbage"), LEVEL_ERRORS);
        assert_eq!(level_to_str(LEVEL_VERBOSE), "verbose");
    }

    #[test]
    fn report_contains_specs_and_log_marker() {
        let r = build_report();
        assert!(r.contains("T2 Center v"));
        assert!(r.contains("sp-cpu"));
        assert!(r.contains("app log"));
    }
}
