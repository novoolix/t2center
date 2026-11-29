//! Privileged helper execution: production goes through pkexec + a Polkit
//! policy; QA runs may use `sudo -n` via
//! T2CENTER_TEST_SUDO=1 because an interactive polkit dialog cannot be
//! scripted in the screenshot . The pkexec route stays the default.
use std::process::Command;

/// Where helpers live (installed location; dev fallback to the repo copy).
pub fn helper_path(name: &str) -> Option<String> {
    const INSTALLED: &str = "/usr/local/lib/t2center/helpers";
    let p = std::path::Path::new(INSTALLED).join(name);
    if p.exists() {
        return Some(p.to_string_lossy().into_owned());
    }
    // dev: helpers/ next to the crate root (cwd during cargo run / tests).
    // MUST be absolute: pkexec refuses relative program paths.
    let dev = std::path::Path::new("helpers").join(name);
    if dev.exists() {
        if let Ok(abs) = std::fs::canonicalize(&dev) {
            return Some(abs.to_string_lossy().into_owned());
        }
    }
    // dev: relative to the executable (target/debug -> ../../helpers)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            let dev = dir.join("helpers").join(name);
            if dev.exists() {
                return Some(dev.to_string_lossy().into_owned());
            }
        }
    }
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

/// Run a helper script with root privileges.
pub fn run_helper(name: &str, args: &[&str]) -> PrivResult {
    let Some(path) = helper_path(name) else {
        return PrivResult {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(format!("helper not found: {name}")),
        };
    };
    let use_sudo = std::env::var("T2CENTER_TEST_SUDO").is_ok();
    let (prog, mut argv) = if use_sudo {
        ("sudo", vec!["-n", path.as_str()])
    } else {
        ("pkexec", vec![path.as_str()])
    };
    argv.extend(args.iter().copied());
    match Command::new(prog).args(&argv).output() {
        Ok(out) => PrivResult {
            ok: {
                if !out.status.success() {
                    // only the subcommand + exit + stderr (never full args:
                    // reports get shared by users; keep argv out of them)
                    crate::diag::log_error(&format!(
                        "helper {name} {} failed (exit {:?}): {}",
                        args.first().copied().unwrap_or(""),
                        out.status.code(),
                        // cap stderr: reports are shared by users (3)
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

/// Run a *read-only* helper subcommand without root (status queries never need
/// privileges; the apply paths still go through run_helper/pkexec).
pub fn run_plain(name: &str, args: &[&str]) -> PrivResult {
    let Some(path) = helper_path(name) else {
        return PrivResult {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(format!("helper not found: {name}")),
        };
    };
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
