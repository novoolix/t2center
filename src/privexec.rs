//! Privileged helper execution: production goes through pkexec + a Polkit
//! policy; QA runs may use `sudo -n`
//! T2CENTER_TEST_SUDO=1 because an interactive polkit dialog cannot be
//! scripted in the. The pkexec route stays the default.
use std::process::Command;

/// the pkexec-executed helper chain must satisfy the same
/// invariant this codebase enforces for every /etc target: root-owned and NOT
/// group/world-writable, and no component may be a symlink (lstat semantics).
/// A writable helpers dir or a planted link there is direct root code exec.
/// The complete exec-time invariant: a trusted file, a REGULAR file
/// (file_trusted's lstat gate only rejects symlinks — a helper swapped
/// to a FIFO or directory between resolution and exec must also fail),
/// and a trusted parent chain. Both root spawn routes (pkexec re-check
/// and the daemon's pre-spawn re-check) call this ONE definition so the
/// gate cannot drift apart between them.
pub fn exec_trusted(hp: &std::path::Path) -> bool {
// ONE lstat per component: owner, write-bits and regular-file shape are
// read from the SAME inode snapshot. Two separate metadata calls would
// each see a possibly different inode (regular at the first call, FIFO
// or link at the second) and the gate would then certify a Frankenstein
// picture of the file. chain_trusted lstats the PARENT components,
// which cannot be the file itself, so their per-component snapshot is
// fine.
    (match std::fs::symlink_metadata(hp) {
        Ok(md) => {
            use std::os::unix::fs::MetadataExt;
            md.uid() == 0
                && md.mode() & 0o022 == 0
                && !md.file_type().is_symlink()
                && md.is_file()
        }
        Err(_) => false,
    }) && chain_trusted(hp.parent().unwrap_or_else(|| std::path::Path::new(INSTALLED_HELPERS)))
}

fn file_trusted(path: &std::path::Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(md) => {
            use std::os::unix::fs::MetadataExt;
            md.uid() == 0 && md.mode() & 0o022 == 0 && !md.file_type().is_symlink()
        }
        Err(_) => false,
    }
}
/// Every ancestor of `dir` (down from "/" as far as it exists) via file_trusted.
fn chain_trusted(dir: &std::path::Path) -> bool {
    let mut cur = dir.to_path_buf();
    loop {
        if !file_trusted(&cur) {
            return false;
        }
        if !cur.pop() {
            return true; // reached root itself, all components passed
        }
    }
}

/// True when the running executable lives under a Cargo target/<profile>/
/// tree (direct build or cargo test's deps/ binary). Production installs
/// never match. pub: the daemon client must NOT route a dev build to an
/// installed daemon — the daemon on the box may predate the feature the
/// dev tree is testing, the same staleness rule helper_path encodes.
pub fn exe_is_dev_build() -> bool {
    std::env::current_exe()
        .ok()
        .map(|exe| {
            let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
            let p1 = match exe.parent() { Some(p) => p, None => return false };
            let p2 = match p1.parent() { Some(p) => p, None => return false };
            if p2.file_name().map(|n| n == "target").unwrap_or(false) {
                return true; // target/<profile>/exe
            }
            match p2.parent() {
                Some(p3) => p3.file_name().map(|n| n == "target").unwrap_or(false),
                None => false,
            } // target/<profile>/deps/exe
        })
        .unwrap_or(false)
}

/// Module-level so run_helper can re-verify the SAME directory it is
/// about to pkexec from helper_path checked trust, then the
/// path travelled as a string to a later exec — a swap in between is root
/// code exec; re-checking shrinks the window from UI-build to microseconds.
pub const INSTALLED_HELPERS: &str = "/usr/local/lib/t2center/helpers";

/// Where helpers live (installed location; dev fallback to the repo copy).
pub fn helper_path(name: &str) -> Option<String> {
    const INSTALLED: &str = INSTALLED_HELPERS;
// dev builds (run from target/) MUST prefer the repo helper: the installed
// one may predate the feature being tested (e.g. the touchbar restart verb).
    let from_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()).map(|d| d.join("helpers").join(name)));
// this gate tested the DERIVED helpers dir for
// target/ — <repo>/helpers never contains it, so on a dev machine that
// once ran install.sh the INSTALLED (possibly stale) helper shadowed the
// repo copy, contradicting the doc above. Test the EXECUTABLE path.
// substring `contains("/target/debug/")` was a
// weak oracle — a path merely CONTAINING that substring anywhere
// including .. traversal: /repo/target/debug/../../evil/bin
// classified as dev. Canonicalize first (kills.. tricks), then check
// the exact Cargo SHAPE at component boundaries: a "target" dir at
// distance 2 target/<profile>/exe or distance 3 the test binary
// under target/<profile>/deps/exe — must keep preferring the
// repo helpers for cargo test.
    let exe_is_dev = exe_is_dev_build();
    if let Some(dev) = from_exe.as_ref().filter(|p| p.exists()) {
// deliberately WITHOUT chain_trusted. The dev
// path is reachable ONLY for an executable under target/<profile>/
// an attacker who can write the repo helpers can equally write the
// binary being run, so the trust boundary is the developer's own
// build tree. Production never reaches here installed exe resolves
// the chain-checked INSTALLED path below.
        if exe_is_dev {
            if let Ok(abs) = std::fs::canonicalize(dev) {
                return Some(abs.to_string_lossy().into_owned());
            }
        }
    }
    let p = std::path::Path::new(INSTALLED).join(name);
    if p.exists() {
// every /etc target enforces "root-owned AND
// not group/world-writable" — but the pkexec-executed helper itself
// was only p.exists. A writable helpers dir or a planted symlink
// there = instant root code execution. Apply the same invariant to
// the component chain and the file (lstat: never follow the link).
// chain_trusted(INSTALLED) walked the chain of
// the helpers DIR — a name like "sub/evil.sh" joined an unchecked
// intermediate dir. Verify the file's REAL parent identical for a
// bare name, covers sub-dir joins too.
        if chain_trusted(p.parent().unwrap_or_else(|| std::path::Path::new(INSTALLED))) && file_trusted(&p)
// file_trusted's lstat gate only excludes symlinks — a planted
// DIRECTORY or FIFO at the helper path passed it. The helper is invoked
// through its shebang interpreter: sh happily OPENs a FIFO and executes
// whatever bytes the planting process feeds it = root code execution.
// Require a REAL regular file at the resolved path, not just "not a
// symlink" — and via symlink_metadata: the plain metadata() FOLLOWED
// links, so a final-component symlink to a regular file passed is_file
// and the guard contradicted the lstat discipline one line above.
&& p.symlink_metadata().map(|m| m.is_file()).unwrap_or(false) {
            return Some(p.to_string_lossy().into_owned());
        }
        eprintln!("t2center: refusing untrusted helper at {} (chain or file not root-owned / writable by group or other)", p.display());
    }
// this CWD fallback used to be LIVE in installed production
// exe-relative paths never resolve for /usr/local/bin — a missing
// installed helper dir plus an attacker-placed./helpers/<name> in the
// admin's CWD fed arbitrary code to pkexec. Only trust CWD when the
// executable itself demonstrably lives under a /target/ dev build.
// this re-derived the dev-build flag
// current_exe a SECOND time — byte-identical predicate, two copies
// that could drift. exe_is_dev above tested against the EXECUTABLE
// path is the single source of truth.
    let dev_build = exe_is_dev;
    if dev_build {
// resolve the dev helpers from the EXECUTABLE path
// repo root = ancestor before /target/<profile>/, never from the
// CWD. The dev_build gate makes CWD exploitation hard, but the
// CWD dependence itself is the smell — the intended directory was
// always the repo one next to target/ anyway.
        let repo = std::env::current_exe().ok().and_then(|exe| {
            let s = exe.to_string_lossy().into_owned();
            for m in ["/target/debug/", "/target/release/"] {
                if let Some(i) = s.find(m) {
                    return Some(std::path::PathBuf::from(&s[..i]));
                }
            }
            None
        });
        if let Some(repo) = repo {
            let dev = repo.join("helpers").join(name);
            if dev.exists() {
// MUST be absolute: pkexec refuses relative program paths.
                if let Ok(abs) = std::fs::canonicalize(&dev) {
                    return Some(abs.to_string_lossy().into_owned());
                }
            }
        }
    }
// "path leakage": the ungated from_exe
// tail here duplicated the /target/-gated branch at the top of this
// function — removed, production now resolves ONLY the INSTALLED path.
    None
}

pub struct PrivResult {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
/// Human-readable reason when the helper could not even start.
    pub error: Option<String>,
}

/// Collapse to one line and cap length (shared-report hygiene).
fn truncate_one_line(s: &str, max_chars: usize) -> String {
    let one = s.lines().collect::<Vec<_>>().join(" | ");
    if one.chars().count() <= max_chars {
        return one;
    }
    let cut: String = one.chars().take(max_chars).collect();
    format!("{cut}…")
}

/// Distinguish "helper missing" from "helper refused by the trust gate"
/// a helper — foreign owner, group/world-writable chain
/// planted symlink — surfaced to the user as plain "helper not found", the
/// worst possible diagnosis for a possibly compromised install.
fn helper_missing_error(name: &str) -> String {
    let installed = std::path::Path::new(INSTALLED_HELPERS).join(name);
// exists follows a symlink; lstat covers the planted-link case too.
    if std::fs::symlink_metadata(&installed).is_ok() {
        format!("helper REFUSED by the trust gate: {name} — check /usr/local/lib/t2center/helpers ownership/perms (possible tampering)")
    } else {
        format!("helper not found: {name}")
    }
}

/// Run a helper script with root privileges.
pub fn run_helper(name: &str, args: &[&str]) -> PrivResult {
// the privileged control daemon (t2centerd) answers whitelisted verbs
// over its socket without a polkit prompt. When it is unreachable
// (dev tree, daemon disabled) or the verb is a polkit exception
// (setup/update/uninstall), fall through to the direct spawn below.
    if let Some(r) = crate::ctl::try_daemon(name, args) {
        return r;
    }
    let Some(path) = helper_path(name) else {
        return PrivResult {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(helper_missing_error(name)),
        };
    };
// trust is re-asserted at exec time for the
// production path dev/repo paths are user-owned by design — that trust
// boundary is the developer's build tree, see helper_path above.
// this was a raw STRING prefix test — it would
// also accept a sibling like <helpers>_evil/x.sh and skip the
// re-check. Path::starts_with compares whole components.
    if std::path::Path::new(&path).starts_with(INSTALLED_HELPERS) {
        let hp = std::path::Path::new(&path);
// the shared exec_trusted definition (regular-file invariant included:
// file_trusted's lstat gate only rejects symlinks, so a helper swapped
// to a FIFO or directory between resolution and exec must fail too).
        if !exec_trusted(hp) {
            return PrivResult {
                ok: false,
                stdout: String::new(),
                stderr: String::new(),
                error: Some(format!("refusing untrusted helper at exec time: {path}")),
            };
        }
    }
    let use_sudo = crate::qa_hook("T2CENTER_TEST_SUDO").is_ok();
// resolve the privilege broker ABSOLUTELY — pkexec/sudo
// inherit the caller's PATH and this diff hardened every other call site
// the same way (a planted ~/.local/bin/pkexec would eat the password prompt)
    let (prog, mut argv) = if use_sudo {
        ("/usr/bin/sudo", vec!["-n", path.as_str()])
    } else {
        ("/usr/bin/pkexec", vec![path.as_str()])
    };
    argv.extend(args.iter().copied());
    match Command::new(prog).args(&argv).output() {
        Ok(out) => PrivResult {
            ok: {
                if !out.status.success() {
// only the subcommand + exit + stderr never full args
// reports get shared by users; keep argv out of them
                    crate::diag::log_error(&format!(
                        "helper {name} {} failed (exit {:?}): {}",
                        args.first().copied().unwrap_or(""),
                        out.status.code(),
// cap stderr: reports are shared by users
                        truncate_one_line(String::from_utf8_lossy(&out.stderr).trim(), 300)
                    ));
                }
                out.status.success()
            },
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            error: None,
        },
        Err(e) => PrivResult {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(e.to_string()),
        },
    }
}

/// Run a *read-only* helper subcommand without root status queries never need
/// privileges; the apply paths still go through run_helper/pkexec.
pub fn run_plain(name: &str, args: &[&str]) -> PrivResult {
    let Some(path) = helper_path(name) else {
        return PrivResult {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(helper_missing_error(name)),
        };
    };
// the privileged path re-asserts file/chain trust right before the
// spawn; this unprivileged path skipped that re-check entirely, so a
// helper swapped between resolution and exec could feed forged status
// data (fake config_ok=1, invented sensor values) into every page.
// Same rule, same INSTALLED-path scope: dev paths stay exempt (the
// trust boundary there is the developer's own build tree).
    if std::path::Path::new(&path).starts_with(INSTALLED_HELPERS) {
        let hp = std::path::Path::new(&path);
        if !file_trusted(hp)
            || !hp.symlink_metadata().map(|m| m.is_file()).unwrap_or(false)
            || !chain_trusted(hp.parent().unwrap_or_else(|| std::path::Path::new(INSTALLED_HELPERS)))
        {
            return PrivResult {
                ok: false,
                stdout: String::new(),
                stderr: String::new(),
                error: Some("refusing untrusted helper at exec time: path swapped after resolution".to_string()),
            };
        }
    }
    match Command::new(&path).args(args).output() {
        Ok(out) => PrivResult {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            error: None,
        },
        Err(e) => PrivResult {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(e.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_paths_resolve_in_repo() {
        assert!(helper_path("t2center-power-apply.sh").is_some());
        assert!(helper_path("does-not-exist.sh").is_none());
    }
}
