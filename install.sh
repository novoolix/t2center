#!/usr/bin/env bash
# T2 Center installer. Run as root: sudo bash install.sh
# Layout:
#   /usr/local/bin/t2center                      binary
#   /usr/local/lib/t2center/helpers/*.sh         privileged helpers (pkexec)
#   /usr/share/polkit-1/actions/de.t2center.App.policy
#   /usr/share/applications/de.t2center.App.desktop
#   /usr/share/icons/hicolor/scalable/apps/de.t2center.App.svg
set -eu
cd "$(dirname "$0")"

BIN=target/release/t2center
[ -x "$BIN" ] || { echo "build first: cargo build --release" >&2; exit 1; }
BLD="$(dirname "$BIN")/backlightd"
# validate before ANY filesystem write: no unit without its binary
[ -f "$BLD" ] || { echo "FATAL: $BLD not built — refusing to install the daemon unit without its binary" >&2; exit 1; }
# leftover release binary older than the sources would be
# installed and started as root. Refuse when any input is newer than either.
STALE=$(find src VERSION Cargo.toml helpers -type f \( -newer "$BIN" -o -newer "$BLD" \) -print 2>/dev/null | head -1)
[ -z "$STALE" ] || { echo "FATAL: release binaries older than $STALE — run cargo build --release first" >&2; exit 1; }

install -Dm 755 "$BIN" /usr/local/bin/t2center
install -d /usr/local/lib/t2center/helpers
install -m 755 helpers/t2center-fan-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-power-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-touchbar-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-gpu-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-setup-apply.sh /usr/local/lib/t2center/helpers/
install -m 755 helpers/t2center-backlight-apply.sh /usr/local/lib/t2center/helpers/
install -Dm 644 helpers/t2center-backlightd.service /etc/systemd/system/t2center-backlightd.service
install -Dm 755 "$BLD" /usr/local/bin/t2center-backlightd
systemctl daemon-reload 2>/dev/null || true
# new StartLimitBurst cap a flapped unit stays
# failed across reinstalls — clear the counter so restart below works.
systemctl reset-failed t2center-backlightd 2>/dev/null || true
# RUNNING daemon would keep the old binary until reboot
if systemctl is-active --quiet t2center-backlightd 2>/dev/null; then
    # silent failure kept the OLD binary loaded until reboot
    systemctl restart t2center-backlightd 2>/dev/null \
        || echo "warning: t2center-backlightd restart failed — old binary stays loaded until reboot" >&2
fi
install -Dm 644 factory/10-t2_161_speakers.conf /usr/local/lib/t2center/factory/10-t2_161_speakers.conf
install -Dm 644 factory/11-t2_161_mic.conf /usr/local/lib/t2center/factory/11-t2_161_mic.conf
install -Dm 644 factory/touchbar.toml /usr/local/lib/t2center/factory/touchbar.toml
install -Dm 644 helpers/de.t2center.App.policy /usr/share/polkit-1/actions/de.t2center.App.policy
install -Dm 644 assets/de.t2center.App.desktop /usr/share/applications/de.t2center.App.desktop
install -Dm 644 assets/hicolor/scalable/apps/de.t2center.App.svg /usr/share/icons/hicolor/scalable/apps/de.t2center.App.svg
# custom symbolic action icons (sidebar/nav) — the installed binary has no
# repo ./assets next to it, so register_icon_theme() cannot find them;
# install them into the system hicolor theme instead.
shopt -s nullglob
for svg in assets/hicolor/scalable/actions/*.svg; do
    install -Dm 644 "$svg" "/usr/share/icons/hicolor/scalable/actions/$(basename "$svg")"
done

update-desktop-database /usr/share/applications 2>/dev/null || true
gtk-update-icon-cache -q /usr/share/icons/hicolor 2>/dev/null || true
echo "INSTALLED bin=/usr/local/bin/t2center helpers=3 policy=1 desktop=1 icon=1 actions=custom"
