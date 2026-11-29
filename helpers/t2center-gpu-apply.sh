#!/bin/sh
# t2center dGPU toggle helper (run via pkexec, or directly when already root).
# Usage: t2center-gpu-apply.sh <on|off|status>
# Mechanism: flips /etc/modprobe.d/blacklist-amdgpu.conf + rebuilds initramfs.
# The real power state change needs a reboot (T2 gmux does POST in firmware)
# — this helper NEVER reboots; the app tells the user to do it manually.
set -eu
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
    if [ -f "$BL" ]; then
      cp -a "$BL" "$BL.t2center-bak"
    fi
    cat > "$BL" <<'EOF'
# amd dGPU deaktiviert (Display laeuft an Intel; dgpu-intel4 muss gesetzt sein!)
blacklist amdgpu
blacklist amdxcp
EOF
    ;;
  on)
    if [ -f "$BL" ]; then
      cp -a "$BL" "$BL.t2center-bak"
      rm -f "$BL"
    fi
    ;;
  *)
    echo "usage: $0 <on|off|status>" >&2
    exit 2
    ;;
esac

update-initramfs -u
echo "APPLIED $ACT (reboot required)"
