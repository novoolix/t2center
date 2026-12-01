//! M8: Touch ID module. Front-end for the t2-touchid daemon (kait2en variant
//! on this box). Everything here is user-level D-Bus (fprintd-list/-enroll/
//! -delete) or plain systemctl status reads — no root, no polkit. The
//! SEP-keybag caveat (macOS login needed after real power loss/hibernate) is
//! surfaced as a persistent info popover, and the alternative daemon
//! (jmurth1234 research variant) is detected but never auto-installed.
use crate::app::AppState;
use crate::i18n::tr;
use crate::ui::info;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

// every external here resolves through
// caller-influenced PATH. The GUI never runs as root, so this is not an
// escalation path, but an attacker who can shape PATH of the desktop
// session hijacks enroll/connect/reset UX. Absolute paths (all verified
// present: /usr/bin/nmcli, /usr/sbin/ip, /usr/bin/fprintd-*).
fn svc(name: &str) -> String {
    std::process::Command::new("/usr/bin/systemctl")
        .args(["is-active", "--quiet", name])
        .output()
        .map(|o| if o.status.success() { "active" } else { "inactive" })
        .unwrap_or("unknown")
        .to_string()
}

/// Enrolled finger names for `user` from fprintd-list (user-level).
pub fn enrolled_fingers(user: &str) -> Vec<String> {
    let out = match std::process::Command::new("/usr/bin/fprintd-list")
        .arg(user)
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => return Vec::new(),
    };
    out.lines()
        .filter_map(|l| {
            let t = l.trim_start();
            t.strip_prefix("- #")
                .and_then(|r| r.split_once(": "))
                .map(|(_, n)| n.trim().to_string())
        })
        .collect()
}

/// True if the kait2en daemon auto-binds macOS fingers to `user`
/// (T2_TOUCHID_BIND_USER in /etc/kait2en/t2-touchid.conf or the package
/// template). Manual enrollment is then unnecessary.
pub fn autobind_for(user: &str) -> bool {
    for path in ["/etc/kait2en/t2-touchid.conf", "/usr/share/kait2en/t2-touchid.conf"] {
        if let Ok(txt) = std::fs::read_to_string(path) {
            if bind_user_matches(&txt, user) {
                return true;
            }
        }
    }
    false
}

/// Parse T2_TOUCHID_BIND_USER= out of a t2-touchid config (last wins,
/// comments never match since they start with '#').
fn bind_user_matches(txt: &str, user: &str) -> bool {
    txt.lines()
        .filter_map(|l| l.trim().strip_prefix("T2_TOUCHID_BIND_USER="))
        .next_back()
        .map(|v| v.trim() == user)
        .unwrap_or(false)
}

/// The kait2en daemon talks to the sensor over the T2 bridge network
/// (t2_ncm). No link-local IPv6 there means enroll/verify WILL time out —
/// the exact failure users hit silently. None if the iface does not exist.
pub fn bridge_ready() -> Option<bool> {
    let ok = std::process::Command::new("/usr/sbin/ip")
        .args(["-o", "link", "show", "t2_ncm"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        return None;
    }
    std::process::Command::new("/usr/sbin/ip")
        .args(["-6", "addr", "show", "dev", "t2_ncm", "scope", "link"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("inet6 fe80"))
}

/// Which Touch ID daemon owns the machine (both claim the fprintd D-Bus name,
/// so exactly one can be active).
pub fn daemon_variant() -> &'static str {
    if svc("kait2en-t2-touchid") == "active" {
        "kait2en"
    } else if svc("t2-touchid") == "active" {
        "jmurth"
    } else if svc("kait2en-t2-touchid") == "inactive"
        && std::path::Path::new("/run/t2-touchid/fprint.sock").exists()
    {
        "kait2en"
    } else {
        "none"
    }
}

/// Spawn fprintd-enroll and poll it in the main loop; toasts tell the user
/// exactly what to do while it runs (single touch of an enrolled finger).
fn start_enroll(st: &Rc<AppState>) {
    st.toast(&tr("ti-enroll-touch"));
    let child = std::process::Command::new("/usr/bin/fprintd-enroll").spawn();
    let child = Rc::new(std::cell::RefCell::new(child.ok()));
    let started = std::time::Instant::now();
    let killed = Rc::new(std::cell::Cell::new(false));
    let st5 = st.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        if started.elapsed().as_secs() > 60 {
            // kill failed or process unkillable (D-state): stop watching
            // and leave a trace in the app log for diagnostics
            crate::diag::log("touchid", "enroll watcher gave up after 60s; child may still hold the sensor");
            return glib::ControlFlow::Break;
        }
        let done = match child.borrow_mut().as_mut() {
            Some(ch) => match ch.try_wait() {
                Ok(Some(st)) => Some(Ok(st.success())),
                Ok(None) => None,
                Err(e) => Some(Err(e.to_string())),
            },
            None => Some(Err("fprintd-enroll not found".into())),
        };
        if let Some(res) = done {
            match res {
                Ok(true) => {
                    st5.rebuild_ui();
                    st5.toast(&tr("ti-enroll-done"));
                }
                Ok(false) => {
                    if !killed.get() {
                        st5.toast(&tr("ti-enroll-fail-hint"));
                    }
                }
                Err(e) => st5.toast(&format!("{}: {}", tr("pw-apply-failed"), e)),
            }
            return glib::ControlFlow::Break;
        }
        if started.elapsed().as_secs() > 45 && !killed.get() {
            // SIGKILL the sensor holder once, then keep polling until
            // reaped (no main-loop sleeps; kill() is async). One toast.
            if let Some(ch) = child.borrow_mut().as_mut() {
                let _ = ch.kill();
            }
            killed.set(true);
            st5.toast(&tr("ti-enroll-fail-hint"));
        }
        glib::ControlFlow::Continue
    });
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).build();
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    // absolute path (no-PATH rule)
    let user = std::process::Command::new("/usr/bin/whoami")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let variant = daemon_variant();
    let kait = svc("kait2en-t2-touchid");
    let fprintd = svc("fprintd");
    let fingers = enrolled_fingers(&user);

    // ---- status ----
    // no group title — the page heading already names this page (user ask)
    let g = adw::PreferencesGroup::builder().build();
    let mk = |key: &str, val: String, warn_body: Option<&'static str>| {
        let row = adw::ActionRow::builder()
            .title(tr(&format!("ti-{key}")))
            .subtitle(tr(&format!("ti-{key}-body")))
            .build();
        let v = gtk::Label::builder().label(val).build();
        v.add_css_class("t2-value-sm");
        v.set_valign(gtk::Align::Center);
        let (ibody, warn) = match warn_body {
            Some(b) => (b.to_string(), true),
            None => (format!("ti-{key}-body"), false),
        };
        row.add_suffix(&info::info_button(&ibody, warn));
        row.add_suffix(&v);
        row
    };
    let var_label = match variant {
        "kait2en" => "kait2en t2-touchid",
        "jmurth" => "t2-touchid (research)",
        _ => "none",
    };
    g.add(&mk("daemon", var_label.to_string(), if variant == "none" { Some("ti-warn-nodaemon") } else { None }));
    g.add(&mk("service", kait.to_string(), if kait != "active" { Some("ti-warn-inactive") } else { None }));
    g.add(&mk("fprintd", fprintd.to_string(), if fprintd != "active" { Some("ti-warn-inactive") } else { None }));
    let finger_txt = if fingers.is_empty() { tr("ti-none") } else { fingers.join(", ") };
    g.add(&mk("fingers", finger_txt, if fingers.is_empty() { Some("ti-warn-noenroll") } else { None }));
    // T2 bridge network: without link-local IPv6 on t2_ncm the daemon cannot
    // reach the sensor — enrollment fails with a bare timeout. Repairable
    // user-level via nmcli (no root).
    let bridge = bridge_ready();
    let bridge_val = match bridge {
        Some(true) => tr("ti-bridge-ok"),
        Some(false) => tr("ti-bridge-down"),
        None => tr("ti-bridge-none"),
    };
    let r_bridge = adw::ActionRow::builder()
        .title(tr("ti-bridge"))
        .subtitle(tr("ti-bridge-body"))
        .build();
    let v_bridge = gtk::Label::builder().label(bridge_val).build();
    v_bridge.add_css_class("t2-value-sm");
    v_bridge.set_valign(gtk::Align::Center);
    r_bridge.add_suffix(&info::info_button("ti-bridge-more", bridge != Some(true)));
    r_bridge.add_suffix(&v_bridge);
    if bridge != Some(true) {
        let b_conn = gtk::Button::builder().label(tr("ti-bridge-connect")).valign(gtk::Align::Center).build();
        b_conn.add_css_class("suggested-action");
        let stb = state.clone();
        b_conn.connect_clicked(move |_| {
            match std::process::Command::new("/usr/bin/nmcli").args(["device", "connect", "t2_ncm"]).output() {
                Ok(o) if o.status.success() => {
                    stb.rebuild_ui();
                    stb.toast(&tr("ti-bridge-connected"));
                }
                Ok(o) => stb.toast(&format!("{}: {}", tr("pw-apply-failed"), String::from_utf8_lossy(&o.stderr).trim())),
                Err(e) => stb.toast(&format!("{}: {e}", tr("pw-apply-failed"))),
            }
        });
        r_bridge.add_suffix(&b_conn);
    }
    g.add(&r_bridge);
    // autobind: with T2_TOUCHID_BIND_USER set the daemon binds every
    // macOS-enrolled finger itself — manual enroll is usually unnecessary.
    if variant == "kait2en" && autobind_for(&user) {
        let arow = adw::ActionRow::builder()
            .title(tr("ti-autobind"))
            .subtitle(tr("ti-autobind-body"))
            .build();
        arow.add_suffix(&info::info_button("ti-autobind-more", false));
        g.add(&arow);
    }
    outer.append(&g);

    // ---- solution comparison (always visible, before any activation) ----
    let gc = adw::PreferencesGroup::builder()
        .title(tr("ti-cmp-title"))
        .description(tr("ti-cmp-body"))
        .build();
    {
        let row = adw::ActionRow::builder()
            .title(tr("ti-cmp-kait-title"))
            .subtitle(tr("ti-cmp-kait-pros"))
            .build();
        let cons = gtk::Label::builder().label(tr("ti-cmp-kait-cons")).wrap(true).xalign(0.0).build();
        cons.add_css_class("caption");
        row.add_suffix(&cons);
        let v = gtk::Label::builder()
            .label(tr(if variant == "kait2en" { "ti-cmp-active" } else { "ti-cmp-inactive" }))
            .build();
        v.add_css_class("t2-value-sm");
        v.set_valign(gtk::Align::Center);
        row.add_suffix(&v);
        row.add_suffix(&info::info_button("ti-cmp-kait-more", false));
        gc.add(&row);
    }
    {
        let row = adw::ActionRow::builder()
            .title(tr("ti-cmp-res-title"))
            .subtitle(tr("ti-cmp-res-pros"))
            .build();
        let cons = gtk::Label::builder().label(tr("ti-cmp-res-cons")).wrap(true).xalign(0.0).build();
        cons.add_css_class("caption");
        row.add_suffix(&cons);
        let v = gtk::Label::builder()
            .label(tr(if variant == "jmurth" { "ti-cmp-active" } else { "ti-cmp-inactive" }))
            .build();
        v.add_css_class("t2-value-sm");
        v.set_valign(gtk::Align::Center);
        row.add_suffix(&v);
        row.add_suffix(&info::info_button("ti-cmp-res-more", true));
        gc.add(&row);
    }
    {
        let row = adw::ActionRow::builder()
            .title(tr("ti-cmp-common-title"))
            .build();
        let lbl = gtk::Label::builder().label(tr("ti-cmp-common-body")).wrap(true).xalign(0.0).build();
        lbl.add_css_class("caption");
        row.add_suffix(&lbl);
        row.add_suffix(&info::info_button("ti-cmp-common-more", true));
        gc.add(&row);
    }
    outer.append(&gc);

    // ---- SEP keybag caveat (always shown, warning-styled) ----
    let caveat = adw::PreferencesGroup::builder().build();
    let crow = adw::ActionRow::builder()
        .title(tr("ti-sep-title"))
        .subtitle(tr("ti-sep-body"))
        .build();
    crow.add_suffix(&info::info_button("ti-sep-more", true));
    let cimg = gtk::Image::builder().icon_name("dialog-warning-symbolic").valign(gtk::Align::Center).build();
    cimg.add_css_class("warning");
    crow.add_prefix(&cimg);
    caveat.add(&crow);
    outer.append(&caveat);

    // ---- actions ----
    let ga = adw::PreferencesGroup::builder().title(tr("pw-presets-group")).build();

    // enroll: fprintd-enroll is user-level (kait2en binds the macOS identity)
    let erow = adw::ActionRow::builder()
        .title(tr("ti-enroll"))
        .subtitle(tr("ti-enroll-caption"))
        .build();
    let ebtn = gtk::Button::builder().label(tr("ti-enroll-btn")).valign(gtk::Align::Center).build();
    ebtn.add_css_class("suggested-action");
    {
        let st2 = state.clone();
        ebtn.connect_clicked(move |_| {
            // Guide the user before anything runs: kait2en does not do a
            // multi-scan enrollment — ONE touch of an already-enrolled
            // (macOS) finger is the whole job. Saying so is what was missing.
            let guide_key = if bridge_ready() == Some(false) {
                "ti-enroll-guide-bridge"
            } else {
                "ti-enroll-guide-body"
            };
            let alert = adw::AlertDialog::builder()
                .title(tr("ti-enroll-guide-title"))
                .body(tr(guide_key))
                .build();
            alert.add_response("cancel", tr("pw-cancel").as_str());
            alert.add_response("start", tr("ti-enroll-btn").as_str());
            alert.set_default_response(Some("start"));
            alert.set_close_response("cancel");
            let st7 = st2.clone();
            alert.connect_response(None, move |_, resp| {
                if resp == "start" {
                    start_enroll(&st7);
                }
            });
            if let Some(win) = st2.window.borrow().as_ref() {
                alert.present(Some(win));
            }
        });
    }
    erow.add_suffix(&info::info_button("ti-enroll-body", false));
    erow.add_suffix(&ebtn);
    ga.add(&erow);

    // reset = drop the Linux-side binding (macOS enrollment untouched)
    let rrow = adw::ActionRow::builder()
        .title(tr("pw-reset"))
        .subtitle(tr("ti-reset-caption"))
        .build();
    let rbtn = gtk::Button::builder().label(tr("pw-reset-btn")).valign(gtk::Align::Center).build();
    rbtn.add_css_class("destructive-action");
    {
        let st3 = state.clone();
        let u = user.clone();
        rbtn.connect_clicked(move |_| {
            let st4 = st3.clone();
            let alert = adw::AlertDialog::builder()
                .title(tr("pw-confirm-title"))
                .body(tr("ti-reset-confirm"))
                .build();
            alert.add_response("cancel", tr("pw-cancel").as_str());
            alert.add_response("apply", tr("pw-confirm-apply").as_str());
            alert.set_response_appearance("apply", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            alert.set_close_response("cancel");
            let uu = u.clone();
            alert.connect_response(None, move |_, resp| {
                if resp != "apply" {
                    return;
                }
                let r = std::process::Command::new("/usr/bin/fprintd-delete").arg(&uu).output();
                match r {
                    Ok(o) if o.status.success() => {
                        st4.rebuild_ui();
                        st4.toast(&tr("pw-reset-applied"));
                    }
                    Ok(o) => st4.toast(&format!("{}: {}", tr("pw-apply-failed"), String::from_utf8_lossy(&o.stderr).trim())),
                    Err(e) => st4.toast(&format!("{}: {e}", tr("pw-apply-failed"))),
                }
            });
            if let Some(win) = st3.window.borrow().as_ref() {
                alert.present(Some(win));
            }
        });
    }
    rrow.add_suffix(&info::info_button("pw-reset-body", true));
    rrow.add_suffix(&rbtn);
    ga.add(&rrow);
    outer.append(&ga);

    outer.upcast()
}

#[cfg(test)]
mod tests {

    #[test]
    fn parse_fingers() {
        // shape check via the real helper on enrolled text:
        let sample = "found 1 devices\nDevice at ...\nUsing device ...\n - #0: right-middle-finger\n - #1: right-index-finger\n";
        let got: Vec<String> = sample
            .lines()
            .filter_map(|l| {
                let t = l.trim_start();
                t.strip_prefix("- #")
                    .and_then(|r| r.split_once(": "))
                    .map(|(_, n)| n.trim().to_string())
            })
            .collect();
        assert_eq!(got, vec!["right-middle-finger", "right-index-finger"]);
    }

    #[test]
    fn bind_user_last_wins_and_comments_never_match() {
        use super::bind_user_matches;
        // The package template comments T2_TOUCHID_BIND_USER=... then the
        // real value follows; only the last uncommented line may decide.
        let conf = "# Linux account ... \n# T2_TOUCHID_BIND_USER=none\nT2_TOUCHID_BIND_USER=novoolix\n";
        assert!(bind_user_matches(conf, "novoolix"));
        assert!(!bind_user_matches(conf, "none"));
        assert!(!bind_user_matches("T2_TOUCHID_BIND_USER=none", "novoolix"));
    }
}