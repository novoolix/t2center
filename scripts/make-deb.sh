#!/usr/bin/env bash
# Build a .deb from the compiled release tree (run after cargo build --release).
# Layout mirrors install.sh 1:1 so both paths land the same files; the deb
# just adds dpkg bookkeeping (version, deps, conffiles, systemd enable).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$(pwd)

BIN=target/release/t2center
CTL=target/release/t2centerd
BLD=target/release/backlightd
[ -x "$BIN" ] && [ -x "$CTL" ] && [ -x "$BLD" ] || {
    echo "FATAL: release binaries missing — run cargo build --release first" >&2; exit 1; }

VER=$(cat VERSION)
ARCH=$(dpkg --print-architecture)
STAGE=$(mktemp -d /tmp/t2center-deb.XXXXXX)
trap 'rm -rf "$STAGE"' EXIT
install -d "$STAGE/DEBIAN"

install -Dm 755 "$BIN" "$STAGE/usr/local/bin/t2center"
install -Dm 755 "$CTL" "$STAGE/usr/local/bin/t2centerd"
install -Dm 755 "$BLD" "$STAGE/usr/local/bin/t2center-backlightd"
install -d "$STAGE/usr/local/lib/t2center/helpers" "$STAGE/usr/local/lib/t2center/factory"
install -m 755 helpers/t2center-apply-lock.sh      "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-backlight-apply.sh "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-fan-apply.sh       "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-gpu-apply.sh       "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-power-apply.sh     "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-setup-apply.sh     "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-touchbar-apply.sh  "$STAGE/usr/local/lib/t2center/helpers/"
install -m 644 factory/10-t2_161_speakers.conf "$STAGE/usr/local/lib/t2center/factory/"
install -m 644 factory/11-t2_161_mic.conf      "$STAGE/usr/local/lib/t2center/factory/"
install -m 644 factory/touchbar.toml           "$STAGE/usr/local/lib/t2center/factory/"
install -Dm 644 helpers/de.t2center.App.policy "$STAGE/usr/share/polkit-1/actions/de.t2center.App.policy"
install -Dm 644 assets/de.t2center.App.desktop "$STAGE/usr/share/applications/de.t2center.App.desktop"
install -Dm 644 assets/hicolor/scalable/apps/de.t2center.App.svg \
        "$STAGE/usr/share/icons/hicolor/scalable/apps/de.t2center.App.svg"
shopt -s nullglob
for svg in assets/hicolor/scalable/actions/*.svg; do
    install -Dm 644 "$svg" "$STAGE/usr/share/icons/hicolor/scalable/actions/$(basename "$svg")"
done
install -Dm 644 helpers/t2centerd.service \
        "$STAGE/etc/systemd/system/t2centerd.service"
install -Dm 644 helpers/t2center-backlightd.service \
        "$STAGE/etc/systemd/system/t2center-backlightd.service"

# control: hard deps = what the BINARY and every apply route need. tlp is a
# hard dep because the Power page writes TLP drop-ins: apt silently SKIPS a
# Recommends whose install would remove another package, and tlp removes
# power-profiles-daemon — as a Recommends it never lands on stock Ubuntu.
# The other t2linux feature daemons stay Recommends (Setup page installs them).
cat > "$STAGE/DEBIAN/control" <<EOF
Package: t2center
Version: $VER
Section: utils
Priority: optional
Architecture: $ARCH
Depends: libc6 (>= 2.35), libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.4), policykit-1, python3, acl, curl, tlp
Recommends: t2fanrd, tiny-dfr, t2-touchid, apple-t2-audio-config, t2-ncm
Maintainer: novoolix <novoolix@users.noreply.github.com>
Homepage: https://github.com/novoolix/t2center
Description: control center for Apple T2 Macs on Linux
 GPU mux repair, fan curves, CPU power presets, Touch Bar layout,
 keyboard backlight with ambient auto-dim, Touch ID enrollment,
 touchpad tuning and the T2 audio DSP pipeline - one GTK4/libadwaita
 window, every privileged action through an auditable shell helper.
EOF

cat > "$STAGE/DEBIAN/conffiles" <<EOF
/etc/systemd/system/t2centerd.service
/etc/systemd/system/t2center-backlightd.service
EOF

cat > "$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
systemctl daemon-reload || true
# enable but do not force-start on a fresh box: t2centerd idles on a
# socket (safe), the backlight daemon only earns its keep with a profile
# applied in the Lighting page (the GUI starts it there).
systemctl enable t2centerd || true
systemctl enable t2center-backlightd || true
systemctl restart t2centerd || true
# Touch Bar: the composite USB device only exposes its DRM display on
# configuration 2. On a fresh box it sits in config 1, appletbdrm never
# binds, tiny-dfr's BindsTo device never appears and its start dies with
# "A dependency job for tiny-dfr.service failed". Same switch the Setup
# helper applies after installing tiny-dfr — the install path must not
# depend on the GUI being opened first.
for d in /sys/bus/usb/devices/*/idProduct; do
    [ "$(cat "$d" 2>/dev/null)" = 8302 ] || continue
    pv=$(dirname "$d")/idVendor
    [ "$(cat "$pv" 2>/dev/null)" = 05ac ] || continue
    echo 0 > "$d/../bConfigurationValue" 2>/dev/null || true
    echo 2 > "$d/../bConfigurationValue" 2>/dev/null || true
done
modprobe appletbdrm 2>/dev/null || true
# tiny-dfr ships static (postinst only starts it once): give it a boot
# target so the bar survives reboots, then pick it up right now.
if [ -e /etc/systemd/system/tiny-dfr.service ] || [ -e /usr/lib/systemd/system/tiny-dfr.service ]; then
    install -d /etc/systemd/system/tiny-dfr.service.d
    printf '[Unit]\nWantedBy=multi-user.target\n' > /etc/systemd/system/tiny-dfr.service.d/enable.conf
    systemctl daemon-reload || true
    systemctl enable tiny-dfr || true
    systemctl try-restart tiny-dfr || true
fi
update-desktop-database /usr/share/applications || true
gtk-update-icon-cache -q /usr/share/icons/hicolor || true
EOF

cat > "$STAGE/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = remove ]; then
    systemctl --no-reload disable --now t2centerd || true
    systemctl --no-reload disable --now t2center-backlightd || true
fi
EOF

cat > "$STAGE/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
systemctl daemon-reload || true
gtk-update-icon-cache -q /usr/share/icons/hicolor || true
EOF
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/prerm" "$STAGE/DEBIAN/postrm"

OUT="t2center_${VER}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT"
echo "DEB: $OUT ($(stat -c %s "$OUT") bytes)"
