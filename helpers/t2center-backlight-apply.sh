#!/usr/bin/env bash
# T2 Center — keyboard/touchbar auto-dim helper. Run via pkexec.
# status         : service state + current config.json (or defaults)
# set <src.json> : install config.json (world-readable tmp streamed by the app),
#                  enable+restart t2center-backlightd
# stop           : disable+stop the daemon, reset kernel autodim to defaults
set -u
CONF=/etc/t2center/backlight.json
SVC=t2center-backlightd

# capture kernel touch-bar params BEFORE the daemon first rewrites them;
# stop restores them hard-coded 60/15 are mainline defaults
# this t2 kernel ships 300/330 — "Deaktivieren" made the bar switch off MORE
# aggressively than the state the user had before enabling us)
save_tb_params() {
    local B=/etc/t2center/tb-kernel.bak a d i
    [ -f "$B" ] && return 0
    a=$(cat /sys/module/hid_appletb_kbd/parameters/autodim 2>/dev/null) || return 0
    d=$(cat /sys/module/hid_appletb_kbd/parameters/dim_timeout 2>/dev/null) || return 0
    i=$(cat /sys/module/hid_appletb_kbd/parameters/idle_timeout 2>/dev/null) || return 0
    install -d /etc/t2center
    printf '%s %s %s\n' "$a" "$d" "$i" > "$B"
}

case "${1:-}" in
  status)
    echo "service=$(systemctl is-active $SVC 2>/dev/null)"
    echo "enabled=$(systemctl is-enabled $SVC 2>/dev/null)"
    echo "als=$(cat /sys/bus/iio/devices/iio:device0/in_illuminance_raw 2>/dev/null)"
    echo "kbd=$(cat /sys/class/leds/:white:kbd_backlight/brightness 2>/dev/null)"
    echo "kbd_max=$(cat /sys/class/leds/:white:kbd_backlight/max_brightness 2>/dev/null)"
    echo "tb_autodim=$(cat /sys/module/hid_appletb_kbd/parameters/autodim 2>/dev/null)"
    echo "tb_dim_timeout=$(cat /sys/module/hid_appletb_kbd/parameters/dim_timeout 2>/dev/null)"
    echo "tb_idle_timeout=$(cat /sys/module/hid_appletb_kbd/parameters/idle_timeout 2>/dev/null)"
    if [ -f "$CONF" ]; then echo "---config---"; cat "$CONF"; fi
    ;;
  set)
    SRC=${2:-}
    # defence in depth: the app streams its config through a world-writable
    # dir, so root must distrust the path: fixed shape, no symlink, owned by
    # the authorising user. pkexec exports PKEXEC_UID (NOT SUDO_UID); sudo
    # exports SUDO_UID. Refuse if neither is present .
    case "$SRC" in
      /tmp/t2center-backlight-[-0-9]*.json) ;;
      *) echo "reject: unexpected source path" >&2; exit 2 ;;
    esac
    # bash case '*' matches '/', so re-check the basename alone
    case "$(basename -- "$SRC")" in
      t2center-backlight-[-0-9]*.json) ;;
      *) echo "reject: path traversal in source name" >&2; exit 2 ;;
    esac
    [ "$SRC" = "/tmp/$(basename -- "$SRC")" ] || { echo "reject: not a flat /tmp path" >&2; exit 2; }
    [ -f "$SRC" ] || { echo "source json missing" >&2; exit 2; }
    [ -L "$SRC" ] && { echo "reject: symlink" >&2; exit 2; }
    UID_OK=${PKEXEC_UID:-${SUDO_UID:-}}
    [ -n "$UID_OK" ] || { echo "reject: no invoking uid available" >&2; exit 2; }
    [ "$(stat -c %u "$SRC")" = "$UID_OK" ] || { echo "reject: wrong owner" >&2; exit 2; }
    # fd-based install open the inode ONCE, then run
    # every check (path, owner, JSON) and the copy against /proc/self/fd —
    # nothing re-resolves the path after the open (no check-vs-copy gap, and
    # the validated bytes are exactly the installed bytes). JSON via argv.
    exec 9<"$SRC" || { echo "reject: cannot open source" >&2; exit 2; }
    case "$(readlink /proc/self/fd/9)" in
      "$SRC") ;;
      *) echo "reject: source moved between checks" >&2; exit 2 ;;
    esac
    [ "$(stat -c %u /proc/self/fd/9)" = "$UID_OK" ] || { echo "reject: fd owner changed" >&2; exit 2; }
    [ "$(stat -c %F /proc/self/fd/9)" = "regular file" ] || { echo "reject: fd not a regular file" >&2; exit 2; }
    [ "$(stat -c %s /proc/self/fd/9)" -le 65536 ] || { echo "reject: source too large" >&2; exit 2; }
    python3 -c 'import json,sys; json.load(open(sys.argv[1]))' /proc/self/fd/9 || { echo "invalid json" >&2; exit 2; }
    install -d /etc/t2center
    install -m 600 /proc/self/fd/9 "$CONF.t2center.tmp" && chmod 644 "$CONF.t2center.tmp" && mv -f "$CONF.t2center.tmp" "$CONF" || { echo "reject: config install failed" >&2; exit 1; }
    save_tb_params
    systemctl enable "$SVC" >/dev/null 2>&1 || true
    # state-truthful failure: the config IS installed
    # running daemon hot-reloads it; only the service restart failed
    systemctl restart "$SVC" || { echo "config installed, but service restart failed (service=$(systemctl is-active $SVC 2>/dev/null))" >&2; exit 1; }
    echo "APPLIED service=$(systemctl is-active $SVC 2>/dev/null)"
    ;;
  start)
    save_tb_params
    systemctl enable "$SVC" >/dev/null 2>&1 || true
    systemctl start "$SVC"
    echo "STARTED service=$(systemctl is-active $SVC 2>/dev/null)"
    ;;
  restart)
    systemctl restart "$SVC"
    echo "RESTARTED service=$(systemctl is-active $SVC 2>/dev/null)"
    ;;
  repair)
    # self-heal: fix unit state, restart daemon (the daemon itself re-asserts
    # the hid_appletb_kbd params on start), and make sure the config parses;
    # prints what it checked.
    ERR=0
    python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$CONF" 2>/dev/null || { echo "repair: config unreadable/invalid (leaving defaults in effect)" >&2; ERR=1; }
    systemctl reset-failed "$SVC" >/dev/null 2>&1 || true
    systemctl restart "$SVC" && echo "service=$(systemctl is-active $SVC 2>/dev/null)" || { echo "repair: service failed to start" >&2; ERR=1; }
    # touch bar display stack: if tiny-dfr is wedged, restart it too
    systemctl is-active tiny-dfr >/dev/null 2>&1 || systemctl restart tiny-dfr 2>/dev/null || true
    # sanity: input devices the daemon needs (model-independent by-id probe)
    # daemon accepts kbd OR mouse nodes (candidate_paths): same union here
    ls /dev/input/by-id 2>/dev/null | grep -q "Apple_Internal_Keyboard.*-event-\(kbd\|mouse\)" || { echo "repair: keyboard input node missing (T2 kbd not enumerated)" >&2; ERR=1; }
    [ $ERR -eq 0 ] && echo "REPAIRED ok" || echo "REPAIRED with warnings (see stderr)"
    ;;
  stop)
    # daemon permanently flips tiny-dfr's config while
    # stopping restores the pre-daemon backup it made (opt-out has a way back).
    # stop the writer FIRST: reverting while the daemon still runs lets it
    # re-clobber the reverted keys
    systemctl disable "$SVC" >/dev/null 2>&1 || true
    systemctl stop "$SVC" 2>/dev/null || true
    TBCONF=/etc/tiny-dfr/config.toml
    if [ -f "$TBCONF.t2center-daemon-bak" ]; then
      # revert ONLY the two keys the daemon owns; user layout edits made after
      # backup stay intact whole-file mv
      # silently destroyed newer touchbar layouts)
      python3 - "$TBCONF" "$TBCONF.t2center-daemon-bak" <<'PYREV'
import re, sys, os
conf, bak = sys.argv[1], sys.argv[2]
keys = ("AdaptiveBrightness", "ActiveBrightness")
orig = {}
try:
    for line in open(bak, encoding="utf-8"):
        m = re.match(r"\s*(\w+)\s*=\s*(.+?)\s*$", line)
        if m and m.group(1) in keys:
            orig[m.group(1)] = m.group(2)
except OSError:
    sys.exit(0)
try:
    text = open(conf, encoding="utf-8").read()
except OSError:
    sys.exit(0)
out, seen = [], set()
for line in text.splitlines():
    m = re.match(r"\s*(\w+)\s*=", line)
    if m and m.group(1) in keys:
        k = m.group(1)
        if k in orig:
            out.append(f"{k} = {orig[k]}")
            seen.add(k)
        continue
    out.append(line)
for k, v in orig.items():
    if k not in seen:
        out.append(f"{k} = {v}")
tmp = conf + ".t2center.stop.tmp"
open(tmp, "w", encoding="utf-8").write("\n".join(out) + "\n")
os.replace(tmp, conf)
PYREV
      if [ $? -eq 0 ]; then
        rm -f "$TBCONF.t2center-daemon-bak"
        systemctl restart tiny-dfr 2>/dev/null || true
      else
        # never delete the only backup after a failed
        echo "reject: touchbar revert failed, backup kept" >&2
        exit 1
      fi
    fi
    # restore kernel touch-bar params to the values captured before the daemon
    # first touched them without a capture, leave them alone
    # mainline 60/15 is measurably wrong on the t2 fork (300/330 live here)
    KBAK=/etc/t2center/tb-kernel.bak
    if [ -f "$KBAK" ]; then
      read -r ka kd ki < "$KBAK"
      [ -n "$ka" ] && [ -n "$kd" ] && [ -n "$ki" ] && {
        echo "$ka" > /sys/module/hid_appletb_kbd/parameters/autodim 2>/dev/null || true
        echo "$kd" > /sys/module/hid_appletb_kbd/parameters/dim_timeout 2>/dev/null || true
        echo "$ki" > /sys/module/hid_appletb_kbd/parameters/idle_timeout 2>/dev/null || true
        rm -f "$KBAK"
      }
    fi
    echo STOPPED
    ;;
  *)
    echo "usage: $0 status | set <src.json> | start | restart | repair | stop" >&2
    exit 2
    ;;
esac
