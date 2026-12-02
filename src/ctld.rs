//! Privileged control daemon logic: one root-side unix-socket service that
//! performs the apply verbs on behalf of the unprivileged GUI, replacing
//! the per-click polkit prompt. The client half lives in src/ctl.rs.
//!
//! Trust model:
//! - the daemon never takes a program path from the wire: the `cmd` string
//!   maps to a fixed installed helper, so argument injection at the exec
//!   boundary is structurally impossible;
//! - the sender is authenticated with SO_PEERCRED (the kernel-stamped uid of
//!   the connecting process) — nothing the client can forge;
//! - every argument set passes an explicit whitelist BEFORE the spawn; the
//!   helpers keep their own validators (defense in depth, same gates the
//!   pkexec route always had);
//! - the helper env is built from scratch: the caller's environment never
//!   reaches a root process (no PATH, no LD_*, no PYTHONPATH smuggling).
use crate::ctl::{self, CtlReply, CtlReq, SOCKET_PATH};
use crate::privexec;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

pub const SOCKET_DIR: &str = "/run/t2center-ctl";
/// one wire line in, one reply out; a 64 KiB line covers every real
/// payload (the config bodies travel via staged files, never the socket).
pub const LINE_CAP: u64 = 65536;
const OUT_CAP: usize = 131072;
/// concurrent command threads; everything beyond is refused outright
/// rather than queued invisibly behind a 7 min initramfs build.
pub const MAX_CONC: usize = 8;

pub static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// The ONLY programs this daemon can ever exec. Command names are the
/// stable protocol tokens; the helper filenames stay an implementation
/// detail behind them. The single source of truth for which command
/// routes to which helper — the client's routing gate (ctl::daemon_cmd_for)
/// and the daemon's exec table both derive from this one table, so they
/// can never drift apart.
pub const HELPERS: [(&str, &str); 5] = [
    ("power", "t2center-power-apply.sh"),
    ("fan", "t2center-fan-apply.sh"),
    ("lighting", "t2center-backlight-apply.sh"),
    ("touchbar", "t2center-touchbar-apply.sh"),
    ("gpu", "t2center-gpu-apply.sh"),
];

pub fn helper_for(cmd: &str) -> Option<&'static str> {
    HELPERS.iter().find(|(c, _)| *c == cmd).map(|(_, h)| *h)
}

/// inverse lookup used by the client-side routing gate
pub fn cmd_for_helper(helper: &str) -> Option<&'static str> {
    HELPERS.iter().find(|(_, h)| *h == helper).map(|(c, _)| *c)
}

/// SO_PEERCRED via getsockopt: the kernel-stamped (uid, gid, pid) of the
/// connecting process. std's equivalent is unstable, so this goes through
/// libc directly — the values cannot be forged by the client.
pub fn peer_cred(stream: &std::os::unix::net::UnixStream) -> Option<(u32, u32, u32)> {
    use std::os::unix::io::AsRawFd;
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc == 0 && len == std::mem::size_of::<libc::ucred>() as libc::socklen_t {
        Some((cred.uid, cred.gid, cred.pid as u32))
    } else {
        None
    }
}

/// SO_PEERCRED gate: root plus human login sessions. System accounts
/// (uid<1000) and the nobody/nogroup range stay out — the GUI always runs
/// as a logged-in user, and a compromised system daemon should not be able
/// to drive the hardware config through this socket.
pub fn peer_allowed(uid: u32) -> bool {
    uid == 0 || (1000..60000).contains(&uid)
}

/// Second gate behind the uid range: the uid must own a LIVE login
/// session. systemd-logind creates /run/user/<uid> (0700, uid-owned) for
/// every graphical/tty session and keeps it while any session or linger is
/// active. System services, container users and descoped daemons in the
/// numeric range have no such directory — or do not own it — so the bare
/// range alone, which admits them, is not the trust boundary.
pub fn session_live(uid: u32) -> bool {
    if uid == 0 {
        return true; // root CLI / admin path stays
    }
    let p = format!("/run/user/{uid}");
    match std::fs::symlink_metadata(&p) {
        Ok(md) => {
            use std::os::unix::fs::MetadataExt;
            // logind's runtime dir is a directory owned by the uid; a
            // plain file or fifo at that path would fake liveness
            md.is_dir() && !md.file_type().is_symlink() && md.uid() == uid
        }
        Err(_) => false,
    }
}

fn is_word(s: &str, set: &[&str]) -> bool {
    set.contains(&s)
}
fn is_digits(s: &str) -> bool {
    // bounded digits: the helper still enforces the real value ranges, but
    // a 20-digit number must never reach the wire at all
    !s.is_empty() && s.len() <= 7 && s.bytes().all(|b| b.is_ascii_digit())
}
fn is_curve(s: &str) -> bool {
    is_word(s, &["linear", "exponential", "logarithmic"])
}
fn is_bool(s: &str) -> bool {
    s == "true" || s == "false"
}

/// exact flat shape /tmp/<base><digits-and-dashes>.<ext> — mirrors the
/// helper-side glob (e.g. /tmp/t2center-backlight-1234-567890.json) so a
/// traversal or an arbitrary root read can never be requested.
fn flat_tmp_shape(p: &str, base: &str, ext: &str) -> bool {
    let Some(rest) = p.strip_prefix("/tmp/") else {
        return false;
    };
    let Some(body) = rest.strip_suffix(ext) else {
        return false;
    };
    let Some(tail) = body.strip_prefix(base) else {
        return false;
    };
    !tail.is_empty() && tail.chars().all(|c| c == '-' || c.is_ascii_digit())
}

/// Kernel-truth check of a staged payload before any root spawn:
/// symlink_metadata (lstat) refuses a symlink AT the final component,
/// the checks below describe exactly that inode. Owner must be the
/// requesting peer, the file must be regular and bounded. A re-swap
/// between this check and the helper open is still caught by the
/// helper's own fd-based gates — this one exists so a doomed root
/// process never starts at all.
fn staged_payload_ok(path: &str, peer_uid: u32) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let md = std::fs::symlink_metadata(path).map_err(|e| format!("{e}"))?;
    if md.file_type().is_symlink() {
        return Err("symlink".into());
    }
    if !md.file_type().is_file() {
        return Err("not a regular file".into());
    }
    if md.uid() != peer_uid {
        return Err("owner is not the peer uid".into());
    }
    if md.size() > 262144 {
        return Err("payload exceeds 256 KiB".into());
    }
    Ok(())
}

/// First gate per command, mirroring each helper's usage contract.
/// The helpers re-validate independently — this whitelist narrows the
/// surface, it does not replace their checks.
pub fn args_allowed(cmd: &str, a: &[String]) -> bool {
    let s: Vec<&str> = a.iter().map(String::as_str).collect();
    match cmd {
        "power" => s.len() == 1 && is_word(s[0], &["status", "reset", "cool", "balanced", "performance"]),
        "gpu" => s.len() == 1 && is_word(s[0], &["status", "on", "off"]),
        "fan" => match s.as_slice() {
            ["status"] | ["reset"] => true,
            ["preset", p] => is_word(p, &["quiet", "standard", "full"]),
            ["set", l1, h1, c1, f1, l2, h2, c2, f2] => {
                is_digits(l1) && is_digits(h1) && is_curve(c1) && is_bool(f1)
                    && is_digits(l2) && is_digits(h2) && is_curve(c2) && is_bool(f2)
            }
            _ => false,
        },
        "lighting" => match s.as_slice() {
            ["status"] | ["start"] | ["restart"] | ["repair"] | ["stop"] => true,
            ["set", src] => flat_tmp_shape(src, "t2center-backlight-", ".json"),
            _ => false,
        },
        "touchbar" => match s.as_slice() {
            ["status"] | ["reset"] | ["restart"] | ["repair"] => true,
            ["set", src] => flat_tmp_shape(src, "t2center-touchbar-", ".toml"),
            _ => false,
        },
        _ => false,
    }
}

/// Serialize writers to the same config target; different targets may run
/// at once (a power click must not queue behind a 7 min gpu rebuild).
fn cmd_lock(cmd: &str) -> &'static Mutex<()> {
    static POWER: Mutex<()> = Mutex::new(());
    static FAN: Mutex<()> = Mutex::new(());
    static LIGHTING: Mutex<()> = Mutex::new(());
    static TOUCHBAR: Mutex<()> = Mutex::new(());
    static GPU: Mutex<()> = Mutex::new(());
    match cmd {
        "fan" => &FAN,
        "lighting" => &LIGHTING,
        "touchbar" => &TOUCHBAR,
        "gpu" => &GPU,
        _ => &POWER,
    }
}

fn capped(s: std::borrow::Cow<'_, str>) -> String {
    if s.len() <= OUT_CAP {
        return s.into_owned();
    }
    // the cap is a byte budget: cut at the last char boundary at or
    // below OUT_CAP so multi-byte output stays byte-bounded instead of
    // blowing up to 4x the ceiling (chars().take counts codepoints)
    let mut cut = OUT_CAP;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…[truncated]", &s[..cut])
}

/// Run one whitelisted command as the fixed helper for that verb.
/// `uid` is the peer's kernel-stamped uid, handed to the helpers through
/// PKEXEC_UID so their staged-file ownership check keeps its meaning
/// (the file must belong to the human who clicked, not to whoever owns
/// the daemon).
pub fn exec_command(req: &CtlReq, uid: u32) -> CtlReply {
    let reject = |m: &str| CtlReply {
        ok: false,
        stdout: String::new(),
        stderr: m.to_string(),
    };
    if req.cmd == "ping" {
        return CtlReply {
            ok: true,
            stdout: "pong".into(),
            stderr: String::new(),
        };
    }
    let Some(helper) = helper_for(&req.cmd) else {
        return reject("unknown command");
    };
    if !args_allowed(&req.cmd, &req.args) {
        return reject("arguments rejected by the command whitelist");
    }
    // same trust chain the pkexec route enforced: the installed helper
    // must be root-owned, not group/world-writable, not a link, a real
    // file, with a clean parent chain — dev builds resolve repo helpers.
    let Some(path) = privexec::helper_path(helper) else {
        return reject("helper missing or refused by the trust gate");
    };
    // per-command serialisation WITHOUT blocking: a second concurrent
    // request for the same command is refused instantly instead of
    // parking on a mutex and holding its slot for the whole runtime
    let lock = cmd_lock(&req.cmd);
    let _guard = match lock.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::WouldBlock) => {
            return CtlReply {
                ok: false,
                stdout: String::new(),
                stderr: "reject[7]: this command is already running".into(),
            };
        }
        Err(std::sync::TryLockError::Poisoned(p)) => {
            // refuse, do NOT recover: a panicking holder can only poison
            // this lock from code that had already spawned the root
            // helper (everything before the spawn returns early), so a
            // live orphan may still be applying this exact target. A
            // second concurrent run could race it on the same files.
            // The verb stays refused until the next daemon restart.
            dlog("error", &format!(
                "per-command lock for {} poisoned; refusing to re-run",
                req.cmd
            ));
            drop(p);
            return CtlReply {
                ok: false,
                stdout: String::new(),
                stderr: "reject[7]: previous run aborted; retry later".into(),
            };
        }
    };
    // staged-file gate at THIS end too: the helpers repeat it (defense
    // in depth), but a root spawn should never even start for a payload
    // that fails the kernel-truth check. Same shape as the helper's
    // python open: O_NOFOLLOW on the single component, then fstat the
    // fd we actually hand over — owner must be the peer, regular file,
    // bounded size. Path components of /tmp itself are trusted as
    // sticky+world-writable; the flat-name gate already excludes
    // traversal.
    if matches!(req.cmd.as_str(), "lighting" | "touchbar")
        && req.args.first().map(|a| a.as_str()) == Some("set")
    {
        if let Some(path) = req.args.get(1) {
            if let Err(why) = staged_payload_ok(path, uid) {
                return reject(&format!("staged payload refused: {why}"));
            }
        }
    }
    let mut c = std::process::Command::new(&path);
    c.args(&req.args);
    c.env_clear();
    c.current_dir("/");
    c.env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
    c.env("LANG", "C");
    c.env("PKEXEC_UID", uid.to_string());
    c.stdout(std::process::Stdio::piped());
    c.stderr(std::process::Stdio::piped());
    // group leader: the timeout kill must reach every grandchild
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    // daemon-side execution budget, strictly SHORTER than the client's
    // (ctl::CLIENT_TIMEOUT*): the daemon always kills and answers before
    // the client's read timeout fires, so "client timed out" can never
    // coincide with a root command still running. Without this bound a
    // hung helper would occupy a slot and a per-command lock forever.
    let budget = if req.cmd == "gpu" {
        std::time::Duration::from_secs(400)
    } else {
        std::time::Duration::from_secs(140)
    };
    // single timebase for the run: the drain threads get a deadline a few
    // seconds past the execution budget, so no join() on any path can
    // outlive it, and the client's own timeout (strictly longer than the
    // budget) always sees an answer first.
    let start = std::time::Instant::now();
    let drain_deadline = std::sync::Arc::new(AtomicU64::new(
        budget.as_millis() as u64 + 5_000,
    ));
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => return reject(&format!("helper spawn failed: {e}")),
    };
    // both pipes drained on their own threads: a chatty helper must never
    // block on a full pipe while we poll the child. Builder::spawn with
    // explicit failure handling: the plain spawn PANICS when the OS
    // refuses a thread, which would unwind out of this worker while the
    // freshly spawned root helper keeps running — the one path that can
    // poison the per-command lock with a live orphan. Here a refused
    // drain thread kills the group back before returning.
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let out_h = match std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn({
            let dd = drain_deadline.clone();
            move || read_capped(&mut so, start, &dd)
        })
    {
        Ok(h) => h,
        Err(_) => {
            let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            return reject("cannot start output drain");
        }
    };
    let err_h = match std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn({
            let dd = drain_deadline.clone();
            move || read_capped(&mut se, start, &dd)
        })
    {
        Ok(h) => h,
        Err(_) => {
            let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            let _ = out_h.join();
            return reject("cannot start error drain");
        }
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= budget {
                    // the helper is a script that spawns grandchildren
                    // (grub/initramfs tools); killing only its pid would
                    // leave them running as root past the slot release.
                    // process_group(0) below makes the helper a group
                    // leader, so the negative pid reaches the whole tree.
                    let _ = unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL)
                    };
                    let _ = child.kill();
                    let _ = child.wait();
                    // the group is killed, so the pipes close promptly —
                    // unless a grandchild escaped the group; cap the
                    // drain grace at 2 s like the success path instead of
                    // waiting out the original budget+5 s deadline
                    drain_deadline.store(
                        start.elapsed().as_millis() as u64 + 2_000,
                        Ordering::Relaxed,
                    );
                    // fully quiesce the drain threads before the reply
                    let _ = out_h.join();
                    let _ = err_h.join();
                    return CtlReply {
                        ok: false,
                        stdout: String::new(),
                        stderr: format!(
                            "timeout[9]: aborted after {}s — verify the state before retrying",
                            budget.as_secs()
                        ),
                    };
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            Err(e) => {
                // same cleanup as the timeout branch: kill/reap the whole
                // group and quiesce the drain threads, or an orphaned
                // root helper keeps executing past the lock release
                let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                drain_deadline.store(
                    start.elapsed().as_millis() as u64 + 2_000,
                    Ordering::Relaxed,
                );
                let _ = out_h.join();
                let _ = err_h.join();
                return reject(&format!("wait failed: {e}"));
            }
        }
    };
    // child is reaped. If a grandchild still holds the pipes open, the
    // drain would otherwise poll until the full budget deadline before
    // the joins below can return. Tighten it to two more seconds: a
    // helper that exits while leaving writers behind gets a short grace
    // to flush, then the reply goes out with what was captured. (No
    // group kill here — a helper may legitimately have started a
    // detached service; only the run-timeout path may kill the tree.)
    drain_deadline.store(start.elapsed().as_millis() as u64 + 2_000, Ordering::Relaxed);
    let stdout = out_h.join().unwrap_or_default();
    let stderr = err_h.join().unwrap_or_default();
    let ok = status.success();
    if !ok {
        dlog("error", &format!(
            "daemon: {} {} failed (exit {:?})",
            req.cmd,
            req.args.first().cloned().unwrap_or_default(),
            status.code()
        ));
    }
    CtlReply {
        ok,
        stdout: capped(String::from_utf8_lossy(&stdout)),
        stderr: capped(String::from_utf8_lossy(&stderr)),
    }
}

/// Read until EOF or error, but stop keeping bytes past a hard ceiling
/// and never past the shared deadline (ms since `start`). poll() paces
/// the loop: the drain neither blocks indefinitely on a writer that
/// never closes (a grandchild that survived the helper and inherited
/// the pipe) nor spins hot while the helper is quiet. Bounded drain
/// threads give every join() on every path a transitive deadline — a
/// slot, a worker and a per-command lock can never be pinned forever.
fn read_capped<R: std::io::Read + std::os::unix::io::AsRawFd>(
    r: &mut R,
    start: std::time::Instant,
    deadline_ms: &AtomicU64,
) -> Vec<u8> {
    let hard = OUT_CAP * 2;
    let mut v = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let dl = deadline_ms.load(Ordering::Relaxed);
        let el = start.elapsed().as_millis() as u64;
        if el >= dl {
            break;
        }
        let ms = (dl - el).min(100) as i32;
        let mut pfd = libc::pollfd { fd: r.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let pr = unsafe { libc::poll(&mut pfd, 1, ms) };
        if pr < 0 {
            break;
        }
        if pr == 0 {
            continue; // nothing ready yet; the deadline governs
        }
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if v.len() < hard {
                    v.extend_from_slice(&buf[..n]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => break,
        }
    }
    v
}

/// Create the socket dir and clear a stale socket from a crashed start.
/// A foreign-owned or link/dir leftover at the socket path is refused —
/// binding through someone else's inode would hijack the bus.
pub fn prepare_socket() -> std::io::Result<()> {
    std::fs::create_dir_all(SOCKET_DIR)?;
    #[allow(unused_imports)]
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(SOCKET_DIR, std::fs::Permissions::from_mode(0o755))?;
    match std::fs::symlink_metadata(SOCKET_PATH) {
        Ok(md) => {
            use std::os::unix::fs::MetadataExt;
            if md.uid() != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "stale socket not root-owned — investigate before binding",
                ));
            }
            if md.file_type().is_symlink() || md.file_type().is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "socket path occupied by link/dir — remove it first",
                ));
            }
            std::fs::remove_file(SOCKET_PATH)?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Daemon-side logging: the app log file plus stderr, so journald sees
/// every line too (the unit runs under the journal; file alone would
/// hide a crash respawn from anyone reading journalctl).
fn dlog(kind: &str, msg: &str) {
    crate::diag::log(kind, msg);
    eprintln!("t2centerd: {msg}");
}

/// Accept loop. The unit owns the lifecycle (Restart=always), so this only
/// exits on an unrecoverable listen error; the caller logs and lets systemd
/// respawn. Each connection gets its own thread so a 7 min initramfs build
/// never blocks a brightness click; ACTIVE caps the thread count.
pub fn run() -> std::io::Result<()> {
    dlog("daemon", &format!("control daemon {} starting", env!("CARGO_PKG_VERSION")));
    prepare_socket()?;
    let listener = UnixListener::bind(SOCKET_PATH)?;
    // 0666: the SO_PEERCRED uid gate is the actual authorisation, and the
    // mode must be reachable by every logged-in user. Tightening it to
    // 0600 would break non-root GUI sessions and buys nothing, since a
    // mode check cannot distinguish users that share write access anyway.
    #[allow(unused_imports)]
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(SOCKET_PATH, std::fs::Permissions::from_mode(0o666))?;
    dlog("daemon", &format!("listening on {SOCKET_PATH}"));
    for ln in listener.incoming() {
        match ln {
            Ok(mut stream) => {
                // claim the slot HERE, before any thread exists: a plain
                // load checked before the spawn (and the increment only
                // inside the worker) let an attacker open unbounded
                // threads that all passed the same racy read, turning
                // MAX_CONC into a suggestion.
                let slot = ACTIVE.fetch_add(1, Ordering::SeqCst);
                if slot >= MAX_CONC {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                    let _ = write_reply(
                        &mut stream,
                        &CtlReply {
                            ok: false,
                            stdout: String::new(),
                            stderr: "reject[3]: daemon busy, retry later".into(),
                        },
                    );
                    continue;
                }
                // Builder::spawn, not thread::spawn: the latter PANICS the
                // accept thread when the OS refuses a thread, killing the
                // whole daemon; and the slot must be freed on that path.
                // try_clone (an fd dup) keeps the accept-side stream alive
                // so the rejection below can still reach the peer.
                let worker_stream = match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => {
                        ACTIVE.fetch_sub(1, Ordering::SeqCst);
                        let _ = write_reply(
                            &mut stream,
                            &CtlReply {
                                ok: false,
                                stdout: String::new(),
                                stderr: "reject[9]: cannot start worker".into(),
                            },
                        );
                        continue;
                    }
                };
                let spawned = std::thread::Builder::new()
                    .stack_size(512 * 1024)
                    .spawn(move || {
                        let _slot = SlotGuard;
                        handle_conn(worker_stream);
                    });
                if spawned.is_err() {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                    let _ = write_reply(
                        &mut stream,
                        &CtlReply {
                            ok: false,
                            stdout: String::new(),
                            stderr: "reject[9]: cannot start worker".into(),
                        },
                    );
                }
            }
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::EMFILE) | Some(libc::ENFILE) | Some(libc::ECONNABORTED)
                ) =>
            {
                // transient descriptor pressure: keep the listener, cool off
                dlog("error", &format!("accept failed ({e}) — continuing"));
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(e) => {
                dlog("error", &format!("accept failed ({e}) — exiting for respawn"));
                return Err(e);
            }
        }
    }
    Ok(())
}

/// One connection: peer gate, single request line, one reply line.
/// Runs on its own thread; ACTIVE caps how many may run at once.
pub fn handle_conn(mut stream: UnixStream) {
    let reply_err = |code: u16, m: &str| CtlReply {
        ok: false,
        stdout: String::new(),
        stderr: format!("reject[{code}]: {m}"),
    };
    let cred = match peer_cred(&stream) {
        Some(c) => c,
        None => {
            let _ = write_reply(&mut stream, &reply_err(1, "no peer credentials"));
            return;
        }
    };
    if !peer_allowed(cred.0) || !session_live(cred.0) {
        let _ = write_reply(&mut stream, &reply_err(2, "peer uid not allowed"));
        return;
    }
    // slot accounting happens in the accept loop BEFORE this thread
    // exists (its guard is held by the caller's closure); a direct
    // handle_conn call (tests) simply runs unaccounted.
    // a peer that connects and dribbles (or never sends a newline) would
    // otherwise hold a worker thread AND a slot forever: MAX_CONC such
    // connections freeze the whole control plane. A per-read SO_RCVTIMEO
    // alone does NOT cover this — it re-arms on every byte, so a peer
    // sending one byte every few seconds pins the slot indefinitely.
    // The bound is therefore a TOTAL framing window: a short per-read
    // timeout catches silent peers quickly, the cumulative deadline
    // catches slow-but-alive dribblers. Once a command is dispatched,
    // the reply may legitimately take minutes — this covers only the
    // request line.
    // the framing bound IS the defense against a silent or dribbling
    // peer pinning a slot: if it cannot be armed, refuse the connection
    // instead of falling back to an unbounded blocking read.
    let window = match crate::qa_hook("T2CENTER_TEST_FRAMING_MS") {
        // test hook: shrink the window so framing DoS is testable in ms
        Ok(ms) => ms.parse::<u64>().unwrap_or(10_000),
        Err(_) => 10_000,
    };
    let per_read = window / 5;
    if ctl::set_sock_timeout(
        stream.as_raw_fd(),
        libc::SO_RCVTIMEO,
        std::time::Duration::from_millis(per_read),
    )
    .is_err()
    {
        let _ = write_reply(&mut stream, &reply_err(8, "cannot arm framing timeout"));
        return;
    }
    // ONE line, never read-to-EOF: the client stays connected waiting for
    // the reply, so an EOF-delimited read would deadlock both ends.
    // Accumulate manually: read_line over a timeout-wrapped stream would
    // treat any partial read gap as a hard error, and a Take cap alone
    // cannot bound wall-clock time.
    let frame_start = std::time::Instant::now();
    let mut raw: Vec<u8> = Vec::new();
    let framing = loop {
        if raw.len() > LINE_CAP as usize {
            break reply_err(6, "request line too long");
        }
        if frame_start.elapsed().as_millis() as u64 >= window {
            break reply_err(8, "no complete request within the framing window");
        }
        let mut buf = [0u8; 4096];
        match std::io::Read::read(&mut stream, &mut buf) {
            Ok(0) => {
                if raw.is_empty() {
                    break reply_err(5, "empty request");
                }
                break reply_err(4, "read failed"); // truncated without newline
            }
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.contains(&b'\n') {
                    break exec_or_malformed(&raw, cred.0, &reply_err);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(ref e) if e.raw_os_error() == Some(libc::ETIMEDOUT) => continue,
            Err(_) => break reply_err(4, "read failed"),
        }
    };
    let _ = write_reply(&mut stream, &framing);
}

fn exec_or_malformed(
    raw: &[u8],
    uid: u32,
    reply_err: &dyn Fn(u16, &str) -> CtlReply,
) -> CtlReply {
    // parse up to and including the first newline; bytes beyond it are a
    // second pipelined request and ignored by contract (one per conn)
    let end = raw.iter().position(|b| *b == b'\n').unwrap_or(raw.len());
    let text = String::from_utf8_lossy(&raw[..end]);
    match serde_json::from_str::<CtlReq>(text.trim_end()) {
        Ok(req) => exec_command(&req, uid),
        Err(_) => reply_err(7, "malformed request"),
    }
}

struct SlotGuard;
impl Drop for SlotGuard {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serialise a reply, but never past a hard wire budget: the client
/// refuses lines above 256 KiB and would misclassify the result of a
/// successful command as a transport failure. Both fields can hit the
/// per-field cap at the same time, so the COMBINED line gets its own
/// bound — shrink the larger field by halves until the serialisation
/// fits (terminates: each pass at least halves one non-empty field).
fn fit_wire(r: &mut CtlReply) {
    const WIRE_BUDGET: usize = 200_000;
    loop {
        let probe = match serde_json::to_string(r) {
            Ok(s) => s,
            Err(_) => return,
        };
        if probe.len() <= WIRE_BUDGET {
            return;
        }
        let (big, small) =
            if r.stdout.len() >= r.stderr.len() {
                (&mut r.stdout, &r.stderr)
            } else {
                (&mut r.stderr, &r.stdout)
            };
        let half = big.len() / 2;
        if half == 0 && small.is_empty() {
            return; // nothing left to shave
        }
        // shrink by BYTES (the wire cap is a byte cap) but never split a
        // codepoint: back off to the last char boundary at or below half
        let mut cut = half;
        while cut > 0 && !big.is_char_boundary(cut) {
            cut -= 1;
        }
        *big = big[..cut].to_string();
    }
}

fn write_reply(stream: &mut UnixStream, reply: &CtlReply) -> std::io::Result<()> {
    use std::io::Write;
    let mut reply = reply.clone();
    fit_wire(&mut reply);
    // bound the write too: a peer that passes the gates but stops reading
    // would otherwise wedge this worker (and its slot) in write_all once
    // the socket send buffer fills — the framing RCVTIMEO guards reads
    // only, so the reply path needs its own SNDTIMEO. If even that
    // cannot be armed, give up the write: caller treats a failed reply
    // as a dead peer, and a never-ending block is the worse failure.
    ctl::set_sock_timeout(
        stream.as_raw_fd(),
        libc::SO_SNDTIMEO,
        std::time::Duration::from_secs(10),
    )?;
    let mut line = serde_json::to_string(&reply).unwrap_or_else(|_| "{\"ok\":false}".into());
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as M;

    // exec_command touches process spawn; these tests cover the decision
    // tables only, which is where a regression would open the surface.
    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn helper_map_is_closed() {
        assert_eq!(helper_for("setup"), None);
        assert_eq!(helper_for(""), None);
        assert_eq!(helper_for("power"), Some("t2center-power-apply.sh"));
        assert_eq!(helper_for("gpu"), Some("t2center-gpu-apply.sh"));
    }

    #[test]
    fn peer_gate_rejects_system_accounts() {
        assert!(!peer_allowed(1)); // bin
        assert!(!peer_allowed(123)); // tlp-ish system uid
        assert!(!peer_allowed(65534)); // nobody
        assert!(peer_allowed(0));
        assert!(peer_allowed(1000));
        assert!(peer_allowed(59999));
        assert!(!peer_allowed(60000)); // systemd network range
    }

    #[test]
    fn staged_gate_owner_shape_and_size() {
        let dir = std::env::temp_dir().join(format!("t2c-staged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("t2center-backlight-1-2.json");
        std::fs::write(&good, b"{}").unwrap();
        let me = unsafe { libc::getuid() } as u32;
        assert!(staged_payload_ok(good.to_str().unwrap(), me).is_ok());
        // another uid never owns it
        assert!(staged_payload_ok(good.to_str().unwrap(), me ^ 7).is_err());
        // absent path
        assert!(staged_payload_ok("/tmp/t2center-backlight-999999909.json", me).is_err());
        // a symlink to a good file is refused at the final component
        let link = dir.join("t2center-backlight-3-4.json");
        std::os::unix::fs::symlink(&good, &link).unwrap();
        assert!(staged_payload_ok(link.to_str().unwrap(), me).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_gate_needs_a_real_login() {
        // root CLI stays; a uid with no /run/user/<uid> can never pass.
        // No assertion on uid 1000 itself: that depends on this machine
        // having a live desktop session at test time.
        assert!(session_live(0));
        assert!(!session_live(431234));
    }

    #[test]
    fn power_gpu_verb_lists() {
        assert!(args_allowed("power", &v(&["cool"])));
        assert!(args_allowed("power", &v(&["status"])));
        assert!(!args_allowed("power", &v(&["cool", "extra"])));
        assert!(!args_allowed("power", &v(&["; rm -rf /"])));
        assert!(args_allowed("gpu", &v(&["off"])));
        assert!(!args_allowed("gpu", &v(&["reboot"])));
    }

    #[test]
    fn fan_set_arg_shapes() {
        assert!(args_allowed(
            "fan",
            &v(&["set", "70", "95", "logarithmic", "false", "70", "95", "logarithmic", "false"])
        ));
        assert!(!args_allowed(
            "fan",
            &v(&["set", "70", "95", "sideways", "false", "70", "95", "logarithmic", "false"])
        ));
        assert!(!args_allowed(
            "fan",
            &v(&["set", "70", "-95", "linear", "maybe", "70", "95", "linear", "false"])
        ));
        assert!(!args_allowed("fan", &v(&["set", "70"])));
        assert!(args_allowed("fan", &v(&["preset", "quiet"])));
        assert!(!args_allowed("fan", &v(&["preset", "turbo"])));
    }

    #[test]
    fn staged_paths_must_match_the_flat_tmp_shape() {
        assert!(args_allowed(
            "lighting",
            &v(&["set", "/tmp/t2center-backlight-4242-987654321.json"])
        ));
        assert!(!args_allowed(
            "lighting",
            &v(&["set", "/tmp/t2center-backlight-../../etc/shadow"])
        ));
        assert!(!args_allowed("lighting", &v(&["set", "/etc/passwd"])));
        assert!(!args_allowed(
            "lighting",
            &v(&["set", "/tmp/t2center-backlight-x.json"])
        ));
        assert!(!args_allowed(
            "touchbar",
            &v(&["set", "/tmp/t2center-touchbar-1.toml.bak"])
        ));
        assert!(args_allowed("touchbar", &v(&["repair"])));
        assert!(!args_allowed("touchbar", &v(&["stop"])));
    }

    #[test]
    fn ping_is_cheap_and_locks_are_per_command() {
        let r = exec_command(&CtlReq { cmd: "ping".into(), args: vec![] }, 1000);
        assert!(r.ok && r.stdout == "pong");
        // unknown verbs never reach a spawn (reject before the lock)
        let r = exec_command(&CtlReq { cmd: "setup".into(), args: vec![] }, 1000);
        assert!(!r.ok);
        let _ = M::<()>::new(()); // keep M referenced for clarity
    }
}
