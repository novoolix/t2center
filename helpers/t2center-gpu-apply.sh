#!/bin/sh
# t2center dGPU toggle helper (run via pkexec, or directly when already root).
# Usage: t2center-gpu-apply.sh <on|off|status>
# Mechanism: flips /etc/modprobe.d/blacklist-amdgpu.conf + rebuilds initramfs.
# The real power state change needs a reboot (T2 gmux does POST in firmware)
# — this helper NEVER reboots; the app tells the user to do it manually.
set -eu
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin
BL="/etc/modprobe.d/blacklist-amdgpu.conf"
ACT="${1:-}"

# EFI gpu-power-prefs: 4-byte attribute header + value; 1 = Intel-first.
mux_intel() {
  for f in /sys/firmware/efi/efivars/gpu-power-prefs-*; do
    [ -f "$f" ] || continue
    v=$(od -A n -t u1 -j 4 -N 1 "$f" | tr -d ' ')
    if [ "$v" = "1" ]; then return 0; else return 1; fi
  done
  return 2
}

panel_drv() {
  for c in /sys/class/drm/card*-eDP-*; do
    [ -e "$c" ] || continue
    card=${c%%-*}   # card1-eDP-1 -> card1
    d="$card/device/driver"
    if [ -e "$d" ]; then
      basename "$(readlink "$d")"
      return
    fi
  done
  echo unknown
}

case "$ACT" in
  status)
    [ -f "$BL" ] && echo "blacklisted=1" || echo "blacklisted=0"
    [ -d /sys/module/amdgpu ] && echo "loaded=1" || echo "loaded=0"
    echo "panel=$(panel_drv)"
    mux_intel && echo "mux=intel" || echo "mux=other"
    exit 0
    ;;
  off)
    # Safety: if the panel currently hangs on the AMD card, blacklisting the
    # driver would black the screen on next boot. Refuse unless mux is
    # confirmed Intel-first AND the panel is not driven by amdgpu.
    if ! mux_intel; then
      if [ "$(panel_drv)" = "amdgpu" ]; then
        echo "REFUSED: display is driven by the AMD dGPU; switching it off would black the screen. Set the Intel mux first (gpu-power-prefs), e.g. via T2 Center specs page or dgpu-intel4.sh." >&2
        exit 3
      fi
    fi
    # symlink guard BEFORE the backup — cp -a preserves links, so
    # a planted symlink at $BL would have been copied as-is into the undo
    # backup (restore would recreate the link instead of the real file).
    [ ! -L "$BL" ] || { echo "REFUSED: $BL is a symlink" >&2; exit 4; }
    if [ -f "$BL" ]; then
      cp -a "$BL" "$BL.t2center-bak"
    fi
    # cat > follows a planted symlink and truncates
    # place; write a temp and rename (atomic, no symlink target write).
    BLTMP="$BL.t2c.$$.tmp"
    # sibling verbs guard temps — cat > still follows
    # planted symlink at the predictable PID name. Guard + clear stale.
    [ -L "$BLTMP" ] && { echo "REFUSED: $BLTMP is a symlink" >&2; exit 4; }
    rm -f "$BLTMP"
    cat > "$BLTMP" <<'EOF'
# amd dGPU deaktiviert (Display laeuft an Intel; dgpu-intel4 muss gesetzt sein!)
blacklist amdgpu
blacklist amdxcp
EOF
    chmod 644 "$BLTMP" && mv -f "$BLTMP" "$BL" || { rm -f "$BLTMP"; echo "write failed" >&2; exit 4; }
    ;;
  on)
    if [ -f "$BL" ]; then
      cp -a "$BL" "$BL.t2center-bak"
      rm -f "$BL"
    fi
    # Self-guard: any leftover switcheroo-off unit would switch the card OFF
    # again at boot (external outputs dead despite the un-blacklist).
    if systemctl is-enabled amdgpu-off.service 2>/dev/null | grep -qx enabled; then
      systemctl disable --now amdgpu-off.service >/dev/null 2>&1 || true
      rm -f /etc/systemd/system/amdgpu-off.service
      systemctl mask amdgpu-off.service >/dev/null 2>&1 || true
    fi
    # Phantom connector guard: after the gmux routes eDP to Intel, amdgpu
    # still reports a connected eDP-2 with no EDID (commit-fail spam).
    if ! grep -q 'video=eDP-2:d' /etc/default/grub; then
      # same rule — sed - without a symlink guard replaces
      # a planted link with a regular file.
      [ ! -L /etc/default/grub ] || { echo "REFUSED: /etc/default/grub is a symlink" >&2; exit 4; }
      # sed - re-resolves the path (TOCTOU after the -L test)
      # writes in place. Edit a temp copy, atomic rename — same discipline
      # as the blacklist write in the `off` verb.
      GRTMP="/etc/default/grub.t2c.$$.tmp"
      if [ -L "$GRTMP" ]; then echo "REFUSED: grub temp is a symlink" >&2; exit 4; fi
      rm -f "$GRTMP"
      cp -a /etc/default/grub /etc/default/grub.t2center-bak
      cp -p /etc/default/grub "$GRTMP" || { echo "grub temp copy failed" >&2; exit 4; }
      sed -i '/^GRUB_CMDLINE_LINUX_DEFAULT=/ s/"$/ video=eDP-2:d"/' "$GRTMP"
      chmod 644 "$GRTMP" && mv -f "$GRTMP" /etc/default/grub || { rm -f "$GRTMP"; echo "grub write failed" >&2; exit 4; }
      update-grub
    fi
    ;;
  *)
    echo "usage: $0 <on|off|status>" >&2
    exit 2
    ;;
esac

update-initramfs -u
echo "APPLIED $ACT (reboot required)"
