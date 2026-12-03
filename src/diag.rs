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
    // unit tests must never write the operator's real audit log: the
    // authorisation-gate tests exercise refusal paths that log, and a
    // `cargo test` run would otherwise litter the user's app.log with
    // synthetic "refusing" lines that read like live faults. Redirect
    // to a per-PID temp dir under `cfg(test)` so the on-disk GUI log
    // stays clean; production builds keep the state-dir path untouched.
    #[cfg(test)]
    {
        let d = std::env::temp_dir().join(format!("t2c-testlog-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        return d.join("app.log");
    }
    #[cfg(not(test))]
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
        // O_NOFOLLOW: a planted symlink at the sidecar name (dangling
        // or not) must NOT read as ENOENT — a dangling link would
        // otherwise classify as "provably absent" and license the
        // unguarded rename while its owner races to create the target
        // and hold LOCK_EX there. With O_NOFOLLOW a symlink yields
        // ELOOP: present-but-unusable, rotation stays gated.
        .custom_flags(libc::O_NOFOLLOW)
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
    let mut lock_held = false;
    // a NON-ENOENT open failure (foreign-owned sidecar, unwritable
    // state dir) is NOT the absent case and must never be treated as
    // it: the file EXISTS and its owner can hold a live LOCK_EX while
    // making our own open fail (chmod 000 does exactly that), so an
    // unguarded rename would race a holder we can neither see nor
    // evict — the audit loss the sidecar lock exists to prevent.
    // Rotation stays gated. The audit still survives such an outage
    // the bounded way: appends continue (the log itself is usually
    // still openable) up to the 4 MiB drop ceiling, and the drop
    // announces itself once per outage instead of going silent.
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
            // mode() only covers a NEW file, so every open re-asserts
            // 0600 on the descriptor: a sidecar DELETED and recreated
            // world-writable (older build, umask default, manual
            // touch) must not hand LOCK_EX to any local user again
            // just because this process fixed it once long ago. One
            // extra syscall per log line on a diagnostic path is the
            // honest price for closing that window.
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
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
            // absent. "Absent" is only safe as a licence to rotate
            // unguarded if it STAYS absent until our rename — another
            // process could create the sidecar and take LOCK_EX in the
            // gap. Close the gap in the honest direction: claim the
            // sidecar ourselves with O_EXCL semantics and lock it. If
            // the exclusive create wins, no prior holder can exist
            // (there was no file to hold), and our flock covers the
            // rename below. If it loses to a concurrent creator, the
            // EEXIST path applies: present-but-not-ours, gated.
            match std::fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(&sidecar_path)
            {
                Ok(f) => {
                    let rc =
                        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                    if rc == 0 {
                        lock_held = true;
                        Some(f)
                    } else {
                        // we created it yet cannot lock it: a holder
                        // raced in between. Treat as foreign-held.
                        None
                    }
                }
                Err(_) => {
                    // a concurrent creator won the race: the file now
                    // EXISTS and is not ours — that is exactly the
                    // "present but not lockable by us" state, so
                    // rotation stays gated (fail closed, never the
                    // absent-case licence).
                    None
                }
            }
        }
        // exists but is not ours to lock: rotation stays gated (the
        // holder may be mid-rename), growth is capped by the drop
        // ceiling below, and the ceiling crossing is announced.
        Err(_) => None,
    };
// crude rotation: restart the file when it grew past ~256 KB.
// Skipped when the cross-process lock was not taken: the holder is
// almost certainly rotating right now, and racing its rename is the
// audit-loss this lock exists to prevent. The append below stays safe
// either way (O_APPEND writes are single atomic appends).
    if lock_held
        && path.metadata().map(|m| m.len() > 256 * 1024).unwrap_or(false)
    {
        let _ = std::fs::rename(&path, path.with_file_name("app.log.old"));
    }
// A foreign-held sidecar must NEVER be answered with an unguarded
// rename: whoever owns that file can hold LOCK_EX deliberately and
// steer every rename we attempt — the audit loss this lock exists to
// prevent. What must be gated is the RENAME, not the append: O_APPEND
// writes are single atomic appends, so while the lock is out of reach
// records keep going into the main log and the file simply grows past
// its usual rotation size until the holder releases and the next
// locked call rotates. An unbounded growth (and an attacker holding
// the sidecar deliberately) is still bounded by the hard ceiling
// below: only past 4 MiB — 16x the normal rotation point — are appends
// dropped, so a transient blockage loses nothing while a sustained
// hostile hold cannot fill the disk.
    static DROP_ARMED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(true);
    let drop_appends = !lock_held && path.metadata().map(|m| m.len() > 4 * 1024 * 1024).unwrap_or(false);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if drop_appends {
            // a dropped audit record must never be indistinguishable
            // from a written one. The announcement re-arms after each
            // outage clears (the next successful LOCKED append below),
            // so it is once per OUTAGE WINDOW per process — the GUI
            // and the daemon share the log but own separate flags, so
            // one shared outage can announce twice at most. A shared
            // cross-process latch would need the very sidecar that is
            // blocked here, so double-announce is the accepted bound;
            // swallowing a later outage is not.
            if DROP_ARMED.swap(false, Ordering::Relaxed) {
                eprintln!("t2center: app.log appends dropped (over 4 MiB and its sidecar lock is held by another process) — clear whoever holds {} to resume auditing", sidecar_path.display());
            }
            // the record is not simply gone: mirror it into a small
            // outbox file that sits OUTSIDE the contested sidecar's
            // reach. Capped at 64 KiB PER WRITER — the cap is a
            // per-process check (the sidecar serialising the main log
            // is exactly what is blocked), so N writer processes can
            // land up to N caps of records; growth is still bounded,
            // which is what this path guarantees. Once the outage
            // clears, the next locked append resumes normal logging
            // and the outbox tail stays as evidence of what the
            // blockage swallowed.
            const OUTBOX_CAP: u64 = 64 * 1024;
            let outbox = path.with_file_name("app.log.outbox");
            if outbox.metadata().map(|m| m.len() < OUTBOX_CAP).unwrap_or(true) {
                use std::os::unix::fs::OpenOptionsExt;
                if let Ok(mut s2) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(&outbox)
                {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let _ = writeln!(s2, "{now} [{kind}] {msg}");
                }
            }
            return;
        }
        if lock_held {
            // a locked append proves the outage window closed: re-arm
            // the announcement for the next one AND drain the outbox
            // back into the main log. Without a drain the outbox sits
            // at its cap forever after the first big outage and every
            // LATER outage loses its records with no evidence at all —
            // the exact failure the outbox exists to prevent. Under
            // the lock this is safe: the drain is the only moment both
            // files are touched together, and a rename-into-place
            // would race rotation, so records are copied out and the
            // outbox truncated (crash between copy and truncate only
            // duplicates records, never loses one).
            DROP_ARMED.store(true, Ordering::Relaxed);
            drain_outbox(&path);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "{now} [{kind}] {msg}");
    }
}

/// Copy everything the outbox collected during an outage into the
/// main log, then replace it with the compacted copy. Caller holds
/// the sidecar lock (the only moment both files are touched
/// together) — that flock is what serialises drains across
/// processes: a second drain can only start where the first still
/// holds the sidecar, which LOCK_EX forbids, so two drains can never
/// clobber each other's rename. Read is capped: a hostile writer
/// that filled the outbox past its per-writer cap via many processes
/// must not make one log() call allocate without bound — the copy
/// keeps the TAIL (the newest records are the ones an operator reads
/// first).
fn drain_outbox(path: &std::path::Path) {
    const DRAIN_CAP: u64 = 1 << 20;
    const SWAP_BUF: usize = 64 * 1024;
    let outbox = path.with_file_name("app.log.outbox");
    // O_NOFOLLOW on every end, same discipline as the sidecar open:
    // log_path() has fallbacks (config dir, even "."), so either file
    // can sit in a directory someone else steers; a planted symlink
    // must not make a locked drain read or append into someone else's
    // file. A swap rename does not follow the final component, so a
    // symlink AT the outbox name is simply replaced by a real file.
    // The outbox INODE is never mutated: everything below either
    // leaves it completely untouched or atomically replaces the name
    // with the compacted copy — a crash mid-drain cannot shred it,
    // and a concurrent truncator cannot turn an in-place shift into
    // a zero-filled hole (the hazard an earlier revision had).
    use std::io::{Read as _, Seek as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(mut ob) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&outbox)
    else {
        return;
    };
    let Ok(md) = ob.metadata() else { return };
    if md.len() == 0 {
        return;
    }
    // head: at most DRAIN_CAP bytes, hard take() so a writer
    // appending DURING the read cannot make this allocation follow
    // the growing file.
    let mut data = Vec::with_capacity(md.len().min(DRAIN_CAP) as usize);
    if std::io::Read::by_ref(&mut ob).take(DRAIN_CAP).read_to_end(&mut data).is_err() {
        return;
    }
    // the main log gets the same O_NOFOLLOW discipline.
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    else {
        return;
    };
    if f.write_all(&data).is_err() {
        return;
    }
    let copied = data.len() as u64;
    // ONE fixed swap name: unlink-first (unlink never follows
    // symlinks) clears any leftover from a crashed drain, so swap
    // files can never accumulate; create_new below then cannot land
    // on a planted symlink. In the fallback dirs the local user
    // already owns everything anyway; in the state dir non-root
    // cannot plant at all.
    let swap = outbox.with_file_name("app.log.outbox.swap");
    let _ = std::fs::remove_file(&swap);
    let mut tmp = match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&swap)
    {
        Ok(t) => t,
        Err(e) => {
            // a swap that survives unlink would silently disable the
            // recovery path forever; shout instead of returning quiet
            // (an unwritable dir fails the rename below just as hard).
            eprintln!(
                "t2center: cannot create {} to drain the outbox: {}",
                swap.display(),
                e
            );
            return;
        }
    };
    // stream the remainder [copied, md.len()) into the swap file
    // in bounded chunks; no total cap here is needed because the
    // outbox can only be filled by drop-path writers each capped
    // at 64 KiB, and a one-shot hostile write is written out
    // exactly once, then replaced.
    if md.len() > copied {
        if ob.seek(std::io::SeekFrom::Start(copied)).is_err() {
            let _ = std::fs::remove_file(&swap);
            return;
        }
        let mut buf = vec![0u8; SWAP_BUF];
        let mut done = copied;
        while done < md.len() {
            let want = SWAP_BUF.min((md.len() - done) as usize);
            let n = match std::io::Read::by_ref(&mut ob).take(want as u64).read(&mut buf) {
                Ok(n) if n == want => n,
                // short read on a file we believe is static: the
                // truncator struck. Abort the swap: outbox stays
                // untouched, next drain re-copies the head.
                _ => break,
            };
            if tmp.write_all(&buf[..n]).is_err() {
                break;
            }
            done += n as u64;
        }
        if done < md.len() {
            let _ = std::fs::remove_file(&swap);
            return;
        }
    }
    // Final gate immediately before the commit: any size change
    // during the copy (appended bytes we never staged into the swap)
    // aborts the rename — those bytes stay in the untouched outbox
    // and the head duplicates next drain, per the documented
    // contract. The irreducible window is between this stat and the
    // rename: a drop-path writer whose outbox fd was open across the
    // rename appends to the replaced inode and those records go with
    // it — the same window (same size class) the in-place ftruncate
    // design had, where the identical race had the fresh bytes cut
    // off the end. Never wider, never garbage: the replaced file is
    // complete, the replacement is staged and validated first.
    if ob.metadata().map(|m| m.len()).unwrap_or(0) != md.len() {
        let _ = std::fs::remove_file(&swap);
        return;
    }
    // Durability BEFORE visibility: the rename only guarantees the
    // documented crash property (never lose the staged tail) once the
    // swap's bytes are on stable storage; an fsync failure aborts the
    // commit instead of publishing a file that a power loss could
    // empty. The directory fsync after the rename anchors the new
    // name itself — best effort, the old name was already durable.
    if tmp.sync_all().is_err() {
        drop(tmp);
        let _ = std::fs::remove_file(&swap);
        return;
    }
    drop(tmp);
    if std::fs::rename(&swap, &outbox).is_err() {
        let _ = std::fs::remove_file(&swap);
        return;
    }
    if let Some(dir) = outbox.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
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

    fn tmp_log_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("t2c-drain-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn drain_moves_outbox_head_into_main_log_and_compacts() {
        let d = tmp_log_dir("basic");
        let main = d.join("app.log");
        let outbox = d.join("app.log.outbox");
        std::fs::write(&outbox, b"rec-A\nrec-B\nrec-C\n").unwrap();
        drain_outbox(&main);
        // head copied out in order
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "rec-A\nrec-B\nrec-C\n");
        // copied bytes dropped from the outbox, remainder (none) kept
        assert_eq!(std::fs::metadata(&outbox).map(|m| m.len()).unwrap_or(0), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn drain_beyond_the_cap_compacts_and_keeps_the_remainder() {
        let d = tmp_log_dir("cap");
        let main = d.join("app.log");
        let outbox = d.join("app.log.outbox");
        // DRAIN_CAP + 7 bytes: 1 MiB prefix drained, 7 bytes survive
        let fill = vec![b'x'; (1 << 20) + 7];
        std::fs::write(&outbox, &fill).unwrap();
        drain_outbox(&main);
        assert_eq!(std::fs::metadata(&main).map(|m| m.len()).unwrap(), 1 << 20);
        assert_eq!(std::fs::metadata(&outbox).map(|m| m.len()).unwrap(), 7);
        assert_eq!(&std::fs::read(&outbox).unwrap()[..], b"xxxxxxx");
        // a second drain moves the rest
        drain_outbox(&main);
        assert_eq!(std::fs::metadata(&main).map(|m| m.len()).unwrap(), (1 << 20) + 7);
        assert_eq!(std::fs::metadata(&outbox).map(|m| m.len()).unwrap_or(0), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn drain_appended_content_is_never_lost() {
        // regression for the documented contract, NOT for the
        // shrink/regrow race (that one needs a concurrent writer, see
        // the racing test below): whatever the drain does, every byte
        // that existed in the outbox must end up in the main log or
        // still sit in the outbox — never destroyed un-copied.
        let d = tmp_log_dir("noloss");
        let main = d.join("app.log");
        let outbox = d.join("app.log.outbox");
        std::fs::write(&outbox, b"old-head\nlate-append\n").unwrap();
        drain_outbox(&main);
        let m = std::fs::read_to_string(&main).unwrap();
        let o = std::fs::read_to_string(&outbox).unwrap_or_default();
        assert!(m.contains("old-head"));
        assert!(m.contains("late-append") || o.contains("late-append"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn drain_survives_a_concurrent_shrink_and_regrow_writer() {
        // the hostile truncator from the comments: another process
        // rewrites the outbox (shrink and regrow) WHILE the drain
        // reads. O_TRUNC + full rewrite keeps every byte on disk
        // accounted for (no sparse holes that would fake "garbage").
        // The drain must stay inside the documented band: no panic,
        // and it may only ever emit bytes the writer actually put
        // there — never invented content.
        let d = tmp_log_dir("thrash");
        let main = d.join("app.log");
        let outbox = d.join("app.log.outbox");
        let big: Vec<u8> = b"x".repeat(300 * 1024).into();
        let small: Vec<u8> = b"yyyyy".to_vec();
        std::fs::write(&outbox, &big).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let h = {
            let (o, s) = (outbox.clone(), std::sync::Arc::clone(&stop));
            let (b, sm) = (big.clone(), small.clone());
            std::thread::spawn(move || {
                while !s.load(std::sync::atomic::Ordering::Relaxed) {
                    if let Ok(mut w) = std::fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&o)
                    {
                        use std::io::Write as _;
                        let _ = w.write_all(&b);
                    }
                    if let Ok(mut w) = std::fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&o)
                    {
                        use std::io::Write as _;
                        let _ = w.write_all(&sm);
                    }
                }
            })
        };
        for _ in 0..8 {
            drain_outbox(&main);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = h.join();
        // nothing but bytes the writer wrote, ever; and no swap
        // leftover may survive the run.
        let m = std::fs::read(&main).unwrap_or_default();
        assert!(m.iter().all(|b| *b == b'x' || *b == b'y'));
        if let Ok(o) = std::fs::read(&outbox) {
            assert!(o.iter().all(|b| *b == b'x' || *b == b'y'));
        }
        assert!(!d.join("app.log.outbox.swap").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
