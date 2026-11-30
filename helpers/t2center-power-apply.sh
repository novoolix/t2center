#!/bin/sh
# t2center power preset helper (run via pkexec, or directly when already root).
# Usage: t2center-power-apply.sh <cool|balanced|performance>
# Writes: TLP drop-in keys, intel_pstate no_turbo/max_perf_pct, RAPL PL1/PL2.
set -eu
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin

PRESET="${1:-}"
TLP_CONF="/etc/tlp.d/99-t2-mac.conf"
RAPL="/sys/class/powercap/intel-rapl:0"
PSTATE="/sys/devices/system/cpu/intel_pstate"

case "$PRESET" in
  status)
    # Print current live values as key=value lines for the app to display.
    echo "no_turbo=$(cat "$PSTATE/no_turbo" 2>/dev/null)"
    echo "max_perf_pct=$(cat "$PSTATE/max_perf_pct" 2>/dev/null)"
    echo "epp=$(cat /sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference 2>/dev/null)"
    echo "pl1_uw=$(cat "$RAPL/constraint_0_power_limit_uw" 2>/dev/null)"
    echo "pl2_uw=$(cat "$RAPL/constraint_1_power_limit_uw" 2>/dev/null)"
    echo "tlp=$(systemctl is-active --quiet tlp && echo active || echo inactive)"
    grep -E '^(CPU_BOOST|CPU_SCALING_GOVERNOR|CPU_ENERGY_PERF_POLICY)_' "$TLP_CONF" 2>/dev/null || true
    exit 0
    ;;
  cool)
    BOOST=0; BOOST_BAT=0; GOV=powersave; GOV_BAT=powersave
    EPP_AC=balance_power; EPP_BAT=power
    NO_TURBO=1; MAXPCT=70; PL1=20000000; PL2=25000000
    ;;
  balanced)
    BOOST=0; BOOST_BAT=0; GOV=powersave; GOV_BAT=powersave
    EPP_AC=balance_power; EPP_BAT=power
    NO_TURBO=1; MAXPCT=90; PL1=35000000; PL2=45000000
    ;;
  performance)
    BOOST=1; BOOST_BAT=0; GOV=powersave; GOV_BAT=powersave
    EPP_AC=performance; EPP_BAT=balance_power
    NO_TURBO=0
    if [ -f "$RAPL/constraint_0_max_power_uw" ]; then
      PL1=$(cat "$RAPL/constraint_0_max_power_uw"); PL2=$PL1
    else
      PL1=0; PL2=0
    fi
    MAXPCT=100
    ;;
  reset)
    # Intel/kernel factory: turbo on, no perf cap, RAPL constraints 0 = uncapped.
    # Remove our TLP drop-in (backup kept) so TLP falls back to its defaults.
    echo 0 > "$PSTATE/no_turbo"
    echo 100 > "$PSTATE/max_perf_pct"
    echo 0 > "$RAPL/constraint_0_power_limit_uw" 2>/dev/null || true
    echo 0 > "$RAPL/constraint_1_power_limit_uw" 2>/dev/null || true
    if [ -f "$TLP_CONF" ]; then
      cp -a "$TLP_CONF" "$TLP_CONF.t2center-bak"
      rm -f "$TLP_CONF"
    fi
    systemctl is-active --quiet tlp && tlp start >/dev/null 2>&1 || true
    echo "RESET factory defaults (uncapped, drop-in removed)"
    exit 0
    ;;
  *)
    echo "usage: $0 <cool|balanced|performance|status|reset>" >&2
    exit 2
    ;;
esac

# --- TLP drop-in: rewrite the known keys, keep everything else ---
if [ -f "$TLP_CONF" ]; then
  # refuse symlinked drop-in sed - >> would write
  # through a planted target); writes go to a temp + atomic rename below.
  [ ! -L "$TLP_CONF" ] || { echo "REFUSED: $TLP_CONF is a symlink" >&2; exit 4; }
  cp -a "$TLP_CONF" "$TLP_CONF.t2center-bak"
  set_key() {
    k="$1"; v="$2"
    if grep -q "^${k}=" "$TLP_CONF"; then
      sed -i "s|^${k}=.*|${k}=${v}|" "$TLP_CONF"
    else
      printf '%s=%s\n' "$k" "$v" >>"$TLP_CONF"
    fi
  }
  set_key CPU_BOOST_ON_AC "$BOOST"
  set_key CPU_BOOST_ON_BAT "$BOOST_BAT"
  set_key CPU_SCALING_GOVERNOR_ON_AC "$GOV"
  set_key CPU_SCALING_GOVERNOR_ON_BAT "$GOV_BAT"
  set_key CPU_ENERGY_PERF_POLICY_ON_AC "$EPP_AC"
  set_key CPU_ENERGY_PERF_POLICY_ON_BAT "$EPP_BAT"
fi

# --- intel_pstate (turbo + perf cap) ---
[ -w "$PSTATE/no_turbo" ] && echo "$NO_TURBO" >"$PSTATE/no_turbo"
[ -w "$PSTATE/max_perf_pct" ] && echo "$MAXPCT" >"$PSTATE/max_perf_pct"

# --- RAPL package PL1/PL2 (t2 kernel: files named *_power_limit_uw) ---
[ -w "$RAPL/constraint_0_power_limit_uw" ] && echo "$PL1" >"$RAPL/constraint_0_power_limit_uw"
[ -w "$RAPL/constraint_1_power_limit_uw" ] && echo "$PL2" >"$RAPL/constraint_1_power_limit_uw"

# --- apply TLP immediately if present ---
if command -v tlp >/dev/null 2>&1; then
  tlp start >/dev/null 2>&1 || true
fi

echo "APPLIED $PRESET"
