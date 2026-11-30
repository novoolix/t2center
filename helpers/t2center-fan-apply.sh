#!/bin/sh
# t2center fan-curve helper (pkexec). Writes /etc/t2fand.conf and restarts t2fanrd.
# Usage:
#   t2center-fan-apply.sh status
#   t2center-fan-apply.sh preset <quiet|standard|full>
#   t2center-fan-apply.sh set <low1> <high1> <curve1> <full1> <low2> <high2> <curve2> <full2>
# curve: linear|exponential|logarithmic ; full: true|false
set -eu
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin
CONF=/etc/t2fand.conf
CMD="${1:-}"

valid_curve() {
  case "$1" in linear|exponential|logarithmic) return 0 ;; *) return 1 ;; esac
}

write_conf() {
  # args: low1 high1 curve1 full1 low2 high2 curve2 full2
  # fan helper was the one writer pair without
  # project symlink discipline on its target, and cp -a re-clobbered the
  # pristine backup on every apply (TLP class).
  if [ -L "$CONF" ]; then
    echo "REFUSED: $CONF is a symlink" >&2
    return 4
  fi
  if [ -f "$CONF" ] && [ ! -e "$CONF.t2center-bak" ]; then
    cp -a "$CONF" "$CONF.t2center-bak"
  fi
  cat > "$CONF" <<EOF
[Fan1]
low_temp=$1
high_temp=$2
speed_curve=$3
always_full_speed=$4

[Fan2]
low_temp=$5
high_temp=$6
speed_curve=$7
always_full_speed=$8
EOF
  # under set -e a failed restart used to abort AFTER
  # new config was already written — the caller saw a bare exit and the
  # fan ran with an unverified profile. Restore the previous file on
  # restart failure so the reported failure matches the actual state.
  if ! systemctl restart t2fanrd.service; then
    if [ -f "$CONF.t2center-bak" ]; then
      cp -a "$CONF.t2center-bak" "$CONF"
      systemctl restart t2fanrd.service || true
    fi
    echo "error: t2fanrd restart failed — previous config restored" >&2
    return 1
  fi
  echo "APPLIED"
}

case "$CMD" in
  status)
    cat "$CONF" 2>/dev/null || echo "[missing $CONF]"
    echo "t2fanrd=$(systemctl is-active --quiet t2fanrd && echo active || echo inactive)"
    exit 0
    ;;
  preset)
    case "${2:-}" in
      quiet)    write_conf 70 95 logarithmic false 70 95 logarithmic false ;;
      standard) write_conf 65 85 logarithmic false 65 85 logarithmic false ;;
      full)     write_conf 50 70 linear true    50 70 linear true ;;
      *) echo "usage: $0 preset <quiet|standard|full>" >&2; exit 2 ;;
    esac
    exit 0
    ;;
  reset)
    # t2fanrd factory defaults (src/config.rs Default): 55/75 linear false
    write_conf 55 75 linear false 55 75 linear false
    echo "RESET factory defaults (55/75 linear)"
    exit 0
    ;;
  set)
    [ $# -eq 9 ] || { echo "usage: $0 set low1 high1 curve1 full1 low2 high2 curve2 full2" >&2; exit 2; }
    for n in "$4" "$8"; do valid_curve "$n" || { echo "bad curve: $n" >&2; exit 2; }; done
    for n in "$5" "$9"; do [ "$n" = true ] || [ "$n" = false ] || { echo "bad bool: $n" >&2; exit 2; }; done
    for n in "$2" "$3" "$6" "$7"; do
      case "$n" in ''|*[!0-9]*) echo "bad number: $n" >&2; exit 2 ;; esac
    done
    write_conf "$2" "$3" "$4" "$5" "$6" "$7" "$8" "$9"
    exit 0
    ;;
  *)
    echo "usage: $0 <status|preset|set> ..." >&2
    exit 2
    ;;
esac
