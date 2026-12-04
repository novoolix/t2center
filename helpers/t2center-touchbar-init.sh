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
# 4. The config switch re-enumerates the device asynchronously. Starting
#    tiny-dfr before appletbdrm has bound fails once and never retries
#    (BindsTo=), so wait for the DRM device first.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin

for d in /sys/bus/usb/devices/*/idVendor; do
    [ "$(cat "$d" 2>/dev/null)" = "05ac" ] || continue
    pdir=$(dirname "$d")
    [ "$(cat "$pdir/idProduct" 2>/dev/null)" = "8302" ] || continue
    cur=$(cat "$pdir/bConfigurationValue" 2>/dev/null || echo "")
    [ "$cur" = "2" ] && break
    echo 0 > "$pdir/bConfigurationValue" 2>/dev/null || true
    echo 2 > "$pdir/bConfigurationValue" 2>/dev/null || true
    got=$(cat "$pdir/bConfigurationValue" 2>/dev/null || echo "")
    [ "$got" = "2" ] && break
    echo "touchbar-init: warning: device $pdir stayed in config '$got', the bar stays keyboard-only" >&2
done
modprobe appletbdrm 2>/dev/null || true

if [ -e /etc/systemd/system/tiny-dfr.service ] || [ -e /usr/lib/systemd/system/tiny-dfr.service ]; then
    install -d /etc/systemd/system/tiny-dfr.service.d
    printf '[Install]\nWantedBy=multi-user.target\n' > /etc/systemd/system/tiny-dfr.service.d/enable.conf
    systemctl daemon-reload || true
# wait (bounded) for the device units the service BindsTo= before
# starting: firing tiny-dfr before appletbdrm rebinds on config 2 dies
# once with "dependency job failed" and never retries (BindsTo=). The
# units follow the DRM connector that appears after re-enumeration.
    udevadm settle --timeout=10 || true
    systemctl daemon-reload || true
    i=0
    while ! systemctl is-active --quiet dev-tiny_dfr_display.device dev-tiny_dfr_backlight.device; do
        [ "$i" -ge 50 ] && break
        sleep 0.2
        i=$((i + 1))
    done
    systemctl enable tiny-dfr || true
    systemctl try-restart tiny-dfr || true
fi
echo "TOUCHBAR_READY"
