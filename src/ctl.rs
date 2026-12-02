//! Control-protocol client: the GUI talks to the privileged control
//! daemon over a unix socket instead of spawning pkexec helpers.
//! Wire format: one JSON request line, one JSON reply line, then close.
use crate::privexec::PrivResult;
use serde::{Deserialize, Serialize};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::time::Duration;

pub const SOCKET_PATH: &str = "/run/t2center-ctl/ctl.sock";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CtlReq {
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CtlReply {
    pub ok: bool,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
}

pub fn set_sock_timeout(fd: i32, opt: i32, d: Duration) -> std::io::Result<()> {
    // {0,0} means NO TIMEOUT in timeval terms. A nonzero duration below
    // one microsecond (the tail of a re-armed aggregate budget) renders
    // as secs=0/usec=0 and would silently turn the read unbounded —
    // exactly at the point the structural client deadline matters.
    // Clamp the whole duration to >=1us and derive both fields from the
    // same microsecond count so no sub-us value can vanish.
    let micros = d.as_micros().max(1);
    let tv = libc::timeval {
        tv_sec: (micros / 1_000_000) as libc::time_t,
        // subsec_micros() is ALREADY microseconds and so is timeval.tv_usec:
        // a *1000 here produced values >= 1e9, setsockopt failed EINVAL
        // (return ignored) and sub-second timeouts silently had NO limit.
        tv_usec: (micros % 1_000_000) as libc::suseconds_t,
    };
    // SAFETY: `tv` is a live local on this stack frame and outlives the
    // call; the pointer is aligned and fully initialised for
    // size_of::<timeval>() bytes, and SOL_SOCKET/{SO_RCV,SO_SND}TIMEO
    // expect exactly a timeval. Do not move `tv` into a scope that ends
    // before setsockopt returns.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            opt,
            &tv as *const libc::timeval as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
    // the timeout IS part of the transport contract: both ends only make
    // their fallback/rejection decisions under the assumption that no
    // socket op blocks forever. A silently missing timeout turns a stuck
    // peer into a permanently wedged thread — so a failed setsockopt must
    // be visible, never swallowed.
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Staged-rollout gate: a command is daemon-routed only when listed in
/// the rollout file (one verb per line, # comments allowed). Missing or
/// unreadable file = nothing migrated (safe default: pkexec route).
pub fn rollout_lists(cmd: &str) -> bool {
    let path = match crate::qa_hook("T2CENTER_TEST_ROLLOUT") {
        Ok(p) => p,
        Err(_) => "/etc/t2center/daemon-rollout".to_string(),
    };
    match std::fs::read_to_string(&path) {
        Ok(s) => s
            .lines()
            .map(str::trim)
            // honour the documented contract: '#' lines are comments.
            // Without this an annotated marker silently routes nothing.
            .map(|l| l.split('#').next().unwrap_or("").trim())
            .any(|l| l == cmd && !l.is_empty()),
        // absent is the legitimate pre-migration default; a marker that
        // EXISTS but cannot be read is a deployment error and must be
        // visible, not silently equal to "no rollout".
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            crate::diag::log_error(&format!(
                "rollout marker {path} unreadable ({e}) — verbs stay on polkit"
            ));
            false
        }
    }
}

/// Send one request and read the reply. Err only for transport problems
/// (no socket, timeout, unparsable reply) — command-level failures come
/// back as ok=false with the reason in stderr.
/// Map a transport failure to the two classes the fallback decision needs:
/// pre-send (nothing was ever written — pkexec fallback is safe) vs
/// post-send (the daemon may be executing right now — NO second run).
/// Classification is structural (which phase produced the error), never
/// derived from the shape of the error string.
pub struct CtlError {
    pub msg: String,
    pub pre_send: bool,
}
impl std::fmt::Display for CtlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}
impl std::fmt::Debug for CtlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // the pre/post-send phase IS the safety verdict (fallback safe
        // vs. must-not-re-run): a log line that drops it forces anyone
        // reading journald to re-derive which case this was.
        if self.pre_send {
            write!(f, "pre-send: {}", self.msg)
        } else {
            write!(f, "post-send: {}", self.msg)
        }
    }
}
fn pre_send(e: impl std::fmt::Display) -> CtlError {
    CtlError { msg: e.to_string(), pre_send: true }
}
fn post_send(e: impl std::fmt::Display) -> CtlError {
    CtlError { msg: e.to_string(), pre_send: false }
}

/// Bounded connect: on a unix socket a blocking connect() sleeps while
/// the listener's accept backlog is full, and no SO_RCVTIMEO armed
/// afterwards can bound THAT wait — the GUI thread would hang past
/// CLIENT_TIMEOUT with nothing written. Connect non-blocking, poll for
/// writability with the caller's own deadline, read back SO_ERROR for
/// the real verdict, then restore blocking mode for the framed
/// exchange. Every outcome still happens BEFORE any byte is sent, so
/// the caller keeps its pre_send classification.
fn connect_bounded(path: &str, timeout: Duration) -> std::io::Result<std::os::unix::net::UnixStream> {
    // std has no public way to build an unconnected UnixStream, so the
    // socket comes from the socket(2) syscall and is adopted via
    // FromRawFd (the raw fd is consumed exactly once below).
    // SAFETY: AF_UNIX/SOCK_STREAM is a valid pair; the returned fd, if
    // valid, is ours to own.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let stream = unsafe {
        std::os::unix::net::UnixStream::from_raw_fd(raw)
    };
    stream.set_nonblocking(true)?;
    // std's connect() is an associated fn that builds its own socket;
    // for an unconnected one the syscall is called directly with a
    // freshly built sockaddr_un.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let pb = path.as_bytes();
    if pb.len() >= addr.sun_path.len() {
        return Err(std::io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    for (i, b) in pb.iter().enumerate() {
        addr.sun_path[i] = *b as libc::c_char;
    }
    // abstract=false: length covers the family plus the NUL-terminated
    // path actually used, not the full 108-byte sun_path padding
    let alen = std::mem::size_of::<libc::sockaddr_un>()
        - (addr.sun_path.len() - pb.len() - 1);
    // SAFETY: addr is a live aligned local fully initialised by zeroed
    // + the path bytes; alen stays within the struct; the fd is ours.
    let rc = unsafe {
        libc::connect(
            stream.as_raw_fd(),
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            alen as libc::socklen_t,
        )
    };
    if rc != 0 {
        let e = std::io::Error::last_os_error();

        // EINTR is NOT synonymous with EINPROGRESS: connect() may fail
        // EINTR BEFORE the attempt started (connect(7) leaves it
        // driver-dependent whether one is running). A never-started
        // socket reports POLLOUT writable with SO_ERROR 0 — the poll
        // below would then claim "connected", the write would die
        // ENOTCONN AFTER the request left the process, and the safety
        // classification would flip to post-send: exactly the case
        // where the pkexec fallback is safe but the caller is told it
        // is not. Only EINPROGRESS may fall through to the poll.
        if e.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(e);
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let mut pfd = libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: pfd is a live local, the pointer is aligned and
            // points at exactly one initialised pollfd.
            let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
            if rc < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    if std::time::Instant::now() >= deadline {
                        return Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
                    }
                    continue;
                }
                return Err(e);
            }
            if rc > 0 {
                // poll wakes for POLLOUT on a successful deferred
                // connect, but ALSO for POLLHUP/POLLERR/POLLNVAL when
                // the socket died without SO_ERROR carrying anything
                // (SO_ERROR then reads back 0). Accepting that as
                // "connected" would let the write die ENOTCONN AFTER
                // the request left this process and flip the safety
                // verdict to post-send — the one case where a pkexec
                // fallback is safe but the caller is told it is not.
                if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    return Err(std::io::Error::from_raw_os_error(libc::ENOTCONN));
                }
                if pfd.revents & libc::POLLOUT == 0 {
                    // woke for something else with no error flag:
                    // spin against the deadline, do not accept blindly
                    if std::time::Instant::now() >= deadline {
                        return Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
                    }
                    continue;
                }
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
            }
        }
        // poll reports writability for BOTH success and deferred
        // connect failure — SO_ERROR carries the distinction.
        let mut err: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: err/len are live aligned locals; getsockopt writes
        // exactly socklen_t bytes into a c_int.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                &mut err as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if err != 0 {
            return Err(std::io::Error::from_raw_os_error(err));
        }
    }
    // framed exchange below relies on blocking reads/writes plus the
    // socket timeouts armed by the caller
    stream.set_nonblocking(false)?;
    Ok(stream)
}

pub fn request(req: &CtlReq, timeout: Duration) -> Result<CtlReply, CtlError> {
    let path = match crate::qa_hook("T2CENTER_TEST_SOCKET") {
        Ok(p) => p,
        Err(_) => SOCKET_PATH.to_string(),
    };
    // serialize FIRST: any error before connect() is pre-send by
    // construction, and no code path can mislabel it later.
    let line = match serde_json::to_string(req) {
        Ok(l) => l + "\n",
        Err(e) => return Err(pre_send(e)),
    };
    // the connect phase gets its OWN short deadline, not the full
    // command budget: a wedged accept backlog (full listen queue, an
    // accept loop parked in a slow reject write) must cost the GUI a
    // few seconds before the pre_send fallback fires, not 165s/435s.
    // The long budget belongs to the reply phase only.
    let connect_deadline = timeout.min(Duration::from_secs(5));
    let mut stream = match connect_bounded(&path, connect_deadline) {
        Ok(s) => s,
        Err(e) => return Err(pre_send(format!("connect {path}: {e}"))),
    };
    // the timeouts are part of the transport contract, not a nicety: if
    // either one fails to apply, every later wait on this socket could
    // hang forever. Still pre-send (nothing written), so the safe pkexec
    // fallback applies.
    if let Err(e) = set_sock_timeout(stream.as_raw_fd(), libc::SO_RCVTIMEO, timeout)
        .and_then(|_| {
            // the WRITE budget is short on purpose: a daemon whose
            // worker never reads (wedged accept thread, exhausted
            // framing window) would otherwise hold this thread for a
            // full timeout in the write and another in the read — up
            // to 2x the advertised CLIENT_TIMEOUT. A few seconds
            // matches the connect cap; the reply keeps the full
            // aggregate budget below.
            let write_budget = timeout.min(Duration::from_secs(5));
            set_sock_timeout(stream.as_raw_fd(), libc::SO_SNDTIMEO, write_budget)
        })
    {
        return Err(pre_send(format!("connect {path}: timeout setup: {e}")));
    }
    use std::io::{Read, Write};
    // from here on the daemon may have received bytes: every failure is
    // post-send and must NEVER re-run the command through pkexec.
    if let Err(e) = stream.write_all(line.as_bytes()) {
        return Err(post_send(format!("write: {e}")));
    }
    // reply is bounded by the daemon; cap reads at 256 KiB.
    // The deadline is AGGREGATE, not per-read: SO_RCVTIMEO alone
    // re-arms on every successful read, so a peer that trickles a
    // byte per interval could hold this thread past the advertised
    // CLIENT_TIMEOUT forever. Re-arming the socket timeout to the
    // remaining wall-clock budget on each read makes the advertised
    // bound structural regardless of daemon behaviour.
    let reply_deadline = std::time::Instant::now() + timeout;
    let mut raw = Vec::new();
    loop {
        let remaining = reply_deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(post_send("reply budget exhausted (peer dribbled bytes)"));
        }
        if let Err(e) = set_sock_timeout(stream.as_raw_fd(), libc::SO_RCVTIMEO, remaining) {
            return Err(post_send(format!("read timeout arm: {e}")));
        }
        let mut chunk = [0u8; 8192];
        let n = match stream.read(&mut chunk) {
            Ok(n) => n,
            Err(e) => return Err(post_send(format!("read: {e}"))),
        };
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 262144 {
            return Err(post_send("reply exceeds 256 KiB"));
        }
    }
    match serde_json::from_slice(&raw) {
        Ok(reply) => Ok(reply),
        Err(e) => Err(post_send(format!("bad reply: {e}"))),
    }
}

/// Map an installed helper name to its daemon command. setup/update and
/// anything unmapped return None: those KEEP the interactive polkit route
/// by design (rare, dangerous, confirmation belongs there). Derived from
/// ctld::HELPERS so client routing and the daemon exec table cannot drift.
pub fn daemon_cmd_for(name: &str) -> Option<&'static str> {
    crate::ctld::cmd_for_helper(name)
}

/// Daemon-side execution budget per verb. Strictly SHORTER than the
/// client's (ctl::CLIENT_TIMEOUT*): the daemon always kills and answers
/// before the client's read timeout fires, so "client timed out" can
/// never coincide with a root command still running. Without this bound
/// a hung helper would occupy a slot and a per-command lock forever.
/// The client asserts the ordering (ctl::tests::client_timeouts_exceed_daemon_budget)
/// so the contract cannot silently drift apart across the two modules.
pub fn verb_budget(cmd: &str) -> std::time::Duration {
    if cmd == "gpu" {
        std::time::Duration::from_secs(400)
    } else {
        std::time::Duration::from_secs(140)
    }
}

/// Client-side socket budgets per class of verb. They MUST stay strictly
/// longer than the daemon's own execution budget (ctl::verb_budget):
/// the daemon always answers before its client gives up, so a client
/// timeout never means "root command may still be running".
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(165);
pub const CLIENT_TIMEOUT_GPU: Duration = Duration::from_secs(435);

/// Structural parts of the daemon's worst-case answer time, stated here
/// so the client-side assertion covers the REAL bound: a request first
/// crosses the framing window, then runs its budget, and every join()
/// path is bounded by budget + DRAIN_GRACE. Anything less than the sum
/// would let a client timeout fire while root work continues.
pub const FRAMING_WINDOW: Duration = Duration::from_secs(10);

/// the minimum helper runtime the daemon will accept when starting a
/// run: if the pre-spawn gates (admin/NSS lookups, staging, trust
/// checks — all INSIDE the budget clock) left less than this, the
/// daemon refuses before spawning rather than killing a healthy
/// helper on its first poll. Must stay far below the client margin
/// (CLIENT_TIMEOUT - budget - FRAMING - DRAIN) so the refusal itself
/// is answered in time.
pub const MIN_RUN_WINDOW: Duration = Duration::from_secs(10);
pub const DRAIN_GRACE: Duration = Duration::from_secs(5);

/// Staged-payload naming: ONE definition shared by the GUI stagers
/// (lighting, touchbar) and the daemon's flat_tmp_shape whitelist. The
/// two ends previously hard-coded the same format string separately —
/// a silent drift would reject every `set` at the whitelist and fall
/// back (or fail) with no obvious cause. The daemon-side test pins
/// names produced HERE through args_allowed.
pub fn staged_tmp_name(base: &str, ext: &str) -> std::path::PathBuf {
    // pid + nanos + a monotonic counter: a local squatter cannot
    // pre-create a name we cannot reclaim under the sticky bit. The
    // counter is what makes the RETRY guarantee real: on a coarse clock
    // two SystemTime::now() calls can return byte-identical nanos, and
    // all three stub-retry attempts would then draw the same name an
    // EEXIST squatter already planted. The counter never repeats in
    // this process, so every attempt is a fresh candidate.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::path::Path::new("/tmp").join(format!(
        "{base}-{}-{}-{}.{ext}",
        std::process::id(),
        nanos,
        seq
    ))
}

/// Ask the daemon to run what the helper would have run.
/// None = daemon unreachable (dev tree, daemon down) — caller falls back
/// to the pkexec route. Some = the command-level answer.
pub fn try_daemon(name: &str, args: &[&str]) -> Option<PrivResult> {
    if crate::qa_hook("T2CENTER_TEST_NO_DAEMON").is_ok() {
        return None;
    }
    // a dev build (cargo run / cargo test under target/) must never talk to
    // the INSTALLED daemon: it may predate the feature under test, exactly
    // the staleness rule helper_path encodes for repo vs installed helpers.
    if crate::privexec::exe_is_dev_build()
        && crate::qa_hook("T2CENTER_TEST_SOCKET").is_err()
    {
        return None;
    }
    let cmd = daemon_cmd_for(name)?;
    // staged rollout switch: install.sh drops /etc/t2center/daemon-rollout
    // with one verb per line while the daemon migration proceeds. A verb
    // that is not listed (file absent = dev tree or pre-0.9 install) keeps
    // the proven pkexec route — the daemon upgrade can be reverted per
    // verb without touching the binary.
    if !rollout_lists(cmd) {
        return None;
    }
    // initramfs/grub rebuild on the gpu verb is by far the slowest;
    // every other verb finishes well under a minute.
    let timeout = if cmd == "gpu" { CLIENT_TIMEOUT_GPU } else { CLIENT_TIMEOUT };
    let req = CtlReq {
        cmd: cmd.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
    };
    match request(&req, timeout) {
        // the daemon answered "this verb is not daemon-routed": it
        // EXECUTED NOTHING (the rollout gate sits before any spawn), so
        // the pkexec route is fully safe — only a marker/version skew
        // between installed daemon and this binary, or a direct wire
        // caller, can land here past the client-side pre-check. Treat
        // it like "daemon not available" instead of a hard failure.
        // ONLY reject[12] falls back, deliberately. The other
        // pre-spawn refusals are not routing skew: reject[7] means the
        // SAME verb is already running (or a previous run was poisoned)
        // — answering that by running the verb through pkexec would
        // execute it a SECOND time at root, the one double-mutation
        // this whole design forbids. reject[3]/[9]/[10] (busy, worker,
        // per-uid share) and reject[13]/[14] (gates ate the window,
        // session gone) say the daemon is loaded or the request is
        // stale; retry semantics belong to the caller, not to a root
        // rerun behind the daemon's back. A hard ok=false is the
        // honest answer for all of those.
        Ok(r) if !r.ok && r.stderr.starts_with("reject[12]:") => {
            crate::diag::log_error(&format!(
                "daemon refuses {cmd} (rollout marker skew) — falling back to direct helper spawn"
            ));
            None
        }
        Ok(r) => Some(PrivResult {
            ok: r.ok,
            stdout: r.stdout,
            stderr: r.stderr,
            error: None,
        }),
        Err(e) if e.pre_send => {
            // connect phase: nothing was ever sent, the daemon cannot be
            // mid-command — the pkexec fallback below stays safe (dev
            // tree, daemon disabled or socket gone).
            crate::diag::log_error(&format!(
                "control daemon unreachable ({e}) — falling back to direct helper spawn"
            ));
            None
        }
        Err(e) => {
            // the request LEFT this process: the daemon may be running the
            // command right now (a slow gpu/initramfs verb past its own
            // budget). Re-spawning the helper via pkexec would execute the
            // root-side change a SECOND time and toast a bogus failure, so
            // this surfaces as an explicit failure instead of a fallback.
            crate::diag::log_error(&format!(
                "control daemon transport failed after send ({e}) — NOT re-running via polkit"
            ));
            Some(PrivResult {
                ok: false,
                stdout: String::new(),
                stderr: e.msg.clone(),
                error: Some(e.msg),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_timeouts_exceed_daemon_budget() {
        // the no-double-execution contract lives in one place: the
        // client must always give up AFTER the daemon killed the run,
        // or a client timeout could fire while a root helper is still
        // executing and the pkexec fallback would run it a second time
        // the bound a client must beat is not the bare budget: framing
        // window + budget + drain grace is the daemon's real worst case,
        // and pinning the SUM stops a future restructure from quietly
        // eating the margin. The daemon's clock starts at REQUEST ENTRY
        // (before the admin/NSS/staging gates), so the budget already
        // covers every pre-spawn step: no gate time hides outside the
        // sum this test pins.
        assert!(CLIENT_TIMEOUT > verb_budget("power") + FRAMING_WINDOW + DRAIN_GRACE);
        assert!(CLIENT_TIMEOUT > verb_budget("fan") + FRAMING_WINDOW + DRAIN_GRACE);
        assert!(CLIENT_TIMEOUT_GPU > verb_budget("gpu") + FRAMING_WINDOW + DRAIN_GRACE);
    }

    #[test]
    fn staged_names_stay_inside_the_whitelist_shape() {
        // GUI stagers and the daemon whitelist share staged_tmp_name;
        // if the shape ever drifts, args_allowed must still accept it
        // (the real whitelist assertion runs in ctld's test)
        let a = staged_tmp_name("t2center-backlight", "json");
        let b = staged_tmp_name("t2center-touchbar", "toml");
        let a = a.to_str().unwrap().to_string();
        let b = b.to_str().unwrap().to_string();
        assert!(a.starts_with("/tmp/t2center-backlight-") && a.ends_with(".json"));
        assert!(b.starts_with("/tmp/t2center-touchbar-") && b.ends_with(".toml"));
        let tail = a.rsplit('-').next().unwrap();
        assert!(!tail.is_empty() && tail.len() <= 64);
    }

    #[test]
    fn request_to_missing_socket_fails_fast() {
        // dev trees have no installed daemon: transport error, no hang.
        // Pin the socket path to a guaranteed-absent file: on a box where
        // t2centerd IS installed and running (the default after install.sh)
        // the real socket would answer ping and the is_err assertion would
        // fail for reasons that have nothing to do with what this pins.
        let sock = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/missing-socket-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        // env is process-global and tests run as threads: arm the hooks
        // only for this test and put the previous values back, or the QA
        // master switch leaks into every later test in this binary.
        // The RAII guard narrows the window but cannot close it while a
        // SECOND test arms different values concurrently — so the
        // invariant is one env-arming test per binary, held by a
        // process-wide lock: any future test that needs QA env hooks
        // shares THIS lock instead of racing the env.
        static QA_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _env_guard = QA_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        struct EnvRestore {
            saved: Vec<(&'static str, Option<String>)>,
        }
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                for (k, v) in self.saved.drain(..) {
                    match v {
                        Some(v) => std::env::set_var(k, v),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }
        let _guard = EnvRestore {
            saved: vec![
                ("T2CENTER_QA_ENABLE", std::env::var("T2CENTER_QA_ENABLE").ok()),
                ("T2CENTER_TEST_SOCKET", std::env::var("T2CENTER_TEST_SOCKET").ok()),
            ],
        };
        std::env::set_var("T2CENTER_QA_ENABLE", "1");
        std::env::set_var("T2CENTER_TEST_SOCKET", &sock);
        let r = request(
            &CtlReq {
                cmd: "ping".into(),
                args: vec![],
            },
            Duration::from_millis(500),
        );
        assert!(r.is_err());
    }

    #[test]
    fn reply_roundtrips() {
        let rep = CtlReply {
            ok: true,
            stdout: "APPLIED cool".into(),
            stderr: String::new(),
        };
        let s = serde_json::to_string(&rep).unwrap();
        let back: CtlReply = serde_json::from_str(&s).unwrap();
        assert!(back.ok && back.stdout == "APPLIED cool");
    }

    #[test]
    fn installer_probe_and_unit_agree_on_the_socket_path() {
        // the health probe in install.sh assembles /run/$CTL_RT_DIR/ctl.sock
        // from the unit's RuntimeDirectory, with a literal fallback dir.
        // THREE copies of that path exist (this constant, the unit file,
        // the installer fallback); a silent drift only ever shows up as a
        // healthy daemon reported down (marker withdrawn, verbs back on
        // polkit) — fail LOUD in CI instead.
        let unit = include_str!("../helpers/t2centerd.service");
        let installer = include_str!("../install.sh");
        let unit_dir = unit
            .lines()
            .find_map(|l| l.trim().strip_prefix("RuntimeDirectory="))
            .expect("unit declares RuntimeDirectory");
        let fb_lit = format!("CTL_RT_DIR={unit_dir}");
        assert!(
            installer.contains(&fb_lit),
            "installer fallback dir must equal the unit's RuntimeDirectory ({fb_lit})"
        );
        assert!(
            installer.contains("CTL_PROBE_SOCK=/run/$CTL_RT_DIR/ctl.sock"),
            "installer probe must build the path as /run/$CTL_RT_DIR/ctl.sock"
        );
        assert_eq!(SOCKET_PATH, format!("/run/{unit_dir}/ctl.sock"));
    }

    #[test]
    fn routing_table_covers_apply_helpers_only() {
        for h in [
            "t2center-power-apply.sh",
            "t2center-fan-apply.sh",
            "t2center-backlight-apply.sh",
            "t2center-touchbar-apply.sh",
            "t2center-gpu-apply.sh",
        ] {
            assert!(daemon_cmd_for(h).is_some(), "{h} must route to daemon");
        }
        // the polkit exceptions must NEVER route
        assert_eq!(daemon_cmd_for("t2center-setup-apply.sh"), None);
        assert_eq!(daemon_cmd_for("t2center-unknown.sh"), None);
    }
}
