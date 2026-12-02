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
// Lock order is mutex -> sidecar: the in-process mutex serialises
// every thread here, so the cross-process flock needs no retry sleep
// at all (one LOCK_NB try). The older order — flock first with a
// 100 ms sleep budget — burned those milliseconds on the GTK main
// thread even when the only competitor was a sibling thread the
// mutex alone could have serialised.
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
    // the sidecar open FAILED for a reason other than "not there"
    // (foreign-owned file, unwritable state dir). That state is not
    // transient like a flock held mid-rotation: it survives process
    // exit, so a drop-until-cleared rule would disable auditing
    // forever and silently. The sidecar cannot be locked by US in
    // this state, and its (foreign) owner cannot be rotated past
    // either — but refusing everything punishes the audit log for a
    // file we can neither fix nor race. Treat it exactly like the
    // provably-absent case: rotate unguarded, keep appending. The
    // rename race this tolerates is the one documented in the absent
    // branch, and losing at most one rotation beats losing every
    // record from here on.
    // the Option binding is what keeps the flocking descriptor alive
    // until the rename below; the gate itself reads lock_held.
    // the in-process mutex is taken FIRST (below): it already
    // serialises every thread of this process, so the cross-process
    // flock needs NO sleep-retry at all — one LOCK_NB attempt. A loss
    // means a foreign process holds the sidecar (mid-rotation); this
    // call skips rotation, the next log line retries. Same guarantee,
    // zero slept milliseconds on the GTK main thread.
    let _guard = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _sidecar = match sidecar_open
    {
        Ok(f) => {
            use std::os::unix::fs::PermissionsExt;
            // 0600 needs enforcing only until it has succeeded once in
            // this process: mode(0o600) covers a NEW file, and the
            // first attempt also fixes a sidecar an older build left
            // world-writable. Re-fchmod-ing every log line was a hot
            // path syscall for nothing.
            static MODED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !MODED.load(Ordering::Relaxed)
                && f.set_permissions(std::fs::Permissions::from_mode(0o600)).is_ok()
            {
                MODED.store(true, Ordering::Relaxed);
            }
            let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                lock_held = true;
                Some(f)
            } else {
                None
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
        // not ENOENT but still unusable for us: rotation proceeds
        // unguarded (see the rationale above); the audit must not die
        // because one sidecar went foreign.
        Err(_) => {
            sidecar_absent = true;
            None
        }
    };
// crude rotation: restart the file when it grew past ~256 KB.
// Skipped when the cross-process lock was not taken: the holder is
// almost certainly rotating right now, and racing its rename is the
// audit-loss this lock exists to prevent. The append below stays safe
// either way (O_APPEND writes are single atomic appends).
    if (lock_held || sidecar_absent)
        && path.metadata().map(|m| m.len() > 256 * 1024).unwrap_or(false)
    {
        let _ = std::fs::rename(&path, path.with_file_name("app.log.old"));
    }
// A foreign-held sidecar must NEVER be answered with an unguarded
// rename: whoever owns that file can hold LOCK_EX deliberately and
// steer every rename we attempt — the audit loss this lock exists to
// prevent. Bounded growth is still guaranteed the other way: when the
// lock is out of reach and the log already sits past a hard ceiling,
// appends are DROPPED until the blockage clears, instead of either
// rotating into a race or growing without end.
    static DROP_ARMED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(true);
    let drop_appends = !lock_held
        && !sidecar_absent
        && path.metadata().map(|m| m.len() > 1024 * 1024).unwrap_or(false);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if drop_appends {
            // a dropped audit record must never be indistinguishable
            // from a written one. The announcement arms once per
            // OUTAGE, not once per process: after the blockage
            // clears, the next successful LOCKED append re-arms it,
            // so a second outage is surfaced again instead of being
            // swallowed by a lifetime-long Once.
            if DROP_ARMED.swap(false, Ordering::Relaxed) {
                eprintln!("t2center: app.log appends dropped (over 1 MiB and its sidecar lock is held by another process) — clear whoever holds ~/.local/state/t2center/app.log.lock to resume auditing");
            }
            return;
        }
        if lock_held {
            // a locked append proves the outage window closed: re-arm
            // the announcement for the next one.
            DROP_ARMED.store(true, Ordering::Relaxed);
        }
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
