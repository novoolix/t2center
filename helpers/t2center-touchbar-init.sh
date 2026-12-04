#!/bin/sh
# t2center touch bar bring-up — THE single implementation, called by the
# .deb postinst, install.sh and the setup-assistant helper. Never inline
# this logic into another script: the three install paths must not drift.
#
# What has to happen on a fresh box, in order:
# 1. tiny-dfr must be installed and not masked; without a live daemon the
#    USB switch and the appletbdrm bind must NOT happen — config 2 behind
#    an absent daemon takes the bar's keyboard function away for no
#    renderer, and a masked unit is an administrator's deliberate "no".
# 2. The composite USB device only exposes its DRM display on configuration
#    2 (05ac:8302). In config 1 the DRM device tiny-dfr's unit BindsTo=
#    never appears and its start dies with "A dependency job for
#    tiny-dfr.service failed".
# 3. Kernel 6.15+ builds the Touch Bar DRM driver as a module (appletbdrm):
#    until it binds, the DRM device never appears at all. The built-in on
#    older t2 kernels simply reports "not found" here.
# 4. tiny-dfr ships STATIC (its postinst only starts it once, no [Install]
#    section): plain systemctl enable is a no-op and the bar dies after
#    every reboot. A namespaced drop-in supplies the boot target. WantedBy
#    is an [Install] directive — under [Unit] systemd ignores it.
# 5. The config switch re-enumerates the device asynchronously: verify the
#    write by read-back with retries, and retry the start itself until the
#    BindsTo= dependency job lands. A start fired too early fails once and
#    nothing ever retries it.
#
# This is bring-up, not repair: a healthy bar (device already in config 2,
# unit already active) is left exactly as it is, so a routine package
# upgrade never flickers the panel. Repairing a wedged panel is the
# touchbar helper's repair verb. If the bring-up fails after we switched
# the bus, we switch BACK to config 1: a dead renderer must not strand the
# bar without its keyboard function.
#
# Marker contract — exactly one of these on stdout, always:
#   TOUCHBAR_SKIPPED exit 0 — nothing touched (no unit, or admin masked it)
#   TOUCHBAR_READY   exit 0 — the bar is up and survives reboots
#   TOUCHBAR_FAILED  exit 1 — the reason is on stderr
# An unexpected set -e abort must not look like a different failure, so the
# EXIT trap reports the marker for any path that did not report one itself.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin

WANTS=/etc/systemd/system/multi-user.target.wants/tiny-dfr.service
DROPIN_CONTENT='[Install]
WantedBy=multi-user.target'
DROPIN_CONTENT_OLD='[Unit]
WantedBy=multi-user.target'

reported=""
rev_note=""
report() {
    [ -n "$reported" ] && return 0
    reported=1
    printf '%s\n' "$1"
}
# A config-2 bus with no live renderer strands the bar: neither panel
# nor keyboard function. revert_dead_bus puts every reachable 05ac:8302
# back on config 1; it runs on hard failures, on the SKIPPED paths (an
# absent unit rules out any live renderer, a masked unit cannot render:
# masking is a decision about the daemon, not about a dead keyboard),
# AND on unexpected set -e/signal aborts (traps below) — so no exit
# path can leave the bar stranded. Only a LIVE renderer is ever left
# on config 2.
revert_dead_bus() {
    rev_note=""
    for d2 in /sys/bus/usb/devices/*/idVendor; do
        [ "$(cat "$d2" 2>/dev/null)" = "05ac" ] || continue
        p2=$(dirname "$d2")
        [ "$(cat "$p2/idProduct" 2>/dev/null)" = "8302" ] || continue
        # no [ -L ] check on bConfigurationValue: sysfs attribute files
        # are kernel-created in a root-owned directory, userspace cannot
        # plant a symlink there — and a false guard would silently
        # strand the bar by skipping the revert write
        [ "$(cat "$p2/bConfigurationValue" 2>/dev/null)" = "2" ] || continue
        echo 1 > "$p2/bConfigurationValue" 2>/dev/null || true
        # same async re-enumeration as the flip: one immediate read-back
        # frequently still shows 2, so verify with the bounded retry and
        # re-issue the write each round — if the device was mid-reset the
        # first write was lost, and a read-only wait would give up on it
        i=0
        back=$(cat "$p2/bConfigurationValue" 2>/dev/null || echo "?")
        while [ "$back" != "1" ] && [ "$back" != "?" ] && [ "$i" -lt 10 ]; do
            echo 1 > "$p2/bConfigurationValue" 2>/dev/null || true
            sleep 1
            back=$(cat "$p2/bConfigurationValue" 2>/dev/null || echo "?")
            i=$((i + 1))
        done
        if [ "$back" = "1" ]; then
            echo "touchbar-init: reverted bus to config 1 so the bar keeps its keyboard function" >&2
        elif [ "$back" = "?" ]; then
# device left the bus during the revert: USB applies the default
# configuration on re-enumeration, so it cannot stay on config 2 —
# a transitional state, not a stranded bar
            echo "touchbar-init: device left the bus during revert; config 1 applies on reconnect" >&2
        else
            rev_note="revert to config 1 failed (bus now $back) — the bar may stay without keyboard function"
        fi
    done
# the loop's last test is usually false (no match): without this the
# function returns 1 and set -e aborts the very script that just
# repaired the bus
    return 0
}
abort_handler() {
    if [ -z "$reported" ]; then
        if ! systemctl is-active --quiet tiny-dfr 2>/dev/null; then
            revert_dead_bus
        fi
# a revert that itself failed must say so here too: this is the only
# report on an unexpected abort, rev_note would otherwise be lost
        [ -n "$rev_note" ] && echo "touchbar-init: $rev_note" >&2
        echo "touchbar-init: aborted unexpectedly" >&2
        report TOUCHBAR_FAILED
    fi
    exit 1
}
# EXIT covers a normal exit or a set -e abort. A shell killed by an
# UNHANDLED signal does NOT run its EXIT trap (documented the same way
# for the mux helper in DECISIONS.md), so the signals that can end this
# run from outside — the setup helper's `timeout`, an operator Ctrl-C —
# get their own handler running the identical revert+report path.
trap 'abort_handler' INT TERM HUP
trap 'if [ -z "$reported" ]; then
        if ! systemctl is-active --quiet tiny-dfr 2>/dev/null; then
            revert_dead_bus
        fi
        [ -n "$rev_note" ] && echo "touchbar-init: $rev_note" >&2
        echo "touchbar-init: aborted unexpectedly" >&2
        report TOUCHBAR_FAILED
        exit 1
      fi' EXIT

UNIT_OK=0
[ -e /etc/systemd/system/tiny-dfr.service ] && UNIT_OK=1
[ -e /usr/lib/systemd/system/tiny-dfr.service ] && UNIT_OK=1
if [ "$UNIT_OK" = 0 ]; then
    echo "touchbar-init: tiny-dfr not installed — nothing brought up" >&2
    # not installed means no renderer can exist: if an earlier or
    # crashed run left the bus on config 2, the bar is stranded
    # without keyboard function even though THIS run skips. The
    # revert keys on bus state, not on who flipped it.
    revert_dead_bus
    report TOUCHBAR_SKIPPED
    exit 0
fi
# systemd quirk: is-enabled prints the state to STDERR (not stdout)
# whenever it is anything but "enabled", and exits non-zero — capture
# both streams, and keep the rc out of set -e via the if.
unit_state=""
if unit_state=$(systemctl is-enabled tiny-dfr 2>&1); then
    :
fi
[ -n "$unit_state" ] || unit_state=unknown
if [ "$unit_state" = masked ]; then
    echo "touchbar-init: tiny-dfr is masked (admin decision) — not starting it" >&2
    # masking is a decision about the DAEMON, not about leaving the
    # keyboard dead: a masked unit cannot be a live renderer, so a
    # config-2 bus left by any earlier run is a stranded bar — the
    # bus-state revert invariant applies here too (revert only, no start)
    revert_dead_bus
    report TOUCHBAR_SKIPPED
    exit 0
fi

fail=""
mp_note=""

# Boot target BEFORE any bus switch: this block's hard rejects (planted
# symlink, unwritable dir) must never run after a flip this script made,
# or the failed exit leaves the bus on config 2 with no renderer — the
# exact stranded state the revert below exists to prevent. Enabling does
# not depend on the live device, and surviving the NEXT reboot matters
# even when this very start attempt fails. The drop-in carries our own
# name, so it cannot collide with a drop-in someone else owns; a
# namespaced file holding foreign content is never overwritten silently.
d=/etc/systemd/system/tiny-dfr.service.d
f=$d/99-t2center-boot.conf
if [ -L "$d" ] || { [ -e "$d" ] && [ ! -d "$d" ]; } || { [ -e "$f" ] && [ -L "$f" ]; }; then
# reject, never follow: an -e test and install -d both traverse a
# planted symlink at the directory name, and a planted FILE at $d
# would otherwise surface as a cryptic mktemp error
    echo "touchbar-init: reject: $d is a symlink or not a directory (or $f is a symlink)" >&2
# no report-before-revert here: report() sets the marker and disarms
# the trap's revert, but an earlier crashed run may have left config 2
# — the bus-state invariant holds on EVERY FAILED exit
    if ! systemctl is-active --quiet tiny-dfr 2>/dev/null; then revert_dead_bus; fi
    [ -n "$rev_note" ] && echo "touchbar-init: $rev_note" >&2
    report TOUCHBAR_FAILED
    exit 1
fi
if [ -f "$f" ] && [ "$(cat "$f")" != "$DROPIN_CONTENT" ]; then
    echo "touchbar-init: reject: $f holds foreign content, leaving it alone" >&2
    fail="${fail:+$fail; }$f is not ours — boot target not guaranteed"
else
    [ -d "$d" ] || install -d "$d"
    t=$(mktemp "$d/.99-t2center-boot.XXXXXX") || {
        echo "touchbar-init: cannot write in $d" >&2
        if ! systemctl is-active --quiet tiny-dfr 2>/dev/null; then revert_dead_bus; fi
        [ -n "$rev_note" ] && echo "touchbar-init: $rev_note" >&2
        report TOUCHBAR_FAILED
        exit 1
    }
    printf '%s\n' "$DROPIN_CONTENT" > "$t"
    chmod 644 "$t"
    mv -f "$t" "$f"
fi
# an older release wrote this file under a plain name; retire only our
# own byte-identical copies of it (both historical contents it ever
# shipped with), never foreign content.
old=$d/enable.conf
if [ -f "$old" ] && ! [ -L "$old" ] && {
    printf '%s\n' "$DROPIN_CONTENT" | cmp -s - "$old" ||
    printf '%s\n' "$DROPIN_CONTENT_OLD" | cmp -s - "$old"; }; then
    rm -f "$old"
fi
systemctl daemon-reload || true
# --quiet: "Created symlink ..." on stdout must not pollute the
# single-marker contract (the setup helper parses our stdout)
systemctl enable --quiet tiny-dfr || true
# enable failing quietly is the boot-persistence bug this whole script
# exists to fix: check the effect, not the exit status.
if [ ! -e "$WANTS" ]; then
    fail="${fail:+$fail; }tiny-dfr enable produced no boot symlink ($WANTS missing)"
fi

modprobe_out=$(modprobe appletbdrm 2>&1) || mp_note="modprobe appletbdrm: $modprobe_out"
# older t2 kernels build the driver in: "not found" there is the
# documented normal case (header comment 3), not a warning — every
# postinst run on those boxes would emit misleading noise. Keep the
# note for the failure line; only warn on genuine load failures.
if [ -n "$mp_note" ] && ! printf '%s' "$modprobe_out" | grep -qi "not found"; then
    echo "touchbar-init: warning: $mp_note" >&2
# a genuine load failure means the DRM device can never appear: the
# config flip (10x2s) and start retries (8x1s) are all guaranteed to
# fail — fail fast with the real reason instead of 30s of futile retry.
# The bus-state invariant still holds: an earlier run may have left
# config 2, and a dead module means no live renderer — revert first.
    if ! systemctl is-active --quiet tiny-dfr 2>/dev/null; then
        revert_dead_bus
    fi
    fail="appletbdrm failed to load — $modprobe_out"
    [ -n "$rev_note" ] && fail="${fail}; $rev_note"
    echo "touchbar-init: $fail" >&2
    report TOUCHBAR_FAILED
    exit 1
fi

swatched=0
# exactly one Touch Bar per T2 Mac (firmware fact, not coincidence): the
# loop examines the FIRST 05ac:8302 device and stops there regardless of
# outcome — a second matching device would mean unexpected hardware, and
# letting a later device mask a failed first one would declare a dead bar
# healthy. Single-device coverage is the explicit assumption of this
# script; revert_dead_bus keys on live bus state instead of on this pick.
for d in /sys/bus/usb/devices/*/idVendor; do
    [ "$(cat "$d" 2>/dev/null)" = "05ac" ] || continue
    pdir=$(dirname "$d")
    [ "$(cat "$pdir/idProduct" 2>/dev/null)" = "8302" ] || continue
    cur=$(cat "$pdir/bConfigurationValue" 2>/dev/null || echo "")
    if [ "$cur" = "2" ]; then swatched=1; break; fi
    i=0
    got="$cur"
    werr=""
    while [ "$got" != "2" ] && [ "$i" -lt 10 ]; do
# match the repair verb's proven timing (0, settle, 2): a write hard
# on the heels of the reset is prone to being dropped mid-window
# capture the last write error — a swallowed EINVAL/EPERM must not
# degrade into the generic "no device reached config 2"
        werr=$( { echo 0 > "$pdir/bConfigurationValue"; } 2>&1) || true
        sleep 1
        werr=$( { echo 2 > "$pdir/bConfigurationValue"; } 2>&1) || true
        sleep 1
        got=$(cat "$pdir/bConfigurationValue" 2>/dev/null || echo "")
        i=$((i + 1))
    done
    if [ "$got" = "2" ]; then swatched=1; fi
# stop at the first 05ac:8302 device whatever its outcome: a later
# match must never mask a failed first one (a second such device
# would be unexpected hardware, and the retry/revert logic assumes
# one bar — see the comment above the loop)
    break
done
[ "$swatched" = 1 ] || fail="${fail:+$fail; }no 05ac:8302 device reached USB config 2 — the bar stays keyboard-only${werr:+; last write error: $werr}${mp_note:+; $mp_note}"

# Bring the service up unless it is already healthy. A healthy bar is left
# alone: postinst runs on every apt upgrade and must not flicker the panel.
if [ "$swatched" = 1 ] && systemctl is-active --quiet tiny-dfr; then
    :
elif [ "$swatched" = 1 ]; then
# The start must land AFTER appletbdrm rebound on config 2: the
# re-enumeration is asynchronous and an early start dies on the
# BindsTo= dependency job, unretried. Retry the start itself (bounded)
# instead of waiting on escaped .device unit names, which systemd
# derives from the sysfs path and which shift with kernel and topology.
    udevadm settle --timeout=10 || true
    started=0
    i=0
    start_err=""
    while [ "$i" -lt 8 ]; do
# keep the last rejection reason: "A dependency job for ... failed"
# is the actual diagnosis and must not vanish behind 2>/dev/null
        if start_err=$(systemctl restart tiny-dfr 2>&1) && systemctl is-active --quiet tiny-dfr; then
            started=1
            break
        fi
        sleep 1
        i=$((i + 1))
    done
    if [ "$started" = 0 ]; then
# the inner is-active exits non-zero on an inactive unit: without || true
# that status propagates through the assignment, set -e aborts here, and
# the $fail reason never reaches the report (only the trap's revert runs)
        svc_state=$(systemctl is-active tiny-dfr 2>/dev/null || true)
# collapse the captured systemctl output to one line: the fail string
# travels as a single diagnostic line into reports and logs
        start_err=$(printf '%s' "$start_err" | tr '\n' ' ' | tr -s ' ')
        fail="${fail:+$fail; }tiny-dfr start failed after re-enumeration (service=$svc_state${start_err:+; systemctl: $start_err})${mp_note:+; $mp_note}"
    fi
fi

# The revert keys on the BUS STATE, not on who flipped it: config 2 with
# no live renderer is a stranded bar regardless of whether this run, an
# earlier run, or a crashed run put it there — and restoring keyboard
# function strictly beats a dead panel. A LIVE renderer is never ripped
# back: the bar works now, and USB resets to config 1 on reboot anyway.
if [ -n "$fail" ] && ! systemctl is-active --quiet tiny-dfr; then
    revert_dead_bus
    if [ -n "$rev_note" ]; then fail="${fail:+$fail; }$rev_note"; fi
fi

if [ -n "$fail" ]; then
    echo "touchbar-init: $fail" >&2
    report TOUCHBAR_FAILED
    exit 1
fi
report TOUCHBAR_READY
