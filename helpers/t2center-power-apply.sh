#!/bin/sh
# t2center power preset helper (run via pkexec, or directly when already root).
# Usage: t2center-power-apply.sh <cool|balanced|performance>
# Writes: TLP drop-in keys, intel_pstate no_turbo/max_perf_pct, RAPL PL1/PL2.
set -eu
# pkexec inherits the caller's env incl. PATH: as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin

PRESET="${1:-}"
TLP_CONF="/etc/tlp.d/99-t2-mac.conf"
# every other helper has the dir-integrity invariant; power
# writes /etc/tlp.d via cp -a backups and mv, so it needs it too.
dirs_root_owned() {
# etc above the leaf was the unguarded link of
# the chain: include it (fan/gpu already guard /etc itself).
  for d in /etc /etc/tlp.d; do
# a DEAD symlink fails -e (it follows) so the -L gate
# below never saw it: the dir slipped through the invariant. Catch
# every symlink BEFORE the existence skip.
    if [ -L "$d" ]; then echo "reject: $d is a symlink: remove it before applying" >&2; return 1; fi
    [ -e "$d" ] || continue
# the old duplicate -L block lived here
# unreachable behind the gate above; removed as dead code.
    u=$(stat -c '%u' "$d" 2>/dev/null)
    [ "$u" = "0" ] || { echo "reject: $d not root-owned (uid=$u)" >&2; return 1; }
    if find "$d" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$d"; then
      echo "reject: $d mode $(stat -c '%a' "$d") is group/world-writable: chmod go-w $d" >&2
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
[ -r "$LOCK_LIB" ] || { echo "fatal: apply-lock library $LOCK_LIB is missing or unreadable: refusing to apply unlocked" >&2; exit 5; }
. "$LOCK_LIB"

bak_guard() {
# class: cp -a writes THROUGH a planted symlink at the backup
# name, and [ ! -e ] follows links, silently losing the pristine file.
  if [ -L "$1" ]; then
    echo "REFUSED: $1 is a symlink: remove it before applying" >&2; exit 4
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
#
# RAPL nodes store power limits in 1/8 W steps (measured on both T2
# kernels: a write of 19800000 reads back 19750000). Only on-grid
# values survive the strict readback in write_sysfs; an off-grid value
# makes an applied preset report as failed. One grid helper keeps all
# presets honest about the same step.
GRID_UW=125000
grid_floor() { # grid_floor <uw> -> largest on-grid value <= input, "" if under one step
  [ "$1" -ge "$GRID_UW" ] || { echo ""; return; }
  echo $(( $1 / GRID_UW * GRID_UW ))
}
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
  # a chip declaring less than one grid step cannot represent any cap
  # at all: any value we could write would be >= its max: skip.
  [ "$rapl_max_uw_val" -ge "$GRID_UW" ] || { echo ""; return; }
  v=$(( rapl_max_uw_val * $1 / 100 ))
  # a share above 100 % can only come from a bug at the call site;
  # never program a budget above what the chip declares
  [ "$v" -le "$rapl_max_uw_val" ] || v=$rapl_max_uw_val
  a=$(grid_floor "$v")
  # a share under one step still programs one step (0 would uncap);
  # legal here because max >= one step, so it stays within max.
  [ -n "$a" ] || a=$GRID_UW
  echo "$a"
}

# the
# form `[ -w X ] && echo v >X || true` swallowed EVERYTHING: as root
# w is almost always true, the kernel write then fails EINVAL/EROFS/
# firmware, and the script still printed APPLIED. The client's success
# toast comes from rc=0 alone (ui/power.rs), so a masked write error =
# guaranteed false success. One helper decides the three cases
# absent node -> note + skip (foreign kernel, driver off)
# write -> real failure (counted)
# readback != wanted -> real failure (counted)
# WRERR is checked before the APPLIED line; a counted failure exits 1.
# Package power limits per branch. A PL of 0 written into a constraint
# node means UNLIMITED, and unlimited is measurably wrong on these
# machines: with PL uncapped on battery the i9 parks at base clock
# (2300 MHz) and drops to 800 MHz once thermald is out of the way,
# while an explicit 45 W yields 2700-3380 MHz. Every preset therefore
# programs an explicit budget taken from the table below instead of
# relying on constraint_0_max_power_uw, which these Macs do not expose.
# Battery budgets stay at or below what the pack and its age support.
PRODUCT=$(cat /sys/devices/virtual/dmi/id/product_name 2>/dev/null || true)
pl_table() { # pl_table <preset> <ac|bat> -> watts, "" = unknown model
  case "$PRODUCT/$1/$2" in
    MacBookPro16,1/performance/*) echo 45;;
    MacBookPro16,1/factory/*)     echo 45;;
    MacBookPro16,1/balanced/ac)   echo 35;;
    MacBookPro16,1/balanced/bat)  echo 30;;
    MacBookPro16,1/cool/ac)       echo 25;;
    MacBookPro16,1/cool/bat)      echo 20;;
    MacBookPro16,2/performance/*) echo 28;;
    MacBookPro16,2/factory/*)     echo 28;;
    MacBookPro16,2/balanced/ac)   echo 22;;
    MacBookPro16,2/balanced/bat)  echo 20;;
    MacBookPro16,2/cool/ac)       echo 16;;
    MacBookPro16,2/cool/bat)      echo 15;;
# unknown model: the battery branch always stays below its AC branch.
# A machine that is not in the table has an unproven pack, so its
# budget may never equal the AC budget.
    *) case "$1/$2" in
         performance/ac)  echo 45;;
         performance/bat) echo 35;;
         balanced/ac)   echo 35;; balanced/bat) echo 30;;
         cool/ac)       echo 25;; cool/bat)     echo 20;;
       esac;;
  esac
}

# One profile per preset+power source: boost, governor, EPP, ceiling of
# intel_pstate, and the package budget in watts. The two branches are
# described independently so a preset can be the standard for the grid,
# for the battery, or for both. min_perf_pct is the driver's idle floor,
# never touched: the clocks-drop bug lives in max_perf_pct alone.
profile() { # profile <preset> <ac|bat> -> "BOOST GOV EPP MAXPCT W"
  case "$1/$2" in
    cool/ac)      echo "0 powersave balance_power 70 $(pl_table cool ac)";;
    cool/bat)     echo "0 powersave power         70 $(pl_table cool bat)";;
    balanced/ac)  echo "0 powersave balance_power 90 $(pl_table balanced ac)";;
    balanced/bat) echo "0 powersave power         90 $(pl_table balanced bat)";;
    performance/ac) echo "1 powersave performance 100 $(pl_table performance ac)";;
    performance/bat) echo "1 powersave performance 100 $(pl_table performance bat)";;
    *) return 1;;
  esac
}

# Unassigned branch: the factory behaviour of this machine expressed as
# explicit keys. TLP's own battery default (CPU_MAX_PERF_ON_BAT=30) is
# what pins these Macs to 800 MHz once a preset is removed, so "no
# profile" still writes the ceiling open instead of leaving keys empty.
neutral() { # neutral <ac|bat> -> "BOOST GOV EPP MAXPCT W"
  w=$(pl_table factory "$1")
  echo "1 powersave default 100 ${w:-0}"
}

# Resolve one branch's line: the assigned profile, or the factory
# behaviour when the branch carries no profile ("-").
resolve() { # resolve <preset|-> <ac|bat> -> "BOOST GOV EPP MAXPCT W"
  if preset_valid "$1"; then profile "$1" "$2"; else neutral "$2"; fi
}

# Which branch is live right now: the function returns success (0) on
# battery and failure otherwise, matching its name. The T2 adapter node
# is the power_supply class device macsmc-ac (the platform device is
# macsmc-power; no "macsmc-ac" platform path exists). For a Mains node
# online=1 means the adapter is plugged in (grid), online=0 off grid.
# Unknown source is treated as battery (the safe branch: it never
# programs the higher budget of the two).
on_battery() {
  for n in /sys/class/power_supply/macsmc-ac/online \
           /sys/class/power_supply/AC/online \
           /sys/class/power_supply/mains/online; do
    if [ -r "$n" ]; then
      v=$(cat "$n" 2>/dev/null)
      [ "$v" = "1" ] && return 1
      [ "$v" = "0" ] && return 0
    fi
  done
# no readable adapter node: battery status is the next evidence, but
# only "Discharging" proves battery and only "Charging" proves grid
# (impossible without an adapter). "Full", "Not charging" or "Unknown"
# are ambiguous right after a source flip: the status poll lags the
# udev event, so a just-unplugged machine may still report Full. Any
# ambiguity keeps the safe branch: battery, never the higher budget.
  for s in /sys/class/power_supply/*/status; do
    [ -r "$s" ] || continue
    v=$(cat "$s" 2>/dev/null)
    case "$v" in
      Discharging) return 0 ;;
      Charging) return 1 ;;
    esac
  done
  return 0
}

WRERR=0
write_sysfs() {
  ws_node="$1"; ws_want="$2"
  if [ ! -e "$ws_node" ]; then
    echo "note: $ws_node absent (driver inactive?): skipped" >&2
    return 0
  fi
# The pstate driver treats the EPP string "default" as an alias for the
# platform preference: it accepts the write but echoes the RESOLVED
# policy back (on this machine "balance_performance"), never the word
# "default". A strict readback compare against "default" would report a
# working apply as failed, so for that one value the readback is
# validated against ..._available_preferences instead of the literal.
  ws_soft=""
  ws_avail_f=""
  case "$ws_node" in
    */energy_performance_preference)
      if [ "$ws_want" = "default" ]; then
        ws_avail_f=$(cat "${ws_node%/*}/energy_performance_available_preferences" 2>/dev/null)
# no list to validate against: the write ITSELF was accepted by the
# driver, which is the only evidence such a kernel offers. The strict
# literal compare would false-fail the documented alias resolution,
# so trust the accepted write instead of counting it as an error.
        if [ -n "$ws_avail_f" ]; then ws_soft=1; else ws_soft=trust; fi
      fi
      ;;
  esac
  if ! echo "$ws_want" >"$ws_node" 2>/dev/null; then
    echo "error: write rejected by $ws_node" >&2
    WRERR=$((WRERR + 1)); return 1
  fi
  ws_got=$(cat "$ws_node" 2>/dev/null)
  if [ "$ws_soft" = trust ]; then
    return 0
  fi
  if [ -n "$ws_soft" ]; then
    for ws_try in $ws_avail_f; do
      [ "$ws_got" = "$ws_try" ] && return 0
    done
    echo "error: $ws_node readback '$ws_got' is not an offered preference" >&2
    WRERR=$((WRERR + 1)); return 1
  fi
  if [ "$ws_got" != "$ws_want" ]; then
    echo "error: $ws_node readback '$ws_got' != '$ws_want'" >&2
    WRERR=$((WRERR + 1)); return 1
  fi
  return 0
}

# Preset selection is per power source: the app assigns a standard
# profile for the grid and for the battery (plus a battery turbo
# switch) and hands the choice to this helper; a udev power-source hook
# calls the branch verb so the live half follows the plug without the
# app running. The selection persists in a small state file next to
# the daemon rollout flag, guarded by the same dir invariants.
preset_valid() { case "$1" in cool|balanced|performance) return 0;; *) return 1;; esac; }

STATE="/etc/t2center/power-preset"
# which branch the kernel currently reflects: the udev hook fires many
# change events for a power_supply device, and re-writing the whole
# profile for an unchanged source is pure churn. lives under /run so a
# reboot clears it: the kernel starts from defaults and the first hook
# of a boot must always write.
BRANCH_MARK="/run/t2center/power-branch"
state_guard() {
  if [ -L /etc/t2center ] || [ -L "$STATE" ] || [ -L /run/t2center ] || [ -L "$BRANCH_MARK" ]; then
    echo "REFUSED: /etc/t2center or its files are a symlink" >&2; return 1
  fi
}
mark_branch() { # mark_branch <ac|bat>: best effort, never fails an apply
  if [ -L /run/t2center ] || [ -L "$BRANCH_MARK" ]; then return 0; fi
  install -d -m 755 /run/t2center 2>/dev/null || return 0
  printf '%s\n' "$1" >"$BRANCH_MARK" 2>/dev/null || true
}
save_state() { # save_state <ac> <bat> <turbo_bat>
  install -d -m 755 /etc/t2center || return 1
  state_guard || return 1
  st_tmp=$(mktemp /etc/t2center/power-preset.t2c.XXXXXX) || return 1
  printf '%s %s %s\n' "$1" "$2" "$3" >"$st_tmp" || { rm -f "$st_tmp"; return 1; }
# flush before the rename: a power loss right after the mv must not
# leave the renamed inode with unwritten data (a torn state file makes
# the udev hook apply nothing, the exact failure this file prevents).
# If neither flush form works, abort BEFORE the rename: the old state
# file stays intact and the caller's note ("not written") is the truth.
  if ! sync "$st_tmp" 2>/dev/null; then
    sync >/dev/null 2>&1 || { rm -f "$st_tmp"; return 1; }
  fi
  mv -f "$st_tmp" "$STATE"
}
read_state() { # -> PS_AC PS_BAT TB
  state_guard || return 1
  [ -r "$STATE" ] || return 1
  set -- $(cat "$STATE" 2>/dev/null) || return 1
  [ "$#" -ge 3 ] || return 1
# "-" is a stored value too: the standard verb records an unassigned
# branch as "-", which resolves to the neutral (factory) profile.
  branch_slot_ok() { case "$1" in -) return 0;; *) preset_valid "$1";; esac; }
  branch_slot_ok "$1" || return 1
  branch_slot_ok "$2" || return 1
  case "$3" in 0|1) ;; *) return 1;; esac
  PS_AC="$1"; PS_BAT="$2"; TB="$3"
}

# Battery turbo switch of the saved assignment, nothing else: a
# one-shot preset apply must keep its own per-branch assignment and
# only inherit this flag.
read_tb() { # -> TB
  state_guard || return 1
  [ -r "$STATE" ] || return 1
  set -- $(cat "$STATE" 2>/dev/null) || return 1
  [ "$#" -ge 3 ] || return 1
  case "$3" in 0|1) TB="$3"; return 0;; *) return 1;; esac
}

# Kernel writes for one branch: pstate ceiling/turbo, RAPL budget,
# per-cpu EPP and governor. Used by the udev branch verb; the preset
# tail below inlines the same writes from its already-resolved values.
live_apply() { # live_apply <preset|neutral> <ac|bat>
  la_branch=$2
  set -- $(resolve "$1" "$2")
  [ "$#" -ge 5 ] || { echo "error: no profile for branch $la_branch" >&2; return 1; }
  la_boost=$1; la_gov=$2; la_epp=$3; la_max=$4; la_w=$5
  if [ "$la_branch" = bat ] && [ "${TB:-1}" = 0 ]; then la_boost=0; fi
  write_sysfs "$PSTATE/no_turbo" $((1 - la_boost)) || true
  write_sysfs "$PSTATE/max_perf_pct" "$la_max" || true
# the watt budget goes through the grid helper: off-grid values would
# fail the strict readback and report a working apply as failed.
  la_pl=$(grid_floor $(( la_w * 1000000 )))
  if [ -n "$la_pl" ]; then
    write_sysfs "$RAPL/constraint_0_power_limit_uw" "$la_pl" || true
    write_sysfs "$RAPL/constraint_1_power_limit_uw" "$la_pl" || true
  else
    echo "note: ${la_w} W below one RAPL grid step: PL left unchanged" >&2
  fi
  for la_cpu in /sys/devices/system/cpu/cpu*/cpufreq/energy_performance_preference; do
    [ -e "$la_cpu" ] || continue
    write_sysfs "$la_cpu" "$la_epp" || true
  done
  for la_cpu in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do
    [ -e "$la_cpu" ] || continue
    write_sysfs "$la_cpu" "$la_gov" || true
  done
}

case "$PRESET" in
  cool|balanced|performance)
# One-shot apply of one preset to BOTH branches (the assignment model's
# shortcut): the tail resolves each branch from the profile table and
# the battery turbo switch keeps its saved value. With no saved value
# the battery branch stays turbo-off, exactly like the factory
# behaviour of every preset: battery turbo is an explicit opt-in
# through the assignment card, never a side effect of one click.
    if on_battery; then BR=bat; else BR=ac; fi
    PS_AC="$PRESET"; PS_BAT="$PRESET"
    TB=0; read_tb || true
    ;;
  standard)
# standard <ac-preset|-> <bat-preset|-> <turbo-on-battery 0|1>: assign
# the standard profile per power source. "-" leaves a branch unassigned
# (factory behaviour). The assignment is persisted for the udev hook.
    PS_AC="${2:-}"; PS_BAT="${3:-}"; TB="${4:-}"
    for w in "$PS_AC" "$PS_BAT"; do
      [ "$w" = "-" ] && continue
      preset_valid "$w" || { echo "usage: $0 standard <cool|balanced|performance|-> <...> <0|1>" >&2; exit 2; }
    done
    case "$TB" in 0|1) ;; *) echo "usage: turbo-on-battery must be 0 or 1" >&2; exit 2;; esac
    if on_battery; then BR=bat; else BR=ac; fi
    ;;
  branch)
# branch <ac|bat>: udev power-source hook. Applies the assigned profile
# for the new source to the kernel nodes. No drop-in rewrite (it already
# describes both branches) and no tlp start (TLP's own udev rule runs
# tlp auto for the same event). If a preset apply holds the lock right
# now, that apply covers the state: exit quietly instead of racing it.
    BR="${2:-}"
    case "$BR" in
      ac|bat) ;;
      "") ;;
      *) echo "usage: $0 branch <ac|bat>" >&2; exit 2;;
    esac
# udev emits several change events per source flip: the mark holds the
# branch the last apply programmed, so a repeat for the same source has
# nothing left to write. The check runs UNDER the apply lock: a rapid
# unplug/replug while the unplug apply is still writing must not read
# the stale pre-flip mark and skip the re-apply it still owes. A
# contended lock must NOT drop the flip either: udev fires no second
# event for it, so the acquire is retried briefly before giving up.
    la_try=0
    until helper_apply_lock power; do
      la_try=$((la_try + 1))
      if [ "$la_try" -ge 9 ]; then
        echo "note: branch switch lock stayed busy for 4 s: left to the next event" >&2
        exit 0
      fi
      sleep 0.5
    done
# an unsupplied branch is resolved from sysfs only after the lock was
# taken: while the lock was contended the source can flip again, and a
# sample taken at event time would program the wrong profile under a
# mark that then claims the flip was handled.
    if [ -z "$BR" ]; then
      if on_battery; then BR=bat; else BR=ac; fi
    fi
    if [ -f "$BRANCH_MARK" ] && ! [ -L "$BRANCH_MARK" ] && [ "$(cat "$BRANCH_MARK" 2>/dev/null)" = "$BR" ]; then
      echo "BRANCH $BR unchanged"
      exit 0
    fi
# nothing assigned (no state file, or an unparseable one): the hook has
# no decision to enforce, so it must not write a neutral profile over
# whatever the distro or TLP defaults do on this machine.
    TB=1
    if ! read_state; then exit 0; fi
    if [ "$BR" = ac ]; then P="$PS_AC"; else P="$PS_BAT"; fi
    if preset_valid "$P"; then live_apply "$P" "$BR" || true; else live_apply neutral "$BR" || true; fi
    if [ "$WRERR" -gt 0 ]; then
      echo "error: branch $BR incomplete: $WRERR sysfs write(s) failed" >&2; exit 1
    fi
    echo "BRANCH $BR applied"
    mark_branch "$BR"
    exit 0
    ;;
  status)
# Print current live values as key=value lines for the app to display.
    echo "no_turbo=$(cat "$PSTATE/no_turbo" 2>/dev/null)"
    echo "max_perf_pct=$(cat "$PSTATE/max_perf_pct" 2>/dev/null)"
    echo "epp=$(cat /sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference 2>/dev/null)"
    echo "pl1_uw=$(cat "$RAPL/constraint_0_power_limit_uw" 2>/dev/null)"
    echo "pl2_uw=$(cat "$RAPL/constraint_1_power_limit_uw" 2>/dev/null)"
# saved per-source assignment (state file is 0600: the app reads it
# only through this verb, never directly). missing/invalid = unassigned.
# nothing saved: report the behaviour the presets actually give on
# battery (turbo off), not a switch value no preset ever set.
    ps_ac_s="-"; ps_bat_s="-"; tb_s=0
    if read_state; then ps_ac_s="$PS_AC"; ps_bat_s="$PS_BAT"; tb_s="$TB"; fi
    echo "ps_ac=$ps_ac_s"
    echo "ps_bat=$ps_bat_s"
    echo "turbo_bat=$tb_s"
    echo "tlp=$(systemctl is-active --quiet tlp && echo active || echo inactive)"
# grep follows a planted symlink at $TLP_CONF: refuse
# the leak instead (sysfs reads above are kernel-owned and stay).
# the test -L and the grep were two separate
# opens: swapping the file between them swapped contents. One open with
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
  reset)
# guards FIRST: a later REFUSED exit used to leave
# the kernel factory-reset while the TLP drop-in stayed (half state).
    helper_apply_lock power || exit 5
    dirs_root_owned || exit 3
    bak_guard "$TLP_CONF.t2center-bak"
    [ ! -L "$TLP_CONF" ] || { echo "REFUSED: $TLP_CONF is a symlink" >&2; exit 4; }
# the state symlink guard belongs with the other guards: only
# state_guard sees /etc/t2center and the state file itself, and
# dirs_root_owned scans /etc and /etc/tlp.d, not their contents.
# Running it after the kernel writes meant a planted symlink still
# factory-reset the machine and then refused the persistence part:
# the half state this block promises to avoid.
    state_guard || exit 4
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
# kernel writes FIRST, persistence removal only once they all stuck
# (same ordering the TLP drop-in below documents): a rejected write
# must leave the per-source assignment intact, because the machine
# was NOT reset and udev must keep following the old tuning. Clearing
# the state before the gate would silently fall the hook back to
# factory behaviour after a reported failure.
# This guard is deliberately a SECOND check (the first one above the
# kernel writes): each call protects the act that follows it. Here the
# act is the unlink of $STATE/$BRANCH_MARK, re-checked immediately
# before it rather than trusting the older answer.
    state_guard || exit 4
    if [ "$WRERR" -gt 0 ]; then
      echo "error: factory reset incomplete: $WRERR sysfs write(s) failed (see above); TLP drop-in kept" >&2
      exit 1
    fi
    rm -f "$STATE" "$BRANCH_MARK"
    if [ -f "$TLP_CONF" ]; then
# unconditional cp -a overwrote the pristine backup with the
# already-tuned state on every apply: same drift the
# backlight/touchbar backups avoid. First-touch semantics.
# guard set hoisted to the top of reset
      if [ ! -e "$TLP_CONF.t2center-bak" ]; then
        cp -a "$TLP_CONF" "$TLP_CONF.t2center-bak"
      fi
      rm -f "$TLP_CONF"
    fi
# TLP stock caps the BATTERY branch at CPU_MAX_PERF_ON_BAT=30: a bare
# drop-in removal handed the machine straight to that default and the
# i9 stuck at 800 MHz under load. Factory behaviour is uncapped, so
# the neutral profile (turbo on, 100 %, explicit budget) replaces the
# removed one whenever TLP is present.
    if command -v tlp >/dev/null 2>&1; then
      install -d -m 755 /etc/tlp.d
      set -- $(neutral ac);   r_boost_ac=$1; r_gov_ac=$2; r_epp_ac=$3; r_max_ac=$4; r_w_ac=$5
      set -- $(neutral bat);  r_boost_bat=$1; r_gov_bat=$2; r_epp_bat=$3; r_max_bat=$4; r_w_bat=$5
      rtmp=$(mktemp "$TLP_CONF.t2c.XXXXXX") || { echo "temp create failed" >&2; exit 4; }
      {
        echo "CPU_BOOST_ON_AC=$r_boost_ac"
        echo "CPU_BOOST_ON_BAT=$r_boost_bat"
        echo "CPU_SCALING_GOVERNOR_ON_AC=$r_gov_ac"
        echo "CPU_SCALING_GOVERNOR_ON_BAT=$r_gov_bat"
        echo "CPU_ENERGY_PERF_POLICY_ON_AC=$r_epp_ac"
        echo "CPU_ENERGY_PERF_POLICY_ON_BAT=$r_epp_bat"
        echo "CPU_MAX_PERF_ON_AC=$r_max_ac"
        echo "CPU_MAX_PERF_ON_BAT=$r_max_bat"
      } >"$rtmp"
      chmod 644 "$rtmp" && mv -f "$rtmp" "$TLP_CONF" || { rm -f "$rtmp"; echo "error: neutral drop-in install failed" >&2; exit 4; }
    fi
    systemctl is-active --quiet tlp && ( 9<&-; tlp start ) >/dev/null 2>&1 || true
    echo "RESET factory defaults (uncapped, neutral drop-in)"
    exit 0
    ;;
  *)
    echo "usage: $0 <cool|balanced|performance|standard|branch|status|reset>" >&2
    exit 2
    ;;
esac
# the preset/standard verbs only assigned PS_AC/PS_BAT/TB/BR above
# (status/reset/branch exit inside the case), so taking the shared
# lock HERE still precedes every write.
helper_apply_lock power || exit 5

# Resolve both branches up front: boost, governor, EPP, ceiling, watts.
# The battery turbo switch overrides only the battery branch's boost.
set -- $(resolve "$PS_AC" ac);   b_ac=$1; GOV_AC=$2; EPP_AC=$3; MAXPCT_AC=$4; W_AC=$5
set -- $(resolve "$PS_BAT" bat); b_bat=$1; GOV_BAT=$2; EPP_BAT=$3; MAXPCT_BAT=$4; W_BAT=$5
[ "$TB" = 0 ] && b_bat=0

# TLP drop-in: rewrite the known keys for BOTH branches, keep the rest.
TLPTMP=""
if [ -f "$TLP_CONF" ]; then
# refuse symlinked drop-in sed -i / >> would write
# through a planted target; writes go to a temp + atomic rename below.
  [ ! -L "$TLP_CONF" ] || { echo "REFUSED: $TLP_CONF is a symlink" >&2; exit 4; }
# keep the FIRST pristine backup; re-applying presets must not
# replace it with the previous preset's tuned file.
  dirs_root_owned || exit 3
  bak_guard "$TLP_CONF.t2center-bak"
  if [ ! -e "$TLP_CONF.t2center-bak" ]; then
    cp -a "$TLP_CONF" "$TLP_CONF.t2center-bak"
  fi
# stage on a temp copy + atomic rename (gpu/backlight/touchbar pattern).
  TLPTMP=$(mktemp "$TLP_CONF.t2c.XXXXXX") || { echo "temp create failed" >&2; exit 4; }
# defense-in-depth: -P never dereferences a source swapped
# for a symlink between the guard and this copy.
  cp -P -p "$TLP_CONF" "$TLPTMP" || { rm -f "$TLPTMP"; echo "temp copy failed" >&2; exit 4; }
elif command -v tlp >/dev/null 2>&1; then
# no drop-in existed -> the preset was kernel/RAPL
# only = VOLATILE, and the next tlp start silently reverted to stock
# (whose battery default CPU_MAX_PERF_ON_BAT=30 pins these Macs low).
# TLP is installed: create the drop-in fresh guards first.
  dirs_root_owned || exit 3
# TLP does NOT ship /etc/tlp.d by default: create it explicitly.
  install -d -m 755 /etc/tlp.d
  TLPTMP=$(mktemp "$TLP_CONF.t2c.XXXXXX") || { echo "temp create failed" >&2; exit 4; }
else
# no TLP on the box: kernel/RAPL is the honest limit.
  echo "note: TLP not installed: preset applied to kernel/RAPL only (resets on reboot; install tlp for persistence)" >&2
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
  set_key CPU_BOOST_ON_AC "$b_ac"
  set_key CPU_BOOST_ON_BAT "$b_bat"
  set_key CPU_SCALING_GOVERNOR_ON_AC "$GOV_AC"
  set_key CPU_SCALING_GOVERNOR_ON_BAT "$GOV_BAT"
  set_key CPU_ENERGY_PERF_POLICY_ON_AC "$EPP_AC"
  set_key CPU_ENERGY_PERF_POLICY_ON_BAT "$EPP_BAT"
# TLP's own perf ceilings: leaving these keys unset lets the stock
# battery default (30 %) reappear on the next tlp run, which is the
# 800 MHz stickiness; both branches carry the preset's ceiling.
  set_key CPU_MAX_PERF_ON_AC "$MAXPCT_AC"
  set_key CPU_MAX_PERF_ON_BAT "$MAXPCT_BAT"
  chmod 644 "$TLPTMP" || { rm -f "$TLPTMP"; TLPTMP=""; echo "drop-in chmod failed" >&2; exit 4; }
fi

# intel_pstate (turbo + perf ceiling) + RAPL budget + per-cpu EPP and
# governor for the branch that is live right now. Values come from the
# resolved lines above (no second table lookup: the drop-in and the
# kernel must describe the same state).
if [ "$BR" = bat ]; then
  NO_TURBO=$((1 - b_bat)); MAXPCT="$MAXPCT_BAT"; W="$W_BAT"; EPP="$EPP_BAT"; GOV="$GOV_BAT"
else
  NO_TURBO=$((1 - b_ac)); MAXPCT="$MAXPCT_AC"; W="$W_AC"; EPP="$EPP_AC"; GOV="$GOV_AC"
fi
write_sysfs "$PSTATE/no_turbo" "$NO_TURBO" || true
write_sysfs "$PSTATE/max_perf_pct" "$MAXPCT" || true
# RAPL package PL1/PL2: an explicit watt budget, never 0 (uncapped
# reads back as unlimited and parks the clocks at base).
pl_w=$(grid_floor $(( W * 1000000 )))
if [ -n "$pl_w" ]; then
  write_sysfs "$RAPL/constraint_0_power_limit_uw" "$pl_w" || true
  write_sysfs "$RAPL/constraint_1_power_limit_uw" "$pl_w" || true
else
  echo "note: ${W} W below one RAPL grid step: PL left unchanged" >&2
fi
for cpu in /sys/devices/system/cpu/cpu*/cpufreq/energy_performance_preference; do
  [ -e "$cpu" ] || continue
  write_sysfs "$cpu" "$EPP" || true
done
for cpu in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do
  [ -e "$cpu" ] || continue
  write_sysfs "$cpu" "$GOV" || true
done

if [ "$WRERR" -gt 0 ]; then
# the drop-in was staged but NEVER installed on a failed preset:
# the mv used to run BEFORE the kernel writes, so a rejected sysfs write
# left a new persistent TLP profile describing limits the kernel refused
# tlp start then re-applied that phantom profile on reboot. Stage,
# verify, then commit.
  if [ -n "$TLPTMP" ]; then rm -f "$TLPTMP"; fi
  echo "error: preset NOT fully applied: $WRERR sysfs write(s) failed (see above); TLP drop-in left unchanged" >&2
  exit 1
fi

# persistent half of the preset LAST: the kernel already accepted the
# same limits, so what lands in /etc/tlp.d now matches live state.
if [ -n "$TLPTMP" ]; then
  mv -f "$TLPTMP" "$TLP_CONF" || { rm -f "$TLPTMP"; echo "error: drop-in install failed (kernel limits are live, persistence is not)" >&2; exit 4; }
fi

# the branch assignment survives reboot and the udev hook: store it.
save_state "$PS_AC" "$PS_BAT" "$TB" || echo "note: preset state file not written (hook will use factory profile)" >&2
# the apply just now programmed the branch the machine currently sits
# on, so the hook can skip re-writing it until the source actually
# changes: the mark names the programmed branch, a source flip gives a
# different branch, and a fresh boot clears /run entirely.
mark_branch "$BR"

# apply TLP immediately if present
if command -v tlp >/dev/null 2>&1; then
  ( 9<&-; tlp start ) >/dev/null 2>&1 || true
fi
echo "APPLIED $PRESET"
