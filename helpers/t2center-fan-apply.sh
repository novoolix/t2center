#!/bin/sh
# t2center fan-curve helper (pkexec). Writes /etc/t2fand.conf and restarts t2fanrd.
# Usage
# t2center-fan-apply.sh status
# t2center-fan-apply.sh preset <quiet|standard|full>
# t2center-fan-apply.sh set <low1> <high1> <curve1> <full1> <low2> <high2> <curve2> <full2>
# curve: linear|exponential|logarithmic; full: true|false
set -eu
# A synchronous restart job can still leave a unit briefly "activating"
# (crash-loop backoff under Restart=always), and a single is-active read
# would then report a false hard failure and roll back a good config.
# Poll the state for a bounded window instead of trusting one read.
unit_active() {
  # One "active" sample proves nothing: under Restart=always a crashing
  # unit cycles active/failed and any single hit reads as success.
  # Authority = the MAIN PID does not change across a 2s gap: a
  # restart always forks a new PID, a healthy daemon keeps its old
  # one - two is-active samples can straddle a flap, a PID cannot.
  # A unit whose main process is gone by design (oneshot +
  # RemainAfterExit) has no PID to hold: for it the 2s apart active
  # pair IS the strongest available signal, so confirm without PID.
  # The window is a deadline in /proc/uptime integer seconds: CLOCK_BOOTTIME,
  # so it is immune to NTP steps AND counts suspend time, unlike date or bash
  # SECONDS (both wall-clock derived). It is also plain POSIX - SECONDS is a
  # bash-ism and this helper may run under dash, where an unset SECONDS under
  # set -u aborts the verb outright. The 2s confirm costs every success path
  # two seconds; verification is the point.
  local _end _p1 _t
  _end=$(( $(cut -d. -f1 /proc/uptime) + 15 ))
  while [ "$(cut -d. -f1 /proc/uptime)" -lt "$_end" ]; do
    if systemctl is-active --quiet "$1"; then
      # `|| _p1=FAIL`: under set -e (fan) a transient D-Bus failure of
      # show must not abort the verb, but it must NOT be mistaken for a
      # main-PID-less unit either - a failed query retries, only a
      # SUCCESSFUL query that reports no main PID (oneshot +
      # RemainAfterExit by design) takes the weaker active-pair path.
      _p1=$(systemctl show "$1" -p ExecMainPID --value) || _p1=FAIL
      if [ "$_p1" = FAIL ]; then
        sleep 0.5
      elif [ -n "$_p1" ] && [ "$_p1" != 0 ]; then
        sleep 2
        if systemctl is-active --quiet "$1" && [ "$(systemctl show "$1" -p ExecMainPID --value)" = "$_p1" ]; then
          return 0
        fi
      else
        # ExecMainPID empty/0 has TWO causes: a by-design main-PID-less
        # unit (oneshot + RemainAfterExit), or a persistent-type daemon
        # caught in its restart gap (PID momentarily 0 while the unit
        # still reports active). Only the first may take the weaker
        # active-pair path; for a persistent type (simple/forking/exec/
        # notify/dbus) PID=0 is transient, so keep polling instead of
        # false-confirming a crash-loop.
        _t=$(systemctl show "$1" -p Type --value) || _t=FAIL
        if [ "$_t" = oneshot ]; then
          sleep 2
          systemctl is-active --quiet "$1" && return 0
        else
          # persistent type (or a Type query that failed / came back
          # empty): transient state, retry at the same 0.5s cadence as
          # every other path. Falling through without a sleep would
          # spin is-active+show back-to-back for the whole window.
          sleep 0.5
        fi
      fi
    else
      sleep 0.5
    fi
  done
  return 1
}
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin
CONF=/etc/t2fand.conf
CMD="${1:-}"

# consistency: fan was the last writer without the project
# dir-integrity gate — if /etc or the conf itself got a foreign owner or a
# group/world-writable mode, every ownership assumption below collapses.
# one shared apply lock for every route (daemon, pkexec, manual root):
# the daemon's per-command mutex only serialises daemon requests, so a
# parallel pkexec/manual apply of the same fan curve would interleave
# on /etc/t2fand.conf. write_conf below is the single writer: the lock
# is taken there, so status reads never queue behind an apply.
# explicit guard (like backlight/touchbar): under this helper's
# set -eu a missing library would abort with the bare shell error;
# name the cause and use the lock's own refusal code instead.
LOCK_LIB="$(dirname "$0")/t2center-apply-lock.sh"
[ -r "$LOCK_LIB" ] || { echo "fatal: apply-lock library $LOCK_LIB is missing or unreadable — refusing to apply unlocked" >&2; exit 5; }
. "$LOCK_LIB"

dirs_root_owned() {
  local d u m
  for d in /etc; do
# a DEAD symlink fails -e (it follows) so the -L gate
# below never saw it — the dir slipped through the invariant. Catch
# every symlink BEFORE the existence skip.
    if [ -L "$d" ]; then echo "reject: $d is a symlink — remove it before applying" >&2; return 1; fi
    [ -e "$d" ] || continue
# the old duplicate -L block lived here
# unreachable behind the gate above; removed as dead code.
    u=$(stat -c '%u' "$d" 2>/dev/null)
    if [ "$u" != "0" ]; then
      echo "reject: $d is not root-owned (uid=$u) — fix ownership before applying" >&2
      return 1
    fi
# the gate used ${m: -2} (bash) in
# fan/gpu which are #!/bin/sh dash -> "Bad substitution" killed EVERY
# fan preset/set/reset (exit 2). find -perm tests the actual write
# bits directly; shell-independent and cannot misread a mode string.
    if find "$d" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$d"; then
      m=$(stat -c '%a' "$d" 2>/dev/null)
      echo "reject: $d mode $m is group/world-writable — chmod go-w $d before applying" >&2
      return 1
    fi
  done
  return 0
}

valid_curve() {
  case "$1" in linear|exponential|logarithmic) return 0 ;; *) return 1 ;; esac
}

write_conf() {
# args: low1 high1 curve1 full1 low2 high2 curve2 full2
  helper_apply_lock fan || exit 5
# the fan helper was the one writer pair without the
# project symlink discipline on its target, and cp -a re-clobbered the
# pristine backup on every apply (TLP class).
  if [ -L "$CONF" ]; then
    echo "REFUSED: $CONF is a symlink" >&2
    return 4
  fi
# the bak -L check used to sit INSIDE the
# `[ ! -e bak ]` gate — a live symlink passes -e (it follows), so the
# gate closed, the guard never ran, and the pristine backup was silently
# skipped. Guard BEFORE the gate, exactly like the gpu helper's fix.
  if [ -L "$CONF.t2center-bak" ]; then
    echo "REFUSED: $CONF.t2center-bak is a symlink — remove it before applying" >&2
    return 4
  fi
  if [ -f "$CONF" ] && [ ! -e "$CONF.t2center-bak" ]; then
    cp -a "$CONF" "$CONF.t2center-bak"
  fi
# [ -L "$CONF" ] + cat > in place still leaves a plant
# window between guard and write. Write to a random-name mktemp atomic
# O_EXCL and rename — same discipline as every other writer here.
  FTMP=$(mktemp "$CONF.t2c.XXXXXX") || { echo "temp create failed" >&2; return 4; }
  cat > "$FTMP" <<EOF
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
  chmod 644 "$FTMP" && mv -f "$FTMP" "$CONF" || { rm -f "$FTMP"; echo "write failed" >&2; return 4; }
# under set -e a failed restart used to abort AFTER the
# new config was already written — the caller saw a bare exit and the
# fan ran with an unverified profile. Restore the previous file on
# restart failure so the reported failure matches the actual state.
  if ! ( 9<&-; systemctl restart t2fanrd.service ); then
    if [ -f "$CONF.t2center-bak" ] && [ ! -L "$CONF.t2center-bak" ]; then
# the restore source got the same no-symlink guard
# the guard and cp were decoupled — cp -a COPIES a link
# planted in between (as a link) onto $CONF. Single O_NOFOLLOW read into
# a temp, atomic rename: a swapped link dies with ELOOP, never lands.
      RTMP_OK=0
      if ! RTMP=$(mktemp "$CONF.t2c.restore.XXXXXX"); then
        echo "error: restore temp create failed — config stays as written" >&2
      elif ! python3 -I -c "
import os,sys,stat
src,dst = sys.argv[1], sys.argv[2]
fd = os.open(src, os.O_RDONLY | os.O_NOFOLLOW)
if not stat.S_ISREG(os.fstat(fd).st_mode): sys.exit(3)
data = b''
while True:
    # os.read() may return fewer bytes than requested; the old single
    # read truncated the rollback source and wrote a partial config as
    # root. Loop until EOF, with the cap checked after every chunk so a
    # grown stream is refused, never installed.
    chunk = os.read(fd, 262145 - len(data))
    if not chunk: break
    data += chunk
    if len(data) > 262144: sys.exit(4)
os.close(fd)
with os.fdopen(os.open(dst, os.O_WRONLY | os.O_TRUNC | os.O_NOFOLLOW), 'wb') as f:
    f.write(data)
" "$CONF.t2center-bak" "$RTMP"; then
        rm -f "$RTMP"
        echo "error: restore refused (symlink swapped in at backup name) — config stays as written" >&2
      elif chmod 644 "$RTMP" && mv -f "$RTMP" "$CONF"; then
        RTMP_OK=1
      else
        rm -f "$RTMP"
        echo "error: restore rename failed — config stays as written" >&2
      fi
      ( 9<&-; systemctl restart t2fanrd.service ) || true
      RT_OK=1
      unit_active t2fanrd.service || RT_OK=0
# $CONF.t2center-bak is FIRST-TOUCH never
# refreshed, so this restores the PRISTINE pre-t2center config, not
# the last working profile — say exactly that.
# this echo ran UNCONDITIONALLY — the restore
# branches above can all fail ("config stays as written") yet the
# message still claimed the pristine backup was restored. Report the
# actual on-disk AND daemon outcome, not the intended one:
# the restart above was retried AFTER the restore and its active state
# read back, so "restored" never masks a daemon that stayed down.
      if [ "$RTMP_OK" = 1 ] && [ "$RT_OK" = 1 ]; then
        echo "note: t2fanrd restart failed with the new profile — pristine (first-touch) backup restored, daemon active again; earlier applied profiles are gone from the config" >&2
      elif [ "$RTMP_OK" = 1 ]; then
        echo "error: pristine (first-touch) backup restored BUT t2fanrd still not active — fan control is at kernel defaults, investigate" >&2
      else
        if [ "$RT_OK" = 1 ]; then
          echo "error: restore incomplete — config left as written, t2fanrd active again with that unverified profile, investigate" >&2
        else
          echo "error: t2fanrd restart failed AND restore incomplete — config left as written, investigate" >&2
        fi
      fi
    elif [ ! -f "$CONF.t2center-bak" ]; then
# first-ever apply has no backup — then the honest
# rollback is removing OUR config entirely (t2fand defaults return).
      rm -f "$CONF"
      ( 9<&-; systemctl restart t2fanrd.service ) || true
      echo "error: t2fanrd restart failed — config removed, defaults active" >&2
    else
      echo "error: t2fanrd restart failed AND backup unusable — config left as-is, investigate" >&2
    fi
    return 1
  fi
  echo "APPLIED"
}

case "$CMD" in
  status)
# every other verb gates the dir invariant, but the
# status read opened $CONF with O_NOFOLLOW alone — the parent dir
# etc was never checked, so a world-writable /etc with a planted
# chain still streamed its content into the GUI. Same rc=3 refusal as
# the write verbs (/etc non-root-owned is system breakage anyway).
    dirs_root_owned || exit 3
# plain cat follows a planted symlink at $CONF and
# streams any root-readable file into the GUI — same guard as the
# backlight/touchbar status verbs.
# [ -L ] test then cat re-resolves the path — a symlink
# planted between test and open still leaks. One open, O_NOFOLLOW
# ELOOP = the planted-link refusal, same rc=4 contract as before.
# path via argv, never
# interpolated into the -c payload.: cap parity with the
# set verbs — over-262144 streams nothing, reports honestly on stderr.
    python3 -I -c "
import os,stat,sys
try:
    fd=os.open(sys.argv[1],os.O_RDONLY|os.O_NOFOLLOW)
    if not stat.S_ISREG(os.fstat(fd).st_mode): sys.exit(4)
    # loop the read: a single os.read can return short, which read as a
    # truncated profile in the GUI. Cap parity kept per chunk.
    d=b''
    while True:
        c=os.read(fd,262145-len(d))
        if not c: break
        d+=c
        if len(d)>262144:
            print('[config over 262144 bytes — refusing to stream]',file=sys.stderr); sys.exit(5)
    os.close(fd)
    sys.stdout.buffer.write(d)
except OSError as e:
    if e.errno==40: print('[symlink %s — fix before reading]' % sys.argv[1],file=sys.stderr); sys.exit(4)
# EACCES/other errno
# claimed '[missing]' — an unreadable profile reads as absent in the
# status output. Absent stays on stdout, unreadable on stderr.
    if e.errno==2: print('[missing %s]' % sys.argv[1])
    else: print('[unreadable %s (errno %d) — fix perms before reading]' % (sys.argv[1], e.errno), file=sys.stderr); sys.exit(6)
" "$CONF" || exit $?
    echo "t2fanrd=$(systemctl is-active --quiet t2fanrd && echo active || echo inactive)"
    exit 0
    ;;
  preset)
    dirs_root_owned || exit 3
    case "${2:-}" in
      quiet)    write_conf 70 95 logarithmic false 70 95 logarithmic false ;;
      standard) write_conf 65 85 logarithmic false 65 85 logarithmic false ;;
      full)     write_conf 50 70 linear true    50 70 linear true ;;
      *) echo "usage: $0 preset <quiet|standard|full>" >&2; exit 2 ;;
    esac
    exit 0
    ;;
  reset)
# dirs_root_owned must gate EVERY writer against /etc/fancon,
# including reset: backup copy and temp rename against a
# potentially compromised directory must never run.
    dirs_root_owned || exit 3
# t2fanrd factory defaults (src/config.rs Default): 55/75 linear false
    write_conf 55 75 linear false 55 75 linear false
    echo "RESET factory defaults (55/75 linear)"
    exit 0
    ;;
  set)
    dirs_root_owned || exit 3
    [ $# -eq 9 ] || { echo "usage: $0 set low1 high1 curve1 full1 low2 high2 curve2 full2" >&2; exit 2; }
    for n in "$4" "$8"; do valid_curve "$n" || { echo "bad curve: $n" >&2; exit 2; }; done
    for n in "$5" "$9"; do [ "$n" = true ] || [ "$n" = false ] || { echo "bad bool: $n" >&2; exit 2; }; done
    for n in "$2" "$3" "$6" "$7"; do
      case "$n" in ''|*[!0-9]*) echo "bad number: $n" >&2; exit 2 ;; esac
    done
# digits alone let nonsense through low>high, 9000 degC
# > t2fand mis-throttles the fans of a hot machine. sane bounds and
# low<high ordering, mirroring the strict input discipline everywhere.
# the whitelist accepts "080"; test(1) reads it
# decimal but $((080)) is an ILLEGAL OCTAL in dash/bash -> the set verb
# died with rc=2 and no message, and the raw string would have been
# written into the config anyway. Canonise decimal-only BEFORE any
# arithmetic and before write_conf (sed, no arithmetic; "0000" -> "0").
    canon() {
      case "$1" in 0|[1-9]*) printf %s "$1" ;; ?*) printf %s "$1" | sed -E 's/^0+([0-9])/\1/; s/^0+$/0/' ;; esac
    }
    lo1=$(canon "$2"); hi1=$(canon "$3"); lo2=$(canon "$6"); hi2=$(canon "$7")
    for pair in "$lo1:$hi1" "$lo2:$hi2"; do
      lo=${pair%%:*}; hi=${pair##*:}
# only an upper bound let nonsense like low=0/hi=1 through
# sane operating band for the T2 sensors plus a minimum low->high span.
      [ "$lo" -ge 20 ] && [ "$lo" -le 150 ] && [ "$hi" -ge 20 ] && [ "$hi" -le 150 ] || { echo "temp out of range (20-150 C): $lo/$hi" >&2; exit 2; }
      [ "$lo" -lt "$hi" ] || { echo "low_temp must be < high_temp: $lo/$hi" >&2; exit 2; }
      [ $((hi - lo)) -ge 5 ] || { echo "high_temp must be at least 5 C above low_temp: $lo/$hi" >&2; exit 2; }
    done
    write_conf "$lo1" "$hi1" "$4" "$5" "$lo2" "$hi2" "$8" "$9"
    exit 0
    ;;
  *)
    echo "usage: $0 <status|preset|set> ..." >&2
    exit 2
    ;;
esac
