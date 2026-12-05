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
# every other helper has the dir-integrity invariant; power
# writes /etc/tlp.d via cp -a backups and mv, so it needs it too.
dirs_root_owned() {
# etc above the leaf was the unguarded link of
# the chain — include it (fan/gpu already guard /etc itself).
  for d in /etc /etc/tlp.d; do
# a DEAD symlink fails -e (it follows) so the -L gate
# below never saw it — the dir slipped through the invariant. Catch
# every symlink BEFORE the existence skip.
    if [ -L "$d" ]; then echo "reject: $d is a symlink — remove it before applying" >&2; return 1; fi
    [ -e "$d" ] || continue
# the old duplicate -L block lived here
# unreachable behind the gate above; removed as dead code.
    u=$(stat -c '%u' "$d" 2>/dev/null)
    [ "$u" = "0" ] || { echo "reject: $d not root-owned (uid=$u)" >&2; return 1; }
    if find "$d" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$d"; then
      echo "reject: $d mode $(stat -c '%a' "$d") is group/world-writable — chmod go-w $d" >&2
      return 1
    fi
  done
  return 0
}
# one shared apply lock for every route (daemon, pkexec, manual root):
# the daemon's own mutex only serialises daemon requests, so a parallel
# pkexec/manual apply of the same preset would interleave on the TLP
# drop-in this verb rewrites.
# explicit guard (like backlight/touchbar): under this helper's
# set -eu a missing library would abort with the bare shell error;
# name the cause and use the lock's own refusal code instead.
LOCK_LIB="$(dirname "$0")/t2center-apply-lock.sh"
[ -r "$LOCK_LIB" ] || { echo "fatal: apply-lock library $LOCK_LIB is missing or unreadable — refusing to apply unlocked" >&2; exit 5; }
. "$LOCK_LIB"

bak_guard() {
# class: cp -a writes THROUGH a planted symlink at the backup
# name, and [ ! -e ] follows links, silently losing the pristine file.
  if [ -L "$1" ]; then
    echo "REFUSED: $1 is a symlink — remove it before applying" >&2; exit 4
  fi
}
RAPL="/sys/class/powercap/intel-rapl:0"
PSTATE="/sys/devices/system/cpu/intel_pstate"

# RAPL watt budgets are NOT universal: the same numbers mean different
# things on a 7 W Y-chip (MacBook Air), a 28 W U-chip (13" Pros) and a
# 45 W H-chip (15"/16"). The chip itself reports its package maximum in
# constraint_0_max_power_uw, so presets derive their PL1/PL2 as a share
# of THAT number (measured shares on the 16,1: cool 20/45, balanced 35/45).
# max == 0 or unreadable means the firmware declares no package limit:
# skip RAPL writes entirely, pstate/EPP still shape the preset.
rapl_max_uw() {
  m=$(cat "$RAPL/constraint_0_max_power_uw" 2>/dev/null || true)
  case "$m" in ''|*[!0-9]*) echo 0; return ;; esac
  # leading zeros would poison arithmetic (octal); kernels emit plain
  # decimal but a defensive strip costs nothing
  while [ "${m#0}" != "$m" ] && [ -n "$m" ]; do m=${m#0}; done
  [ -n "$m" ] || m=0
  echo "$m"
}
rapl_max_uw_val=$(rapl_max_uw)
# An empty string (not 0) is the skip marker: a numeric 0 handed to a
# constraint *_power_limit_uw node means "uncapped", which is the
# opposite of a limiting preset.
share_pct() { # share_pct <pct> -> that share of max, "" = skip RAPL
  [ "$rapl_max_uw_val" -gt 0 ] || { echo ""; return; }
  # a chip declaring less than one grid step cannot represent any cap:
  # anything we could write would be >= its max — skip instead.
  [ "$rapl_max_uw_val" -ge 125000 ] || { echo ""; return; }
  v=$(( rapl_max_uw_val * $1 / 100 ))
  # RAPL nodes store the limit in 1/8 W steps: a value off that grid is
  # silently rounded DOWN by the kernel (measured on both T2 kernels:
  # 19800000 -> 19750000, 12320000 -> 12250000), which would fail the
  # strict readback below and report an applied preset as broken.
  # Program the grid value directly so write and readback agree — the
  # floor never exceeds max (it is <= v <= max), and a nonzero budget
  # never collapses to 0 (= uncapped) because one grid step fits.
  a=$(( v / 125000 * 125000 ))
  [ "$a" -gt 0 ] || a=125000
  echo "$a"
}

# the
# form `[ -w X ] && echo v >X || true` swallowed EVERYTHING — as root
# w is almost always true, the kernel write then fails EINVAL/EROFS/
# firmware, and the script still printed APPLIED. The client's success
# toast comes from rc=0 alone (ui/power.rs), so a masked write error =
# guaranteed false success. One helper decides the three cases
# absent node -> note + skip (foreign kernel, driver off)
# write -> real failure (counted)
# readback != wanted -> real failure (counted)
# WRERR is checked before the APPLIED line; a counted failure exits 1.
WRERR=0
write_sysfs() {
  ws_node="$1"; ws_want="$2"
  if [ ! -e "$ws_node" ]; then
    echo "note: $ws_node absent (driver inactive?) — skipped" >&2
    return 0
  fi
  if ! echo "$ws_want" >"$ws_node" 2>/dev/null; then
    echo "error: write rejected by $ws_node" >&2
    WRERR=$((WRERR + 1)); return 1
  fi
  ws_got=$(cat "$ws_node" 2>/dev/null)
  if [ "$ws_got" != "$ws_want" ]; then
    echo "error: $ws_node readback '$ws_got' != '$ws_want'" >&2
    WRERR=$((WRERR + 1)); return 1
  fi
  return 0
}

case "$PRESET" in
  status)
# Print current live values as key=value lines for the app to display.
    echo "no_turbo=$(cat "$PSTATE/no_turbo" 2>/dev/null)"
    echo "max_perf_pct=$(cat "$PSTATE/max_perf_pct" 2>/dev/null)"
    echo "epp=$(cat /sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference 2>/dev/null)"
    echo "pl1_uw=$(cat "$RAPL/constraint_0_power_limit_uw" 2>/dev/null)"
    echo "pl2_uw=$(cat "$RAPL/constraint_1_power_limit_uw" 2>/dev/null)"
    echo "tlp=$(systemctl is-active --quiet tlp && echo active || echo inactive)"
# grep follows a planted symlink at $TLP_CONF — refuse
# the leak instead (sysfs reads above are kernel-owned and stay).
# the test -L and the grep were two separate
# opens — swapping the file between them swapped contents. One open with
# O_NOFOLLOW (fan/backlight pattern); symlink still reports the stdout
# marker (status is parsed from stdout).
    if ! command -v python3 >/dev/null 2>&1; then
        echo "tlp_conf_unreadable=1"
# this heredoc ran WITHOUT -while every other
# root-side python in the diff uses -I. Under pkexec we are root and
# PYTHONPATH/PYTHONSTARTUP come from the CALLER's environment -> a
# trivially reachable root-code-execution vector. -ignores env-derived
# sys.path entirely (same pin as the fan status read).
    elif python3 -I - "$TLP_CONF" <<'PSTAT'
import os, sys
try:
    fd = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW)
except FileNotFoundError:
    sys.exit(0) # absent drop-in: nothing to show, like the old grep
except OSError:
    print("tlp_conf_symlink=1")
    sys.exit(0)
with os.fdopen(fd, "r", encoding="utf-8", errors="replace") as fh:
    for line in fh:
        if line.startswith(("CPU_BOOST_", "CPU_SCALING_GOVERNOR_", "CPU_ENERGY_PERF_POLICY_")):
            sys.stdout.write(line)
PSTAT
    then :
    else echo "tlp_conf_unreadable=1"; fi
    exit 0
    ;;
  cool)
    BOOST=0; BOOST_BAT=0; GOV=powersave; GOV_BAT=powersave
    EPP_AC=balance_power; EPP_BAT=power
    NO_TURBO=1; MAXPCT=70; PL1=$(share_pct 44); PL2=$(share_pct 55)
    ;;
  balanced)
    BOOST=0; BOOST_BAT=0; GOV=powersave; GOV_BAT=powersave
    EPP_AC=balance_power; EPP_BAT=power
    NO_TURBO=1; MAXPCT=90; PL1=$(share_pct 78); PL2=$(share_pct 100)
    ;;
  performance)
    BOOST=1; BOOST_BAT=0; GOV=powersave; GOV_BAT=powersave
    EPP_AC=performance; EPP_BAT=balance_power
    NO_TURBO=0
# an empty/failed cat produced PL1='' which the write
# then pushed as an empty line into the RAPL node silently
# the old || true. Only a numeric HW max is accepted, else uncap 0.
    if [ -f "$RAPL/constraint_0_max_power_uw" ]; then
      PL1=$(cat "$RAPL/constraint_0_max_power_uw" 2>/dev/null || true)
      case "$PL1" in ''|*[!0-9]*) echo "note: unreadable RAPL max_power_uw — performance preset leaves PL uncapped" >&2; PL1=0 ;; esac
      # same leading-zero strip as rapl_max_uw: $(( )) reads 0-padded
      # values as octal, which would disagree with share_pct's base
      while [ "${PL1#0}" != "$PL1" ] && [ -n "$PL1" ]; do PL1=${PL1#0}; done
      [ -n "$PL1" ] || PL1=0
      # same 1/8 W grid rule as share_pct: an off-grid max would be
      # rounded down by the kernel and fail the strict readback.
      # 125000 uW is the smallest representable cap, so a tiny nonzero
      # max clamps up to it rather than collapsing to 0 (= uncapped).
      case "$PL1" in
        0|"") ;;
        *)
          # below one grid step no representable cap exists; for the
          # performance preset the honest choice is the explicit uncap
          # (0), not a value above the chip's declared maximum.
          if [ "$PL1" -lt 125000 ]; then
            PL1=0
          else
            PL1=$(( PL1 / 125000 * 125000 ))
          fi
          ;;
      esac
    else
      PL1=0
    fi
    PL2=$PL1
    MAXPCT=100
    ;;
  reset)
# guards FIRST — a later REFUSED exit used to leave
# the kernel factory-reset while the TLP drop-in stayed (half state).
    helper_apply_lock power || exit 5
    dirs_root_owned || exit 3
    bak_guard "$TLP_CONF.t2center-bak"
    [ ! -L "$TLP_CONF" ] || { echo "REFUSED: $TLP_CONF is a symlink" >&2; exit 4; }
# Intel/kernel factory: turbo on, no perf cap, RAPL constraints 0 = uncapped.
# Remove TLP drop-in (backup kept) so TLP falls back to its defaults.
# reset wrote the intel_pstate nodes bare
# under set -eu a missing/no_turbo node driver inactive, other T2
# model aborted the whole factory reset at this line with NO
# diagnostic, after the guards above had already run (half state).
# Mirror the preset discipline; write_sysfs distinguishes absent node
# from a /failed write WRERR -> exit 1 before
# the success line.: the old `|| true`
# swallowed real kernel errors and still printed RESET/APPLIED.
    write_sysfs "$PSTATE/no_turbo" 0 || true
    write_sysfs "$PSTATE/max_perf_pct" 100 || true
    write_sysfs "$RAPL/constraint_0_power_limit_uw" 0 || true
    write_sysfs "$RAPL/constraint_1_power_limit_uw" 0 || true
# kernel writes FIRST, drop-in removal only once they all stuck:
# the old order rm-ed the TLP profile and restarted tlp BEFORE the
# WRERR gate, so a rejected kernel write left the machine still capped
# with its persistent profile gone — a worse state than before the click.
    if [ "$WRERR" -gt 0 ]; then
      echo "error: factory reset incomplete — $WRERR sysfs write(s) failed (see above); TLP drop-in kept" >&2
      exit 1
    fi
    if [ -f "$TLP_CONF" ]; then
# unconditional cp -a overwrote the pristine backup with the
# already-tuned state on every apply — same drift the
# backlight/touchbar backups avoid. First-touch semantics.
# guard set hoisted to the top of reset
      if [ ! -e "$TLP_CONF.t2center-bak" ]; then
        cp -a "$TLP_CONF" "$TLP_CONF.t2center-bak"
      fi
      rm -f "$TLP_CONF"
    fi
    systemctl is-active --quiet tlp && ( 9<&-; tlp start ) >/dev/null 2>&1 || true
    echo "RESET factory defaults (uncapped, drop-in removed)"
    exit 0
    ;;
  *)
    echo "usage: $0 <cool|balanced|performance|status|reset>" >&2
    exit 2
    ;;
esac
# the presets only assigned variables above (status exited inside the
# case), so taking the shared lock HERE still precedes every write.
helper_apply_lock power || exit 5

# TLP drop-in: rewrite the known keys, keep everything else
TLPTMP=""
if [ -f "$TLP_CONF" ]; then
# refuse symlinked drop-in sed -i / >> would write
# through a planted target; writes go to a temp + atomic rename below.
  [ ! -L "$TLP_CONF" ] || { echo "REFUSED: $TLP_CONF is a symlink" >&2; exit 4; }
# keep the FIRST pristine backup; re-applying presets must not
# replace it with the previous preset's tuned file.
# minor: this guard pair was pasted TWICE
# idempotent but noise; one pair is enough.
  dirs_root_owned || exit 3
  bak_guard "$TLP_CONF.t2center-bak"
  if [ ! -e "$TLP_CONF.t2center-bak" ]; then
    cp -a "$TLP_CONF" "$TLP_CONF.t2center-bak"
  fi
# the guard comment promised temp+rename but set_key still wrote
# in place (sed -i / >>) with a check-vs-use gap. Operate on a temp copy
# atomic rename at the end — same pattern as gpu/backlight/touchbar.
# power was the LAST writer on a PID-predictable
# temp + check-then-rm (squat window) while gpu/fan/backlight/touchbar all
# temp files here use mktemp (atomic O_EXCL, unpredictable name).
  TLPTMP=$(mktemp "$TLP_CONF.t2c.XXXXXX") || { echo "temp create failed" >&2; exit 4; }
# defense-in-depth: -P never dereferences a source swapped
# for a symlink between the guard and this copy.
  cp -P -p "$TLP_CONF" "$TLPTMP" || { rm -f "$TLPTMP"; echo "temp copy failed" >&2; exit 4; }
elif command -v tlp >/dev/null 2>&1; then
# no drop-in existed -> the preset was kernel/RAPL
# only = VOLATILE, and the next tlp start silently reverted to stock.
# TLP is installed: create the drop-in fresh guards first; the shared
# set_key tail below appends all keys to the empty temp.
  dirs_root_owned || exit 3
# TLP does NOT ship
# etc/tlp.d by default — mktemp died with "temp create failed" in
# exactly this branch's common case (tlp installed, no drop-in dir).
# Create it explicitly (755 root, same pattern as the other helpers).
  install -d -m 755 /etc/tlp.d
  TLPTMP=$(mktemp "$TLP_CONF.t2c.XXXXXX") || { echo "temp create failed" >&2; exit 4; }
else
# no TLP on the box — kernel/RAPL is the honest limit.
  echo "note: TLP not installed — preset applied to kernel/RAPL only (resets on reboot; install tlp for persistence)" >&2
fi
if [ -n "$TLPTMP" ]; then
  set_key() {
    k="$1"; v="$2"
# both sides land inside a sed expression, so anything outside a
# conservative charset (a delimiter or & in a value would rewrite the
# file in unintended ways) is refused instead of escaped by hand.
    case "$k" in (*[!A-Za-z0-9_]*|"") echo "reject: bad key name" >&2; rm -f "$TLPTMP"; exit 4;; esac
    case "$v" in (*[!A-Za-z0-9_.+-]*|"") echo "reject: bad value for $k" >&2; rm -f "$TLPTMP"; exit 4;; esac
    if grep -q "^${k}=" "$TLPTMP"; then
      sed -i "s|^${k}=.*|${k}=${v}|" "$TLPTMP"
    else
      printf '%s=%s\n' "$k" "$v" >>"$TLPTMP"
    fi
  }
  set_key CPU_BOOST_ON_AC "$BOOST"
  set_key CPU_BOOST_ON_BAT "$BOOST_BAT"
  set_key CPU_SCALING_GOVERNOR_ON_AC "$GOV"
  set_key CPU_SCALING_GOVERNOR_ON_BAT "$GOV_BAT"
  set_key CPU_ENERGY_PERF_POLICY_ON_AC "$EPP_AC"
  set_key CPU_ENERGY_PERF_POLICY_ON_BAT "$EPP_BAT"
  chmod 644 "$TLPTMP" || { rm -f "$TLPTMP"; TLPTMP=""; echo "drop-in chmod failed" >&2; exit 4; }
fi

# intel_pstate (turbo + perf cap)
# the
# `[ -w ] && echo... || true` form masked EVERY real write failure
# root: -w nearly always true, kernel can still reject EINVAL/EROFS
# and the script printed APPLIED anyway. write_sysfs keeps the
# foreign-kernel skip but counts writes; WRERR gates APPLIED.
write_sysfs "$PSTATE/no_turbo" "$NO_TURBO" || true
write_sysfs "$PSTATE/max_perf_pct" "$MAXPCT" || true

# RAPL package PL1/PL2 (t2 kernel: files named *_power_limit_uw)
# empty PL = firmware declared no max -> skip, never write 0 (uncap).
if [ -n "$PL1" ]; then
  write_sysfs "$RAPL/constraint_0_power_limit_uw" "$PL1" || true
fi
if [ -n "$PL2" ]; then
  write_sysfs "$RAPL/constraint_1_power_limit_uw" "$PL2" || true
fi

if [ "$WRERR" -gt 0 ]; then
# the drop-in was staged but NEVER installed on a failed preset:
# the mv used to run BEFORE the kernel writes, so a rejected sysfs write
# left a new persistent TLP profile describing limits the kernel refused
# tlp start then re-applied that phantom profile on reboot. Stage,
# verify, then commit.
  if [ -n "$TLPTMP" ]; then rm -f "$TLPTMP"; fi
  echo "error: preset NOT fully applied — $WRERR sysfs write(s) failed (see above); TLP drop-in left unchanged" >&2
  exit 1
fi

# persistent half of the preset LAST: the kernel already accepted the
# same limits, so what lands in /etc/tlp.d now matches live state.
if [ -n "$TLPTMP" ]; then
  mv -f "$TLPTMP" "$TLP_CONF" || { rm -f "$TLPTMP"; echo "error: drop-in install failed (kernel limits are live, persistence is not)" >&2; exit 4; }
fi

# apply TLP immediately if present
if command -v tlp >/dev/null 2>&1; then
  ( 9<&-; tlp start ) >/dev/null 2>&1 || true
fi
echo "APPLIED $PRESET"
