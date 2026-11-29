//! M14: Setup assistant. Detects missing T2 Linux components (repo feed,
//! t2 kernel, fan daemon, TLP, tiny-dfr, Touch ID, audio DSP, APFS) and
//! installs/activates them through the pkexec helper `t2center-setup-apply.sh`,
//! which only accepts allowlisted package/service names. A confirm dialog
//! gates every privileged action (same risk pattern as fan/power pages).
use crate::app::AppState;
use crate::i18n::tr;
use crate::privexec;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

/// One detectable component of the T2 Linux stack.
#[derive(Clone, Copy)]
pub struct Component {
    /// apt package that must be installed (None = the repo feed itself).
    pub pkg: Option<&'static str>,
    /// systemd unit that must be enabled (None = nothing to enable).
    pub svc: Option<&'static str>,
    /// true = the unit may legitimately be 'static' (device-activated: tiny-dfr).
    pub svc_static_ok: bool,
    /// i18n key for the row title.
    pub title_key: &'static str,
}

pub fn components() -> Vec<Component> {
    vec![
        Component { pkg: None, svc: None, svc_static_ok: false, title_key: "setup-repo" },
        Component { pkg: Some("KERNEL"), svc: None, svc_static_ok: false, title_key: "setup-kernel" },
        Component { pkg: Some("t2fanrd"), svc: Some("t2fanrd"), svc_static_ok: false, title_key: "setup-fan" },
        Component { pkg: Some("tlp"), svc: Some("tlp"), svc_static_ok: false, title_key: "setup-power" },
        Component { pkg: Some("tiny-dfr"), svc: Some("tiny-dfr"), svc_static_ok: true, title_key: "setup-touchbar" },
        Component { pkg: Some("t2-touchid"), svc: Some("kait2en-t2-touchid"), svc_static_ok: false, title_key: "setup-touchid" },
        Component { pkg: Some("apple-t2-audio-config"), svc: None, svc_static_ok: false, title_key: "setup-audio" },
        Component { pkg: Some("apfs-dkms"), svc: None, svc_static_ok: false, title_key: "setup-apfs" },
    ]
}

fn cmd_ok(prog: &str, args: &[&str]) -> bool {
    std::process::Command::new(prog)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn pkg_installed(name: &str) -> bool {
    // 'KERNEL' matches either flavour of the t2 kernel package.
    if name == "KERNEL" {
        return cmd_ok("dpkg-query", &["-W", "-f={Version}", "linux-t2"])
            || cmd_ok("dpkg-query", &["-W", "-f={Version}", "linux-t2-lts"]);
    }
    cmd_ok("dpkg-query", &["-W", "-f={Version}", name])
}

/// Repo feed file present (created by add-repo or the t2linux install docs).
fn repo_present() -> bool {
    std::path::Path::new("/etc/apt/sources.list.d/t2.list").exists()
}

/// Running kernel is a t2 flavour (e.g. 7.3.6-1-t2-noble)?
fn kernel_running_t2() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.contains("-t2"))
        .unwrap_or(false)
}

/// "active" | "inactive" | "enabled" | "static" | "disabled" | "unknown"
fn svc_state(name: &str) -> String {
    let code = std::process::Command::new("systemctl")
        .args(["is-enabled", name])
        .output()
        .map(|o| o.status.code().unwrap_or(2))
        .unwrap_or(2);
    let enabled = match code {
        0 => "enabled",
        1 => "disabled",
        _ => "static",
    };
    if enabled != "enabled" {
        return enabled.to_string();
    }
    let active = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", name])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if active { "active" } else { "inactive" }.to_string()
}

/// Per-component verdict used for pill + button state.
enum Verdict {
    Ok,
    Missing,
    Inactive,
    Reboot,
}

fn check(c: &Component) -> Verdict {
    let pkg_ok = match c.pkg {
        None => repo_present(),
        Some(p) => pkg_installed(p),
    };
    let svc_ok = match c.svc {
        None => true,
        Some(s) => {
            let st = svc_state(s);
            st == "active" || (c.svc_static_ok && (st == "static" || st == "enabled"))
        }
    };
    if c.pkg == Some("KERNEL") && pkg_ok && !kernel_running_t2() {
        return Verdict::Reboot;
    }
    if pkg_ok && svc_ok {
        Verdict::Ok
    } else if !pkg_ok {
        Verdict::Missing
    } else {
        Verdict::Inactive
    }
}

fn concrete_pkg(c: &Component) -> Option<&'static str> {
    match c.pkg {
        // Prefer whichever t2 kernel flavour is present; plain linux-t2 otherwise.
        Some("KERNEL") => {
            if pkg_installed("linux-t2-lts") {
                Some("linux-t2-lts")
            } else {
                Some("linux-t2")
            }
        }
        other => other,
    }
}

fn run_and_report(st: &AppState, args: &[&str]) -> bool {
    let r = privexec::run_helper("t2center-setup-apply.sh", args);
    if !r.ok {
        let detail = r.error.unwrap_or_else(|| r.stderr.trim().to_string());
        st.toast(&format!("{}: {}", tr("setup-failed"), detail));
    }
    r.ok
}

pub fn build(state: &Rc<AppState>) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 18);
    outer.set_margin_top(18);
    outer.set_margin_bottom(18);
    outer.set_margin_start(18);
    outer.set_margin_end(18);

    outer.append(&crate::ui::page_head("nav-setup", "applications-system-symbolic"));
    let sub = gtk::Label::builder()
        .label(tr("setup-sub"))
        .halign(gtk::Align::Start)
        .wrap(true)
        .xalign(0.0)
        .build();
    sub.add_css_class("dim-label");
    outer.append(&sub);

    let group = adw::PreferencesGroup::builder()
        .title(tr("setup-group"))
        .description(tr("setup-group-body"))
        .build();

    let comps = Rc::new(components());
    struct RowRefs {
        pill: gtk::Label,
        btn: gtk::Button,
    }
    let rows: Rc<Vec<RowRefs>> = Rc::new(
        comps
            .iter()
            .map(|_| RowRefs { pill: gtk::Label::new(None), btn: gtk::Button::new() })
            .collect(),
    );

    let summary = gtk::Label::new(None);
    summary.add_css_class("dim-label");
    summary.set_halign(gtk::Align::Start);
    let all_btn = gtk::Button::builder().label(tr("setup-fix-all")).build();
    all_btn.add_css_class("suggested-action");

    for (i, c) in comps.iter().enumerate() {
        let row = adw::ActionRow::builder().title(tr(c.title_key)).build();
        let r = &rows[i];
        r.pill.add_css_class("t2-pill");
        row.add_suffix(&r.pill);
        r.btn.set_valign(gtk::Align::Center);
        row.add_suffix(&r.btn);
        group.add(&row);
    }

    let fix_all_row = adw::ActionRow::builder()
        .title(tr("setup-fix-all"))
        .build();
    fix_all_row.add_suffix(&all_btn);
    fix_all_row.add_prefix(&summary);

    fn set_pill(pill: &gtk::Label, v: &Verdict) {
        for cls in ["t2-pill-ok", "t2-pill-warn", "t2-pill-accent", "t2-pill-off"] {
            pill.remove_css_class(cls);
        }
        let (key, cls) = match v {
            Verdict::Ok => ("setup-state-ok", "t2-pill-ok"),
            Verdict::Missing => ("setup-state-missing", "t2-pill-warn"),
            Verdict::Inactive => ("setup-state-inactive", "t2-pill-warn"),
            Verdict::Reboot => ("setup-state-reboot", "t2-pill-accent"),
        };
        pill.add_css_class(cls);
        pill.set_label(&tr(key));
    }

    // (re)read live state into pills + buttons + summary.
    let refresh: Rc<dyn Fn()> = {
        let comps = comps.clone();
        let rows = rows.clone();
        let summary = summary.clone();
        let all_btn = all_btn.clone();
        Rc::new(move || {
            let mut missing = 0usize;
            for (i, c) in comps.iter().enumerate() {
                let v = check(c);
                let r = &rows[i];
                set_pill(&r.pill, &v);
                match &v {
                    Verdict::Ok => r.btn.set_visible(false),
                    Verdict::Reboot => {
                        missing += 1;
                        r.btn.set_visible(false);
                    }
                    Verdict::Missing => {
                        missing += 1;
                        r.btn.set_label(&tr("setup-fix-install"));
                        r.btn.set_visible(true);
                    }
                    Verdict::Inactive => {
                        missing += 1;
                        r.btn.set_label(&tr("setup-fix-enable"));
                        r.btn.set_visible(true);
                    }
                }
            }
            summary.set_label(&if missing == 0 {
                tr("setup-ok-all")
            } else {
                tr("setup-pending").replace("%n", &missing.to_string())
            });
            all_btn.set_visible(missing > 0);
        })
    };

    // Per-row: confirm dialog -> helper -> refresh.
    for (i, c) in comps.iter().enumerate() {
        let btn = rows[i].btn.clone();
        let st = state.clone();
        let rf = refresh.clone();
        let comp = Component {
            pkg: c.pkg,
            svc: c.svc,
            svc_static_ok: c.svc_static_ok,
            title_key: c.title_key,
        };
        btn.connect_clicked(move |_| {
            let st2 = st.clone();
            let rf2 = rf.clone();
            let c2 = comp;
            show_confirm(&st, "setup-confirm-title", "setup-confirm-body", move || {
                apply_component(&st2, &c2);
            });
            rf2();
        });
    }

    // Fix everything that is missing/inactive, in list order.
    {
        let comps2 = comps.clone();
        let st = state.clone();
        let rf = refresh.clone();
        all_btn.connect_clicked(move |_| {
            let pending: Vec<Component> = comps2
                .iter()
                .filter(|c| !matches!(check(c), Verdict::Ok))
                .map(|c| Component {
                    pkg: c.pkg,
                    svc: c.svc,
                    svc_static_ok: c.svc_static_ok,
                    title_key: c.title_key,
                })
                .collect();
            let st2 = st.clone();
            show_confirm(
                &st,
                "setup-confirm-all-title",
                "setup-confirm-body",
                move || {
                    for c in &pending {
                        apply_component(&st2, c);
                    }
                },
            );
            rf();
        });
    }

    group.add(&fix_all_row);
    outer.append(&group);

    refresh();

    // Quiet background refresh (catches apt/systemd changes made elsewhere);
    // stops when the page widget is destroyed.
    let alive = Rc::new(std::cell::Cell::new(true));
    {
        let alive2 = alive.clone();
        outer.connect_destroy(move |_| alive2.set(false));
    }
    glib::timeout_add_local(std::time::Duration::from_secs(30), {
        let rf = refresh.clone();
        move || {
            if !alive.get() {
                return glib::ControlFlow::Break;
            }
            rf();
            glib::ControlFlow::Continue
        }
    });

    outer.upcast()
}

/// Install (if missing) then enable (if inactive) one component. Privileged:
/// every call goes through the pkexec allowlist helper behind a confirm.
fn apply_component(st: &AppState, c: &Component) -> bool {
    let mut ok = true;
    let pkg_ok = match c.pkg {
        None => repo_present(),
        Some(p) => pkg_installed(p),
    };
    if !pkg_ok {
        if c.pkg.is_none() {
            ok &= run_and_report(st, &["add-repo"]);
        } else if let Some(p) = concrete_pkg(c) {
            ok &= run_and_report(st, &["install", p]);
        }
    }
    let svc_ok = match c.svc {
        None => true,
        Some(s) => {
            let stt = svc_state(s);
            stt == "active" || (c.svc_static_ok && (stt == "static" || stt == "enabled"))
        }
    };
    if ok && !svc_ok {
        if let Some(s) = c.svc {
            ok &= run_and_report(st, &["enable", s]);
        }
    }
    if ok {
        st.toast(&tr("setup-applied"));
        if c.pkg == Some("KERNEL") && !kernel_running_t2() {
            st.toast(&tr("setup-reboot-need"));
        }
    }
    ok
}

/// Confirm dialog before any privileged action (same shape as fan/power).
fn show_confirm(
    st: &AppState,
    title_key: &'static str,
    body_key: &'static str,
    apply: impl Fn() + 'static,
) {
    let alert = adw::AlertDialog::builder()
        .title(tr(title_key))
        .body(tr(body_key))
        .build();
    alert.add_response("cancel", tr("fn-cancel").as_str());
    alert.add_response("apply", tr("fn-confirm-apply").as_str());
    alert.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("apply"));
    alert.set_close_response("cancel");
    alert.connect_response(None, move |_, resp| {
        if resp == "apply" {
            apply();
        }
    });
    if let Some(win) = st.window.borrow().as_ref() {
        alert.present(Some(win));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every package/service this page may touch must appear in the helper's
    /// allowlists — otherwise the helper would refuse at runtime.
    #[test]
    fn names_match_helper_allowlists() {
        let helper = std::fs::read_to_string("helpers/t2center-setup-apply.sh").expect("helper");
        let pkgs = helper.lines().find(|l| l.starts_with("PKGS_OK=")).unwrap().split('"').nth(1).unwrap().to_string();
        let svcs = helper.lines().find(|l| l.starts_with("SVCS_OK=")).unwrap().split('"').nth(1).unwrap().to_string();
        for c in components() {
            if let Some(p) = c.pkg {
                if p == "KERNEL" {
                    assert!(pkgs.split_whitespace().any(|x| x == "linux-t2"));
                    assert!(pkgs.split_whitespace().any(|x| x == "linux-t2-lts"));
                } else {
                    assert!(pkgs.split_whitespace().any(|x| x == p), "pkg {p} not allowlisted");
                }
            }
            if let Some(s) = c.svc {
                assert!(svcs.split_whitespace().any(|x| x == s), "svc {s} not allowlisted");
            }
        }
    }

    #[test]
    fn repo_component_has_no_pkg() {
        let c = &components()[0];
        assert!(c.pkg.is_none() && c.svc.is_none());
    }
}
