//! Control-protocol client: the GUI talks to the privileged control
//! daemon over a unix socket instead of spawning pkexec helpers.
//! Wire format: one JSON request line, one JSON reply line, then close.
use crate::privexec::PrivResult;
use serde::{Deserialize, Serialize};
use std::os::unix::io::AsRawFd;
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

fn set_sock_timeout(fd: i32, opt: i32, d: Duration) {
    let tv = libc::timeval {
        tv_sec: d.as_secs() as libc::time_t,
        tv_usec: (d.subsec_micros() as libc::suseconds_t) * 1000,
    };
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            opt,
            &tv as *const libc::timeval as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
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
            .any(|l| l == cmd && !l.is_empty()),
        Err(_) => false,
    }
}

/// Send one request and read the reply. Err only for transport problems
/// (no socket, timeout, unparsable reply) — command-level failures come
/// back as ok=false with the reason in stderr.
pub fn request(req: &CtlReq, timeout: Duration) -> Result<CtlReply, String> {
    let path = match crate::qa_hook("T2CENTER_TEST_SOCKET") {
        Ok(p) => p,
        Err(_) => SOCKET_PATH.to_string(),
    };
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|e| format!("connect {path}: {e}"))?;
    set_sock_timeout(stream.as_raw_fd(), libc::SO_RCVTIMEO, timeout);
    set_sock_timeout(stream.as_raw_fd(), libc::SO_SNDTIMEO, timeout);
    let line = serde_json::to_string(req).map_err(|e| e.to_string())? + "\n";
    use std::io::{Read, Write};
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    // reply is bounded by the daemon; cap reads at 256 KiB
    let mut raw = Vec::new();
    loop {
        let mut chunk = [0u8; 8192];
        let n = stream.read(&mut chunk).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 262144 {
            return Err("reply exceeds 256 KiB".into());
        }
    }
    let reply: CtlReply =
        serde_json::from_slice(&raw).map_err(|e| format!("bad reply: {e}"))?;
    Ok(reply)
}

/// Map an installed helper name to its daemon command. setup/update and
/// anything unmapped return None: those KEEP the interactive polkit route
/// by design (rare, dangerous, confirmation belongs there).
pub fn daemon_cmd_for(name: &str) -> Option<&'static str> {
    match name {
        "t2center-power-apply.sh" => Some("power"),
        "t2center-fan-apply.sh" => Some("fan"),
        "t2center-backlight-apply.sh" => Some("lighting"),
        "t2center-touchbar-apply.sh" => Some("touchbar"),
        "t2center-gpu-apply.sh" => Some("gpu"),
        _ => None,
    }
}

/// Ask the daemon to run what the helper would have run.
/// None = daemon unreachable (dev tree, daemon down) — caller falls back
/// to the pkexec route. Some = the command-level answer.
pub fn try_daemon(name: &str, args: &[&str]) -> Option<PrivResult> {
    if crate::qa_hook("T2CENTER_TEST_NO_DAEMON").is_ok() {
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
    let timeout = if cmd == "gpu" {
        Duration::from_secs(420)
    } else {
        Duration::from_secs(150)
    };
    let req = CtlReq {
        cmd: cmd.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
    };
    match request(&req, timeout) {
        Ok(r) => Some(PrivResult {
            ok: r.ok,
            stdout: r.stdout,
            stderr: r.stderr,
            error: None,
        }),
        Err(e) => {
            crate::diag::log_error(&format!(
                "control daemon unreachable ({e}) — falling back to direct helper spawn"
            ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_to_missing_socket_fails_fast() {
        // dev trees have no installed daemon: transport error, no hang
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
