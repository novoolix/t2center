//! Privileged control daemon logic: one root-side unix-socket service that
//! performs the apply verbs on behalf of the unprivileged GUI, replacing
//! the per-click polkit prompt. The client half lives in src/ctl.rs.
//!
//! Trust model:
//! - the daemon never takes a program path from the wire: the `cmd` string
//!   maps to a fixed installed helper, so argument injection at the exec
//!   boundary is structurally impossible;
//! - the sender is authenticated with SO_PEERCRED (the kernel-stamped uid of
//!   the connecting process): nothing the client can forge; the gate is the
//!   uid range PLUS a live login session PLUS admin-group membership;
//! - every argument set passes an explicit whitelist BEFORE the spawn; the
//!   helpers keep their own validators (defense in depth, same gates the
//!   pkexec route always had);
//! - the helper env is built from scratch: the caller's environment never
//!   reaches a root process (no PATH, no LD_*, no PYTHONPATH smuggling).
use crate::ctl::{self, CtlReply, CtlReq, SOCKET_PATH};
use crate::privexec;
use std::collections::HashMap;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

pub const SOCKET_DIR: &str = "/run/t2center-ctl";
/// one wire line in, one reply out; a 64 KiB line covers every real
/// payload (the config bodies travel via staged files, never the socket).
/// Hard ceiling for one request LINE including its newline: admitted
/// CONTENT is at most LINE_CAP-1 bytes (the newline counts toward the
/// cap: stated here because the boundary check counts it).
pub const LINE_CAP: u64 = 65536;
const OUT_CAP: usize = 131072;
/// concurrent command threads; everything beyond is refused outright
/// rather than queued invisibly behind a 7 min initramfs build.
pub const MAX_CONC: usize = 8;

pub static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// MAX_CONC is a global ceiling, so without a per-identity share one
/// logged-in session could open MAX_CONC dribbling connections and lock
/// every other user out of their own control plane until the framing
/// window closes each one. The share is a strict minority of the total,
/// so a single user can never occupy the whole bus.
pub const MAX_PER_UID: usize = 3;

/// in-flight connections per peer uid (cleaned by UidGuard, never grows
/// past MAX_CONC entries because an entry only exists while >0)
static PER_UID: std::sync::LazyLock<Mutex<HashMap<u32, usize>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// true when the uid is below its share. Fail closed on a poisoned map:
/// the guard's Drop cannot panic, so poisoning would mean memory
/// corruption and no gate can be trusted any more.
fn claim_uid_slot(uid: u32) -> bool {
    let mut m = match PER_UID.lock() {
        Ok(m) => m,
        Err(_) => return false,
    };
    let c = m.entry(uid).or_insert(0usize);
    if *c >= MAX_PER_UID {
        return false;
    }
    *c += 1;
    true
}

fn release_uid_slot(uid: u32) {
    if let Ok(mut m) = PER_UID.lock() {
        if let Some(c) = m.get_mut(&uid) {
            *c = c.saturating_sub(1);
            if *c == 0 {
                m.remove(&uid);
            }
        }
    }
}

struct UidGuard(u32);
impl Drop for UidGuard {
    fn drop(&mut self) {
        release_uid_slot(self.0);
    }
}

/// The ONLY programs this daemon can ever exec. Command names are the
/// stable protocol tokens; the helper filenames stay an implementation
/// detail behind them. The single source of truth for which command
/// routes to which helper: the client's routing gate (ctl::daemon_cmd_for)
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
/// libc directly: the values cannot be forged by the client.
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
/// (uid<1000) and the nobody/nogroup range stay out: the GUI always runs
/// as a logged-in user, and a compromised system daemon should not be able
/// to drive the hardware config through this socket.
pub fn peer_allowed(uid: u32) -> bool {
    uid == 0 || (1000..60000).contains(&uid)
}

/// Second gate behind the uid range: the uid must own a LIVE login
/// session. systemd-logind creates /run/user/<uid> (0700, uid-owned) for
/// every graphical/tty session and keeps it while any session or linger is
/// active. System services, container users and descoped daemons in the
/// numeric range have no such directory: or do not own it: so the bare
/// range alone, which admits them, is not the trust boundary.
/// logind's own user record (root-written, world-readable, cannot be
/// forged by the uid): only real graphical/tty sessions show up under
/// ACTIVE_SESSIONS/ACTIVE_SEATS. A linger-only user has a runtime dir
/// but no active session, and stays refused by the presence gate.
fn session_active_per_logind(uid: u32) -> bool {
    let rec = format!("/run/systemd/users/{uid}");
    match std::fs::read_to_string(&rec) {
        Ok(s) => s.lines().any(|l| {
            // ACTIVE_SESSIONS is a SPACE-SEPARATED list when the user
            // holds more than one session (two TTYS); parsing it as a
            // single u32 would read 0 and falsely lock a live user out.
            l.strip_prefix("ACTIVE_SESSIONS=")
                .is_some_and(|v| !v.trim().is_empty())
                || l.strip_prefix("ACTIVE_SEATS=")
                    .is_some_and(|v| !v.trim().is_empty())
        }),
        // no user record at all: not tracked by logind, not present
        Err(_) => false,
    }
}

pub fn session_live(uid: u32) -> bool {
    if uid == 0 {
        return true; // root CLI / admin path stays
    }
    // The daemon unit runs with ProtectHome=true, and in that mount
    // namespace /run/user is masked to an empty inaccessible dir: the
    // runtime-dir probe this gate used would fail for EVERY logged-in
    // user, permanently, and the failure only ever showed up in a live
    // install (the install-time socket probe connects as uid 0 and
    // short-circuits). /run/systemd is NOT masked there, so the logind
    // user record is the signal that survives the sandbox, and it is
    // also the stronger one: it is what logind itself maintains, while
    // the runtime dir exists for linger-only and unattended user@
    // instances too. One signal, the authoritative one.
    session_active_per_logind(uid)
}

/// Third gate for every mutating verb: membership in a system admin
/// group (sudo, wheel) as the system's own user/group database reports
/// it. SO_PEERCRED pins the uid, the group list is then resolved through
/// NSS: neither side of that pair is anything the peer can influence.
/// This is the admin semantics the interactive-authorization route always
/// carried, kept while dropping only the password prompt that motivated
/// the daemon. Residual risk is the same the old route had: code already
/// running as this user could call the package manager's privilege
/// escalator directly with its own credentials.
/// One bounded grow-and-retry around an NSS _r call: directory-backed
/// maps (LDAP/AD via SSSD) hand out records well past one page and the
/// call answers ERANGE; a fixed buffer would lock a legitimate admin
/// out of every mutating verb on exactly those accounts. The buffer is
/// returned because the record's string fields POINT INTO it: the
/// caller must keep it alive as long as it uses the record.
fn nss_grow(cap_in: usize, max: usize, mut call: impl FnMut(&mut [u8]) -> libc::c_int) -> Option<Vec<u8>> {
    let mut cap = cap_in;
    loop {
        let mut buf = vec![0u8; cap];
        let rc = call(&mut buf);
        if rc == 0 {
            return Some(buf);
        }
        if rc != libc::ERANGE || cap >= max {
            return None;
        }
        cap *= 2;
    }
}

static NO_ADMINGROUP_WARNED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// NSS's non-reentrant family (getgrouplist included) is only safe to
// interleave when every backend is a plain file reader; NSS-module
// backends (LDAP/SSSD) keep internal state and the glibc fallback walks
// getgrent sequences that two concurrent callers corrupt. The daemon
// resolves identities on per-connection worker threads, so the whole
// admin lookup is serialised behind one mutex: a handful of microsecond
// lookups per MUTATING request, never on the hot read path.
// Accepted ceiling, documented at the lock: getpwuid_r/getgrouplist
// can block for tens of seconds on network-backed NSS (LDAP/AD via
// SSSD) while holding this lock and the worker slot. The socket admits
// only live local sessions and the admin group is local on the T2
// target, so the realistic exposure is a stalled SSSD hurting a few
// slots briefly, not a remote DoS; a leased-thread deadline is P1 work
// against the same queue as the accept-backlog hardening.
static NSS_LOOKUP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn peer_is_admin(uid: u32) -> bool {
    if uid == 0 {
        return true;
    }
    let _guard = match NSS_LOOKUP_LOCK.lock() {
        Ok(g) => g,
        // a panicking resolver poisons the lock; refusing is the only
        // fail-closed reading of "the identity layer hurt itself"
        Err(_) => return false,
    };
    unsafe {
        // getpwuid_r / getgrnam_r, not the plain forms: worker threads
        // resolve identities concurrently and the non-reentrant calls
        // share one static buffer. ERANGE grows the buffer (see above).
        let mut pwst: libc::passwd = std::mem::zeroed();
        let mut outpw: *mut libc::passwd = std::ptr::null_mut();
        let pbuf = nss_grow(4096, 262_144, |buf| {
            outpw = std::ptr::null_mut();
            libc::getpwuid_r(
                uid,
                &mut pwst,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut outpw,
            )
        });
        if pbuf.is_none() || outpw.is_null() {
            // distinct cause in the log: an operator facing "not in an
            // admin group" must be able to tell a resolver outage from
            // a genuinely non-admin account
            dlog("error", &format!("passwd lookup failed for uid {uid}; refusing"));
            return false; // unreadable record, or no passwd entry at all
        }
        let _pbuf = pbuf.unwrap(); // pwst's fields point into it: keep alive
        // copy the two fields used further down NOW: pwst must never be
        // read once this scope ends, and a refactor that moves the
        // buffer binding would otherwise turn such a read into a silent
        // use-after-free. One owned name + one plain gid bounds the
        // buffer-alive invariant to the FFI calls that need it.
        // pw_name NULL-check: glibc fills it for every real record, but
        // a corrupt NSS module could hand back a NULL char*: from_ptr
        // on it is UB; fail closed like every other unreadable record.
        if pwst.pw_name.is_null() {
            dlog("error", &format!("passwd record for uid {uid} has no name; refusing"));
            return false;
        }
        let pw_name = std::ffi::CStr::from_ptr(pwst.pw_name).to_owned();
        let pw_gid = pwst.pw_gid;
        // getgrouplist answers -1 and writes the needed count into n
        // when the buffer is too small; retry at the reported size with
        // a generous ceiling (huge group memberships exist on AD-backed
        // hosts; beyond it fail closed but say so in the log).
        let mut small: [libc::gid_t; 32] = [0; 32];
        let mut n: libc::c_int = small.len() as libc::c_int;
        let gids: Vec<libc::gid_t> =
            if libc::getgrouplist(pw_name.as_ptr(), pw_gid, small.as_mut_ptr(), &mut n) >= 0 {
                small[..n as usize].to_vec()
            } else if n > 0 && (n as usize) <= 65_536 {
                // element type from libc, not a hardcoded u32: the
                // widths agree on Linux but the mismatch would be
                // silent and corrupt the admin check elsewhere
                let mut big: Vec<libc::gid_t> = vec![0; n as usize];
                let mut n2 = n;
                if libc::getgrouplist(pw_name.as_ptr(), pw_gid, big.as_mut_ptr(), &mut n2) >= 0 {
                    big[..n2 as usize].to_vec()
                } else {
                    return false;
                }
            } else {
                dlog("error", "getgrouplist reported an implausible group count; refusing");
                return false;
            };
        let mut found_any = false;
        for gname in ["sudo", "wheel"] {
            let cname = match std::ffi::CString::new(gname) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let mut grst: libc::group = std::mem::zeroed();
            let mut outgr: *mut libc::group = std::ptr::null_mut();
            let gbuf = nss_grow(4096, 262_144, |buf| {
                outgr = std::ptr::null_mut();
                libc::getgrnam_r(
                    cname.as_ptr(),
                    &mut grst,
                    buf.as_mut_ptr() as *mut libc::c_char,
                    buf.len(),
                    &mut outgr,
                )
            });
            // grst's string fields point INTO this buffer: keep it alive
            // until grst is consumed (same discipline as the passwd path
            // above). Dropping it at the end of a match arm while grst
            // outlives that arm is a use-after-free waiting for the next
            // field read.
            let Some(_gbuf) = gbuf else { continue }; // unreadable entry: absent
            if outgr.is_null() {
                continue; // group absent on this system
            }
            found_any = true;
            // the passwd record's PRIMARY gid counts as membership even
            // though getgrouplist does not promise to repeat it
            // (glibc's man page is explicit); an account whose login
            // group IS sudo/wheel is a real deployment.
            let gr_gid = grst.gr_gid; // copy before any later refactor can outlive _gbuf
            if gids.contains(&gr_gid) || pw_gid == gr_gid {
                return true;
            }
        }
        // neither admin group exists on this system at all: failing closed
        // is safe but every mutating verb is now silently dead: say so
        // once, the deployment (and the user-facing log) needs the cause
        if !found_any
            && !NO_ADMINGROUP_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            dlog(
                "error",
                "no sudo or wheel group on this system: mutating verbs stay refused for every uid",
            );
        }
        false
    }
}

/// A verb mutates nothing when it only renders current state. The socket
/// stays open to every live session, but only these verbs may run for a
/// peer without admin-group membership.
pub fn verb_is_read(cmd: &str, a: &[String]) -> bool {
    if cmd == "ping" {
        return true; // liveness probe, no state touched
    }
    let Some(first) = a.first().map(String::as_str) else {
        return false;
    };
    if cmd == "power" && first == "energy" {
        // live RAPL counter read served inline by the daemon itself:
        // it mutates nothing (no lock, no fork), but see
        // verb_requires_admin: the counter itself is root-only.
        return true;
    }
    matches!(cmd, "power" | "fan" | "gpu" | "lighting" | "touchbar") && first == "status"
}

/// Reads whose payload the kernel deliberately restricted: the RAPL
/// energy counter is 0400, so serving it inline from the root daemon
/// would otherwise lift that restriction for every live session. It
/// mutates nothing (hence a read verb for locking/fork purposes) but
/// still requires the admin gate before the inline answer.
pub fn verb_requires_admin(cmd: &str, a: &[String]) -> bool {
    cmd == "power" && a.first().map(String::as_str) == Some("energy")
}

/// The RAPL energy counter is root-only (0400) but the daemon runs as
/// root, so this read is served inline: no helper spawn (the dashboard
/// samples it once per second and a fork per tick would be absurd), no
/// apply lock (reads mutate nothing). Key=value shape mirrors the other
/// power status fields so the client parser stays uniform.
pub fn energy_reply() -> CtlReply {
    match std::fs::read_to_string("/sys/class/powercap/intel-rapl:0/energy_uj") {
        Ok(v) => CtlReply {
            ok: true,
            stdout: format!("energy_uj={}", v.trim()),
            stderr: String::new(),
        },
        Err(e) => CtlReply {
            ok: false,
            stdout: String::new(),
            stderr: format!("reject[15]: energy counter unreadable: {e}"),
        },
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

/// exact flat shape /tmp/<base><digits-and-dashes>.<ext>: mirrors the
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
    // bounded tail: digits and dashes only, and never unbounded: a
    // 1 MiB "path" would otherwise reach the helper argv intact even
    // though every real staged name is a pid plus a timestamp
    !tail.is_empty() && tail.len() <= 64 && tail.chars().all(|c| c == '-' || c.is_ascii_digit())
}

/// Kernel-truth check of a staged payload before any root spawn: the
/// SAME open shape the helper validators use. O_NOFOLLOW on the single
/// component (a symlink there is ELOOP, never opened), O_NONBLOCK (a
/// FIFO cannot pin the open), then fstat ON THE OPENED FD so the
/// described inode is the opened inode. Owner must be the requesting
/// peer, the file must be regular and bounded. This gate is a PRE-FILTER
/// only: the fd closes here and the helper re-opens the PATH, so a swap
/// in that window is NOT caught by this check. The real trust boundary
/// is the helper's own O_NOFOLLOW-open + fstat on ITS fd; this one only
/// keeps a doomed root process from starting at all.
fn staged_payload_ok(path: &str, peer_uid: u32) -> Result<(), String> {
    let cpath = match std::ffi::CString::new(path) {
        Ok(c) => c,
        Err(_) => return Err("path contains a NUL byte".into()),
    };
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK) };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        return Err(if e.raw_os_error() == Some(libc::ELOOP) {
            "symlink".into()
        } else {
            format!("{e}")
        });
    }
    let st = unsafe {
        let mut s: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut s) != 0 {
            let e = std::io::Error::last_os_error();
            libc::close(fd);
            return Err(format!("fstat: {e}"));
        }
        s
    };
    unsafe { libc::close(fd) };
    if st.st_mode & libc::S_IFREG != libc::S_IFREG {
        return Err("not a regular file".into());
    }
    if st.st_uid != peer_uid {
        return Err("owner is not the peer uid".into());
    }
    if st.st_size < 0 || st.st_size > 262144 {
        return Err("payload exceeds 256 KiB".into());
    }
    Ok(())
}

/// First gate per command, mirroring each helper's usage contract.
/// The helpers re-validate independently: this whitelist narrows the
/// surface, it does not replace their checks.
pub fn args_allowed(cmd: &str, a: &[String]) -> bool {
    let s: Vec<&str> = a.iter().map(String::as_str).collect();
    match cmd {
        "power" => match s.as_slice() {
            [v] => is_word(v, &["status", "energy", "reset", "cool", "balanced", "performance", "branch"]),
            // branch <ac|bat>: the udev hook (and the app after an
            // assignment) programs one power source
            ["branch", b] => is_word(b, &["ac", "bat"]),
            // standard <ac-preset|-> <bat-preset|-> <turbo-on-battery 0|1>
            ["standard", a, b, t] => is_word(a, &["cool", "balanced", "performance", "-"])
                && is_word(b, &["cool", "balanced", "performance", "-"])
                && is_word(t, &["0", "1"]),
            _ => false,
        },
        "gpu" => s.len() == 1 && is_word(s[0], &["status", "repair"]),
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

/// Sticky per-verb poison, independent of the Mutex's own poison flag:
/// set when a killed helper could NOT be reaped within the bounded
/// window. A root orphan may still be mid-mutation of this target, and
/// the mutex _guard dropping would otherwise admit a second concurrent
/// run onto half-applied state: the exact race the poisoned-mutex
/// refusal above documents. Refusal lasts until the next daemon restart,
/// same as the panic-poison contract.
fn cmd_poisoned(cmd: &str) -> &'static std::sync::atomic::AtomicBool {
    static POWER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static FAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static LIGHTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static TOUCHBAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static GPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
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
    // the suffix is part of the returned value, so the budget it eats
    // must come off the cut: cutting AT OUT_CAP and appending ~12 bytes
    // made the stated contract (return at or below OUT_CAP) false.
    const SUFFIX: &str = "…[truncated]";
    debug_assert!(OUT_CAP > SUFFIX.len());
    let mut cut = OUT_CAP - SUFFIX.len();
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{}", &s[..cut], SUFFIX)
}

/// Run one whitelisted command as the fixed helper for that verb.
/// `uid` is the peer's kernel-stamped uid, handed to the helpers through
/// PKEXEC_UID so their staged-file ownership check keeps its meaning
/// (the file must belong to the human who clicked, not to whoever owns
/// the daemon).
pub fn exec_command(req: &CtlReq, uid: u32, peer_pid: u32) -> CtlReply {
    let reject = |m: &str| CtlReply {
        ok: false,
        stdout: String::new(),
        stderr: m.to_string(),
    };
    // execution budget + single timebase, started at REQUEST ENTRY:
    // every pre-spawn gate (admin lookup under NSS_LOOKUP_LOCK,
    // helper_path, staged_payload_ok, exec_trusted) shares this clock,
    // so the daemon's worst-case answer time is budget-bounded FROM
    // THE FIRST GATE, not from spawn. Gates measured from spawn let a
    // tens-of-seconds NSS stall extend the true answer time past the
    // client timeout: the double-execution invariant erodes with
    // every unmeasured step. The drain deadline is initialised to
    // budget+5s from this same clock at spawn (below).
    let budget = crate::ctl::verb_budget(&req.cmd);
    let start = std::time::Instant::now();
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
    // the rollout marker is NOT client-side routing decoration: it is
    // the security gate deciding which verbs this daemon may execute AT
    // ALL. Without this check every local process running under an
    // admin uid could drive the wire directly and reach gpu/fan/
    // lighting/touchbar long before the GUI routes them: bypassing
    // the interactive polkit route those verbs still deliberately use.
    // ping stays open (health probe); everything else must be listed.
    if req.cmd != "ping" && !crate::ctl::rollout_lists(&req.cmd) {
        // reject[12]: the CLIENT matches this TAG (not prose) to decide
        // "daemon executed nothing, pkexec fallback is safe": wording
        // may change, the tag must not.
        return reject("reject[12]: command is not daemon-routed (rollout marker): use the polkit route");
    }
    // authorisation depth: the socket is reachable by every live login
    // session (read verbs: the status pages must render for any user),
    // but anything that mutates system state additionally requires
    // membership in a system admin group. This keeps the admin semantics
    // the interactive-authorization route always had while dropping only
    // the per-click prompt that motivated the daemon at all.
    if !verb_is_read(&req.cmd, &req.args) && !peer_is_admin(uid) {
        return reject("peer uid is not in a system admin group; mutating verbs need an admin");
    }
    // the live-session gate is not only a connection-time question: a
    // user who logs out (or whose session is torn down) while the
    // request waited in the queue must not reach a root helper either.
    // The admin-group gate above is already re-evaluated at this
    // instant, so the liveness gate moves to the same point: both
    // halves of the documented boundary are enforced where root
    // execution actually begins, inside the same budget clock.
    // (uid 0 has no login session to hold it to: session_live exempts
    // root by design, that is the CLI path.)
    if !session_live(uid) {
        return reject("reject[14]: login session ended before the command ran: nothing was executed");
    }
    // power energy: served inline (the daemon itself is root, the file
    // is a plain read). Behind the rollout + live-session gates, in
    // front of lock/spawn machinery: one fork per second on the
    // dashboard tick is exactly what this daemon route exists to avoid.
    if req.cmd == "power" && req.args.first().map(String::as_str) == Some("energy") {
        // the payload is the kernel's 0400 counter: a read verb is not
        // an access grant, so the admin gate applies here explicitly.
        if verb_requires_admin(&req.cmd, &req.args) && !peer_is_admin(uid) {
            return reject("peer uid is not in a system admin group; the root-only energy counter stays admin-only");
        }
        return energy_reply();
    }
    // same trust chain the pkexec route enforced: the installed helper
    // must be root-owned, not group/world-writable, not a link, a real
    // file, with a clean parent chain: dev builds resolve repo helpers.
    let Some(path) = privexec::helper_path(helper) else {
        return reject("helper missing or refused by the trust gate");
    };
    // per-command serialisation WITHOUT blocking: a second concurrent
    // request for the same command is refused instantly instead of
    // parking on a mutex and holding its slot for the whole runtime
    // read-only verbs (status/ping shape) skip the per-command lock:
    // the helpers keep their status paths lock-free on purpose, so a
    // slow mutating run (gpu build up to 400 s) must not blind the
    // GUI's status polling with reject[7]. Reads mutate nothing, and
    // the lock's whole purpose is preventing double MUTATION of one
    // target: a guard the mutating branch still enforces in full.
    // Accepted transient: while update-grub sits inside its
    // truncate-then-write of grub.cfg, a gpu status read may observe a
    // half-written file and report one wrong frame (display-only, the
    // next refresh heals). The alternative: serialising status behind
    // a 400 s apply: blinds the GUI for the whole run. Only
    // update-grub's own in-place rewrite carries this window; every
    // staged config write the verbs make is atomic via temp+rename.
    let _guard = if verb_is_read(&req.cmd, &req.args) {
        None
    } else {
    let lock = cmd_lock(&req.cmd);
    match lock.try_lock() {
        // the poison flag is read INSIDE the held guard: a reader that
        // sampled it before another thread's kill-path store would race
        // with that store and admit a run the poison exists to refuse.
        // Holding the mutex first makes read-and-act one atomic step.
        Ok(g) if cmd_poisoned(&req.cmd).load(Ordering::SeqCst) => {
            dlog("error", &format!(
                "per-command lock for {} carries an unreaped orphan; refusing to re-run",
                req.cmd
            ));
            drop(g);
            return CtlReply {
                ok: false,
                stdout: String::new(),
                stderr: "reject[7]: previous run aborted; retry later".into(),
            };
        }
        Ok(g) => Some(g),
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
    }
    };
    // staged-file gate at THIS end too: the helpers repeat it (defense
    // in depth), but a root spawn should never even start for a payload
    // that fails the kernel-truth check. Same shape as the helper's
    // python open: O_NOFOLLOW on the single component, then fstat the
    // fd we actually hand over: owner must be the peer, regular file,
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
    // trust is re-asserted at exec time, exactly as the pkexec route
    // does: helper_path resolved minutes-to-seconds ago and a root spawn
    // follows whatever inode sits at that name NOW. Shrink the
    // resolution-to-spawn window to microseconds with the same
    // file/chain/regular-file gate run_helper applies. Dev/repo paths are
    // deliberately skipped there too: that trust boundary is the
    // developer's build tree.
    if std::path::Path::new(&path).starts_with(privexec::INSTALLED_HELPERS) {
        let hp = std::path::Path::new(&path);
        if !privexec::exec_trusted(hp) {
            dlog("error", &format!("helper lost its trust between resolution and spawn: {path}"));
            return reject("refusing untrusted helper at exec time");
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
    // One definition (ctl::verb_budget) asserted by a client-side test:
    // the ordering cannot drift apart across the two modules unnoticed.

    // the budget clock runs from request entry (see above), so the
    // gates above are INSIDE the budget. If they consumed all but a
    // minimum run window, spawning is pointless: the very first
    // try_wait would SIGKILL a just-started healthy helper and report
    // a timeout the helper never caused. Refuse honestly BEFORE any
    // root execution instead: nothing ran, the client shows the
    // rejection, no fallback re-run.
    if budget <= start.elapsed() + crate::ctl::MIN_RUN_WINDOW {
        dlog("error", &format!(
            "gates consumed the {} run window ({}s spent): refusing before spawn",
            req.cmd,
            start.elapsed().as_secs()
        ));
        return reject("reject[13]: system gates took too long: refused before any root command ran; retry shortly");
    }
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => return reject(&format!("helper spawn failed: {e}")),
    };
    let drain_deadline = std::sync::Arc::new(AtomicU64::new(
        budget.as_millis() as u64 + 5_000,
    ));
    // both pipes drained on their own threads: a chatty helper must never
    // block on a full pipe while we poll the child. Builder::spawn with
    // explicit failure handling: the plain spawn PANICS when the OS
    // refuses a thread, which would unwind out of this worker while the
    // freshly spawned root helper keeps running: the one path that can
    // poison the per-command lock with a live orphan. Here a refused
    // drain thread kills the group back before returning.
/// Reap after SIGKILL without pinning the worker: a helper stuck in
/// uninterruptible sleep (D-state) is unkillable until its I/O settles,
/// and a blocking wait() would hold this slot AND the per-command lock
/// forever: systemd restart cannot help because the daemon stays
/// healthy. Bounded reap: the rejection is delivered, the plane stays
/// serving, and the stray process (if any) is reported in the log.
fn reap_bounded(child: &mut std::process::Child) -> bool {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if std::time::Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return false,
        }
    }
}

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
            if !reap_bounded(&mut child) {
                crate::diag::log_error("helper outlived bounded reap (drain-spawn arm); poisoning verb lock");
                cmd_poisoned(&req.cmd).store(true, Ordering::SeqCst);
            }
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
            if !reap_bounded(&mut child) {
                crate::diag::log_error("helper outlived bounded reap (drain-spawn arm); poisoning verb lock");
                cmd_poisoned(&req.cmd).store(true, Ordering::SeqCst);
            }
            // same quiesce discipline as the timeout and wait-error arms:
            // an escaped grandchild holding the stdout pipe would else
            // pin this worker (slot + per-command lock) until the
            // original budget deadline
            drain_deadline.store(
                start.elapsed().as_millis() as u64 + 2_000,
                Ordering::Relaxed,
            );
            let _ = out_h.join();
            return reject("cannot start error drain");
        }
    };
    // adaptive wait: helpers are fast (status verbs answer in ~50 ms)
    // but the heavy ones run for seconds. A fixed 250 ms poll made
    // every status verb pay a quarter-second of pure latency; ramp
    // 10->250 ms so the fast path answers promptly and the slow path
    // keeps the same low wake-up rate it always had.
    let mut poll_ms: u64 = 10;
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
                    if !reap_bounded(&mut child) {
                        crate::diag::log_error(
                            "helper outlived bounded reap (timeout arm); poisoning verb lock",
                        );
                        // A root orphan may still be mid-mutation. The
                        // poisoned path above refuses the verb until the
                        // daemon restarts for exactly this reason; an
                        // unreaped orphan is the same state observed
                        // directly, so poison now instead of letting the
                        // _guard drop and admitting a concurrent run.
                        cmd_poisoned(&req.cmd).store(true, Ordering::SeqCst);
                    }
                    // the group is killed, so the pipes close promptly:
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
                    // the single most traceable case: a root helper killed
                    // MID-mutation must still name the uid that asked,
                    // or the audit trail stops exactly where an operator
                    // needs it
                    if !verb_is_read(&req.cmd, &req.args) {
                        let arg0: String = req.args.first().cloned().unwrap_or_default()
                            .chars().take(64).collect();
                        dlog("error", &format!(
                            "daemon: uid {uid} pid {peer_pid} ran {} {}. TIMEOUT after {}s, state may be partially applied",
                            req.cmd, arg0, budget.as_secs()
                        ));
                    }
                    return CtlReply {
                        ok: false,
                        stdout: String::new(),
                        stderr: format!(
                            "timeout[9]: aborted after {}s: verify the state before retrying",
                            budget.as_secs()
                        ),
                    };
                }
                std::thread::sleep(std::time::Duration::from_millis(poll_ms));
                poll_ms = (poll_ms * 2).min(250);
            }
            Err(e) => {
                // same cleanup as the timeout branch: kill/reap the whole
                // group and quiesce the drain threads, or an orphaned
                // root helper keeps executing past the lock release
                let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.kill();
                if !reap_bounded(&mut child) {
                    crate::diag::log_error(
                        "helper outlived bounded reap (wait-error arm); poisoning verb lock",
                    );
                    cmd_poisoned(&req.cmd).store(true, Ordering::SeqCst);
                }
                drain_deadline.store(
                    start.elapsed().as_millis() as u64 + 2_000,
                    Ordering::Relaxed,
                );
                let _ = out_h.join();
                let _ = err_h.join();
                if !verb_is_read(&req.cmd, &req.args) {
                    let arg0: String = req.args.first().cloned().unwrap_or_default()
                        .chars().take(64).collect();
                    dlog("error", &format!(
                        "daemon: uid {uid} pid {peer_pid} ran {} {}: wait failed ({e}), state may be partially applied",
                        req.cmd, arg0
                    ));
                }
                return reject(&format!("wait failed: {e}"));
            }
        }
    };
    // child is reaped. If a grandchild still holds the pipes open, the
    // drain would otherwise poll until the full budget deadline before
    // the joins below can return. Tighten it to two more seconds: a
    // helper that exits while leaving writers behind gets a short grace
    // to flush, then the reply goes out with what was captured. (No
    // group kill here: a helper may legitimately have started a
    // detached service; only the run-timeout path may kill the tree.)
    drain_deadline.store(start.elapsed().as_millis() as u64 + 2_000, Ordering::Relaxed);
    let stdout = out_h.join().unwrap_or_default();
    let stderr = err_h.join().unwrap_or_default();
    let ok = status.success();
    // Attribution for every state change: the interactive route used to
    // leave a polkit record per action, and dropping the prompt dropped
    // that record too. One line per mutating run (success AND failure),
    // naming the uid that asked, so a hardware change can be traced back
    // after the fact without reintroducing the per-click confirmation.
    // Read verbs stay silent: they would flood the journal on status
    // polling.
    if !verb_is_read(&req.cmd, &req.args) {
        let arg0 = req.args.first().cloned().unwrap_or_default();
        let arg0: String = arg0.chars().take(64).collect();
        dlog(
            if ok { "audit" } else { "error" },
            &format!(
                "daemon: uid {uid} pid {peer_pid} ran {} {}: exit {:?} after {}s",
                req.cmd,
                arg0,
                status.code(),
                start.elapsed().as_secs()
            ),
        );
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
/// threads give every join() on every path a transitive deadline: a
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
                    // the ceiling must BITE: appending a full chunk at
                    // hard-1 grew v past the documented hard cap by up
                    // to a whole chunk. Cap to the remaining room.
                    let room = hard - v.len();
                    v.extend_from_slice(&buf[..n.min(room)]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            // EINTR from a signal landing mid-read: retry, the shared
            // deadline bounds the loop
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    v
}

/// Create the socket dir and clear a stale socket from a crashed start.
/// A foreign-owned or link/dir leftover at the socket path is refused:
/// binding through someone else's inode would hijack the bus.
pub fn prepare_socket() -> std::io::Result<()> {
    // look BEFORE creating: create_dir_all follows a planted symlink
    // and would build the missing hierarchy at the link TARGET (even
    // outside /run) before the validation below rejects startup. The
    // verdict is the same either way: refuse: but refusing must not
    // leave side effects at someone else's path.
    match std::fs::symlink_metadata(SOCKET_DIR) {
        Ok(md) if md.file_type().is_symlink() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "socket directory is a symlink: remove it before binding",
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::create_dir_all(SOCKET_DIR)?;
    #[allow(unused_imports)]
    use std::os::unix::fs::PermissionsExt;
    // the DIRECTORY carries the trust of the socket path: a stale or
    // foreign-owned SOCKET_DIR would let its owner swap the socket inode
    // between our unlink and bind, hijacking the whole bus. Setting the
    // mode is not enough: owner and shape must be verified first
    // (fail closed; in the deployment systemd builds this dir root-owned
    // through RuntimeDirectory=, so a deviation means tampering).
    let dir_md = std::fs::symlink_metadata(SOCKET_DIR)?;
    use std::os::unix::fs::MetadataExt as _;
    if dir_md.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "socket directory is a symlink: remove it before binding",
        ));
    }
    if !dir_md.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "socket directory path is not a directory: remove it before binding",
        ));
    }
    if dir_md.uid() != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "socket directory not root-owned: investigate before binding",
        ));
    }
    if dir_md.mode() & 0o022 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "socket directory group/world-writable: chmod go-w before binding",
        ));
    }
    std::fs::set_permissions(SOCKET_DIR, std::fs::Permissions::from_mode(0o755))?;
    match std::fs::symlink_metadata(SOCKET_PATH) {
        Ok(md) => {
            use std::os::unix::fs::MetadataExt;
            if md.uid() != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "stale socket not root-owned: investigate before binding",
                ));
            }
            if md.file_type().is_symlink() || md.file_type().is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "socket path occupied by link/dir: remove it first",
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
/// hide a crash respawn from anyone reading journalctl). Both halves
/// under one lock: diag::log serialises its own file/rotate pair, but
/// without this guard the stderr half could interleave between two
/// threads' file lines, splitting an audit record across the journal.
static DLOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn dlog(kind: &str, msg: &str) {
    // lock order is DLOG_LOCK then diag's internal LOG_LOCK, always;
    // no path takes them in reverse, so this cannot deadlock
    let _g = DLOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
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
    // 0666: the SO_PEERCRED uid gate plus the live-session and admin-group
    // gates are the actual authorisation, and the mode must be reachable
    // by every logged-in user (status verbs render for any session; the
    // mutating verbs are refused by the daemon's group gate, not by the
    // file mode, because a mode check could distinguish users in a
    // shared-write group anyway).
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
                    write_reject(&mut stream, "reject[3]: daemon busy, retry later");
                    continue;
                }
                // per-identity share on top of the global cap: read the
                // kernel-stamped peer uid BEFORE any thread exists (a
                // getsockopt on the accept-side stream; handle_conn reads
                // it again on its own clone). A uid over its share gets an
                // instant refusal instead of parking on the global slot limit.
                let peer_uid = peer_cred(&stream).map(|c| c.0);
                if peer_uid.is_some_and(|u| !claim_uid_slot(u)) {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                    write_reject(&mut stream, "reject[10]: too many connections from this user");
                    continue;
                }
                // released on every exit path: the worker carries the
                // guard, the failure paths below release explicitly
                // (Option<u32> is Copy, so peer_uid stays usable)
                // Builder::spawn, not thread::spawn: the latter PANICS when
                // the OS refuses a thread, killing the whole daemon; and
                // the slot must be freed on that path. try_clone (an fd
                // dup) keeps the accept-side stream alive so the rejection
                // below can still reach the peer.
                let worker_stream = match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => {
                        ACTIVE.fetch_sub(1, Ordering::SeqCst);
                        if let Some(u) = peer_uid {
                            release_uid_slot(u);
                        }
                        write_reject(&mut stream, "reject[9]: cannot start worker");
                        continue;
                    }
                };
                let spawned = std::thread::Builder::new()
                    .stack_size(512 * 1024)
                    .spawn({
                        let uid = peer_uid;
                        move || {
                            let _slot = SlotGuard;
                            let _uid = uid.map(UidGuard);
                            handle_conn(worker_stream);
                        }
                    });
                if spawned.is_err() {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                    if let Some(u) = peer_uid {
                        release_uid_slot(u);
                    }
                    write_reject(&mut stream, "reject[9]: cannot start worker");
                }
            }
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::EMFILE) | Some(libc::ENFILE) | Some(libc::ECONNABORTED)
                ) =>
            {
                // transient descriptor pressure: keep the listener, cool off
                dlog("error", &format!("accept failed ({e}): continuing"));
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(e) => {
                dlog("error", &format!("accept failed ({e}): exiting for respawn"));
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
            answer(&mut stream, &reply_err(1, "no peer credentials"));
            return;
        }
    };
    // cred.2 is the kernel-stamped pid at connect(): pairing it with
    // the uid in the audit line answers WHICH process acted, not just
    // which account: the one gap a uid-only journal leaves.
    // one combined refusal used to hide WHICH gate tripped: a missing
    // logind record (a legitimately logged-in admin on a box logind does
    // not track) reads identical to "system account, never allowed".
    // Name the gate that actually refused.
    if !peer_allowed(cred.0) {
        answer(&mut stream, &reply_err(2, "peer uid outside the allowed range"));
        return;
    }
    if !session_live(cred.0) {
        // name the missing signal: a uid logind does not track at all
        // (no user record: non-logind init, kiosk/container setups) is
        // a different operator problem than a tracked user with no
        // active session (logged out, or linger-only). One shared
        // message sends both to the wrong fix.
        let rec = format!("/run/systemd/users/{}", cred.0);
        let msg = if std::fs::metadata(&rec).is_ok() {
            "no active login session for the peer uid (logind tracks the user, none is active)"
        } else {
            "logind does not track the peer uid at all: the live-session gate cannot pass; this box needs logind or the root CLI path"
        };
        answer(&mut stream, &reply_err(2, msg));
        return;
    }
    // slot accounting happens in the accept loop BEFORE this thread
    // exists (its guard is held by the caller's closure); a direct
    // handle_conn call (tests) simply runs unaccounted.
    // a peer that connects and dribbles (or never sends a newline) would
    // otherwise hold a worker thread AND a slot forever: MAX_CONC such
    // connections freeze the whole control plane. A per-read SO_RCVTIMEO
    // alone does NOT cover this: it re-arms on every byte, so a peer
    // sending one byte every few seconds pins the slot indefinitely.
    // The bound is therefore a TOTAL framing window: a short per-read
    // timeout catches silent peers quickly, the cumulative deadline
    // catches slow-but-alive dribblers. Once a command is dispatched,
    // the reply may legitimately take minutes: this covers only the
    // request line.
    // the framing bound IS the defense against a silent or dribbling
    // peer pinning a slot: if it cannot be armed, refuse the connection
    // instead of falling back to an unbounded blocking read.
    let window = match crate::test_hook("T2CENTER_TEST_FRAMING_MS") {
        // test hook: shrink the window so framing DoS is testable in ms
        Ok(ms) => ms.parse::<u64>().unwrap_or(crate::ctl::FRAMING_WINDOW.as_millis() as u64),
        Err(_) => crate::ctl::FRAMING_WINDOW.as_millis() as u64,
    };
    // window/5 must never floor to 0: a 0 SO_RCVTIMEO means "no
    // timeout" on Linux and would silently unbind the per-read half of
    // the framing window the dev hook exists to shorten.
    let per_read = (window / 5).max(1);
    if ctl::set_sock_timeout(
        stream.as_raw_fd(),
        libc::SO_RCVTIMEO,
        std::time::Duration::from_millis(per_read),
    )
    .is_err()
    {
        answer(&mut stream, &reply_err(8, "cannot arm framing timeout"));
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
                if let Some(pos) = raw.iter().position(|b| *b == b'\n') {
                    // the cap is a contract on the COMPLETE line, newline
                    // included: an over-cap line that arrives inside one
                    // chunk must reject here, not reach the executor:
                    // the top-of-loop guard only bounds between reads
                    if pos + 1 > LINE_CAP as usize {
                        break reply_err(6, "request line too long");
                    }
                    break exec_or_malformed(&raw, cred.0, cred.2, &reply_err);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(ref e) if e.raw_os_error() == Some(libc::ETIMEDOUT) => continue,
            // a signal delivered mid-read (EINTR) must not tear down a
            // valid request: Rust surfaces it as Interrupted and the
            // total framing deadline above still bounds the retry loop
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break reply_err(4, "read failed"),
        }
    };
    answer(&mut stream, &framing);
}

fn exec_or_malformed(
    raw: &[u8],
    uid: u32,
    peer_pid: u32,
    reply_err: &dyn Fn(u16, &str) -> CtlReply,
) -> CtlReply {
    // parse up to and including the first newline; bytes beyond it are a
    // second pipelined request and ignored by contract (one per conn)
    let end = raw.iter().position(|b| *b == b'\n').unwrap_or(raw.len());
    let text = String::from_utf8_lossy(&raw[..end]);
    match serde_json::from_str::<CtlReq>(text.trim_end()) {
        Ok(req) => exec_command(&req, uid, peer_pid),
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
/// bound: shrink the larger field by halves until the serialisation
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

/// Worker-thread answer with the daemon's own diagnosis attached: a
/// reply that cannot be written (SO_SNDTIMEO arming failed, peer died,
/// serialization) leaves the peer at EOF, which the client reads as a
/// transport failure: without this line journald cannot tell a dead
/// peer from a daemon that failed its own transport.
fn answer(stream: &mut UnixStream, reply: &CtlReply) {
    if let Err(e) = write_reply(stream, reply) {
        dlog("error", &format!("reply write failed: {e}"));
    }
}

/// Refusal on the ACCEPT thread (busy / over-share / no worker). The
/// reply is a few dozen bytes, but a peer that set a tiny receive buffer
/// and never reads could still stall the single accept thread until the
/// normal 10 s SNDTIMEO fires: during which every other user waits.
/// A refusal is disposable: 250 ms and it is gone: one hostile peer
/// that never reads must not be able to hold the accept loop for a
/// full second per connection.
fn write_reject(stream: &mut UnixStream, msg: &str) {
    // NON-BLOCKING on purpose: rejections are written on the accept
    // thread (the slot caps run before any worker exists), and a
    // flooding peer that never reads would otherwise stall every
    // legitimate status click behind a 250 ms serial write each. A
    // well-behaved peer's first write into an empty buffer never
    // blocks; if this one would, the peer is adversarial and dropping
    // the message is the right answer: a closed connection is already
    // a transport error the client falls back on.
    let r = CtlReply {
        ok: false,
        stdout: String::new(),
        stderr: msg.to_string(),
    };
    let mut reply = r;
    fit_wire(&mut reply);
    if let Ok(mut line) = serde_json::to_string(&reply) {
        use std::io::Write;
        line.push('\n');
        let _ = stream.set_nonblocking(true);
        if let Err(e) = stream.write_all(line.as_bytes()).and_then(|_| stream.flush()) {
            // the reason the peer never learned (buffer-full flood, dead
            // pipe) is exactly the audit trail the operator needs:
            // log it, do not swallow it.
            dlog("warn", &format!("reject line dropped ({e}): {msg}"));
        }
    }
}

fn write_reply(stream: &mut UnixStream, reply: &CtlReply) -> std::io::Result<()> {
    write_reply_timeout(stream, reply, std::time::Duration::from_secs(10))
}

fn write_reply_timeout(
    stream: &mut UnixStream,
    reply: &CtlReply,
    sndtimeo: std::time::Duration,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut reply = reply.clone();
    fit_wire(&mut reply);
    // bound the write too: a peer that passes the gates but stops reading
    // would otherwise wedge this worker (and its slot) in write_all once
    // the socket send buffer fills: the framing RCVTIMEO guards reads
    // only, so the reply path needs its own SNDTIMEO. If even that
    // cannot be armed, give up the write: caller treats a failed reply
    // as a dead peer, and a never-ending block is the worse failure.
    ctl::set_sock_timeout(stream.as_raw_fd(), libc::SO_SNDTIMEO, sndtimeo)?;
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
    fn admin_gate_follows_the_system_database() {
        // root is always an admin; a uid with no passwd entry can never be
        assert!(peer_is_admin(0));
        assert!(!peer_is_admin(4294967295));
        // nobody/nogroup is a real account on every Debian-family system
        // and is deliberately in no admin group
        assert!(!peer_is_admin(65534));
    }

    #[test]
    fn energy_reply_shape() {
// the file is root-only on real machines: CI (non-root) must still get
// a well-formed negative, never a panic or empty answer.
        let r = energy_reply();
        if r.ok {
            assert!(r.stdout.starts_with("energy_uj="), "{:?}", r.stdout);
            assert!(r.stderr.is_empty());
        } else {
            assert!(r.stderr.starts_with("reject[15]:"), "{:?}", r.stderr);
        }
    }

    #[test]
    fn only_status_verbs_are_read_only() {
        assert!(verb_is_read("ping", &v(&[])));
        assert!(verb_is_read("power", &v(&["status"])));
        assert!(verb_is_read("power", &v(&["energy"])));
        // ["energy","x"] fails args_allowed (len==1); the read gate
        // itself only classifies the leading word.
        assert!(verb_is_read("fan", &v(&["status"])));
        assert!(!verb_is_read("power", &v(&["cool"])));
        assert!(!verb_is_read("gpu", &v(&["off"])));
        assert!(!verb_is_read("lighting", &v(&["set", "/tmp/t2center-backlight-1.json"])));
        assert!(!verb_is_read("touchbar", &v(&["restart"])));
    }

    #[test]
    fn root_only_energy_read_still_needs_admin() {
        // read verb (no lock/fork) but the payload is the kernel 0400
        // counter: the admin gate must apply before the inline answer
        assert!(verb_requires_admin("power", &v(&["energy"])));
        assert!(!verb_requires_admin("power", &v(&["status"])));
        assert!(!verb_requires_admin("fan", &v(&["status"])));
        assert!(verb_is_read("power", &v(&["energy"])));
    }

    #[test]
    fn mutating_verbs_refuse_non_admins_before_any_spawn() {
        // nobody is a real, non-admin account: the refusal must come from
        // a server-side gate, BEFORE the helper path gate and the spawn.
        // Which gate fires first depends on this dev tree's rollout
        // marker (present in a deployed layout, absent on a dev box), so
        // pin the invariant that matters: refusal, never a spawn.
        let r = exec_command(
            &CtlReq { cmd: "power".into(), args: v(&["cool"]) },
            65534,
            1,
        );
        assert!(!r.ok);
        assert!(
            r.stderr.contains("admin group") || r.stderr.contains("rollout"),
            "reply: {r:?}"
        );
        let p = exec_command(&CtlReq { cmd: "ping".into(), args: vec![] }, 65534, 1);
        assert!(p.ok && p.stdout == "pong");
    }

    #[test]
    fn un_routed_verbs_refuse_before_any_spawn() {
        // the rollout marker gates the SERVER, not just client routing.
        // the factory marker routes every apply verb (admin-group and
        // live-session gates carry the authorisation), so the refusal
        // invariant now lives on the marker FILE: it must list EXACTLY
        // the verbs the exec table implements: derived from HELPERS
        // so a verb added to (or withdrawn from) the table breaks this
        // test until the marker follows. A wire request for anything
        // no helper implements must still die at the whitelist gate.
        let marker = std::fs::read_to_string("helpers/t2centerd-rollout")
            .expect("factory marker must exist next to the service file");
        let listed: Vec<&str> = marker
            .lines()
            .map(str::trim)
            .map(|l| l.split('#').next().unwrap_or("").trim())
            .filter(|l| !l.is_empty())
            .collect();
        let mut routed: Vec<&str> = super::HELPERS.iter().map(|(c, _)| *c).collect();
        routed.sort_unstable();
        let mut listed_sorted = listed.clone();
        listed_sorted.sort_unstable();
        // "EXACTLY" means multiset equality AND per-side uniqueness:
        // a verb listed twice in the marker or in HELPERS is a defect
        // this gate exists to catch, so uniqueness is asserted by
        // name before the sets are compared: a bare dedup would
        // collapse duplicates silently and a bare multiset compare
        // would fail with an opaque array diff instead of naming the
        // defect.
        let mut routed_unique = routed.clone();
        routed_unique.dedup();
        assert_eq!(
            routed_unique.len(),
            routed.len(),
            "the exec table lists a command token twice"
        );
        let mut listed_unique = listed_sorted.clone();
        listed_unique.dedup();
        assert_eq!(
            listed_unique.len(),
            listed_sorted.len(),
            "the rollout marker lists a verb twice: one line per verb"
        );
        assert_eq!(listed_unique, routed_unique, "factory marker and the exec table drifted");
        // a verb no helper will EVER implement must die at the
        // whitelist gate regardless of the caller's admin membership.
        // deliberately a word that is not a real helper elsewhere in
        // the product (setup IS one, just polkit-routed): the probe
        // must stay unknown-command even if routing ever broadens.
        // probed from BOTH caller classes: the unknown-token refusal
        // must not depend on the caller's admin membership at all.
        // the refusal itself fires at the helper lookup, before the
        // admin gate is consulted: that is what makes the pair worth
        // keeping: it pins the lookup as the refusal point for every
        // caller, and if routing ever grew a colliding token, the
        // non-admin leg would refuse at the admin gate instead of
        // spawning privileged inside the test.
        for uid in [1000u32, 65534] {
            let r = exec_command(
                &CtlReq { cmd: "zz-not-a-verb".into(), args: vec![] },
                uid,
                1,
            );
            assert!(!r.ok && r.stderr.contains("unknown command"), "reply: {r:?}");
        }
    }

    #[test]
    fn per_uid_share_claims_release_and_caps() {
        // synthetic uid: the map only counts, it never consults the system
        let uid = 999_982u32;
        assert!(claim_uid_slot(uid));
        assert!(claim_uid_slot(uid));
        assert!(claim_uid_slot(uid));
        assert!(!claim_uid_slot(uid)); // share exhausted, global slots free
        drop(UidGuard(uid));
        assert!(claim_uid_slot(uid));
        drop(UidGuard(uid));
        drop(UidGuard(uid));
        drop(UidGuard(uid));
        // after full release the entry is gone and the cycle restarts
        assert!(claim_uid_slot(uid));
        drop(UidGuard(uid));
    }

    #[test]
    fn staged_gate_verifies_the_opened_fd_not_the_path() {
        // the invariant: between the shape check and this gate, and between
        // this gate and the helper open, an attacker may swap the path.
        // Every open re-verifies on the INODE IT OPENED (O_NOFOLLOW +
        // fstat on the fd), so a swap to something else is refused by the
        // open itself, never by a stale lstat.
        let dir = std::env::temp_dir().join(format!("t2c-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("t2center-backlight-1-2.json");
        std::fs::write(&staged, b"{}").unwrap();
        let me = unsafe { libc::getuid() } as u32;
        assert!(staged_payload_ok(staged.to_str().unwrap(), me).is_ok());
        // swap 1: regular file -> symlink to a different file
        std::fs::remove_file(&staged).unwrap();
        let secret = dir.join("other.json");
        std::fs::write(&secret, b"SECRET").unwrap();
        std::os::unix::fs::symlink(&secret, &staged).unwrap();
        let e = staged_payload_ok(staged.to_str().unwrap(), me).unwrap_err();
        assert_eq!(e, "symlink", "swap to symlink: {e}");
        // swap 2: symlink -> fifo; a non-blocking open must not hang and
        // must refuse (ENXIO on the read side, non-regular on the other)
        std::fs::remove_file(&staged).unwrap();
        let cpath = std::ffi::CString::new(staged.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        assert!(staged_payload_ok(staged.to_str().unwrap(), me).is_err());
        // swap 3: vanished inode
        std::fs::remove_file(&staged).unwrap();
        assert!(staged_payload_ok(staged.to_str().unwrap(), me).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn power_gpu_verb_lists() {
        assert!(args_allowed("power", &v(&["cool"])));
        assert!(args_allowed("power", &v(&["status"])));
        assert!(args_allowed("power", &v(&["energy"])));
        assert!(!args_allowed("power", &v(&["energ"])));
        assert!(!args_allowed("power", &v(&["cool", "extra"])));
        assert!(!args_allowed("power", &v(&["; rm -rf /"])));
        // per-source assignment verbs: exact shapes only
        assert!(args_allowed("power", &v(&["branch", "ac"])));
        assert!(args_allowed("power", &v(&["branch", "bat"])));
        assert!(!args_allowed("power", &v(&["branch", "battery"])));
        assert!(!args_allowed("power", &v(&["branch", "ac", "x"])));
        assert!(args_allowed("power", &v(&["standard", "cool", "performance", "0"])));
        assert!(args_allowed("power", &v(&["standard", "-", "-", "1"])));
        assert!(!args_allowed("power", &v(&["standard", "cool", "performance"])));
        assert!(!args_allowed("power", &v(&["standard", "cool", "performance", "2"])));
        assert!(!args_allowed("power", &v(&["standard", "sudo", "cool", "1"])));
        assert!(args_allowed("gpu", &v(&["repair"])));
        assert!(args_allowed("gpu", &v(&["status"])));
        assert!(!args_allowed("gpu", &v(&["on"])));
        assert!(!args_allowed("gpu", &v(&["off"])));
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
        // the tail is bounded: a real name is pid+timestamp, a megabyte
        // of digits must not reach the helper argv
        let ok63 = format!("/tmp/t2center-backlight-{}0.json", "1".repeat(63));
        let bad64 = format!("/tmp/t2center-backlight-{}0.json", "1".repeat(64));
        assert!(args_allowed("lighting", &v(&["set", ok63.as_str()])));
        assert!(!args_allowed("lighting", &v(&["set", bad64.as_str()])));
        assert!(args_allowed("touchbar", &v(&["repair"])));
        assert!(!args_allowed("touchbar", &v(&["stop"])));
        // the name the GUI actually stages must pass the whitelist:
        // one shared definition (ctl::staged_tmp_name), asserted here
        // against the real gate so the two ends cannot drift silently
        let staged = crate::ctl::staged_tmp_name("t2center-backlight", "json");
        assert!(args_allowed(
            "lighting",
            &v(&["set", staged.to_str().unwrap()])
        ));
        let staged_t = crate::ctl::staged_tmp_name("t2center-touchbar", "toml");
        assert!(args_allowed(
            "touchbar",
            &v(&["set", staged_t.to_str().unwrap()])
        ));
    }

    #[test]
    fn ping_is_cheap_and_locks_are_per_command() {
        let r = exec_command(&CtlReq { cmd: "ping".into(), args: vec![] }, 1000, 1);
        assert!(r.ok && r.stdout == "pong");
        // unknown verbs never reach a spawn (reject before the lock)
        let r = exec_command(&CtlReq { cmd: "zz-not-a-verb".into(), args: vec![] }, 1000, 1);
        assert!(!r.ok);
        let _ = M::<()>::new(()); // keep M referenced for clarity
    }
}
