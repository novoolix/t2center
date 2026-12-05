#!/usr/bin/env bash
# T2 Center installer. Run as root: sudo bash install.sh
# Layout
# usr/local/bin/t2center binary
# usr/local/lib/t2center/helpers/*.sh privileged helpers (pkexec)
# usr/share/polkit-1/actions/de.t2center.App.policy
# usr/share/applications/de.t2center.App.desktop
# usr/share/icons/hicolor/scalable/apps/de.t2center.App.svg
set -eu
cd "$(dirname "$0")"

# Platform honesty: everything shipped here is only tested on Ubuntu
# 22.04/24.04. The layout below needs nothing but systemd + polkit, but
# the Setup page's install buttons (dpkg-query, apt-get, t2 APT repo)
# are Debian/Ubuntu-only, so on any other base the user must bring the
# t2 stack from their own distro first. Say it BEFORE touching files.
OS_ID=$(. /etc/os-release 2>/dev/null && echo "${ID:-} ${ID_LIKE:-}")
case " $OS_ID " in
  *ubuntu*|*debian*) ;;
  *)
    echo "note: this system is not Debian/Ubuntu (found:${OS_ID:- unknown})." >&2
    echo "      T2 Center is built and tested on Ubuntu 24.04 only; the install" >&2
    echo "      layout below should work on any systemd+polkit system, but the" >&2
    echo "      app's Setup page cannot install packages here (apt/dpkg only)." >&2
    echo "      Bring the t2linux kernel and daemons from your distro first." >&2
    ;;
esac

BIN=target/release/t2center
[ -x "$BIN" ] || { echo "build first: cargo build --release" >&2; exit 1; }
BLD="$(dirname "$BIN")/backlightd"
CTL="$(dirname "$BIN")/t2centerd"
# validate before ANY filesystem write: no unit without its binary
[ -x "$BLD" ] || { echo "FATAL: $BLD not built or not executable: refusing to install the daemon unit" >&2; exit 1; }
[ -x "$CTL" ] || { echo "FATAL: $CTL not built or not executable: refusing to install the control daemon unit" >&2; exit 1; }
# a leftover release binary older than the sources would be
# installed and started as root. Refuse when any input is newer than either.
# helpers/ + factory/ ship verbatim (never compiled): their
# mtime must not veto a deploy; only actual BUILD inputs gate the binaries.
# build.rs AND assets/styles.css are genuine build inputs too
# include_str! embeds the CSS; build.rs rerun-if-changed on locales
# omitting them let a stale CSS-embedded binary pass the guard.
# VERSION stays in this list DELIBERATELY their suggestion to drop
# it was checked and: the app binary embeds CARGO_PKG_VERSION. A
# post-build version bump that skipped this gate would install a binary
# reporting the OLD version next to a NEW VERSION file: the gate forcing a
# rebuild is the correct behaviour, not a false veto.
# one undivided file set was compared against
# BOTH binaries an app-only rebuild FATALed a perfectly current daemon on
# styles.css/VERSION age, and head -1 named only ONE arbitrary stale file.
# Per-binary input sets + full listing. App embeds styles.css/VERSION; both
# daemons (src/bin/backlightd.rs, src/bin/t2centerd.rs) share build.rs/Cargo
# but embed neither of those two.
STALE=$( { find src build.rs Cargo.toml Cargo.lock -type f -newer "$BLD" -print 2>/dev/null;
           find src build.rs Cargo.toml Cargo.lock -type f -newer "$CTL" -print 2>/dev/null;
           find src build.rs assets/styles.css VERSION Cargo.toml Cargo.lock -type f -newer "$BIN" -print 2>/dev/null; } | sort -u | tr "\n" " ")
[ -z "$STALE" ] || {
# the gate is CORRECT installing a
# binary older than its sources is the bug class it screens and stays
# FATAL by default. But a shipped/prebuilt binary that is current despite
# fresh mtimes (git checkout, copied artifacts) had no way through on an
# offline machine. Documented escape hatch for the human who KNOWS the
# binary is current: default behaviour unchanged.
  if [ -n "${T2CENTER_ALLOW_STALE:-}" ]; then
    echo "warning: release binaries older than $STALE: proceeding via T2CENTER_ALLOW_STALE (operator override)" >&2
  else
    echo "FATAL: release binaries older than $STALE: run cargo build --release first (or set T2CENTER_ALLOW_STALE=1 to override deliberately)" >&2
    exit 1
  fi
}
# the guard above compares sources vs BOTH binaries but not the
# binaries against each other: a partial rebuild app refreshed, daemon a
# month old passes it. A full cargo release build of BOTH targets can write
# them up to the build duration apart (~13 min cold here), so the gap that
# still proves "never one build" is an hour, not 5 minutes
# 300 s vetoed a legit 13-min build with a 315 s link gap.
# the STALE check above already vetoes any binary older than an
# input: a >1 h gap with BOTH newer than all sources is a legitimate
# single-target rebuild, not staleness. Downgraded FATAL -> warning.
BIN_T=$(stat -c %Y "$BIN"); BLD_T=$(stat -c %Y "$BLD")
# the daemon binary simply is not there on a first install; an "0"
# timestamp would then fabricate a huge build gap and blame pairs that
# were never both built. Only compare binaries that exist.
CTL_T=""; [ -f "$CTL" ] && CTL_T=$(stat -c %Y "$CTL")
# (the -f guard is belt-and-braces: line 18 already FATALs without an
# executable $CTL, so CTL_T is always set here: the guard only keeps
# the arithmetic below safe if that gate ever moves.)
GAP=""
[ $(( BIN_T > BLD_T ? BIN_T - BLD_T : BLD_T - BIN_T )) -gt 3600 ] && GAP="$GAP t2center/t2center-backlightd"
if [ -n "$CTL_T" ]; then
  [ $(( CTL_T > BLD_T ? CTL_T - BLD_T : BLD_T - CTL_T )) -gt 3600 ] && GAP="$GAP t2centerd/t2center-backlightd"
  [ $(( BIN_T > CTL_T ? BIN_T - CTL_T : CTL_T - BIN_T )) -gt 3600 ] && GAP="$GAP t2center/t2centerd"
fi
if [ -n "$GAP" ]; then
# name the PAIRS that drifted: saying "the three binaries" when only one
# pair is far apart invites operators to wave off a real partial build
  echo "warning: these binaries were built more than 1 h apart:${GAP}: all still newer than all sources, installing anyway" >&2
fi

install -Dm 755 "$BIN" /usr/local/bin/t2center
install -d /usr/local/lib/t2center/helpers
install -m 755 helpers/t2center-apply-lock.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-fan-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-power-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-touchbar-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-gpu-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-setup-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-audio-seed.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-touchbar-init.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-backlight-apply.sh /usr/local/lib/t2center/helpers/
install -Dm 644 helpers/99-t2center-power.rules /usr/lib/udev/rules.d/99-t2center-power.rules
udevadm control --reload-rules || true
# the enable decision below queried is-enabled
# AFTER this line placed the unit file: a brand-new unit then reports
# "disabled", never "not-found", so the else-branch first-install
# auto-enable could never fire and its own "note: disabled outside the GUI"
# arm always swallowed a true first install. Capture the state BEFORE the
# unit lands: only then do not-found/empty mean "never installed".
PREV_EN=$(systemctl is-enabled t2center-backlightd 2>/dev/null || true)
# same before/after discipline for the control daemon: `install -Dm`
# UNLINKS a masked unit's /dev/null symlink, so the operator's explicit
# opt-out must be detected BEFORE the unit lands or it is never seen.
# is-enabled speaks for EVERY mask location (/etc, /run runtime, vendor
# /usr/lib) at once: a bare symlink probe on /etc would miss a vendor
# mask that install -Dm then shadows with a real unit.
CTL_PREV_EN=$(systemctl is-enabled t2centerd 2>/dev/null || true)
CTL_PREV_MASK=0
# ONLY the literal persistent mask counts here. is-enabled reports a
# runtime mask as "masked-runtime"; matching that wildcard would route a
# pure `mask --runtime` into the persistent re-arm below and convert a
# reboot-cleared opt-out into a permanent /etc mask (and make the
# runtime parking arm dead code). masked-runtime falls through to the
# /run probe below, which handles it with runtime semantics.
case "$CTL_PREV_EN" in masked) CTL_PREV_MASK=1 ;; esac
if [ -L /etc/systemd/system/t2centerd.service ] && \
   [ "$(readlink /etc/systemd/system/t2centerd.service)" = /dev/null ]; then
  CTL_PREV_MASK=1
fi
# a --runtime mask lives in /run and clears at reboot: enabling the unit
# anyway would silently undo the operator's opt-out after the next boot.
# Same discipline as the RUNTIME_MASKED block for t2center-backlightd.
CTL_RUNTIME_MASK=0
if [ -L /run/systemd/system/t2centerd.service ] && \
   [ "$(readlink /run/systemd/system/t2centerd.service)" = /dev/null ]; then
  CTL_RUNTIME_MASK=1
fi
# follow-up: `install -Dm` UNLINKS a masked
# unit's /dev/null symlink: the operator's explicit opt-out died silently.
# Detect the mask BEFORE the unit lands, re-arm it right after.
MASKED_WAS=0
if [ -L /etc/systemd/system/t2center-backlightd.service ] && \
   [ "$(readlink /etc/systemd/system/t2center-backlightd.service)" = /dev/null ]; then
  MASKED_WAS=1
fi
# a runtime mask lives in /run/systemd/system and was invisible to the
# check above: install wrote the real unit, the /run mask still shadowed
# it, and the operator saw a "successful" install with a dead daemon.
# Detect it too; the re-arm below covers /etc, /run clears itself on
# reboot but re-arms it now so the state the user set survives this boot.
RUNTIME_MASKED=0
if [ -L /run/systemd/system/t2center-backlightd.service ] && \
   [ "$(readlink /run/systemd/system/t2center-backlightd.service)" = /dev/null ]; then
  RUNTIME_MASKED=1
fi
# every systemd arm below is non-fatal, yet the script
# always ended with daemon=1: a failed enable/start looked like success.
DAEMON_STATE=up
install -Dm 644 helpers/t2center-backlightd.service /etc/systemd/system/t2center-backlightd.service
install -Dm 755 "$BLD" /usr/local/bin/t2center-backlightd
install -Dm 644 helpers/t2centerd.service /etc/systemd/system/t2centerd.service
# install -Dm unlinked the operator's persistent mask: re-arm it HERE,
# immediately, before the stop/kill/poll block below. The blob between
# this write and the full re-arm is guarded but not interrupt-proof:
# a Ctrl-C or set -e abort in that window used to leave a real unit
# where a mask stood (opt-out silently destroyed, daemon enabled at
# next boot). The re-arm branch below repeats this idempotently.
if [ "$CTL_PREV_MASK" = 1 ]; then
  # stop the OLD daemon BEFORE re-arming the mask: once the mask is
  # back, systemctl refuses to stop a masked unit and is-active reads
  # it as inactive even while the old process still serves root verbs
  #: the later stop/kill block would probe a masked unit, never see
  # the orphan, and the previous binary would keep running for the
  # rest of the boot. With the real unit still loaded here, systemd
  # can actually track and terminate it.
  systemctl daemon-reload 2>/dev/null || true
  systemctl stop t2centerd 2>/dev/null || true
  if systemctl is-active --quiet t2centerd 2>/dev/null; then
    echo "note: t2centerd still active under the old unit: escalating to SIGKILL before re-arming the mask" >&2
    systemctl kill --kill-who=all -s SIGKILL t2centerd 2>/dev/null || true
    _kill_settle=0
    while [ "$_kill_settle" -lt 4 ] && systemctl is-active --quiet t2centerd 2>/dev/null; do
      sleep 0.5; _kill_settle=$((_kill_settle+1))
    done
  fi
  ln -sf /dev/null /etc/systemd/system/t2centerd.service || true
elif [ "$CTL_RUNTIME_MASK" = 1 ]; then
# install -Dm above just wrote the REAL unit into /etc, and /etc
# outranks the operator's /run `mask --runtime`: every daemon-reload
# between this point and the full runtime-mask arm in the control
# daemon section far below resolves the unit UNMASKED: a stale enable
# symlink in multi-user.target.wants resolves to the freshly written
# file again, and the runtime-masked daemon silently comes back. Close
# the window HERE: stop the old daemon while systemd still tracks the
# unit (once the unit is parked, neither stop nor Restart= can reach
# the orphan anymore), re-arm the /run symlink, and park the unit the
# same way the section below does. Every step below re-reads current
# state and repeats idempotently.
  systemctl stop t2centerd 2>/dev/null || true
  if systemctl is-active --quiet t2centerd 2>/dev/null; then
    echo "note: t2centerd still active under the old unit: escalating to SIGKILL before re-arming the runtime mask" >&2
    systemctl kill --kill-who=all -s SIGKILL t2centerd 2>/dev/null || true
    _kill_settle=0
    while [ "$_kill_settle" -lt 4 ] && systemctl is-active --quiet t2centerd 2>/dev/null; do
      sleep 0.5; _kill_settle=$((_kill_settle+1))
    done
  fi
  if systemctl is-active --quiet t2centerd 2>/dev/null; then
    CTL_PID=$(systemctl show -p MainPID --value t2centerd 2>/dev/null || echo "")
    echo "warning: t2centerd refuses to stop even on SIGKILL: kill it directly (kill -9 ${CTL_PID:-<MainPID>}) before the runtime mask parks its unit" >&2
  fi
# the restore rule goes down BEFORE the park, same as the section
# below: a kill between rule and park must never leave a parked unit
# with no way back (type C copies only when the target is absent).
# If the rule cannot be staged, skip the early park entirely: the
# full section below then handles the un-parked state with its own
# failure arms, instead of this window inventing a worse one.
  if install -d /var/lib/t2center/units 2>/dev/null && \
     printf 'C /etc/systemd/system/t2centerd.service 0644 root root - /var/lib/t2center/units/t2centerd.service\n' > /etc/tmpfiles.d/t2centerd-restore.conf; then
    ln -sf /dev/null /run/systemd/system/t2centerd.service || true
    mv -f /etc/systemd/system/t2centerd.service /var/lib/t2center/units/t2centerd.service 2>/dev/null || true
  fi
fi
install -Dm 755 "$CTL" /usr/local/bin/t2centerd
# install.sh:40: a failed reload on an invalid unit used to pass
# silently while every later is-active read speaks for the STALE unit.
systemctl daemon-reload || echo "warning: systemctl daemon-reload failed: unit may be stale" >&2
# every lighting/fan helper verb shells out to python3
# schema gates, JSON/TOML validators; on a minimal box without it every
# verb failed with interpreter errors swallowed by 2>/dev/null redirects.
# Say it plainly once, at install time.
command -v python3 >/dev/null 2>&1 || echo "warning: python3 is NOT installed: the lighting/fan helper verbs will fail; install python3" >&2
# the shared apply lock audits its lock dir's ACLs and REFUSES every
# mutating verb without both acl tools; the package is Priority:required
# on Ubuntu, but a stripped image can lack it: say so at install time
# rather than letting each verb fail later with one line in a dialog
command -v setfacl >/dev/null 2>&1 && command -v getfacl >/dev/null 2>&1 || echo "warning: setfacl/getfacl (acl package) are NOT installed: every privileged apply verb will refuse; install acl" >&2
# both start branches guarded on file EXISTENCE
# a corrupt/truncated backlight.json the very partial-write the
# staging fixes prevent, but a hand-edited or filesystem-damaged file remains
# booted the daemon into load_config's default wait-loop: a "running" service
# regulating nothing. Guard the START on the same schema gate the apply verbs
# use; a broken profile now reports like the absent-profile case.
profile_json_ok() {
# a plain open followed symlinks every other root-side read uses
# O_NOFOLLOW, and the gate was far looser than the daemon schema: a
# dict-shaped file with only "enabled" passed here, install.sh started
# the daemon, and the daemon the profile into its boot
# wait-loop = a running service regulating nothing. Mirror the
# config_schema_ok int ceilings (dim_after<=3600 etc) so anything this
# gate blesses, the daemon actually accepts.
# every other root-side python in the tree runs with
# this gate ran without it, so PYTHONPATH/PYTHONSTARTUP from the
# calling environment shaped its import path (install.sh runs as root).
  python3 -I - /etc/t2center/backlight.json <<'PYEOF' 2>/dev/null
import json, os, stat as _st, sys
try:
# only the immediate parent is
# lstat-ed: /etc itself is never checked here or in config_schema_ok.
# A symlinked /etc breaks pkexec, systemd and every other root path of
# the machine before this gate matters; chain-walking to / buys nothing
# and would diverge from the helper gate this mirror must equal.
    _pd = os.lstat(os.path.dirname(sys.argv[1]))
    if _st.S_ISLNK(_pd.st_mode) or _pd.st_uid != 0 or (_pd.st_mode & 0o022):
        sys.exit(1)
    fd = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW)
    if not _st.S_ISREG(os.fstat(fd).st_mode):
        sys.exit(1)
    with os.fdopen(fd, "rb") as f:
        if f.seek(0, 2) > 262144:
            raise ValueError("too large")
        f.seek(0)
        d = json.load(f)
except Exception:
    sys.exit(1)
if not isinstance(d, dict):
    sys.exit(1)
# second half: the gate must accept EXACTLY the set the
# daemon's raw_profile_complete accepts (via migrate_legacy_profile)
# which is what config_schema_ok in the helper already mirrors. One side
# only, or missing dim_after/kbd_max/tb_max, = daemon wait-loop -> reject.
for side in ("ac", "battery"):
    p = d.get(side)
    if not isinstance(p, dict):
        sys.exit(1)
    for k in ("dim_after", "kbd_max", "tb_max"):
        v = p.get(k)
        if isinstance(v, bool) or not isinstance(v, int) or v < 0:
            sys.exit(1)
# same one-shot healing as config_schema_ok / migrate_legacy_profile
# pre-0.7.4 files lack the bools; a PRESENT non-bool is a defect.
    for k, heal in (("link_kbd", True), ("als", False)):
        if k not in p and all(isinstance(p.get(x), int) and not isinstance(p.get(x), bool) and p.get(x) >= 0 for x in ("dim_after", "kbd_max", "tb_max")):
            p[k] = heal
    for k in ("link_kbd", "als"):
        if not isinstance(p.get(k), bool):
            sys.exit(1)
    for k in ("screen_off_blanks", "als_display"):
        if k in p and not isinstance(p[k], bool):
            sys.exit(1)
    for k in ("dim_after", "kbd_max", "tb_max", "disp_cap", "disp_floor",
              "night_cap", "night_from", "night_to", "als_dark", "als_mid", "als_full"):
        v = p.get(k, 0)
        if isinstance(v, bool) or not isinstance(v, int) or v < 0:
            sys.exit(1)
    for k, hi in (("kbd_max", 100), ("tb_max", 255), ("dim_after", 3600),
                  ("disp_cap", 100), ("disp_floor", 50), ("night_cap", 100),
                  ("night_from", 23), ("night_to", 23),
                  ("als_dark", 1000000), ("als_mid", 1000000), ("als_full", 1000000)):
        if p.get(k, 0) > hi:
            sys.exit(1)
# config_schema_ok also floors
# disp_cap>=20 and rejects a dead night window; without these
# install.sh starts the daemon on a profile its own status gate
# reports broken daemon clamps, so no wait-loop, but the two
# gates' accepted sets diverged: the drift class pinned by the
# schema-parity regression test below.
    if p.get("disp_cap",100)<20:
        sys.exit(1)
    if p.get("night_cap",0)>0 and p.get("night_from",0)==p.get("night_to",0):
        sys.exit(1)
sys.exit(0)
PYEOF
}
if [ "$MASKED_WAS" = 1 ]; then
  ln -sf /dev/null /etc/systemd/system/t2center-backlightd.service || true
  if [ "$(readlink /etc/systemd/system/t2center-backlightd.service 2>/dev/null)" != /dev/null ]; then
    echo "warning: could not re-arm the backlightd mask: check /etc/systemd/system" >&2
  fi
  systemctl daemon-reload || true
  echo "note: t2center-backlightd mask state above (unmask manually to use it)" >&2
fi
if [ "$RUNTIME_MASKED" = 1 ]; then
  ln -sf /dev/null /run/systemd/system/t2center-backlightd.service || true
  if [ "$(readlink /run/systemd/system/t2center-backlightd.service 2>/dev/null)" != /dev/null ]; then
    echo "warning: could not re-arm the backlightd runtime mask: check /run/systemd/system" >&2
  fi
  systemctl daemon-reload || true
  echo "note: t2center-backlightd was runtime-masked (systemctl mask --runtime): re-armed until reboot" >&2
fi
# after the new StartLimitBurst cap a flapped unit stays
# failed across reinstalls: clear the counter so restart below works.
systemctl reset-failed t2center-backlightd 2>/dev/null || true
# a RUNNING daemon would keep the old binary until reboot
if systemctl is-active --quiet t2center-backlightd 2>/dev/null \
   && [ ! -f /etc/t2center/user-disabled ]; then
# silent failure kept the OLD binary loaded until reboot.
# the user-disabled marker outranks is-enabled
# everywhere else; an active-but-user-disabled unit stop whose disable
# AND stop legs partially failed must fall through to the opt-out
# branch, not get restarted and reported daemon=up.
# no 2>/dev/null here: a real systemd error must be visible.
# the two START branches gate on the profile, this
# RESTART branch used to restart blind. The wait-loop state pre-exists
# a running daemon with a deleted profile was already in it, and
# refusing the restart would instead strand the OLD binary: so the
# restart stays, but the operator must not read "daemon=up" as healthy.
    if ! [ -f /etc/t2center/backlight.json ]; then
      DAEMON_STATE=armed # restarted but regulating NOTHING: 'up' would read as healthy
      echo "note: t2center-backlightd restarted but has NO profile: it idles in the config wait-loop until one is applied in the Beleuchtung page" >&2
    elif ! command -v python3 >/dev/null 2>&1; then
# without
# python3 the validator itself fails, which this line reported as
# "missing/corrupt" for a possibly perfectly healthy profile.
      DAEMON_STATE=untested # up, but nobody checked the profile
      echo "note: t2center-backlightd restarted but its profile could NOT be validated (python3 missing): install python3 to check it" >&2
    elif ! profile_json_ok; then
      DAEMON_STATE=armed # schema-defect profile: wait-loop, not healthy
      echo "note: t2center-backlightd restarted but its profile fails the schema gate (corrupt?): it idles in the config wait-loop until re-applied in the Beleuchtung page" >&2
    fi
    systemctl restart t2center-backlightd \
        || { DAEMON_STATE=down; echo "warning: t2center-backlightd restart failed: old binary stays loaded until reboot" >&2; }
elif systemctl is-enabled --quiet t2center-backlightd 2>/dev/null \
     && [ ! -f /etc/t2center/user-disabled ]; then
# an ENABLED unit that was failed/inactive got its counter
# cleared above but stayed down: reinstall with a fixed binary must
# bring an enabled service back up, not leave it off until manual start.
# same profile guard as the first-install branch
# an enabled machine whose profile was later REMOVED must not be started
# into the boot wait-loop by a reinstall.
# a stop whose systemctl disable FAILED leaves the unit
# enabled WITH the user-disabled marker; consulting the marker only
# further down re-armed the opt-out. The marker outranks is-enabled
# such a machine falls through to the explicit opt-out branch below.
    if [ -f /etc/t2center/backlight.json ] && profile_json_ok; then
      systemctl start t2center-backlightd \
          || { DAEMON_STATE=down; echo "warning: t2center-backlightd start failed after reinstall" >&2; }
    else
      DAEMON_STATE=armed # enabled, intentionally not started (no profile)
      if [ -f /etc/t2center/backlight.json ]; then
        if ! command -v python3 >/dev/null 2>&1; then
          echo "warning: python3 missing: cannot validate /etc/t2center/backlight.json; daemon stays enabled but was NOT started (install python3 or apply a profile in the Beleuchtung page)" >&2
        else
          echo "warning: /etc/t2center/backlight.json exists but fails the schema gate (corrupt?): daemon stays enabled but was NOT started; re-apply the profile in the Beleuchtung page" >&2
        fi
      else
        echo "note: no lighting profile: daemon stays enabled but was not started; apply a profile in the Beleuchtung page" >&2
      fi
    fi
elif systemctl is-enabled t2center-backlightd 2>/dev/null | grep -qE "^masked"; then
# masked-runtime systemctl mask --runtime, state
# under /run reported "masked-runtime" and fell through to the plain
# disabled wording: an explicit operator mask must read as masked.
# a MASKED unit is an explicit operator opt-out
# stronger than disabled. is-enabled --quiet reports non-zero for it
# which used to fall into the enable branch and silently unmask+start.
    DAEMON_STATE=masked # an explicit opt-out is NOT "up"
    echo "note: t2center-backlightd is masked: staying untouched (unmask manually to use it)" >&2
elif [ -f /etc/t2center/user-disabled ]; then
# a USER-DISABLED daemon must never be re-armed by an
# upgrade: the opt-out would silently come back live. stop writes an
# explicit marker profile presence alone cannot tell "never configured"
# from "configured then disabled"; set and start: both explicit
# opt-ins: remove it. Only a never-configured machine auto-enables.
    DAEMON_STATE=disabled # opt-out branches must not print daemon=up
# marker present but the process still RUNNING (a stop whose disable
# leg failed, or a manual start): the freshly installed binary would
# sit on disk while the OLD root process keeps regulating: and the
# summary said 'disabled'. A stale root daemon is worse than an honest
# warning: stop it, then report.
    if systemctl is-active --quiet t2center-backlightd 2>/dev/null; then
      echo "note: t2center-backlightd still RUNNING despite the opt-out marker (partial stop?): stopping it so the old binary stops regulating" >&2
      systemctl stop t2center-backlightd 2>/dev/null || true
      systemctl is-active --quiet t2center-backlightd 2>/dev/null && { echo "warning: t2center-backlightd refuses to stop: old binary still active, investigate manually" >&2; DAEMON_STATE=half-stopped; }
    fi
    echo "note: t2center-backlightd stays disabled: user opt-out marker present (apply a profile in the Beleuchtung page to re-enable)" >&2
else
# an operator who disabled via plain `systemctl
# disable` (never through the GUI) wrote no user-disabled marker, and
# this branch silently re-armed them on the next reinstall. is-enabled
# tells a KNOWN-but-disabled unit ("disabled") from a never-installed
# one ("not-found"): only the latter is a true first install.
# the decision uses the PRE-install state (PREV_EN)
# is-enabled NOW always says "disabled" for a unit we just installed.
    if [ -n "$PREV_EN" ] && [ "$PREV_EN" != "not-found" ]; then
      DAEMON_STATE=disabled # staying disabled, report it honestly
# a mask outside /etc/systemd/system e.g.
# vendor mask in /lib never set MASKED_WAS and is-enabled no longer
# says masked here. PREV_EN=masked would claim "disabled". Own wording.
# systemctl mask --runtime records
# "masked-runtime" under /run: it fell to the generic "disabled"
# wording, contradicting this branch's own "a mask must read as
# masked" invariant (line above).
      if [ "$PREV_EN" = "masked" ] || [ "$PREV_EN" = "masked-runtime" ]; then
        echo "note: t2center-backlightd was masked outside the standard path (pre-install state=masked): staying disabled; run systemctl enable to opt back in" >&2
      else
      echo "note: t2center-backlightd was disabled outside the GUI (pre-install state=$PREV_EN): staying disabled; run systemctl enable to opt back in" >&2
      fi
    else
# first install had NO enable branch at all: the
# freshly installed unit stayed disabled+stopped until the user opened
# the Beleuchtung page. The unit file was just installed above, so a
# failed enable here is a hard fact the operator must see.
    ENABLE_OK=1
    systemctl enable t2center-backlightd \
        || { ENABLE_OK=0; DAEMON_STATE=down; echo "warning: t2center-backlightd enable failed: enable it manually or apply a profile in the Beleuchtung page" >&2; }
# starting on first install WITHOUT a profile put
# a root daemon into the boot wait-loop forever: one journal line
# minute (~525k lines/year) on machines that never use Beleuchtung.
# enable stays (opt-in survives), start only when a profile exists
# the GUI apply verb starts the unit itself the moment one is set.
    if [ "$ENABLE_OK" = 0 ]; then
      : # enable failed: DAEMON_STATE stays down; do NOT start: a running
# but unenabled unit reads as a contradiction. The GUI
# start/apply verbs bring it up once enable is fixed.
      echo "note: daemon not started (enable failed): fix enable, then apply a profile" >&2
    elif [ -f /etc/t2center/backlight.json ] && profile_json_ok; then
      systemctl start t2center-backlightd \
          || { DAEMON_STATE=down; echo "warning: t2center-backlightd start after first-install enable failed" >&2; }
    else
      DAEMON_STATE=armed # enabled, intentionally not started yet
      if [ -f /etc/t2center/backlight.json ]; then
        if ! command -v python3 >/dev/null 2>&1; then
          echo "warning: python3 missing: cannot validate /etc/t2center/backlight.json; daemon enabled but NOT started (install python3 or apply a profile in the Beleuchtung page)" >&2
        else
          echo "warning: /etc/t2center/backlight.json exists but fails the schema gate (corrupt?): daemon enabled but NOT started; re-apply the profile in the Beleuchtung page" >&2
        fi
      else
        echo "note: no lighting profile yet: daemon enabled but not started; it starts when you apply one in the Beleuchtung page"
      fi
    fi
    fi
fi
install -Dm 644 factory/touchbar.toml /usr/local/lib/t2center/factory/touchbar.toml
# DSP profiles: factory confs per profile dir + FIR wavs for generated
# profiles: same layout the deb ships and the seed script reads. The FIR
# data is not in the repo, so pull the pinned upstream revision first.
bash scripts/fetch-dsp.sh
for d in 16_1 16_2 16_3 16_4 15_1 15_2 15_4 8_1 8_2 9_1; do
    install -d /usr/local/lib/t2center/factory/$d
    install -m 644 factory/$d/*.conf /usr/local/lib/t2center/factory/$d/
    install -m 644 factory/$d/requirements.txt /usr/local/lib/t2center/factory/$d/
done
for d in 16_2 16_3 16_4 15_1 15_2 15_4 8_1 8_2 9_1; do
    install -d /usr/local/share/t2center/dsp/$d
    install -m 644 dsp/$d/*.wav /usr/local/share/t2center/dsp/$d/
    install -m 644 dsp/$d/*.json /usr/local/share/t2center/dsp/$d/
    [ -f dsp/$d/LICENSE.asahi-audio ] && install -m 644 dsp/$d/LICENSE.asahi-audio /usr/local/share/t2center/dsp/$d/ || true
done
install -m 644 dsp/LICENSE.asahi-audio /usr/local/share/t2center/dsp/
install -m 644 dsp/LICENSE /usr/local/share/t2center/dsp/LICENSE.upstream
install -Dm 644 helpers/de.t2center.App.policy /usr/share/polkit-1/actions/de.t2center.App.policy
install -Dm 644 assets/de.t2center.App.desktop /usr/share/applications/de.t2center.App.desktop
install -Dm 644 assets/hicolor/scalable/apps/de.t2center.App.svg /usr/share/icons/hicolor/scalable/apps/de.t2center.App.svg
# custom symbolic action icons (sidebar/nav): the installed binary has no
# repo./assets next to it, so register_icon_theme cannot find them
# install them into the system hicolor theme instead.
shopt -s nullglob
for svg in assets/hicolor/scalable/actions/*.svg; do
    install -Dm 644 "$svg" "/usr/share/icons/hicolor/scalable/actions/$(basename "$svg")"
done

# --- privileged control daemon -------------------------------------------------
# the control daemon needs no profile and no opt-in marker: it idles on a
# socket and only acts when the GUI asks. Enabling it is always safe; an
# operator who masked it explicitly stays respected (mask re-armed below).
CTL_STATE=up
if [ "$CTL_PREV_MASK" = 1 ]; then
# a persistent mask outranks a runtime mask: install -Dm above already
# unlinked the /etc /dev/null symlink, and if the runtime arm handled
# the combined state it would park the unit and re-arm only /run: the
# persistent /etc mask would be gone and the tmpfiles restore rule would
# bring the real unit back at the next boot, silently reviving a daemon
# the operator permanently opted out of. Re-arm /etc (it shadows /run
# anyway); the existing /run symlink covers this boot and clears at
# reboot by design, exactly as the persistent mask intends.
# masking on disk does not terminate a live process: a daemon left
# running from a previous install keeps serving this boot with only the
# unit shadowed. Stop it first (best effort: it may not be running).
  systemctl stop t2centerd 2>/dev/null || true
  if systemctl is-active --quiet t2centerd 2>/dev/null; then
# same escalation as the runtime branch: SIGTERM did not take, and the
# operator explicitly opted out of this daemon: escalate while the
# unit still exists so the orphan cannot serve root verbs all boot.
    systemctl kill --kill-who=all -s SIGKILL t2centerd 2>/dev/null || true
    # SIGKILL lands instantly on the task, but the cgroup teardown that
    # flips the unit to inactive is not instant: one fixed sleep can
    # outlive it and mislabel a dying process as unkillable. Poll the
    # state, then decide.
    _kill_settle=0
    while [ "$_kill_settle" -lt 4 ] && systemctl is-active --quiet t2centerd 2>/dev/null; do
      sleep 0.5; _kill_settle=$((_kill_settle+1))
    done
  fi
  # (unit is still real HERE: the ln below masks it; after the ln,
  # pgrep is the honest probe: see the check that follows the mask)
  if systemctl is-active --quiet t2centerd 2>/dev/null; then
    CTL_PID=$(systemctl show -p MainPID --value t2centerd 2>/dev/null || echo "")
    echo "warning: t2centerd refuses to stop even on SIGKILL: the unit is still loaded; kill it directly (kill -9 ${CTL_PID:-<MainPID>})" >&2
  fi
  ln -sf /dev/null /etc/systemd/system/t2centerd.service || true
  # verification AFTER the mask must not ask systemd about a masked
  # unit: systemctl reads a masked unit as inactive no matter what the
  # process table says, so an is-active gate here can never fire and
  # the "refuses to stop" warning below it is unreachable. Ask the
  # process table directly instead: the unit may be shadowed, but a
  # surviving orphan is a surviving orphan.
  if [ -n "$(pgrep -x t2centerd 2>/dev/null)" ]; then
    CTL_PID=$(pgrep -x t2centerd 2>/dev/null | head -1)
    echo "warning: t2centerd refuses to stop even on SIGKILL: the masked unit is still running this boot; kill it directly (kill -9 ${CTL_PID:-<MainPID>})" >&2
  fi
# the restore rule and the parked copy are the LAST fallback if this
# mask symlink did not land (read-only /etc late in the run): deleting
# them before verifying the link leaves an unmasked boot with no
# scaffolding left at all. Drop them only once the mask is real.
  if [ "$(readlink /etc/systemd/system/t2centerd.service 2>/dev/null)" = /dev/null ]; then
    rm -f /etc/tmpfiles.d/t2centerd-restore.conf /var/lib/t2center/units/t2centerd.service
  fi
  CTL_RELOAD_OK=1
  systemctl daemon-reload || { CTL_RELOAD_OK=0; echo "warning: daemon-reload after ctl mask re-arm failed" >&2; }
# report what is on disk, not what the arm intended: a read-only /etc
# makes the /dev/null symlink a silent no-op, and "masked" would then
# hide a real unit the next boot happily starts. And when the reload
# failed, the LOADED unit may still be the unmasked one install -Dm
# brought in above: disk and memory disagree until the next reload, so
# say down instead of a masked promise this boot does not keep.
  if [ "$CTL_RELOAD_OK" = 0 ]; then
# is-enabled would read the just-written disk state (masked) and prove
# nothing about the LOADED unit: without a successful reload the
# manager may still run the unmasked unit from the earlier reload.
# Derive the verdict from the reload result itself: down = "cannot
# promise this boot obeys the mask".
    CTL_STATE=down
    echo "warning: on-disk mask created but no successful daemon-reload: the running systemd may still hold the unmasked unit loaded; the mask lands with the next daemon-reload/reboot" >&2
  elif [ "$(readlink /etc/systemd/system/t2centerd.service 2>/dev/null)" = /dev/null ]; then
    CTL_STATE=masked
  else
    CTL_STATE=down
    echo "warning: could not create the persistent mask symlink: unit reported unmasked; check /etc/systemd/system" >&2
  fi
elif [ "$CTL_RUNTIME_MASK" = 1 ]; then
# /etc outranks /run in systemd, so the real unit installed above would
# silently shadow the operator's `mask --runtime`. Move it out of the
# tree and re-arm the /run symlink (install -Dm never touched it): the
# mask stays effective this boot. A runtime mask clears at reboot by
# design: so leave a tmpfiles rule that restores the unit file at the
# next boot, before units are resolved: the daemon comes back exactly
# when the operator asked for it, no reinstall needed.
# A daemon that is RUNNING right now keeps serving until it dies:
# masking on disk does not stop a live process, and once the unit file
# is moved out neither Restart=always nor a manual systemctl stop can
# reach it anymore. Stop it first (best effort: it may not be running).
  systemctl stop t2centerd 2>/dev/null || true
  if systemctl is-active --quiet t2centerd 2>/dev/null; then
# a unit that survives SIGTERM (stuck in D, ignoring the default kill
# signal) must be forced down BEFORE the unit is parked: after the
# move, systemd has no handle left and the orphan serves root verbs
# for the rest of the boot. Escalate while the unit still exists.
    systemctl kill --kill-who=all -s SIGKILL t2centerd 2>/dev/null || true
    # SIGKILL lands instantly on the task, but the cgroup teardown that
    # flips the unit to inactive is not instant: one fixed sleep can
    # outlive it and mislabel a dying process as unkillable. Poll the
    # state, then decide.
    _kill_settle=0
    while [ "$_kill_settle" -lt 4 ] && systemctl is-active --quiet t2centerd 2>/dev/null; do
      sleep 0.5; _kill_settle=$((_kill_settle+1))
    done
  fi
  if systemctl is-active --quiet t2centerd 2>/dev/null; then
# even SIGKILL through systemd failed: name the concrete undo instead
# of a vague "investigate manually".
    CTL_PID=$(systemctl show -p MainPID --value t2centerd 2>/dev/null || echo "")
    echo "warning: t2centerd refuses to stop even on SIGKILL: after parking, kill it directly (kill -9 ${CTL_PID:-<MainPID>}) to end the orphan" >&2
  fi
# The restore rule is staged BEFORE the unit is parked: a kill between
# the two used to leave a parked unit with no rule: the silent-loss
# class this branch exists to prevent. A staged rule whose target is
# still in /etc is harmless (type C copies only when the target is
# absent, and the real unit IS the target at that moment).
  if install -d /var/lib/t2center/units 2>/dev/null && \
     printf 'C /etc/systemd/system/t2centerd.service 0644 root root - /var/lib/t2center/units/t2centerd.service\n' > /etc/tmpfiles.d/t2centerd-restore.conf; then
# type C (not C+): copies only when the target is ABSENT: a later
# persistent `systemctl mask` leaves a /dev/null symlink at the
# target that this rule must never replace with the real unit.
    # mask first, park second: the old order removed the /etc unit and
    # only then created the /run symlink: a window in which a
    # concurrent daemon-reload resolved the unit as ABSENT and the
    # operator's mask was briefly not in effect. With the symlink
    # already in /run, every reload in between sees the unit masked.
    ln -sf /dev/null /run/systemd/system/t2centerd.service || true
# idempotence with the early park next to the install -Dm: if the unit
# was already moved in this run, mv would "fail" on a missing source
# and this arm would fail closed to a PERSISTENT /etc mask: the wrong
# opt-out semantics for a runtime mask. An already-parked copy with no
# /etc unit is the success state of the early park, not a failure.
    if [ ! -e /etc/systemd/system/t2centerd.service ] && \
       [ -f /var/lib/t2center/units/t2centerd.service ]; then
      CTL_RELOAD_OK=1
      systemctl daemon-reload \
        || { CTL_RELOAD_OK=0; echo "warning: daemon-reload after ctl runtime-mask re-arm failed: the mask is on disk but may only take effect at the next daemon-reload/reboot" >&2; }
# same state reporting as the mv path below: an early-parked unit is
# MASKED, not up. Leaving CTL_STATE=up here would arm the rollout
# marker (the gate at the end of this section checks for up) and send
# the GUI to a socket no daemon will ever serve again: the operator
# opted out, the summary must say masked.
      if [ "$CTL_RELOAD_OK" = 0 ]; then
        CTL_STATE=down
      elif [ "$(readlink /run/systemd/system/t2centerd.service 2>/dev/null)" = /dev/null ]; then
        CTL_STATE=masked
      else
        CTL_STATE=down
        echo "warning: runtime mask could not be created in /run: the daemon stays unmasked but not running; re-run install to retry" >&2
      fi
    elif mv -f /etc/systemd/system/t2centerd.service /var/lib/t2center/units/t2centerd.service; then
      CTL_RELOAD_OK=1
      systemctl daemon-reload \
        || { CTL_RELOAD_OK=0; echo "warning: daemon-reload after ctl runtime-mask re-arm failed: the mask is on disk but may only take effect at the next daemon-reload/reboot" >&2; }
      if [ "$CTL_RELOAD_OK" = 0 ]; then
# the manager still holds the UNMASKED unit it loaded earlier: the disk
# says masked, memory says otherwise. Report what this boot actually
# does, not what the disk promises for the next one.
        CTL_STATE=down
        echo "warning: the running systemd still has the unmasked unit loaded despite the on-disk mask: state reports down; the mask takes effect at the next daemon-reload/reboot" >&2
      elif [ "$(readlink /run/systemd/system/t2centerd.service 2>/dev/null)" = /dev/null ]; then
        CTL_STATE=masked
      else
    # the unit was parked but the runtime mask did not land: the daemon is
    # simply down, NOT masked. Reporting masked would send the operator to
    # 'systemctl unmask' for a state that does not exist.
        CTL_STATE=down
        echo "warning: runtime mask could not be created in /run: the daemon stays unmasked but not running; re-run install to retry" >&2
      fi
    else
# parking failed after the rule was staged: un-stage it (a rule whose
# source never appears is only noise) and fail closed to the
# persistent mask: a real unit left in /etc would shadow the /run
# mask and the script would still report masked.
      rm -f /etc/tmpfiles.d/t2centerd-restore.conf
      ln -sf /dev/null /etc/systemd/system/t2centerd.service || true
      CTL_RELOAD_OK=1
      systemctl daemon-reload \
        || { CTL_RELOAD_OK=0; echo "warning: daemon-reload after ctl mask re-arm failed: the mask is on disk but may only take effect at the next daemon-reload/reboot" >&2; }
      if [ "$CTL_RELOAD_OK" = 0 ]; then
# disk says masked, the loaded unit may not be: same reasoning as the
# persistent-mask branch: report what this boot actually obeys.
        CTL_STATE=down
      elif [ "$(readlink /etc/systemd/system/t2centerd.service 2>/dev/null)" = /dev/null ]; then
        CTL_STATE=masked
# the mask symlink replaced the freshly installed unit file: unmasking
# alone leaves NO unit at all. Be explicit that the undo is a reinstall,
# not an unmask.
        echo "warning: could not park the unit for a runtime mask: masked persistently INSTEAD OF the unit file (the unit itself is gone); re-run install.sh after unmask to restore it" >&2
      else
        CTL_STATE=down
        echo "warning: neither the park nor the persistent mask worked: the unit stays as installed; fix /var/lib or /etc/systemd/system and re-run" >&2
      fi
    fi
  else
    # rule could not be staged (read-only /etc/tmpfiles.d, fs error):
    # no park, no partial state: persistent mask and say how to undo.
    # an OLDER restore rule from a previous runtime mask stays exactly
    # as it is until this persistent mask verifiably landed: the rule is
    # type C (copies only when the target is ABSENT), so while the
    # /dev/null symlink stands at the target it is harmless, and if the
    # symlink could NOT be written it is the only thing keeping the
    # parked unit restorable.
    ln -sf /dev/null /etc/systemd/system/t2centerd.service || true
    if [ "$(readlink /etc/systemd/system/t2centerd.service 2>/dev/null)" = /dev/null ]; then
      rm -f /etc/tmpfiles.d/t2centerd-restore.conf
    fi
    systemctl daemon-reload \
      || echo "warning: daemon-reload after ctl mask re-arm failed: the mask is on disk but may only take effect at the next daemon-reload/reboot" >&2
    if [ "$(readlink /etc/systemd/system/t2centerd.service 2>/dev/null)" = /dev/null ]; then
      CTL_STATE=masked
      # no park happened on this route (staging the rule failed first),
      # so the ONLY copy of the unit was the /etc file ln -sf just
      # replaced: name the truth: re-install restores it.
      echo "warning: could not stage the runtime-mask restore rule: masked persistently instead, and the unit file in /etc was replaced by the mask itself: unmask alone leaves no unit to start: re-run install.sh to restore the daemon, then mask --runtime if that was the intent" >&2
    else
# even the persistent mask did not land (/etc unwritable in a way that
# defeated ln -sf): nothing was staged, nothing was parked: the unit
# simply stays exactly as installed, running and unmasked.
      CTL_STATE=down
      echo "warning: neither the restore rule nor the persistent mask landed: the unit stays as installed (unmasked); fix /etc/systemd/system writability and re-run" >&2
    fi
  fi
else
# any restore scaffolding from a past runtime-mask state is obsolete the
# moment the unit is managed normally again: install -Dm above already
# wrote the current unit into /etc.
  rm -f /etc/tmpfiles.d/t2centerd-restore.conf /var/lib/t2center/units/t2centerd.service
  if [ "$CTL_PREV_EN" = "disabled" ]; then
# ONLY the literal 'disabled' state is a plain operator opt-out: an
# installed-and-ENABLED daemon (PREV_EN=enabled) must take the
# enable/restart path below, or the reinstall would withdraw the
# rollout marker while the unit stays enabled and keeps starting.
# Masked states were handled by the mask arms above.
    CTL_STATE=disabled
# 'disabled' on disk does not prove the process is gone: a disable
# whose stop leg failed, or a manual start, leaves the OLD privileged
# daemon serving while this branch withdraws the rollout marker and
# reports ctld=disabled. Same handling the backlightd opt-out branch
# got: probe, stop, warn if it refuses.
    if systemctl is-active --quiet t2centerd 2>/dev/null; then
      echo "note: t2centerd still RUNNING despite the opt-out: stopping it so the old binary stops serving" >&2
      systemctl stop t2centerd 2>/dev/null || true
      if systemctl is-active --quiet t2centerd 2>/dev/null; then
        # a live root daemon serving verbs IS the same risk the mask
        # branches escalate for: an unmasked orphan must not survive
        # the install just because its enable state differs. Same
        # SIGKILL escalation + bounded settle as the masked paths.
        echo "note: t2centerd ignores SIGTERM: escalating to SIGKILL" >&2
        systemctl kill -s SIGKILL t2centerd 2>/dev/null || true
        for _ks in 1 2 3 4; do
          systemctl is-active --quiet t2centerd 2>/dev/null || break
          sleep 0.5
        done
        systemctl is-active --quiet t2centerd 2>/dev/null && echo "warning: t2centerd refuses even SIGKILL: old binary still active, investigate manually" >&2
      fi
    fi
    echo "note: t2centerd was disabled outside the GUI (pre-install state=$CTL_PREV_EN): staying disabled; run systemctl enable t2centerd, then re-run install.sh to re-arm the rollout marker" >&2
  elif ! systemctl enable t2centerd >/dev/null 2>&1; then
    CTL_STATE=down
    echo "warning: systemctl enable t2centerd failed: skipping start, verbs stay on polkit" >&2
  else
    systemctl reset-failed t2centerd 2>/dev/null || true
    systemctl restart t2centerd 2>/dev/null || echo "warning: t2centerd start reported failure" >&2
    # the exit code alone is not proof: Restart=always can mask a
    # crash-looping unit that "restarted" fine. Trust only the read-back,
    # and poll it: one instant is-active probe can land in the brief
    # activating window of a healthy start (falsely down, marker wrongly
    # withdrawn) or in the short active window between crash respawns
    # (falsely up, marker armed for a dying daemon). Up to ~5 s of
    # 0.5 s polls settles both directions.
    CTL_STATE=down
# process liveness is not a serving server: a crash-loop inside the
# StartLimitBurst window shows brief is-active windows between respawns
# (socket bound, later fault). The proof that matters is one framed
# ping/pong over the real socket: the exact round trip the GUI will
# use: so poll THAT, not is-active.
    echo "note: probing the daemon socket for its first answer..." >&2
# probe path derived from the UNIT itself, not a third hardcoding:
# RuntimeDirectory names the dir the unit mounts, and the daemon's
# ctl.sock lives under it: two definitions (unit + ctld), one probe
# read from the unit. If a refactor moves the unit's dir, the probe
# follows instead of silently failing safe on a stale literal.
    CTL_RT_DIR=$(systemctl show -p RuntimeDirectory --value t2centerd 2>/dev/null || true)
    [ -n "$CTL_RT_DIR" ] && [ "$CTL_RT_DIR" != none ] || CTL_RT_DIR=t2center-ctl
    CTL_PROBE_SOCK=/run/$CTL_RT_DIR/ctl.sock
    # NRestarts only ever counts AUTOMATIC restarts: a crash-loop bumps
    # it on every respawn, a manual restart never does. Time-based pong
    # criteria alone are beatable by periodic crash windows (each
    # respawn rebinds the socket), so the pairing rule is: answer across
    # a full RestartSec span AND show zero automatic restarts meanwhile.
    CTL_N0=$(systemctl show -p NRestarts --value t2centerd 2>/dev/null || echo 0)
# the rest-proof windows below are 4 s: they only separate a healthy
# daemon from a crash-loop while RestartSec stays below them, because
# one respawn lands after RestartSec. Read it from the unit instead of
# trusting the margin. NOT a hard abort: binaries, units and helpers
# are already installed at this point: aborting would leave a
# half-installed system. Degrade instead: mark the health verdict
# untrustworthy so every proof path (socket probe, no-python3
# fallback, patient round) leaves the marker withdrawn and all verbs
# on the proven polkit route until the probe windows are raised
# (search 'rest-proof windows').
    # PINNED against systemd 255 (Ubuntu 24.04 noble), which is what
    # this installer targets: 255 prints timespan properties in HUMAN units ("3s",
    # "100ms", "1min 30s", "infinity"), never bare integers. A purely
    # numeric parse treats every real value as unknown and the guard
    # silently never fires. Sum the unit tokens to whole seconds.
    CTL_RESTART_SEC=$(systemctl show -p RestartUSec --value t2centerd 2>/dev/null | awk '
      function unitsec(n, un) {
        if (un == "")             return n
        if (un == "us")           return n / 1000000
        if (un == "ms")           return n / 1000
        if (un == "s" || un == "sec" || un == "second") return n
        if (un == "min" || un == "minute")              return n * 60
        if (un == "h" || un == "hr" || un == "hour")    return n * 3600
        if (un == "d" || un == "day")                   return n * 86400
        if (un == "w" || un == "week")                  return n * 604800
        if (un == "mo" || un == "month")                return n * 2592000
        if (un == "y" || un == "yr" || un == "year")    return n * 31536000
        return -1
      }
      function secs(tok, m, n, un, v) {
        # a value like [2][months] arrives as TWO tokens and is joined
        # by the loop below; the UNIT is then looked up in a fixed
        # table and never guessed from the tail. A bare s$ catchall
        # once turned "2days" into "2day", awk coerced that to the
        # number 0, and the probe windows were silently trusted for a
        # days-long restart interval. Exact unit match first, then ONE
        # optional plural s (so "ms" stays ms and "days" finds day);
        # anything unknown returns -1 = untrusted, never a number.
        # match() RETURNS the start position (always 1 for ^...), the
        # LENGTH lives in RLENGTH: using the return value silently
        # truncated every multi-digit value to its first digit.
        if (match(tok, /^[0-9]+/) == 0) return -1
        n = substr(tok, 1, RLENGTH) + 0
        un = substr(tok, RLENGTH + 1)
        # a fractional amount ("1.5s") is built by integer arithmetic:
        # coercing "2.5" with +0 is LOCALE-DEPENDENT (mawk on a
        # comma-decimal locale silently truncated it to 2): digits
        # divided by a power of ten give the same value everywhere.
        if (un ~ /^\.[0-9]/) {
          # digits only up to the first non-digit after the dot:
          # ".5min" is NOT the digit string "5min"
          f = substr(un, 2); dl = 0
          while (dl < length(f) && substr(f, dl + 1, 1) ~ /[0-9]/) dl++
          fv = substr(f, 1, dl) + 0; pw = 1
          for (di = 0; di < dl; di++) pw *= 10
          n = n + fv / pw
          un = substr(un, dl + 2)
        }
        v = unitsec(n, un)
        if (v >= 0 || un == "") return v
        if (un ~ /s$/) return unitsec(n, substr(un, 1, length(un) - 1))
        return -1
      }
      { if ($0 ~ /infinity/) { print "inf"; exit }
        # an EMPTY but successful read is unknown, not zero: NF=0
        # would sum to 0 and the 4s window would be trusted for an
        # interval nobody ever read.
        if (NF == 0) { print "x"; exit }
        j = ""; n2 = 0
        for (i = 1; i <= NF; i++) {
          if ($i ~ /^[0-9]+(\.[0-9]+)?$/ && i < NF && $(i+1) ~ /^[a-z]+$/) { j = j (n2 ? " " : "") $i $(i+1); i++; n2++ }
          else { j = j (n2 ? " " : "") $i; n2++ }
        }
        n = split(j, u, " ")
        t = 0; ok = 1
        for (i = 1; i <= n; i++) { v = secs(u[i]); if (v < 0) { ok = 0; break } t += v }
        print (ok ? int(t) : "x") }' || true)
    case "$CTL_RESTART_SEC" in
      inf) ;; # genuinely never auto-respawns: cannot crash-loop past
              # the windows, so the probe windows need no re-check
      '') # an EMPTY read means the property was UNREADABLE (older
          # systemd, transient dbus failure), not "never respawns".
          # Trusting the window for an unknown interval is the same
          # guess as an unparseable one: degrade, marker stays out.
          echo "warning: t2centerd RestartSec could not be read: the rest-proof window cannot be trusted; the daemon stays UNROUTED until it is" >&2
          CTL_RESTART_SEC_BAD=1;;
      x) # UNPARSEABLE span: trusting the 4 s window would be a guess:
         # an interval above it is entirely possible (e.g. a unit set to
         # respawn every hour), and then a pong inside one serving window
         # proves nothing. Degrade like the explicit >= 4 s case.
         echo "warning: t2centerd RestartSec is not a parseable timespan ($CTL_RESTART_SEC): the rest-proof window cannot be trusted; the daemon stays UNROUTED until it is" >&2
         CTL_RESTART_SEC_BAD=1;;
      *) if [ "$CTL_RESTART_SEC" -ge 4 ]; then
           echo "warning: t2centerd RestartSec=${CTL_RESTART_SEC}s is >= the 4s rest-proof window: the health probe cannot tell a crash-loop from a healthy daemon; the daemon stays UNROUTED until the probe windows are raised" >&2
           CTL_RESTART_SEC_BAD=1
         fi;;
    esac
# set -u: the pong branch reads this on its FIRST hit, before any
# assignment below can have run: unset meant "unbound variable" and
# killed the install exactly when the daemon answered healthily.
    CTL_FIRST_PONG_T=""
    for _probe in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18; do
      # no python3 on the box: the socket probe below cannot run; fall
      # back to the weaker liveness read (the helper verbs need python3
      # anyway, so this only affects which verdict gets reported)
      if ! command -v python3 >/dev/null 2>&1; then
        # weaker read, but do not settle on one instant: restart is async
        # and a single probe can land mid-startup (falsely down, marker
        # wrongly withdrawn). Three 0.5 s polls cover the start window.
        for _act in 1 2 3; do
          if systemctl is-active --quiet t2centerd 2>/dev/null; then CTL_STATE=up; break; fi
          sleep 0.5
        done
# is-active alone is NOT rest proof: a crash-looping unit (RestartSec=3)
# shows active windows between respawns, and without python3 the socket
# cannot be probed at all. Demand survival across a full RestartSec
# span, and check NRestarts (only automatic restarts bump it): if the
# unit respawned during the span, the marker stays withdrawn.
        if [ "$CTL_STATE" = up ]; then
          CTL_NP0=$(systemctl show -p NRestarts --value t2centerd 2>/dev/null || echo x)
          sleep 4
          if ! systemctl is-active --quiet t2centerd 2>/dev/null \
             || [ "$(systemctl show -p NRestarts --value t2centerd 2>/dev/null || echo y)" != "$CTL_NP0" ]; then
            CTL_STATE=down
          fi
        fi
        break
      fi
      # the path below is ctl.rs SOCKET_PATH + the unit's RuntimeDirectory
      # by convention; if either moves, this probe fails SAFE (marker
      # withdrawn, verbs fall back to polkit), never mis-arms.
      if T2C_PROBE_SOCK="$CTL_PROBE_SOCK" python3 -I - <<'PYEOF' >/dev/null 2>&1
import os, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(1)
try:
    s.connect(os.environ["T2C_PROBE_SOCK"])
    s.sendall(b'{"cmd":"ping","args":[]}\n')
    d = s.recv(4096)
    sys.exit(0 if b"pong" in d else 1)
except Exception:
    sys.exit(1)
PYEOF
      then
# ONE pong is not proof, and even two pongs at 0.5 s are not: with
# RestartSec=3 a crash-looping unit serves its socket for seconds at a
# time between respawns, so 2 pongs fit inside a single serving
# window. The rest criterion is TIME: pong, wait longer than
# RestartSec, pong again: answering across a full respawn interval
# means the process survived one.
        if [ -z "$CTL_FIRST_PONG_T" ]; then
          CTL_FIRST_PONG_T=$SECONDS
        elif [ $(( SECONDS - CTL_FIRST_PONG_T )) -ge 4 ]; then
          # ONE systemctl read carries BOTH facts: NRestarts and
          # ActiveState come from the same manager snapshot, so a crash
          # and auto-respawn cannot slip between two separate probes
          # (read NRestarts, then is-active lands in the respawn's
          # brief active window and the pair falsely proves calm).
          CTL_STATE_LINE=$(systemctl show -p NRestarts -p ActiveState --value t2centerd 2>/dev/null || true)
          # ONE systemctl read for both facts (a crash+respawn cannot
          # slip between two probes). --value prints one line per
          # property but the ORDER is an implementation detail, so
          # identify by shape: NRestarts is all digits, ActiveState a
          # word. mapfile keeps both from the same manager snapshot.
          CTL_N1=x; CTL_ACT1=x
          while IFS= read -r _bal_v; do
            case "$_bal_v" in
              ''|*[!0-9]*) [ "$CTL_ACT1" = x ] && CTL_ACT1="$_bal_v";;
              *)           [ "$CTL_N1" = x ] && CTL_N1="$_bal_v";;
            esac
          done <<CTL_SPLIT_EOF
${CTL_STATE_LINE:-}
CTL_SPLIT_EOF
          if [ "$CTL_N1" = "$CTL_N0" ] && [ "$CTL_ACT1" = active ]; then
            CTL_STATE=up
            break
          fi
          # respawned inside the window: demand a fresh quiet
          # interval AND move the NRestarts baseline to what was just
          # observed: a stale CTL_N0 makes the equality test above
          # unmatchable for the rest of the install, so a daemon that
          # crashed once and then stayed healthy would still end up
          # UNROUTED.
          CTL_N0="$CTL_N1"
          CTL_FIRST_PONG_T=""
        fi
      else
        CTL_FIRST_PONG_T=""
      fi
      sleep 0.5
    done
    # a very slow box can still sit in `activating` when the fast polls
    # ran out: is-active says false there, and the marker withdrawal
    # would punish a daemon that only needed longer to bind the socket.
    if [ "$CTL_STATE" != up ] && systemctl show -p ActiveState --value t2centerd 2>/dev/null | grep -qE '^(activating|active)$'; then
# active but mute: a cold or loaded box can need longer than the
# 0.5 s cadence to bind and serve. ONE more patient round before the
# (sticky until next install) marker withdrawal decides.
      sleep 3
      CTL_PAT_FIRST=""
      CTL_PAT_N0=$(systemctl show -p NRestarts --value t2centerd 2>/dev/null || echo 0)
      for _pat in 1 2 3 4; do
        if T2C_PROBE_SOCK="$CTL_PROBE_SOCK" python3 -I - <<'PYEOF2' >/dev/null 2>&1
import os, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(2)
try:
    s.connect(os.environ["T2C_PROBE_SOCK"])
    s.sendall(b'{"cmd":"ping","args":[]}\n')
    d = s.recv(4096)
    sys.exit(0 if b"pong" in d else 1)
except Exception:
    sys.exit(1)
PYEOF2
        then
          if [ -z "$CTL_PAT_FIRST" ]; then CTL_PAT_FIRST=$SECONDS; fi
        else
          CTL_PAT_FIRST=""
        fi
        sleep 2
      done
      CTL_PAT_LINE=$(systemctl show -p NRestarts -p ActiveState --value t2centerd 2>/dev/null || true)
      CTL_PAT_N1=x; CTL_PAT_ACT1=x
      while IFS= read -r _bal_pv; do
        case "$_bal_pv" in
          ''|*[!0-9]*) [ "$CTL_PAT_ACT1" = x ] && CTL_PAT_ACT1="$_bal_pv";;
          *)           [ "$CTL_PAT_N1" = x ] && CTL_PAT_N1="$_bal_pv";;
        esac
      done <<CTL_PAT_EOF
${CTL_PAT_LINE:-}
CTL_PAT_EOF
      if [ -n "$CTL_PAT_FIRST" ] && [ $(( SECONDS - CTL_PAT_FIRST )) -ge 4 ] \
         && [ "$CTL_PAT_ACT1" = active ]; then
        if [ "$CTL_PAT_N1" = "$CTL_PAT_N0" ]; then
          CTL_STATE=up
        elif [ "$CTL_PAT_N1" != x ]; then
          # a crash landed INSIDE the patient window: the daemon then
          # kept serving for the remaining quiet seconds (that is how
          # CTL_PAT_FIRST stayed set), exactly the recovery the fast
          # loop re-baselines for. A stale CTL_PAT_N0 would strand a
          # healthy daemon UNROUTED until the next install: re-base on
          # the observed count and let the next patient round prove the
          # quiet interval against it.
          echo "note: t2centerd restarted once during the patient window: re-based the restart proof on NRestarts=$CTL_PAT_N1; the next install re-arms if it stays healthy" >&2
          CTL_PAT_N0="$CTL_PAT_N1"
        fi
      fi
    fi
    if [ "$CTL_STATE" != up ]; then
      echo "warning: t2centerd not answering on its socket after start: apply verbs fall back to polkit prompts (re-run install.sh to re-arm once it is healthy)" >&2
    fi
  fi
fi
# rollout marker: the GUI routes a helper's verbs to the daemon only while
# both the daemon is proven running AND the verb is listed here. One file,
# one line per migrated verb. P0 ships power only.
# the shared apply lock refuses EVERY mutating verb without
# setfacl/getfacl (daemon route AND polkit route alike): arming the
# marker on an acl-less box would only launder the guaranteed failure
# into a socket round-trip. No acl tooling -> no marker; the polkit
# route keeps the helper's explicit error message instead.
if [ -n "${CTL_RESTART_SEC_BAD:-}" ]; then
  # the marker stays withdrawn regardless of CTL_STATE here
  rm -f /etc/t2center/daemon-rollout
  # the summary must not claim a routed daemon it did not arm:
  # an operator reading ctld=up would assume the socket route is live
  # while every verb actually falls back to polkit.
  if [ "$CTL_STATE" = up ]; then
    CTL_STATE=unrouted
    echo "warning: t2centerd is healthy but NOT routed (restart-interval proof failed): apply verbs use polkit until the RestartSec windows are fixed" >&2
  fi
elif [ "$CTL_STATE" = up ] && command -v python3 >/dev/null 2>&1 && command -v setfacl >/dev/null 2>&1 && command -v getfacl >/dev/null 2>&1; then
  # python3 joins the gate: CTL_STATE can read `up` from the
  # no-python3 fallback, yet the routed power verb runs a
  # python3-requiring helper: arming the marker without it would
  # launder a guaranteed helper failure into a socket round-trip.
  # a missing source marker must not abort a finished install either:
  # degrade to the polkit route (no marker) like every other unproven
  # state, instead of dying under set -e after 95% of the work landed.
  install -Dm 644 helpers/t2centerd-rollout /etc/t2center/daemon-rollout || rm -f /etc/t2center/daemon-rollout
else
# masked or failed to start: a stale marker would keep the GUI probing a
# dead socket on every click (instant refusal + log noise): withdraw it
# so all verbs take the proven pkexec route until the daemon is healthy.
  rm -f /etc/t2center/daemon-rollout
  # a healthy daemon whose marker this gate withheld (python3 or the acl
  # tools missing) is NOT routed either: the same reasoning the
  # restart-proof arm above applies: claiming ctld=up here would promise
  # a socket route the summary never armed.
  if [ "$CTL_STATE" = up ]; then
    CTL_STATE=unrouted
    echo "warning: t2centerd is healthy but NOT routed (python3 or setfacl/getfacl missing): apply verbs use polkit until those tools are installed" >&2
  fi
fi

update-desktop-database /usr/share/applications 2>/dev/null || true
gtk-update-icon-cache -q /usr/share/icons/hicolor 2>/dev/null || true
# the third caller of the touch bar bring-up (postinst + setup helper +
# here): a source install on a box that already has tiny-dfr must place
# the boot drop-in too, or the bar dies on the next reboot. The script
# itself no-ops (TOUCHBAR_SKIPPED) when tiny-dfr is absent or masked.
# stdout carries only the marker contract, stderr carries the reason:
# keep stdout quiet, surface stderr so a source-install failure is
# diagnosable from the install log.
tb_helper=/usr/local/lib/t2center/helpers/t2center-touchbar-init.sh
if [ -x "$tb_helper" ] && ! [ -L "$tb_helper" ]; then
# stderr was captured, not shown: collapse it to ONE line and
# print it once so the install log stays line-structured
tb_reason=$("$tb_helper" 2>&1 >/dev/null) \
  || { tb_reason=$(printf '%s' "$tb_reason" | tr '\n' ' ' | tr -s ' ')
       echo "note: touch bar bring-up failed: ${tb_reason:-see journalctl}" >&2; }
fi
# audio DSP seeding: the third shared call site (postinst + setup helper +
# here) of the ONE seeding script. Same contract: it refuses
# (rc=4/5) unless every filter-chain plugin prerequisite is present: on a
# source install the packages usually come from the manual t2linux steps,
# and where they don't the Setup page's audio DSP row repairs and re-seeds.
as_helper=/usr/local/lib/t2center/helpers/t2center-audio-seed.sh
if [ -x "$as_helper" ] && ! [ -L "$as_helper" ]; then
as_reason=$(timeout -k 10 60 "$as_helper" 2>&1 >/dev/null) \
  || { as_reason=$(printf '%s' "$as_reason" | tr '\n' ' ' | tr -s ' ')
       echo "note: audio DSP confs NOT seeded: ${as_reason:-run the Setup page}" >&2; }
fi
# the counter used to lie; count what is actually on disk instead.
# find, not ls-with-glob: with nullglob an unmatched glob leaves ls
# with NO arguments and it lists the CWD instead of reporting 0.
# only the executable VERB helpers count: t2center-apply-lock.sh is a
# sourced library with no verb of its own, and counting it as a helper
# inflated the number the operator compares against the six verbs.
INSTALLED_HELPERS=$(find /usr/local/lib/t2center/helpers -maxdepth 1 -name '*-apply.sh' 2>/dev/null | wc -l)
# services counted from disk like helpers: the hardcoded 2 went stale
# the day a unit failed to install, and the line promised what was not
# there. A masked unit still EXISTS on disk (/dev/null symlink): the
# honest reading of "installed"; enabled/running state is what
# daemon=/ctld= carry.
INSTALLED_UNITS=0
for _u in /etc/systemd/system/t2center-backlightd.service /etc/systemd/system/t2centerd.service; do
  [ -e "$_u" ] && INSTALLED_UNITS=$((INSTALLED_UNITS+1))
done
echo "INSTALLED bin=/usr/local/bin/t2center helperscripts=$INSTALLED_HELPERS daemon=$DAEMON_STATE ctld=$CTL_STATE service=$INSTALLED_UNITS policy=1 desktop=1 icon=1 actions=custom"
