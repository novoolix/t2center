#!/bin/sh
# t2center touch bar bring-up — THE single implementation, called by the
# .deb postinst, install.sh and the setup-assistant helper. Never inline
# this logic into another script: the three install paths must not drift.
#
# What has to happen on a fresh box, in order:
# 1. The composite USB device only exposes its DRM display on configuration
#    2 (05ac:8302). In config 1 the DRM device tiny-dfr's unit BindsTo=
#    never appears and its start dies with "A dependency job for
#    tiny-dfr.service failed".
# 2. Kernel 6.15+ builds the Touch Bar DRM driver as a module (appletbdrm):
#    until it binds, the DRM device never appears at all. The built-in on
#    older t2 kernels simply reports "not found" here.
# 3. tiny-dfr ships STATIC (its postinst only starts it once, no [Install]
#    section): plain systemctl enable is a no-op and the bar dies after
#    every reboot. A drop-in supplies the boot target. WantedBy is an
#    [Install] directive — under [Unit] systemd ignores it.
# 4. The config switch re-enumerates the device asynchronously: verify the
#    write by read-back with retries, and only start tiny-dfr once the
#    BindsTo= device units are plugged — a start before that dies once
#    and never retries.
# Exit 0 + TOUCHBAR_READY only if the bar came up; exit 1 +
# TOUCHBAR_FAILED with the reason on stderr otherwise.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin

fail=""
swatched=0
for d in /sys/bus/usb/devices/*/idVendor; do
    [ "$(cat "$d" 2>/dev/null)" = "05ac" ] || continue
    pdir=$(dirname "$d")
    [ "$(cat "$pdir/idProduct" 2>/dev/null)" = "8302" ] || continue
    cur=$(cat "$pdir/bConfigurationValue" 2>/dev/null || echo "")
    if [ "$cur" = "2" ]; then swatched=1; break; fi
    i=0
    got="$cur"
    while [ "$got" != "2" ] && [ "$i" -lt 10 ]; do
        echo 0 > "$pdir/bConfigurationValue" 2>/dev/null || true
        echo 2 > "$pdir/bConfigurationValue" 2>/dev/null || true
        sleep 0.2
        got=$(cat "$pdir/bConfigurationValue" 2>/dev/null || echo "")
        i=$((i + 1))
    done
    [ "$got" = "2" ] && swatched=1
done
[ "$swatched" = 1 ] || fail="no 05ac:8302 device reached USB config 2 — the bar stays keyboard-only"
modprobe appletbdrm 2>/dev/null || true

if [ -e /etc/systemd/system/tiny-dfr.service ] || [ -e /usr/lib/systemd/system/tiny-dfr.service ]; then
# same fd-hardened write pattern the staged-payload helpers use: never
# follow a planted symlink at the target name, write a temp next to it
# and rename atomically into place.
    d=/etc/systemd/system/tiny-dfr.service.d
    f=$d/enable.conf
    [ -e "$d" ] || install -d "$d"
    t=$(mktemp "$d/.enable.XXXXXX") || { echo "touchbar-init: cannot write $d" >&2; exit 1; }
    printf '[Install]\nWantedBy=multi-user.target\n' > "$t"
    chmod 644 "$t"
    mv -f "$t" "$f"
    systemctl daemon-reload || true
# wait (bounded) for the device units the service BindsTo= before
# starting: firing tiny-dfr before appletbdrm rebinds on config 2 dies
# once with "dependency job failed" and never retries (BindsTo=). The
# units follow the DRM connector that appears after re-enumeration.
    udevadm settle --timeout=10 || true
    i=0
    while ! systemctl is-active --quiet dev-tiny_dfr_display.device dev-tiny_dfr_backlight.device; do
        [ "$i" -ge 50 ] && break
        sleep 0.2
        i=$((i + 1))
    done
    if [ "$i" -ge 50 ]; then
        fail="${fail:+$fail; }tiny-dfr BindsTo= device units never plugged (appletbdrm not bound?)"
    else
        systemctl enable tiny-dfr || true
# plain restart, NOT try-restart: try-restart is a no-op on a service
# that is inactive — exactly the fresh-box state this script exists for.
        if ! systemctl restart tiny-dfr 2>/dev/null; then
            fail="${fail:+$fail; }tiny-dfr failed to start (service=$(systemctl is-active tiny-dfr 2>/dev/null))"
        fi
    fi
fi

if [ -n "$fail" ]; then
    echo "touchbar-init: $fail" >&2
    echo "TOUCHBAR_FAILED"
    exit 1
fi
echo "TOUCHBAR_READY"
