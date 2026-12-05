//! Control-daemon end-to-end: client half (src/ctl.rs) against the server
//! half (src/ctld.rs) over a real unix socket in the target tmpdir, then
//! the real power helper spawned through the daemon's exec path. test hooks
//! are armed here (debug build + master switch) so the socket and the
//! rollout file never touch system paths during the test.
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;


#[test]
fn daemon_roundtrip_through_the_whole_chain() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("ctl-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("ctl.sock");
    // a socket left by a crashed earlier test run would EADDRINUSE the bind
    let _ = std::fs::remove_file(&sock);
    let rollout = dir.join("rollout");
    // master switch plus the two dev hooks: socket path and rollout path
    std::env::set_var("T2CENTER_TEST_ENABLE", "1");
    std::env::set_var("T2CENTER_TEST_SOCKET", &sock);
    std::env::set_var("T2CENTER_TEST_ROLLOUT", &rollout);

    // phase A: rollout file absent -> routing OFF, pkexec route kept
    let _ = std::fs::remove_file(&rollout);
    assert!(t2center::ctl::try_daemon("t2center-power-apply.sh", &["status"]).is_none());

    // server: one thread accepting connections until the binary exits
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            t2center::ctld::handle_conn(stream);
        }
    });

    // phase B: power listed -> routed through the daemon.
    // `status` is read-only: safe for any user, answers live kernel values.
    std::fs::write(&rollout, "power\n").unwrap();
    let res = t2center::ctl::try_daemon("t2center-power-apply.sh", &["status"])
        .expect("daemon answer expected once listed");
    assert!(res.ok, "power status failed: {}", res.stderr);
    assert!(res.stdout.contains("no_turbo="), "stdout: {}", res.stdout);
    assert!(res.stdout.contains("max_perf_pct="), "stdout: {}", res.stdout);

    // fan is NOT in the rollout file -> never reaches the daemon
    assert!(t2center::ctl::try_daemon("t2center-fan-apply.sh", &["status"]).is_none());

    // wire-level refusals (bypassing the routing gate on purpose)
    let bad = t2center::ctl::request(
        &t2center::ctl::CtlReq { cmd: "setup".into(), args: vec![] },
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    assert!(!bad.ok && bad.stderr.contains("unknown command"));

    let rej = t2center::ctl::request(
        &t2center::ctl::CtlReq {
            cmd: "fan".into(),
            args: vec!["set".into(), "70".into(), "-1".into()],
        },
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    assert!(!rej.ok && rej.stderr.contains("whitelist"));

    // the rollout marker is a SERVER gate, not client routing trivia:
    // a direct wire client naming a verb this daemon is not allowed to
    // execute (fan is not in the rollout file) must be refused even
    // though its arguments would pass the whitelist
    let not_routed = t2center::ctl::request(
        &t2center::ctl::CtlReq { cmd: "fan".into(), args: vec!["status".into()] },
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    assert!(!not_routed.ok && not_routed.stderr.contains("rollout"), "reply: {not_routed:?}");

    let ping = t2center::ctl::request(
        &t2center::ctl::CtlReq { cmd: "ping".into(), args: vec![] },
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    assert!(ping.ok && ping.stdout == "pong");
}

/// Live-system probe against the INSTALLED daemon and the default socket.
/// Only meaningful after the control daemon is deployed; run explicitly
/// with: cargo test --test live_probe -- --ignored
#[test]
#[ignore]
fn live_daemon_answers_power_status() {
    let res = t2center::ctl::request(
        &t2center::ctl::CtlReq { cmd: "ping".into(), args: vec![] },
        std::time::Duration::from_secs(5),
    )
    .expect("installed daemon unreachable");
    assert!(res.ok && res.stdout == "pong");
    let st = t2center::ctl::request(
        &t2center::ctl::CtlReq { cmd: "power".into(), args: vec!["status".into()] },
        std::time::Duration::from_secs(30),
    )
    .expect("power status transport failed");
    assert!(st.ok && st.stdout.contains("no_turbo="), "stderr: {}", st.stderr);
    // the draw row depends on this: the root-only energy counter served
    // inline by the daemon (admin gate), no helper spawn per tick
    let en = t2center::ctl::request(
        &t2center::ctl::CtlReq { cmd: "power".into(), args: vec!["energy".into()] },
        std::time::Duration::from_secs(10),
    )
    .expect("power energy transport failed");
    assert!(en.ok && en.stdout.contains("energy_uj="), "reply: {en:?}");
}

/// Invariant: the daemon's staged-payload pre-check is only a filter: the
/// real trust boundary is each staged-file helper opening the payload ONCE
/// through a fd and re-checking owner/regular/size ON that fd (O_NOFOLLOW +
/// fstat + size cap). If a helper ever regresses to path-based reading, a
/// swap between the daemon's lstat and the helper's open would feed root a
/// file nobody vetted. This test pins the gates in the helper sources so
/// such a regression fails here instead of shipping.
#[test]
fn staged_file_helpers_gate_the_opened_fd() {
    for helper in [
        "helpers/t2center-backlight-apply.sh",
        "helpers/t2center-touchbar-apply.sh",
    ] {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(helper),
        )
        .expect("helper source must be readable");
        assert!(
            src.contains("os.O_NOFOLLOW"),
            "{helper}: staged payload must never be opened without O_NOFOLLOW"
        );
        assert!(
            src.contains("os.fstat(fd)"),
            "{helper}: payload checks must run on the opened fd, not the path"
        );
        assert!(
            src.contains("262144"),
            "{helper}: payload size must be capped on the read side too"
        );
    }
}

/// Invariant behind the daemon's timeout kill: the helper is spawned as a
/// process-group leader and the kill targets the negative pgid, so the
/// whole tree dies at the budget. That containment only holds while no
/// helper detaches children from the group. No routed helper daemonizes;
/// this gate fails if one ever starts to.
#[test]
fn helpers_never_detach_from_the_process_group() {
    for helper in [
        "helpers/t2center-power-apply.sh",
        "helpers/t2center-fan-apply.sh",
        "helpers/t2center-backlight-apply.sh",
        "helpers/t2center-touchbar-apply.sh",
        "helpers/t2center-gpu-apply.sh",
    ] {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(helper),
        )
        .expect("helper source must be readable");
        for detach in ["setsid", "nohup", "disown", "systemd-run"] {
            assert!(
                !src.contains(detach),
                "{helper}: {detach} would escape the daemon's group kill"
            );
        }
    }
}

/// The gpu helper speaks exactly <status|repair>: no on/off lever can
/// creep back through the helper while the daemon whitelist and the UI
/// both refuse those verbs (the toggle bricked a real machine when its
/// initramfs rebuild was interrupted, so the surface stays closed).
/// And the repair route must end in the nvme verification: an initrd
/// that builds empty is only caught by checking the finished file.
#[test]
fn gpu_helper_verbs_are_status_and_repair_only() {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("helpers/t2center-gpu-apply.sh"),
    )
    .expect("helper source must be readable");
    let lines: Vec<&str> = src.lines().collect();
    let case_at = lines
        .iter()
        .position(|l| *l == "case \"$ACT\" in")
        .expect("the verb dispatch must exist");
    let case_end = case_at
        + 1
        + lines[case_at + 1..]
            .iter()
            .position(|l| *l == "esac")
            .expect("the verb dispatch must close at column 0");
    let branch_names: Vec<&str> = lines[case_at + 1..case_end]
        .iter()
        .filter_map(|l| {
            let t = l.trim_end();
            // a real branch label is an indent followed by one bare
            // word (or '*') and ')': code that merely ends in ')'
            // (a $(( )) or $() line) is not one
            let indented = t.strip_prefix("  ")?;
            let name = indented.strip_suffix(')')?;
            if name == "*"
                || (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        branch_names,
        vec!["status", "repair", "*"],
        "gpu helper must offer exactly status + repair (+ the refusal default)"
    );
    // the usage line and the helper header must agree with the dispatch
    assert!(
        src.contains("<status|repair>"),
        "the usage contract must name status and repair"
    );
    assert!(
        !src.contains("\"gpu\" ") && !src.lines().any(|l| l.trim_start().starts_with("on)") || l.trim_start().starts_with("off)")),
        "no on/off branch may exist on the gpu route"
    );
    // repair's core: a rebuilt initrd is verified to carry the live
    // root device's storage driver: trusting update-initramfs' exit
    // code alone let a module-free initrd ship and brick the boot chain.
    assert!(
        src.contains("lsinitramfs") && src.contains("nvme"),
        "the repair route lost its per-kernel initrd verification"
    );
    // repair also owns the display routing: this hardware's firmware
    // default puts the panel on the AMD card after every macOS boot,
    // and the panel then pins the dGPU at full power. The repair route
    // must therefore restore the Intel-first gpu-power-prefs: but only
    // behind a CONFIRMED non-Intel read, never on an unreadable efivar.
    assert!(
        src.contains("mux_restore() {") && src.contains("mux_restore || _mrc=$?"),
        "the repair route lost its Intel-first mux restoration"
    );
    let gated = src
        .find("if [ \"$_muxrc\" = 1 ]; then\n      _mrc=0")
        .is_some();
    assert!(
        gated,
        "the mux write must only run when mux_intel confirmed a non-Intel value"
    );
}

/// The mux probe decides every gpu-power-prefs decision in the helper:
/// value byte 1 = Intel-first (rc 0), any other readable value = a
/// confirmed foreign routing (rc 1), nothing readable = proves nothing
/// (rc 2, never act on it). Run the extracted probe against fake
/// efivar files (4-byte attribute header + value) instead of trusting
/// grep on the helper source.
#[test]
fn gpu_helper_mux_probe_classifies_read_value_and_missing() {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("helpers/t2center-gpu-apply.sh"),
    )
    .expect("helper source must be readable");
    let lines: Vec<&str> = src.lines().collect();
    let open = lines
        .iter()
        .position(|l| l.starts_with("mux_intel() {"))
        .expect("mux_intel must exist in the helper");
    let close = open
        + 1
        + lines[open + 1..]
            .iter()
            .position(|l| *l == "}")
            .expect("mux_intel must close at column 0");
    let body = lines[open..=close].join("\n");
    assert!(
        body.contains("gpu-power-prefs-"),
        "extracted mux_intel lost its efivar glob"
    );
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("mux-probe")
        .join("efivars");
    std::fs::create_dir_all(&dir).unwrap();
    let write_var = |name: &str, value: u8| {
        let mut bytes = vec![0x07, 0x00, 0x00, 0x00]; // attribute header
        bytes.extend_from_slice(&[value, 0x00, 0x00, 0x00]); // LE value
        std::fs::write(dir.join(name), bytes).unwrap();
    };
    let probe = |expect: i32| {
        // the probe runs against a fixture dir, not the real efivars
        let body = body.replace(
            "/sys/firmware/efi/efivars/gpu-power-prefs-*",
            &dir.join("gpu-power-prefs-*").to_string_lossy(),
        );
        let canonical = {
            let co = lines
                .iter()
                .position(|l| l.starts_with("mux_canonical() {"))
                .expect("mux_canonical must exist in the helper");
            let cc = co + 1 + lines[co + 1..]
                .iter()
                .position(|l| *l == "}")
                .expect("mux_canonical must close at column 0");
            lines[co..=cc].join("\n")
        };
        let rc = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("{canonical}\n{body}\nmux_intel"))
            .status()
            .expect("bash must run")
            .code()
            .unwrap();
        assert_eq!(rc, expect);
    };
    for f in std::fs::read_dir(&dir).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    probe(2); // no efivar at all: proves nothing
    write_var("gpu-power-prefs-test", 1);
    probe(0); // 01 00 00 00 = Intel-first
    write_var("gpu-power-prefs-test", 7);
    probe(1); // 07 00 00 00 = AMD-first: a confirmed foreign routing
    // a corrupt value with the low byte set but a non-zero upper byte
    // is NOT Intel-first: the whole 4-byte value must match.
    std::fs::write(dir.join("gpu-power-prefs-test"), [0x07, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00]).unwrap();
    probe(1);
    // a corrupt/empty entry must not count as confirmed-anything: it is
    // skipped, and with only that entry present the verdict is unknown
    std::fs::write(dir.join("gpu-power-prefs-test"), []).unwrap();
    probe(2);
}

/// mux_restore must behave, not just exist. Run the extracted function
/// against a fixture efivar tree under a fake root with chattr stubbed
/// (calls logged) and stat stubbed (fake root reads as root-owned), then
/// assert the resulting BYTES: the happy path rewrites the value to 01
/// while keeping the live variable's own attribute header, and leaves a
/// complete undo copy; every unsafe target (symlinked undo copy,
/// group-writable fake root, corrupt efivar, duplicate efivars, a
/// refused write) leaves the efivar byte-identical; and when the
/// read-back cannot confirm Intel-first (here: a doctored od so the
/// probe denies it), the backup is restored AND the variable is pinned
/// immutable again on that failure path too.
#[test]
fn gpu_helper_mux_restore_behaviour_fixtures() {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("helpers/t2center-gpu-apply.sh"),
    )
    .expect("helper source must be readable");
    let lines: Vec<&str> = src.lines().collect();
    let extract = |sig: &str| -> String {
        let open = lines
            .iter()
            .position(|l| l.starts_with(sig))
            .expect(sig);
        let close = open
            + 1
            + lines[open + 1..]
                .iter()
                .position(|l| *l == "}")
                .expect(sig);
        lines[open..=close].join("\n")
    };
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("mux-restore")
        .join("root");
    let glob = "/sys/firmware/efi/efivars/gpu-power-prefs-*";
    let body = {
        let probe = extract("mux_intel() {").replace(glob, &root.join("efivars/gpu-power-prefs-*").to_string_lossy());
        // /root first, then the glob: the fake root's own path contains
        // "/root", so swapping the order would rewrite the inserted path.
        let restore = extract("mux_restore() {")
            .replace("/root", &root.to_string_lossy())
            .replace(glob, &root.join("efivars/gpu-power-prefs-*").to_string_lossy());
        let canonical = extract("mux_canonical() {");
        format!(
            "SB={root}\nset -eu\nchattr() {{ echo \"$*\" >> \"$SB/chattr.log\"; }}\nstat() {{ echo 0; }}\n{probe}\n{canonical}\n{restore}\n",
            root = root.display()
        )
    };
    let efivar = root.join("efivars/gpu-power-prefs-test");
    let bak = root.join("gpu-power-prefs.pre-t2center.bak");
    let log = root.join("chattr.log");
    let amd: [u8; 8] = [0x07, 0, 0, 0, 0x07, 0, 0, 0];
    let intel: [u8; 8] = [0x07, 0, 0, 0, 0x01, 0, 0, 0];
    let fresh = |value: Option<&[u8]>| {
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(root.join("efivars")).unwrap();
        // the fake root must pass the same integrity bar as the real
        // /root, whatever the target tmpdir's inherited mode is
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&log, "").unwrap();
        if let Some(v) = value {
            std::fs::write(&efivar, v).unwrap();
        }
    };
    let run = |tail: &str| -> i32 {
        std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("{body}{tail}"))
            .status()
            .expect("bash must run")
            .code()
            .unwrap()
    };
    let bytes = |p: &std::path::Path| -> Vec<u8> { std::fs::read(p).unwrap_or_default() };

    // happy path: confirmed AMD-first efivar -> Intel-first bytes,
    // the live header preserved, complete undo copy, pin dropped once
    // and re-applied once.
    fresh(Some(&amd));
    assert_eq!(run("mux_restore"), 0);
    assert_eq!(bytes(&efivar), intel, "the mux write must land value 01");
    assert_eq!(bytes(&bak), amd, "the undo copy must hold the raw old bytes");
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.contains("-i") && !l.contains("+i\n+i"), "pin dropped and re-applied exactly once: {l}");

    // hostile header bytes (0xFF 0x80 0x0F 0x01): the copy path feeds
    // them through od's fixed-width octal tokens, so the write must
    // reproduce them verbatim and keep value 01, not mangle them into
    // garbage and not fall back to the default header.
    fresh(Some(&[0xFF, 0x80, 0x0F, 0x01, 0x07, 0, 0, 0]));
    assert_eq!(run("mux_restore"), 0);
    assert_eq!(
        bytes(&efivar),
        vec![0xFF, 0x80, 0x0F, 0x01, 0x01, 0, 0, 0],
        "a hostile header must round-trip byte-for-byte"
    );

    // a pre-planted symlink as the undo copy: refuse without touching the efivar
    fresh(Some(&amd));
    std::fs::write(root.join("sentinel"), b"do-not-write-through").unwrap();
    std::os::unix::fs::symlink(root.join("sentinel"), &bak).unwrap();
    assert_eq!(run("mux_restore"), 2);
    assert_eq!(bytes(&efivar), amd, "symlinked backup must abort before any write");
    assert_eq!(&bytes(&root.join("sentinel")), b"do-not-write-through");

    // an unsafe (group/world-writable) root: refuse before staging anything
    fresh(Some(&amd));
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(run("mux_restore"), 2);
    assert_eq!(bytes(&efivar), amd, "writable root must abort before any write");
    assert!(!bak.exists(), "nothing may be staged into an unsafe root");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();

    // corrupt efivar (zero bytes): the header read finds no tokens and
    // the write never happens
    fresh(Some(&[]));
    assert_eq!(run("mux_restore"), 2);
    assert!(!bak.exists(), "a truncated source must never become the undo copy");

    // a short 5-byte attribute: not the known 8-byte shape: the whole
    // operation is refused before the variable is ever unlocked.
    fresh(Some(&[0x07, 0, 0, 0, 0x07]));
    assert_eq!(run("mux_restore"), 2);
    assert_eq!(bytes(&efivar), vec![0x07, 0, 0, 0, 0x07], "a short attribute must not be rewritten");
    assert!(!bak.exists(), "a short attribute must not become the undo copy");
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(!l.contains("-i"), "shape refusal must not unlock the variable: {l}");

    // a 12-byte foreign-format attribute: the exact-size gate refuses
    // it instead of letting the 8-byte write silently truncate it.
    let long_attr: Vec<u8> = vec![0x07, 0, 0, 0, 0x07, 0, 0, 0, 0, 0, 0, 0];
    fresh(Some(&long_attr));
    assert_eq!(run("mux_restore"), 2);
    assert_eq!(bytes(&efivar), long_attr, "a foreign-size attribute must not be rewritten");
    assert!(!bak.exists(), "a foreign-size attribute must not become the undo copy");

    // two gpu-power-prefs entries: no basis to act at all
    fresh(Some(&amd));
    std::fs::write(root.join("efivars/gpu-power-prefs-other"), amd).unwrap();
    assert_eq!(run("mux_restore"), 2);
    assert_eq!(bytes(&efivar), amd);
    assert!(!bak.exists());

    // efivarfs refuses the write (read-only file): the variable must be
    // pinned immutable again on this path too, and the full-byte
    // comparison against the backup must CONFIRM the value unchanged:
    // no boot-check note for a provably clean refusal.
    fresh(Some(&amd));
    std::fs::set_permissions(&efivar, std::fs::Permissions::from_mode(0o444)).unwrap();
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body}mux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(bytes(&efivar), amd);
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.contains("+i"), "a refused write must still re-pin the variable: {l}");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !err.contains("changed although the write was refused"),
        "a byte-identical refused write must not demand a boot check: {err}"
    );
    assert!(
        !err.contains("could not be read after the refused write"),
        "a readable refused write must not claim an unreadable value: {err}"
    );

    // refused write whose read-back differs from this run's pre-write
    // bytes (the 3rd non-j od call: the post-write read: reports a
    // different value): the boot check must be demanded right here.
    fresh(Some(&amd));
    std::fs::set_permissions(&efivar, std::fs::Permissions::from_mode(0o444)).unwrap();
    let body_changed = body.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "od() { case \"$*\" in *-j*) /usr/bin/od \"$@\" ;; *efivars*) n=$(cat \"$SB/odn\" 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > \"$SB/odn\"; if [ \"$n\" -ge 3 ]; then echo \" 7 0 0 0 9 0 0 0\"; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }\nchattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
    );
    assert_ne!(body_changed, body, "the changed-readback variant must actually modify the stub");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_changed}mux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("changed although the write was refused"),
        "a refused write with a changed value must demand a boot check: {err}"
    );

    // refused write whose read-back is unreadable: an honest
    // could-not-be-read note, NOT the mislabelled "changed" claim.
    fresh(Some(&amd));
    std::fs::set_permissions(&efivar, std::fs::Permissions::from_mode(0o444)).unwrap();
    let body_unreadable = body.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "od() { case \"$*\" in *-j*) /usr/bin/od \"$@\" ;; *efivars*) n=$(cat \"$SB/odn\" 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > \"$SB/odn\"; if [ \"$n\" -ge 3 ]; then printf ''; return 1; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }\nchattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
    );
    assert_ne!(body_unreadable, body, "the unreadable-readback variant must actually modify the stub");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_unreadable}mux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("could not be read after the refused write"),
        "an unreadable post-refusal value needs its own note: {err}"
    );
    assert!(
        !err.contains("changed although the write was refused"),
        "an unreadable value must not be mislabelled as changed: {err}"
    );
    // the PRE-write read (2nd non-j od call) fails while the variable
    // is fully writable: the before/after verification has no baseline,
    // so NOTHING may be written: the run aborts before the write with
    // its own note and re-pins on the way out.
    fresh(Some(&amd));
    let body_preunreadable = body.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "od() { case \"$*\" in *-j*) /usr/bin/od \"$@\" ;; *efivars*) n=$(cat \"$SB/odn\" 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > \"$SB/odn\"; if [ \"$n\" -eq 2 ]; then printf ''; return 1; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }\nchattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
    );
    assert_ne!(body_preunreadable, body, "the unreadable-pre-read variant must actually modify the stub");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_preunreadable}mux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        bytes(&efivar),
        amd,
        "an unreadable pre-write baseline must stop the write entirely"
    );
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("could not be read before writing, no write was attempted"),
        "an aborted pre-read must say no write was attempted: {err}"
    );
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.contains("+i"), "the abort must re-pin the variable: {l}");

    // the same pre-read abort with a FAILING re-pin: the operator must
    // hear the pin failure exactly once, and the EXIT guard must retry
    // the pin on the way out (repin.log counts attempts).
    fresh(Some(&amd));
    let guard_def_pre = format!("{}\n", extract("mux_repin_guard() {"));
    let body_pre_fail = body_preunreadable.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "chattr() { case \"$1\" in +i) echo \"attempt\" >> \"$SB/repin.log\"; echo \"chattr: Operation not permitted\" >&2; return 1;; *) echo \"$*\" >> \"$SB/chattr.log\";; esac; }",
    );
    assert_ne!(body_pre_fail, body_preunreadable, "the failing-repin abort variant must modify the stub");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_pre_fail}{guard_def_pre}trap 'mux_repin_guard' EXIT\nmux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        err.matches("left the variable UNPINNED").count(),
        1,
        "the abort-path pin failure must be stated exactly once: {err}"
    );
    assert!(
        !err.contains("abnormal exit"),
        "the guard must not add a second voice for the same failure: {err}"
    );
    let attempts = std::fs::read_to_string(root.join("repin.log")).unwrap_or_default();
    assert_eq!(
        attempts.matches("attempt").count(),
        2,
        "the EXIT guard must retry the failed abort-path pin: {attempts}"
    );

    // same abort shape but the EXIT guard's retry SUCCEEDS (first +i
    // fails, second passes): the window must close silently: exactly
    // one stated pin failure, no guard voice, both attempts logged.
    fresh(Some(&amd));
    let body_pre_retry_ok = body_preunreadable.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "chattr() { case \"$1\" in +i) echo \"attempt\" >> \"$SB/repin.log\"; if [ \"$(wc -l < \"$SB/repin.log\" 2>/dev/null || echo 1)\" -ge 2 ]; then echo \"$*\" >> \"$SB/chattr.log\"; else echo \"chattr: transient failure\" >&2; return 1; fi;; *) echo \"$*\" >> \"$SB/chattr.log\";; esac; }",
    );
    assert_ne!(body_pre_retry_ok, body_preunreadable, "the retry-succeeds variant must modify the stub");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_pre_retry_ok}{guard_def_pre}trap 'mux_repin_guard' EXIT\nmux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        err.matches("left the variable UNPINNED").count(),
        1,
        "the failed first pin must be stated exactly once: {err}"
    );
    assert!(
        !err.contains("abnormal exit"),
        "a guard retry that succeeds must stay silent: {err}"
    );
    let l = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        l.matches("+i").count(),
        1,
        "exactly the retry's successful pin may pass through chattr: {l}"
    );
    let attempts = std::fs::read_to_string(root.join("repin.log")).unwrap_or_default();
    assert_eq!(
        attempts.matches("attempt").count(),
        2,
        "both the failed first pin and the successful retry must be attempted: {attempts}"
    );

    // the unlock itself fails (chattr -i refused): the attribute never
    // came off, the window must close on the spot: the EXIT guard may
    // not fire for a state this run never opened.
    fresh(Some(&amd));
    let body_nolock = body.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "chattr() { case \"$1\" in -i) echo \"chattr: Operation not permitted\" >&2; return 1;; *) echo \"$*\" >> \"$SB/chattr.log\";; esac; }\nlsattr() { echo \"----i---------e------- ${2:-$1}\"; }",
    );
    assert_ne!(body_nolock, body, "the failing-unlock variant must modify the stub");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_nolock}{guard_def_pre}trap 'mux_repin_guard' EXIT\nmux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("cannot unlock the gpu-power-prefs efivar"),
        "a failed unlock must say so: {err}"
    );
    assert!(
        !err.contains("abnormal exit"),
        "the guard must not fire when the attribute never came off: {err}"
    );
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(
        !l.contains("+i"),
        "no re-pin may run for an unlock that never succeeded: {l}"
    );

    // the same failed unlock but lsattr reports the attribute OFF (the
    // pin came off behind the failing chattr): the window must stay
    // open and the EXIT guard must re-pin.
    fresh(Some(&amd));
    let body_nolock_loose = body.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "chattr() { case \"$1\" in -i) echo \"chattr: Operation not permitted\" >&2; return 1;; *) echo \"$*\" >> \"$SB/chattr.log\";; esac; }\nlsattr() { echo \"--------------e------- ${2:-$1}\"; }",
    );
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_nolock_loose}{guard_def_pre}trap 'mux_repin_guard' EXIT\nmux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(2));
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(
        l.contains("+i"),
        "the guard must retry the pin when lsattr denies immutability: {l}"
    );

    // one canonical definition, no drifted copies: the octal constant
    // pipeline may appear exactly once in the whole helper.
    assert_eq!(
        src.matches("printf '\\001\\000\\000\\000' | od").count(),
        1,
        "the canonical Intel-first constant must be defined exactly once"
    );

    // a transient read-back failure right after a GOOD write: the
    // first od -j read denies the value, the retry read sees it landed.
    // The undo is destructive (AMD backup back onto firmware), so a
    // single transient denial must NOT roll back a landed Intel value.
    fresh(Some(&amd));
    let body_hiccup = body.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }\nod() { case \"$*\" in *-j*) if [ ! -e \"$SB/hiccup\" ]; then touch \"$SB/hiccup\"; echo \" 9 9\"; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }",
    );
    assert_ne!(body_hiccup, body, "the transient-readback variant must modify the stub");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_hiccup}mux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        bytes(&efivar),
        intel,
        "a transient read-back denial must not undo the landed Intel value"
    );
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !err.contains("did not survive the read-back"),
        "the retry must settle the verdict before any undo: {err}"
    );

    // od unreadable from the start: the header cannot be read, so the
    // variable is never unlocked and no header is ever invented for it.
    fresh(Some(&amd));
    assert_eq!(
        run("od() { printf '  9 9\\n'; }\nmux_restore"),
        2,
        "an unreadable header must abort before any mutation"
    );
    assert_eq!(bytes(&efivar), amd, "unreadable header must leave the efivar untouched");
    assert!(!bak.exists(), "unreadable header must not stage a backup");
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.is_empty(), "unreadable header must never reach chattr: {l}");

    // od works for the header but garbles payload reads (-j probes):
    // the write lands, the read-back denies it, the old bytes are
    // restored AND re-pinned, rc 2.
    fresh(Some(&amd));
    assert_eq!(
        run("od() { case \"$*\" in *-j*) printf '  9 9\\n' ;; *) /usr/bin/od \"$@\" ;; esac; }\nmux_restore"),
        2,
        "a denied read-back must undo and report failure"
    );
    assert_eq!(bytes(&efivar), amd, "a failed read-back must restore the backup");
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.contains("+i"), "the undo path must not leave the variable unpinned: {l}");

    // SIGTERM while the helper is parked between write and read-back
    // (here: a slow od probe): the handler must re-pin the variable
    // and exit 143, not die silently with the firmware unlocked. The
    // value written before the signal stays: it is the target value,
    // and the next repair run verifies it idempotently.
    // The od stub marks the park BEFORE sleeping so the signal is only
    // delivered once the helper is demonstrably inside the read-back
    // probe, not in the microsecond window between write and park.
    fresh(Some(&amd));
    let parked = root.join("parked");
    let child = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{body}od() {{ case \"$*\" in *-j*) if [ ! -e \"$SB/parked\" ]; then touch \"$SB/parked\"; sleep 5; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }}\nmux_restore"
        ))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("bash must run");
    let written = std::time::Instant::now();
    while !parked.exists() && written.elapsed() < std::time::Duration::from_secs(4) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(parked.exists(), "the helper must reach the read-back probe");
    assert_eq!(bytes(&efivar), intel, "the write must land before the probe stalls");
    std::process::Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("kill must run");
    let out = child.wait_with_output().expect("child must be waitable");
    assert_eq!(out.status.code(), Some(143), "the TERM handler must exit with 128+15");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("switches over at the next reboot"),
        "a signalled run whose write already landed must still say a reboot is required: {err}"
    );
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.contains("+i"), "a signalled helper must not leave the variable unpinned: {l}");

    // the re-pin itself failing inside the signal handler: the operator
    // must get the explicit 'could not be re-pinned' warning: this is
    // the message that says a firmware variable is live-unpinned.
    fresh(Some(&amd));
    let body_fail = body.replace(
        "chattr() { echo \"$*\" >> \"$SB/chattr.log\"; }",
        "chattr() { case \"$1\" in +i) echo \"attempt\" >> \"$SB/repin.log\"; echo \"chattr: Operation not permitted\" >&2; return 1;; *) echo \"$*\" >> \"$SB/chattr.log\";; esac; }",
    );
    assert_ne!(body_fail, body, "the failing-chattr variant must actually modify the stub");
    // the repair branch wires mux_repin_guard as the EXIT guard; the
    // fixture needs the same function present to model that wiring.
    let guard_def = format!("{}\n", extract("mux_repin_guard() {"));
    let parked2 = root.join("parked");
    let child = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{body_fail}{guard_def}od() {{ case \"$*\" in *-j*) if [ ! -e \"$SB/parked\" ]; then touch \"$SB/parked\"; sleep 5; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }}\ntrap 'mux_repin_guard' EXIT\nmux_restore"
        ))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("bash must run");
    let written = std::time::Instant::now();
    while !parked2.exists() && written.elapsed() < std::time::Duration::from_secs(4) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(parked2.exists(), "the helper must reach the probe with failing chattr");
    std::process::Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("kill must run");
    let out = child.wait_with_output().expect("child must be waitable");
    assert_eq!(out.status.code(), Some(143));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        err.matches("could not be re-pinned after a signal").count(),
        1,
        "a failing re-pin in the handler must warn exactly once: {err}"
    );
    assert!(
        !err.contains("abnormal exit"),
        "the guard must not add a second voice for the same pin failure: {err}"
    );
    // the window flag tracks the PHYSICAL pin state: the handler's
    // re-pin failed, so the repair route's EXIT guard must attempt the
    // pin a second time on the way out (repin.log counts attempts).
    let attempts = std::fs::read_to_string(root.join("repin.log")).unwrap_or_default();
    assert_eq!(
        attempts.matches("attempt").count(),
        2,
        "a failed handler re-pin must leave the window open for the EXIT guard: {attempts}"
    );

    // a different signal (USR1) hits the same handler: every catchable
    // signal is armed, not just the three the daemon would ever send.
    fresh(Some(&amd));
    let parked3 = root.join("parked");
    let child = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{body}od() {{ case \"$*\" in *-j*) if [ ! -e \"$SB/parked\" ]; then touch \"$SB/parked\"; sleep 5; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }}\nmux_restore"
        ))
        .spawn()
        .expect("bash must run");
    let written = std::time::Instant::now();
    while !parked3.exists() && written.elapsed() < std::time::Duration::from_secs(4) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(parked3.exists());
    std::process::Command::new("kill")
        .arg("-USR1")
        .arg(child.id().to_string())
        .status()
        .expect("kill must run");
    let out = child.wait_with_output().expect("child must be waitable");
    assert_eq!(out.status.code(), Some(138), "USR1 must exit with 128+10");
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.contains("+i"), "USR1 must re-pin as well: {l}");

    // success path whose final re-pin fails: this is a completed repair,
    // not an abnormal exit: the operator must hear about the pin
    // failure exactly ONCE, and the EXIT guard must retry the pin yet
    // stay silent.
    fresh(Some(&amd));
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("{body_fail}{guard_def}trap 'mux_repin_guard' EXIT\nmux_restore"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("bash must run");
    assert_eq!(out.status.code(), Some(0), "a written mux with a failed pin still repairs");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        err.matches("could not be pinned immutable again").count(),
        1,
        "the pin failure must be stated exactly once: {err}"
    );
    assert!(
        !err.contains("abnormal exit"),
        "a completed repair must not be mislabelled an abnormal exit: {err}"
    );
    let attempts = std::fs::read_to_string(root.join("repin.log")).unwrap_or_default();
    assert_eq!(
        attempts.matches("attempt").count(),
        2,
        "the EXIT guard must still retry the pin after the stated failure: {attempts}"
    );

    // a signal whose handler ALSO cannot read the routing byte (od -j
    // fails there too): the operator must still be told the write may
    // have landed: a silent boot-file change is not acceptable.
    fresh(Some(&amd));
    let parked4 = root.join("parked");
    let child = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{body}od() {{ case \"$*\" in *-j*) if [ ! -e \"$SB/parked\" ]; then touch \"$SB/parked\"; sleep 5; else printf ''; return 1; fi ;; *) /usr/bin/od \"$@\" ;; esac; }}\nmux_restore"
        ))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("bash must run");
    let written = std::time::Instant::now();
    while !parked4.exists() && written.elapsed() < std::time::Duration::from_secs(4) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(parked4.exists());
    std::process::Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("kill must run");
    let out = child.wait_with_output().expect("child must be waitable");
    assert_eq!(out.status.code(), Some(143));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("could not be read whether the Intel-first mux write landed"),
        "an unreadable routing byte at signal time must warn about the unknown state: {err}"
    );

    // a signal arriving while the READ-BACK probe is parked, with the
    // efivar meanwhile readable as a NON-Intel value (simulated by the
    // test overwriting it during the park): the handler must state
    // that this run did NOT switch the routing, no silent verdict gap.
    fresh(Some(&amd));
    let parked5 = root.join("parked");
    let child = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{body}od() {{ case \"$*\" in *-j*) if [ ! -e \"$SB/parked\" ]; then touch \"$SB/parked\"; sleep 5; else /usr/bin/od \"$@\"; fi ;; *) /usr/bin/od \"$@\" ;; esac; }}\nmux_restore"
        ))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("bash must run");
    let written = std::time::Instant::now();
    while !parked5.exists() && written.elapsed() < std::time::Duration::from_secs(4) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(parked5.exists());
    std::fs::write(&efivar, amd).unwrap(); // routing reverted behind the helper
    std::process::Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("kill must run");
    let out = child.wait_with_output().expect("child must be waitable");
    assert_eq!(out.status.code(), Some(143));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("does not read as Intel-first after an interrupted write"),
        "a readable non-Intel value with a write in flight must demand a boot check: {err}"
    );

    // a signal BEFORE any write was started (park inside the chattr
    // unlock itself) plus a failing od: the unknown-landing note must
    // stay silent: nothing was in flight, so no boot check to demand.
    fresh(Some(&amd));
    let child = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{body}chattr() {{ case \"$1\" in -i) touch \"$SB/parked\"; sleep 5;; esac; echo \"$*\" >> \"$SB/chattr.log\"; }}\nod() {{ case \"$*\" in *-j*) return 1;; *) /usr/bin/od \"$@\" ;; esac; }}\nmux_restore"
        ))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("bash must run");
    let written = std::time::Instant::now();
    while !root.join("parked").exists() && written.elapsed() < std::time::Duration::from_secs(4) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(root.join("parked").exists(), "the helper must park in the unlock");
    std::process::Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("kill must run");
    let out = child.wait_with_output().expect("child must be waitable");
    assert_eq!(out.status.code(), Some(143));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !err.contains("could not be read whether"),
        "no write was in flight: the unknown-landing note must not fire: {err}"
    );

    // structural pins for the handler shape: the traps stay ARMED while
    // the window is open (a shell killed by an uncaught signal never
    // runs its EXIT trap, which would skip the guard's retry), re-entry
    // is fenced by the busy flag, and the single disarm comes after the
    // pin.
    let mk = extract("  _mkill() {");
    // the body ends at the handler's own closing brace (one indent level)
    let mk = mk.split("\n  }\n").next().unwrap_or(&mk).to_string();
    assert!(
        mk.contains("exit \"$1\""),
        "_mkill body extraction must reach the handler's exit: {mk}"
    );
    assert_eq!(
        mk.matches("trap - HUP").count(),
        1,
        "_mkill must carry exactly one trap disarm: {mk}"
    );
    let disarm = mk.find("trap - HUP").expect("the handler must disarm its traps");
    let pin = mk.find("chattr +i").expect("the handler must re-pin");
    assert!(
        pin < disarm,
        "_mkill must keep the traps armed while the window is open and disarm only before exiting: {mk}"
    );
    assert!(
        mk.contains("_mkbusy"),
        "_mkill must fence re-entry with the busy flag, not by disarming: {mk}"
    );

    // the window flag must open BEFORE the unlock command: any signal
    // landing right after chattr -i succeeded still finds the guard
    // armed when the handler's re-pin fails.
    let mr = extract("mux_restore() {");
    let open_at = mr.find("_mux_open=1").expect("mux_restore must open the window flag");
    let unlock_at = mr
        .find("chattr -i \"$_mf\"")
        .expect("mux_restore must unlock the variable");
    assert!(
        open_at < unlock_at,
        "the window flag must be set before the unlock attempt: {mr}"
    );

    // set -e abort inside the unlock window (no signal at all): the
    // repair route's EXIT guard must still re-pin. Simulated exactly as
    // the repair branch wires it: guard on EXIT, window flag open.
    fresh(Some(&amd));
    let guard = extract("mux_repin_guard() {")
        .replace("\"$_muxfile\"", &format!("\"{}\"", efivar.to_string_lossy()));
    let g = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "SB={root}\nchattr() {{ echo \"$*\" >> \"$SB/chattr.log\"; }}\n{guard}\n_mux_open=1\n_muxfile=\"{efivar}\"\ntrap 'mux_repin_guard' EXIT\nset -eu\nfalse\n",
            root = root.display(),
            efivar = efivar.to_string_lossy()
        ))
        .status()
        .expect("bash must run");
    assert!(!g.success(), "the simulated abort must end non-zero");
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.contains("+i"), "a set -e abort must not leave the variable unpinned: {l}");
    // and the guard is inert when the window never opened
    std::fs::write(&log, "").unwrap();
    let g = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "SB={root}\nchattr() {{ echo \"$*\" >> \"$SB/chattr.log\"; }}\n{guard}\ntrap 'mux_repin_guard' EXIT\nexit 3\n",
            root = root.display()
        ))
        .status()
        .expect("bash must run");
    assert_eq!(g.code(), Some(3));
    let l = std::fs::read_to_string(&log).unwrap();
    assert!(l.is_empty(), "the guard must no-op outside the unlock window: {l}");
}

/// The in-helper staged-payload gate, driven as behavior instead of
/// grepped for strings: the real python block is extracted verbatim
/// from each helper at test time and executed against the swap shapes
/// the TOCTOU discussion is about. The open-stage rejections must come
/// from the open stage: a control payload (regular, owned, small) gets
/// past the open gate and fails later on CONTENT, with a stderr that
/// does not mention "open:". A symlink must die ELOOP, a FIFO must die
/// on the regular-file check on the opened fd, and an oversized file
/// must die on the size cap before any parsing.
#[test]
fn staged_open_gate_rejects_swaps_as_behavior() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("staged-gate");
    std::fs::create_dir_all(&dir).unwrap();
    // invoking uid straight from the kernel view, no libc in test scope
    let uid = std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find(|l| l.starts_with("Uid:"))
        .and_then(|l| l.split_whitespace().nth(1).map(str::to_owned))
        .expect("Uid line in /proc/self/status");

    for (helper, marker) in [
        ("helpers/t2center-backlight-apply.sh", "JSONCHK"),
        ("helpers/t2center-touchbar-apply.sh", "TOMCHK"),
    ] {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(helper),
        )
        .expect("helper source must be readable");
        // extract the heredoc: from the line ending in <<'<marker>' up to
        // (not including) the bare <marker> terminator
        let lines: Vec<&str> = src.lines().collect();
        // the opener line continues with the || fallback after the
        // heredoc marker, so match on containment, not line end
        let open_line = lines
            .iter()
            .position(|l| l.contains(&format!("<<'{marker}'")))
            .unwrap_or_else(|| panic!("{helper}: heredoc <<'{marker}' not found"));
        let close_line = open_line
            + 1
            + lines[open_line + 1..]
                .iter()
                .position(|l| *l == marker)
                .unwrap_or_else(|| panic!("{helper}: heredoc terminator {marker} not found"));
        let payload = lines[open_line + 1..close_line].join("\n");
        let gate = dir.join(format!("{marker}.py"));
        std::fs::write(&gate, &payload).unwrap();

        let run = |src_file: &std::path::Path| {
            let out = std::process::Command::new("python3")
                .arg("-I")
                .arg(&gate)
                .arg(dir.join(format!("{marker}-out")))
                .arg(src_file)
                .arg(&uid)
                .output()
                .expect("python3 gate must run");
            (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
        };

        // control: regular, owned, small, content garbage -> the open
        // gate PASSES (no "open:" in stderr); failure comes later
        let good = dir.join(format!("{marker}-good"));
        std::fs::write(&good, b"not a valid payload").unwrap();
        let (code, err) = run(&good);
        assert_ne!(code, Some(0), "{helper}: garbage payload must not pass");
        assert!(
            !err.contains("open:"),
            "{helper}: control payload must pass the OPEN gate, got: {err}"
        );

        // symlink at the payload path -> ELOOP on open, never followed
        let link = dir.join(format!("{marker}-link"));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&good, &link).unwrap();
        let (code, err) = run(&link);
        assert_ne!(code, Some(0), "{helper}: symlink payload must be refused");
        assert!(
            err.contains("open:"),
            "{helper}: symlink must die AT THE OPEN, got: {err}"
        );

        // FIFO -> open returns (O_NONBLOCK) but the OPENED INODE is not
        // a regular file: refused on fstat, never read
        let fifo = dir.join(format!("{marker}-fifo"));
        let _ = std::fs::remove_file(&fifo);
        let mk = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .output()
            .expect("mkfifo must run");
        assert!(mk.status.success(), "mkfifo failed: {mk:?}");
        let (code, err) = run(&fifo);
        let _ = std::fs::remove_file(&fifo);
        assert_ne!(code, Some(0), "{helper}: FIFO payload must be refused");
        assert!(
            err.contains("open:"),
            "{helper}: FIFO must die on the opened-fd checks, got: {err}"
        );

        // oversized regular file -> size cap fires before parsing
        let big = dir.join(format!("{marker}-big"));
        std::fs::write(&big, vec![b'x'; 300_000]).unwrap();
        let (code, err) = run(&big);
        assert_ne!(code, Some(0), "{helper}: oversized payload must be refused");
        assert!(
            err.contains("open:") && err.contains("too large"),
            "{helper}: size cap must fire on the read side, got: {err}"
        );
    }
}

/// A peer that dribbles bytes with fresh gaps under the per-read timeout
/// must NOT pin the framing loop forever: the total window bounds the
/// whole request line. This is the slot-exhaustion DoS a plain
/// SO_RCVTIMEO cannot catch (it re-arms on every byte).
#[test]
fn dribbling_peer_hits_the_total_framing_window() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("framing");
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("f.sock");
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();
    // window 200 ms (per-read 40 ms) via the dev hook, armed before the
    // handler thread starts
    std::env::set_var("T2CENTER_TEST_ENABLE", "1");
    std::env::set_var("T2CENTER_TEST_FRAMING_MS", "200");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            t2center::ctld::handle_conn(stream);
        }
    });

    let started = std::time::Instant::now();
    let mut c = UnixStream::connect(&sock).unwrap();
    // byte gaps of 10 ms: below every per-read bound, but no newline.
    // EPIPE mid-dribble is fine: it proves the server closed on its own
    // total deadline: then the reply is what matters, not the writes.
    for b in b"{\"cmd\":\"ping\"" {
        if c.write_all(&[*b]).is_err() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut buf = [0u8; 4096];
    let n = match std::io::Read::read(&mut c, &mut buf) {
        Ok(n) => n,
        // the server answered and closed before the last dribble byte
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => 0,
        Err(e) => panic!("read failed: {e}"),
    };
    let reply = String::from_utf8_lossy(&buf[..n]).to_string();
    let took = started.elapsed();
    // the total window must answer actively, not just drop the socket
    assert!(reply.contains("reject[8]"), "reply was: {reply} (n={n})");
    assert!(took < std::time::Duration::from_secs(5), "window not enforced: {took:?}");
}

/// The LINE_CAP contract covers the COMPLETE line, newline included.
/// A line that crosses the cap inside a single read chunk must still
/// reject with reject[6]: the top-of-loop guard between reads alone
/// would let one big chunk reach the executor past the cap.
#[test]
fn oversized_line_in_one_chunk_hits_the_cap() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("linecap");
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("cap.sock");
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            t2center::ctld::handle_conn(stream);
        }
    });
    let mut c = UnixStream::connect(&sock).unwrap();
    // one write: pad past the cap, terminated, never reaches exec
    let mut line = b"{\"cmd\":\"ping\",\"pad\":\"".to_vec();
    line.resize(t2center::ctld::LINE_CAP as usize + 10, b'x');
    line.extend_from_slice(b"\"}\n");
    c.write_all(&line).unwrap();
    let mut buf = [0u8; 4096];
    let n = std::io::Read::read(&mut c, &mut buf).unwrap_or(0);
    let reply = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(reply.contains("reject[6]"), "reply was: {reply}");
}

/// The grub preamble probe decides whether a boot config looks intact;
/// run it as behavior against the shapes real grub.cfgs carry, not by
/// grepping the helper for regexes. The stock Ubuntu 00_header template
/// emits `set default=`/`set timeout=` INSIDE if/fi blocks: a probe
/// anchored at column 0 called every intact Ubuntu config damaged:
/// status reported grub_recovery_pending forever and the on-route
/// post-write verify would have rolled a successful regeneration back
/// to the pre-run snapshot. The function is extracted verbatim from
/// the helper at test time so the helper's actual probe is under test.
#[test]
fn grub_preamble_probe_accepts_indented_ubuntu_defaults() {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("helpers/t2center-gpu-apply.sh"),
    )
    .expect("helper source must be readable");
    // extract grub_preamble_ok() { ... } up to the column-0 closing brace
    let lines: Vec<&str> = src.lines().collect();
    let open = lines
        .iter()
        .position(|l| l.starts_with("grub_preamble_ok() {"))
        .expect("grub_preamble_ok must exist in the helper");
    let close = open
        + 1
        + lines[open + 1..]
            .iter()
            .position(|l| *l == "}")
            .expect("grub_preamble_ok must close at column 0");
    let body = lines[open..=close].join("\n");
    // the slice must actually contain the probe: if a future nested
    // column-0 brace cuts it early, fail HERE with a named message
    // instead of testing a comment-only function whose every case
    // would hinge on luck.
    assert!(body.contains("grep -qE"), "extracted grub_preamble_ok lost its grep probe");

    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("grub-preamble");
    std::fs::create_dir_all(&dir).unwrap();
    let probe = |name: &str, content: &str| -> bool {
        let f = dir.join(name);
        std::fs::write(&f, content).unwrap();
        // probe runs in a fresh bash: the extracted function only
        std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("{body}\ngrub_preamble_ok \"$1\"", ))
            .arg("probe")
            .arg(&f)
            .status()
            .expect("bash must run")
            .success()
    };
    // the Ubuntu 00_header shape: defaults live inside if/fi, indented
    // (a real config also carries entries: the probe is
    // self-contained and rejects entry-less input regardless)
    assert!(
        probe("ubuntu.cfg", "if [ \"${next_entry}\" ] ; then\n   set default=\"${next_entry}\"\nelse\n   set default=\"0\"\nfi\n   set timeout=0\nmenuentry \"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n"),
        "indented defaults (stock Ubuntu) must count as an intact preamble"
    );
    // a hand-written or upstream config may keep them at column 0
    assert!(
        probe("plain.cfg", "set default=0\nset timeout=5\nmenuentry \"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n"),
        "column-0 defaults must still count"
    );
    // the truncated header this probe exists for: entries present,
    // defaults stanza gone
    assert!(
        !probe("no-defaults.cfg", "# generated\nmenuentry \"x\" {\n linux /vmlinuz\n}\n"),
        "a config without any defaults line must fail the probe"
    );
    // grub-mkconfig writes both defaults lines from the same header
    // section: a config that lost ONE of them is a partial header
    assert!(
        !probe("half-defaults.cfg", "   set default=\"0\"\nmenuentry \"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n"),
        "a config missing the timeout line must fail the probe"
    );
    assert!(
        !probe("timeout-only.cfg", "   set timeout=5\nmenuentry \"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n"),
        "a config missing the default line must fail the probe"
    );
    // a header truncated right after the first entry keeps the
    // defaults lines that later fallback stanzas emit: the probe
    // only looks at the region before the first entry, so this must
    // fail even though both defaults lines are present further down
    assert!(
        !probe("tail-defaults.cfg", "# header truncated\nmenuentry \"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n   set default=\"0\"\n   set timeout=5\n"),
        "defaults lines only AFTER the first entry must not pass a preamble probe"
    );
    // the same damage with NO comment before the entry: the first
    // line opens a menu entry, the header is gone entirely: an
    // empty preamble region is a failure, never a whole-file re-read
    assert!(
        !probe("first-line-entry.cfg", "menuentry \"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n   set default=\"0\"\n   set timeout=5\n"),
        "a config whose first line is a menu entry has no preamble and must fail the probe"
    );
    // entry delimiter is whitespace, not a literal space, matching
    // the sanity walk: a tab-separated entry still bounds the region
    assert!(
        probe("tab-entry.cfg", "   set default=\"0\"\n   set timeout=5\nmenuentry\t\"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n"),
        "a tab after menuentry must still bound the preamble region"
    );
    assert!(
        !probe("tab-entry-tail.cfg", "menuentry\t\"x\" {\n linux /vmlinuz\n initrd /initrd\n}\n   set default=\"0\"\n   set timeout=5\n"),
        "a tab-separated first entry must fail the probe too"
    );
    // a header truncated right BEFORE the first entry: no entry line
    // exists anywhere, so the region would silently be the whole
    // file: the probe must reject entry-less input on its own, not
    // by trusting the caller to run the sanity walk first
    assert!(
        !probe("header-only.cfg", "# generated header\n   set default=\"0\"\n   set timeout=5\nif [ \"${next_entry}\" ] ; then\nfi\n"),
        "a config with defaults but no menu entry at all must fail the probe"
    );
    // the empty-input edges: no bytes, and whitespace-only content
    assert!(!probe("empty.cfg", ""), "an empty config must fail the probe");
    assert!(
        !probe("blank.cfg", "\n\n   \n"),
        "a whitespace-only config must fail the probe"
    );
}
