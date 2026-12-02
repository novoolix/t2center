#!/bin/bash
# T2 Center — keyboard/touchbar auto-dim helper. Run via pkexec.
# status: service state + current config.json (or defaults)
# set <src.json>: install config.json (private 0600 tmp streamed by the app)
# enable+restart t2center-backlightd
# stop: disable+stop the daemon, reset kernel autodim to defaults
set -u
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
CONF=/etc/t2center/backlight.json
SVC=t2center-backlightd

# every owner/symlink guard in this file assumes the config
# dirs are root-owned 0755. install.sh and the helpers set that, but
# nothing ever VERIFIED it — a package mishap or hand chmod would silently
# collapse the whole chain at once. Refuse loudly instead.
# one shared apply lock for every route (daemon, pkexec, manual root):
# the daemon's per-command mutex only serialises daemon requests, so a
# parallel pkexec/manual apply would interleave on the config file and
# the service restarts this verb drives. status reads stay lock-free.
# the apply lock is not optional: without the library every verb of
# this helper runs UNLOCKED and reopens the cross-route race the lock
# closes. This helper has no 'set -e', so a missing '.' would fail
# silently — fail closed and loud with the lock's own refusal code.
LOCK_LIB="$(dirname "$0")/t2center-apply-lock.sh"
[ -r "$LOCK_LIB" ] || { echo "fatal: apply-lock library $LOCK_LIB is missing or unreadable — refusing to apply unlocked" >&2; exit 5; }
. "$LOCK_LIB"

dirs_root_owned() {
# uid==0 alone was NOT enough — a root-owned dir set to
# 0777/0766 by accident (package bug, hand chmod) still lets any local
# user pre-plant symlinks at predictable PID-based temp names and
# hollow out every O_EXCL/O_NOFOLLOW guard downstream. Root-owned AND
# not group/world-writable is the load-bearing invariant.
  local d u m
# a foreign/writable /var/lib/t2center let root
# chmod+flock the tiny-dfr writer lock there (stop does exec 8>).
# the unconditional entry also
# broke READ-only verbs (status etc.) on legacy machines with odd /var/lib
# perms — the lock dir is now guarded exactly where its lock is opened
# dir_lock_ok below, called before every exec 8>, not everywhere.
  for d in /etc /etc/t2center /etc/tiny-dfr; do
# a DEAD symlink fails -e (it follows) so the -L gate
# below never saw it — the dir slipped through the invariant. Catch
# every symlink BEFORE the existence skip.
    if [ -L "$d" ]; then echo "reject: $d is a symlink — remove it before applying" >&2; return 1; fi
    [ -e "$d" ] || continue
# the old duplicate -L block lived here
# unreachable behind the gate above; removed as dead code.
    u=$(stat -c '%u' "$d" 2>/dev/null)
    if [ "$u" != "0" ]; then
      echo "reject: $d is not root-owned (uid=$u) — fix ownership (chown root:root $d) before applying" >&2
      return 1
    fi
# the old *2|*3|*6|*7 case
# matched only the LAST octal digit — a group-writable 775/757 slipped
# through. Check the group AND world digits explicitly owner bits like
# 711 stay legal.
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

# same invariants as dirs_root_owned but scoped to the verbs that
# actually open /var/lib/t2center/tinydfr.lock (stop). Read verbs stay
# available on machines with legacy perms there; a repair hint is printed.
dir_lock_ok() {
# the leaf alone was not enough — a writable/symlinked
# var or /var/lib re-opens the same plant path one level up. Walk the
# chain like dirs_root_owned does the leaf [ -e ] skip stays: creating
# var/lib/t2center is the verb's own business.
  local d u m
  for d in /var /var/lib; do
    if [ -L "$d" ]; then echo "reject: $d is a symlink — remove it before applying" >&2; return 1; fi
    [ -e "$d" ] || continue
    u=$(stat -c '%u' "$d" 2>/dev/null)
    if [ "$u" != "0" ]; then
      echo "reject: $d is not root-owned (uid=$u) — fix ownership (chown root:root $d) before applying" >&2
      return 1
    fi
    if find "$d" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$d"; then
      m=$(stat -c '%a' "$d" 2>/dev/null)
      echo "reject: $d mode $m is group/world-writable — chmod go-w $d before applying" >&2
      return 1
    fi
  done
  d=/var/lib/t2center
  if [ -L "$d" ]; then echo "reject: $d is a symlink — remove it before applying" >&2; return 1; fi
  [ -e "$d" ] || return 0
  u=$(stat -c '%u' "$d" 2>/dev/null)
  if [ "$u" != "0" ]; then
    echo "reject: $d is not root-owned (uid=$u) — fix ownership (chown root:root $d) before applying" >&2
    return 1
  fi
  if find "$d" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$d"; then
    m=$(stat -c '%a' "$d" 2>/dev/null)
    echo "reject: $d mode $m is group/world-writable — chmod go-w $d before applying" >&2
    return 1
  fi
  return 0
}

# config_schema_ok must
# accept EXACTLY the profile set that `set`'s JSONCHK accepts and the daemon's
# serde can parse. The old 3-field gate let start/restart/repair report
# "STARTED service=active" while the daemon sat in the boot wait-loop forever
# link_kbd:"yes" or dim_after:999999 pass serde-shape but not serde.
# KEEP IN SYNC with the JSONCHK block below types for optional fields only
# when present: the daemon fills serde defaults for missing ones.
path_no_symlink() {
# `-L "$CONF"` sees only the LAST component. O_NOFOLLOW refuses exactly
# that one, so a symlink anywhere ABOVE it (/etc/t2center -> /attacker)
# is followed happily and the tamper guard reports a clean config read
# from an attacker-chosen file. Walk the whole chain — every component,
# leaf to root. Write verbs get this through dirs_root_owned; this
# exists for the read-only verbs, which deliberately skip the ownership
# checks (legacy machines with odd /var perms must still read status).
  local p=$1
  while [ -n "$p" ] && [ "$p" != "/" ]; do
    if [ -L "$p" ]; then echo "reject: $p is a symlink in the path of $1" >&2; return 1; fi
    p=${p%/*}
  done
  return 0
}

config_schema_ok() {
  python3 -I -c '
import json,sys,os,errno,stat as _stat
try:
# the last two plain opens on the root config — every other
# root-side read here uses O_NOFOLLOW; keep the invariant the
# O_NOFOLLOW discipline is what makes the root-owned dir load-bearing.
# dirs_root_owned is load-bearing for the WRITE
# verbs; the daemon read_config_text refuses a foreign-owned or
# group/world-writable /etc/t2center — this read path must apply the
# same invariant or a planted regular config shows config_ok=1 while
# the daemon fails closed on it.
    try:
# realpath
# FOLLOWED a symlinked /etc/t2center and blessed its target
# asymmetric with the -L refusals everywhere else. lstat the dir
# itself: a symlink AT the dir name is a hard reject.
        _pd = os.lstat(os.path.dirname(sys.argv[1]))
        if _stat.S_ISLNK(_pd.st_mode) or _pd.st_uid != 0 or (_pd.st_mode & 0o022):
            sys.exit(1)
    except OSError:
        sys.exit(1)
    _fd = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    if not _stat.S_ISREG(os.fstat(_fd).st_mode):
        sys.exit(1)
    with os.fdopen(_fd, "rb") as _f:
        raw = _f.read(262145)
    if len(raw) > 262144: # parity with daemon CONFIG_MAX_BYTES
        sys.exit(1)
# exit 1 = proven content-invalid, exit 2 = the gate could not read the
# file (EACCES, transient IO). repair uses the split: a profile nobody
# could READ must not trigger the permanent disable+opt-out that only a
# proven schema defect earns.
    cfg=json.loads(raw)
except OSError as _e:
# ELOOP (O_NOFOLLOW refusal at the config itself) is PROVEN tampering
# with a file at the config path — same class as a schema defect, not
# transient IO. It must keep the fail-closed repair response (disable +
# opt-out marker); only EACCES/ENOENT/IO stay exit 2 (untestable).
    sys.exit(1 if _e.errno==errno.ELOOP else 2)
except Exception:
    sys.exit(1)
if not isinstance(cfg,dict):
    sys.exit(1)
for side in ("ac","battery"):
    p=cfg.get(side)
    if not isinstance(p,dict):
        sys.exit(1)
    for k in ("dim_after","kbd_max","tb_max"):
        v=p.get(k)
        if isinstance(v,bool) or not isinstance(v,int) or v<0:
            sys.exit(1)
# the daemon migrates pre-0.7.4 files valid ints
# the two bools simply ABSENT via migrate_legacy_profile; this gate used
# to reject exactly that shape, so Start/Restart refused a self-healing
# install and Repair STOPPED a working daemon. Same one-shot migration.
# parity: heal with the FACTORY values link_kbd true
# als false, exactly like migrate_legacy_profile in the daemon. The
# values only feed validation here, but a drifting copy is how the
# three gates diverged before. NO apostrophes in here
# this whole block lives inside a single-quoted shell string.
    for k, heal in (("link_kbd", True), ("als", False)):
        if k not in p and all(isinstance(p.get(x), int) and not isinstance(p.get(x), bool) and p.get(x) >= 0 for x in ("dim_after","kbd_max","tb_max")):
            p[k] = heal
    for k in ("link_kbd","als"):
        if not isinstance(p.get(k),bool):
            sys.exit(1)
    for k in ("dim_after","kbd_max","tb_max","disp_cap","disp_floor",
              "night_cap","night_from","night_to","als_dark","als_mid","als_full"):
        v=p.get(k,0)
        if isinstance(v,bool) or not isinstance(v,int) or v<0:
            sys.exit(1)
    for k in ("link_kbd","als","screen_off_blanks","als_display"):
        if k not in p:
            continue # a FRESH install never shows
# red (config_ok defaults on absent conf), but config_schema_ok
# also gates repair/status for PRE-0.7.4 files whose four bools
# are simply absent — the daemon migrates those in, so the gate
# must not call them broken. Only a PRESENT non-bool is a defect.
        if not isinstance(p[k],bool):
            sys.exit(1)
# backlight-apply:51-52: als_* were the only ints without the
# daemon clamp 1_000_000 ceiling — a gate-passing curve silently
# diverged from what the daemon applies. Gate == clamp, both directions.
    for k,hi in (("kbd_max",100),("tb_max",255),("dim_after",3600),
                 ("disp_cap",100),("disp_floor",50),("night_cap",100),
                 ("night_from",23),("night_to",23),
                 ("als_dark",1000000),("als_mid",1000000),("als_full",1000000)):
        if p.get(k,0)>hi:
            sys.exit(1)
    if p.get("disp_cap",100)<20:
        sys.exit(1)
# the set gate (JSONCHK) rejects a
# dead night window (night_cap>0 && from==to) — this gate
# start/restart/repair/status silently blessed hand-edited ones, so
# config_ok=1 lied for a profile whose night rule can never fire.
    if p.get("night_cap",0)>0 and p.get("night_from",0)==p.get("night_to",0):
        sys.exit(1)
sys.exit(0)
' "$1" 2>/dev/null
}

# hand back a parked LED to the CONFIGURED profile level
# kbd_max % of max for the keyboard, tb_max clamped to max for the bar
# never the raw hardware max. $1 = sysfs node; fails if config unreadable.
profile_level() {
  python3 -I -c '
import json,sys,os,stat as _stat
node=sys.argv[1]
try:
    mx=int(open(node+"/max_brightness").read().strip())
# max_brightness=0 means the driver is mid-init or failed: no configured
# percentage of it is computable, and writing 0 over an unknown parked
# level would be a blind blast. Fail closed here — the caller only
# writes when this returns a number, so the hand-back is skipped and
# the node keeps its current (visible, recoverable) level.
    if mx<=0: sys.exit(1)
# THIS config read drives a root-level brightness write at
# stop — plain open followed symlinks. O_NOFOLLOW + regular check.
    _fd = os.open("/etc/t2center/backlight.json", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    if not _stat.S_ISREG(os.fstat(_fd).st_mode):
        sys.exit(1)
    with os.fdopen(_fd, "rb") as _f:
        raw = _f.read(262145)
    if len(raw)>262144: sys.exit(1) # daemon cap parity
    cfg=json.loads(raw)
# pick the profile that was ACTUALLY live, same
# source lookup as the daemon (macsmc-ac first, then any online node).
    side="ac"
    ps="/sys/class/power_supply"
    def online(p):
        try:
            return open(p).read().strip() != "0"
        except OSError:
            return None
    det=None
    if os.path.exists(ps+"/macsmc-ac/online"):
        det=online(ps+"/macsmc-ac/online")
    else:
# mirror the daemon ac_source_fresh exactly word-boundary
# ac/adapter/charger or -ac suffix, battery nodes EXCLUDED. The old
# first-online-in-sorted-order fallback could read a macsmc-battery
# online=0 as "AC" on machines without macsmc-ac and hand back the
# brighter profile at stop.
        try:
            for d in sorted(os.listdir(ps)):
                low=d.lower()
                words=[w for w in low.replace("-"," ").replace("_"," ").split() if w]
                acish=(any(w in ("ac","adapter","charger") for w in words) or low.endswith("-ac")) and "battery" not in low
                if not acish:
                    continue
                v=online(os.path.join(ps,d,"online"))
                if v is not None:
                    det=v
                    break
        except OSError:
            pass
# det=None (no power node enumerable) must NOT fall
# back to the AC profile — daemon treats unknown as not-AC too. The
# battery profile is the darker, safer hand-back either way.
    if det is not True:
        side="battery"
    p=cfg[side]
# missing keys used to default to 100 % / raw mx
# a truncated config blasted raw hardware max on hand-back. Safe
# defaults and the same ceilings daemon clamp enforces.
    if "kbd_backlight" in node:
        lv=min(int(p.get("kbd_max",50)),100)*mx//100
    else:
        lv=min(int(p.get("tb_max",128)),255,mx)
    sys.stdout.write(str(max(lv,0)))
except Exception:
    sys.exit(1)
' "$1" 2>/dev/null
}

case "${1:-}" in
  status)
    echo "service=$(systemctl is-active $SVC 2>/dev/null)"
    echo "enabled=$(systemctl is-enabled $SVC 2>/dev/null)"
# a schema- profile parks the daemon in the
# boot wait-loop while the unit stays "active" — the GUI showed a healthy
# switch for a daemon doing NOTHING. Surface the schema verdict; the
# lighting page turns it into a visible warning + Repair hint.
    if [ ! -f "$CONF" ]; then
      : # absent -> config_ok=0 below is the legit bootstrap state; GUI excludes it via config_absent
    elif { config_schema_ok "$CONF" 2>/dev/null; SC=$?; }; [ "$SC" = 0 ]; then
      echo "config_ok=1"
    else
      echo "config_ok=0"
# python3 missing (127) or an untestable file (2) must not read as
# "proven schema defect": same fail-closed pill, but the GUI shows the
# honest cause instead of accusing the profile of corruption.
      if [ "$SC" = 2 ] || [ "$SC" = 127 ]; then
        echo "config_untestable=1"
      fi
    fi
# do not hardcode iio:device0 — hwprobe finds the ALS
# attribute; mirror that here so non-device0 models show real values
    ALSV=""
# hwprobe identifies the ALS by device NAME; probing
# blindly by attribute lets helper and app disagree about WHICH iio
# device is the light sensor on multi-sensor kernels. Name first
# any-illuminance-channel as fallback.
    for d in /sys/bus/iio/devices/iio:device*; do
      NM=$(cat "$d/name" 2>/dev/null)
      case "$NM" in als|als-*|*light*) [ -f "$d/in_illuminance_raw" ] && { ALSV=$(cat "$d/in_illuminance_raw" 2>/dev/null); break; } ;; esac
    done
    if [ -z "$ALSV" ]; then
      for d in /sys/bus/iio/devices/iio:device*; do
        if [ -f "$d/in_illuminance_raw" ]; then ALSV=$(cat "$d/in_illuminance_raw" 2>/dev/null); break; fi
      done
    fi
    echo "als=$ALSV"
    echo "kbd=$(cat /sys/class/leds/:white:kbd_backlight/brightness 2>/dev/null)"
    echo "kbd_max=$(cat /sys/class/leds/:white:kbd_backlight/max_brightness 2>/dev/null)"
    echo "tb_autodim=$(cat /sys/module/hid_appletb_kbd/parameters/autodim 2>/dev/null)"
    echo "tb_dim_timeout=$(cat /sys/module/hid_appletb_kbd/parameters/dim_timeout 2>/dev/null)"
    echo "tb_idle_timeout=$(cat /sys/module/hid_appletb_kbd/parameters/idle_timeout 2>/dev/null)"
# distinguish 'config absent' (bootstrap OK) from 'read/parse
# failed' (data-loss hazard) — the app gates Apply only on the latter
# f follows a symlink, python O_NOFOLLOW refuses it
# the verb used to emit config_present=1 AND config_unreadable=1 in one
# run. Report the symlink coherently (GUI treats it as unreadable).
    if [ -L "$CONF" ] || ! path_no_symlink "$CONF"; then
      echo "config_symlink=1"
    elif [ -f "$CONF" ]; then
# python3 ABSENT is not unreadable: without the fd-reading validator we
# cannot examine the file at all. The old bare `|| echo
# config_unreadable=1` then emitted config_present=1 AND
# config_unreadable=1 together — the GUI read that as a corrupt profile
# for a file it never examined. Untestable gets its own marker; the GUI
# must treat it as neither healthy nor proven-corrupt (Apply stays
# blocked, Repair does not disable).
      if ! command -v python3 >/dev/null 2>&1; then
        echo "config_untestable=1"
      else
# bound the dump — sysfs nodes cap themselves, $CONF is
# the only unbounded file in this verb; never stream an oversized
# root-owned file into the GUI.
# #2/#2/: stat-then-cat was the last
# TOCTOU pair in this file size validated on one inode, bytes streamed
# from another and plain cat followed a planted symlink. One python
# open(O_NOFOLLOW)+S_ISREG+size-cap read is now the single source
# same fd discipline as config_schema_ok and the set verb, and the
# size check happens on the bytes we actually emit.
      python3 -I -c '
import json,os,stat,sys
# One fd chain, no check-then-use: open the DIRECTORY first with
# O_DIRECTORY|O_NOFOLLOW and validate the properties of THAT fd, then
# resolve the config through the same fd with openat(). A later swap of
# /etc/t2center cannot repoint the read, because the kernel already
# pinned the directory for us - the parent-chain guarantee the shell
# path_no_symlink walk can only promise at check time.
def _unreadable():
    print("config_unreadable=1"); sys.exit(0)
dfd=None
try:
    dfd=os.open("/etc/t2center",os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW)
    _pd=os.fstat(dfd)
    if not stat.S_ISDIR(_pd.st_mode) or _pd.st_uid!=0 or (_pd.st_mode & 0o022):
        _unreadable()
    fd=os.open("backlight.json",os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK,dir_fd=dfd)
    try:
        _pf=os.fstat(fd)
        if not stat.S_ISREG(_pf.st_mode): _unreadable()
# the config FILE gets the same owner/mode invariant as its directory:
# a 644 root file is normal, a world-writable or foreign-owned one is
# tamper evidence and the dump must not bless it as a readable profile.
        if _pf.st_uid!=0 or (_pf.st_mode & 0o022): _unreadable()
# the 262144 parity check below was
# dead because the read stayed capped at 65537 — a valid 64-256 KiB
# profile was truncated, failed json.loads and reported bogus
# config_invalid. Read cap+1 so the parity check can actually fire.
# read from the fd directly, never via fdopen: fdopen takes ownership
# and closes on exit, and a second close in a finally then risks
# closing a recycled descriptor number belonging to something else.
# One owner (this finally), one close.
        raw=b""
        while len(raw)<=262144:
            # ask for exactly cap+1 minus what we hold: never read more
            # than one byte past the parity threshold.
            _c=os.read(fd,262145-len(raw))
            if not _c: break
            raw+=_c
    finally:
        os.close(fd)
except OSError:
# absent/unreadable stays distinguishable from parse failure
# emit the marker and an empty body, never a bogus size verdict
    _unreadable()
finally:
    if dfd is not None:
        try: os.close(dfd)
        except OSError: pass
print("config_present=1")
if len(raw)>262144: # daemon cap parity
    print("config_too_large=%d"%len(raw)); sys.exit(0)
try:
    json.loads(raw)
except Exception:
# the GUI parses the body; an invalid dump must not be streamed as if it
# were a profile (matches the config_ok=0 marker above)
    print("config_invalid=1"); sys.exit(0)
print("---config---")
sys.stdout.write(raw.decode("utf-8","replace"))
' || echo "config_unreadable=1"
      fi
    else
      echo "config_absent=1"
    fi
    ;;
  set)
    helper_apply_lock lighting || exit 5
    dirs_root_owned || exit 3
    SRC=${2:-}
# defence in depth: the app streams its config through a world-writable
# dir, so root must distrust the path: fixed shape, no symlink, owned
# the authorising user. pkexec exports PKEXEC_UID (NOT SUDO_UID); sudo
# exports SUDO_UID. Refuse if neither is present.
    case "$SRC" in
      /tmp/t2center-backlight-[-0-9]*.json) ;;
      *) echo "reject: unexpected source path" >&2; exit 2 ;;
    esac
# bash case '*' matches '/', so re-check the basename alone
    case "$(basename -- "$SRC")" in
      t2center-backlight-[-0-9]*.json) ;;
      *) echo "reject: path traversal in source name" >&2; exit 2 ;;
    esac
    [ "$SRC" = "/tmp/$(basename -- "$SRC")" ] || { echo "reject: not a flat /tmp path" >&2; exit 2; }
    [ -f "$SRC" ] || { echo "source json missing" >&2; exit 2; }
    [ -L "$SRC" ] && { echo "reject: symlink" >&2; exit 2; }
    UID_OK=${PKEXEC_UID:-${SUDO_UID:-}}
    [ -n "$UID_OK" ] || { echo "reject: no invoking uid available" >&2; exit 2; }
    [ "$(stat -c %u "$SRC")" = "$UID_OK" ] || { echo "reject: wrong owner" >&2; exit 2; }
# fd-based install: open the inode ONCE, then run
# every check (path, owner, JSON) and the copy against /proc/self/fd
# nothing re-resolves the path after the open no check-vs-copy gap, and
# the validated bytes are exactly the installed bytes. JSON via argv.
# minor: open on an attacker-held FIFO BLOCKS forever in
# pkexec (the -p check ran after the open). '<>' never blocks on FIFOs
# and the -p rejection below still refuses them.
# switched this to 9< and REINTRODUCED the FIFO
# hang — a read-only open blocks forever when the (authorising user's own)
# staged file is a FIFO. '9<>' (O_RDWR) never blocks on FIFOs; keep it and
# reject FIFOs up front instead. the fd/9 dance below was
# replaced by an O_CREAT-free python open — see the note there.
    [ -p "$SRC" ] && { echo "reject: source is a FIFO" >&2; exit 2; }
# the bash redirect
# `exec 9<>"$SRC"` opens with O_RDWR|O_CREAT, and Ubuntu 24.04 ships
# fs.protected_regular=2: O_CREAT on a FOREIGN-owned file in sticky
# world-writable /tmp is denied even for root (no capability bypass).
# Every GUI `set` died right there with "Permission denied". The open
# moved into the validator below: os.open WITHOUT O_CREAT and with
# O_NONBLOCK (an attacker-swapped FIFO still cannot hang pkexec), then
# regular/owner/size checks on the opened fd itself — the identical
# "check the opened inode, never re-resolve" chain, minus the open
# flag the shell redirection forced on since.
# `install` RE-RESOLVES the path, so the
# owner could rewrite the inode between validation and copy — the
# "validated bytes == installed bytes" claim was false. One python
# process now reads the fd once, validates the bytes and writes EXACTLY
# those (O_NOFOLLOW on a fresh 0600 tmp the attacker cannot pre-plant).
# plain install -d inherits the pkexec umask — a
# permissive umask made the fresh dir group/world-writable, the exact
# invariant dirs_root_owned guards it had already run, and its
# [ -e ] skip never verified a not-yet-existing dir. Explicit mode.
    install -d -m 755 /etc/t2center
    BTMP="$CONF.$$.t2center.tmp"
    python3 -I - "$BTMP" "$SRC" "$UID_OK" <<'JSONCHK' || { rm -f "$BTMP"; echo "invalid json" >&2; exit 2; }
import json, os, stat, sys, time
tmp, src, uid = sys.argv[1], sys.argv[2], int(sys.argv[3])
# single open of the source (O_NOFOLLOW, NO O_CREAT, O_NONBLOCK)
# every security check runs on the fd we actually read .
try:
    fd = os.open(src, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
except OSError as e:
    sys.stderr.write("open: %s\n" % e)
    sys.exit(2)
try:
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode):
        sys.stderr.write("open: not a regular file\n")
        sys.exit(2)
    if st.st_uid != uid:
        sys.stderr.write("open: wrong owner\n")
        sys.exit(2)
# size capped HERE on the fd, so validated bytes ==
# installed bytes — a grown-after-stat file can never be installed.
    data = b""
    while True:
# with the 65537 request
# budget, os.read(fd, 0) at len==65537 returned EOF and silently
# truncated valid 64-256 KiB configs before the JSON gate. The
# budget must be cap+1 to match the 262144 check below.
        chunk = os.read(fd, 262145 - len(data))
        if not chunk:
            break
        data += chunk
        if len(data) > 262144: # daemon cap parity
            sys.stderr.write("open: source too large\n")
            sys.exit(2)
finally:
    os.close(fd)
cfg = json.loads(data)
# syntax alone is not a gate — a valid-JSON but semantically
# broken profile becomes the live fallback config the root daemon hot-reloads
# under Restart=always. Mirror the daemon's serde shape required fields
# bools are bools and clamp ceilings BEFORE install, not after damage.
def bad(msg):
    sys.stderr.write("schema: " + msg + "\n")
    sys.exit(2)
if not isinstance(cfg, dict):
    bad("top level must be an object")
for side in ("ac", "battery"):
    p = cfg.get(side)
    if not isinstance(p, dict):
        bad(side + " profile object missing")
# STRICTER than config_schema_ok ON PURPOSE — this payload is
# produced by own GUI (which migrates legacy files on read), so a
# missing bool here means a broken writer: fail loud. config_schema_ok
# gates files already ON DISK (upgrade path) and heals absent bools.
# link_kbd/als have NO serde default in backlightd::Profile
# missing them parses as Ok in this gate but fails the daemon's serde and
# parks it in the boot wait-loop behind an "active" unit. Required here.
    for k in ("dim_after", "kbd_max", "tb_max", "link_kbd", "als"):
        if k not in p:
            bad(side + "." + k + " required (daemon has no default)")
    for k in ("dim_after", "kbd_max", "tb_max", "disp_cap", "disp_floor",
              "night_cap", "night_from", "night_to", "als_dark", "als_mid", "als_full"):
        v = p.get(k, 0)
        if isinstance(v, bool) or not isinstance(v, int) or v < 0:
            bad(side + "." + k + " must be a non-negative integer")
    for k in ("link_kbd", "als", "screen_off_blanks", "als_display"):
        if not isinstance(p.get(k, False), bool):
            bad(side + "." + k + " must be a boolean")
# same 1M als ceilings as config_schema_ok and daemon clamp
    for k, hi in (("kbd_max", 100), ("tb_max", 255), ("dim_after", 3600),
                  ("disp_cap", 100), ("disp_floor", 50), ("night_cap", 100),
                  ("night_from", 23), ("night_to", 23),
                  ("als_dark", 1000000), ("als_mid", 1000000), ("als_full", 1000000)):
        if p.get(k, 0) > hi:
            bad(side + "." + k + "=" + str(p.get(k)) + " above " + str(hi))
    if p.get("disp_cap", 100) < 20:
        bad("disp_cap below 20")
# the UI warns but apply installed it anyway
# the daemon reads from==to as "no window" (policy). cap>0 with a
# dead window is nonsense -> reject at apply. Legacy saved configs stay
# readable (config_schema_ok deliberately untouched).
    if p.get("night_cap", 0) > 0 and p.get("night_from", 0) == p.get("night_to", 0):
        bad("night_from == night_to with night_cap>0 (dead window)")
# project invariant is predictable-name -> O_EXCL; a
# leftover from a crashed run must be refused-and-replaced, not silently
# truncated under a reused PID.
flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
try:
    fd = os.open(tmp, flags, 0o600)
except FileExistsError:
# the old unlink+reopen was the TOCTOU this gate is supposed to close:
# reopen WITHOUT O_EXCL followed a re-planted symlink (root write-
# through). But refusing on every EEXIST had its own failure mode:
# PIDs are recycled, so a leftover from a crashed run can block the
# very same name forever once a later process inherits that PID -
# a permanent self-DoS of this verb by its own old debris.
# Safe middle: reap only a provably dead leftover - regular file, our
# uid, older than any plausible live run - and keep O_EXCL on the
# reopen. unlink never follows links, and a re-plant in the window
# makes the reopen EEXIST again and refuse. Never write through
# anything we did not create.
    try:
        _st = os.lstat(tmp)
    except FileNotFoundError:
        _st = None
    if _st is not None and (not stat.S_ISREG(_st.st_mode)
                            or _st.st_uid != os.getuid()
                            or time.time() - _st.st_mtime < 3600):
        sys.exit("refusing: staged temp already exists (planted, foreign or live): " + tmp)
    if _st is not None:
        os.unlink(tmp)
    try:
        fd = os.open(tmp, flags, 0o600)
    except FileExistsError:
        sys.exit("refusing: staged temp reappeared after reaping a stale leftover: " + tmp)
with os.fdopen(fd, "wb") as f:
    f.write(data)
JSONCHK
# DESIGNED 0644 (all flagged): the GUI
# reads the profile UNPRIVILEGED via `status` for page pre-fill; 0600
# would break every settings page. The values (dim windows, ALS curve)
# are not secrets and the only local account is the machine owner.
    chmod 644 "$BTMP" && mv -f "$BTMP" "$CONF" || { rm -f "$BTMP"; echo "reject: config install failed" >&2; exit 1; }
# the unit declares ReadWritePaths=/etc/tiny-dfr
# etc/t2center; a missing target aborts exec with 226/NAMESPACE and
# Restart=always flaps into StartLimitBurst — the exact class the unit
# file documents for RuntimeDirectory. On TB-less T2 models /etc/tiny-dfr
# never exists (tiny-dfr not installed). Create both BEFORE enable/
# restart; an empty dir is harmless everywhere.
    install -d -m 755 /etc/tiny-dfr /etc/t2center
    systemctl daemon-reload >/dev/null 2>&1 || true
    systemctl enable "$SVC" >/dev/null 2>&1 || true
# enable ran '|| true' with NO is-enabled readback
# while is-active got the readback gate in 5 places. If persistence
# failed, APPLIED lied about a reboot-surviving opt-in. Config install
# + live restart are verified below; persistence gets its own honest
# marker instead of silence.
    systemctl is-enabled --quiet "$SVC" 2>/dev/null || echo "warning: unit enabled persistently FAILED — daemon runs now but will NOT autostart after reboot (journalctl -u $SVC; then systemctl enable $SVC)" >&2
# applying a profile / starting = explicit opt-in
    rm -f /etc/t2center/user-disabled 2>/dev/null || true
# state-truthful failure: the config IS installed and the
# running daemon hot-reloads it; only the service restart failed
    systemctl reset-failed "$SVC" >/dev/null 2>&1 || true
    ( 9<&-; systemctl restart "$SVC" ) || { echo "config installed, but service restart failed (service=$(systemctl is-active $SVC 2>/dev/null))" >&2; exit 1; }
# `set` was the ONLY verb without the is-active gate
# a systemd job can return 0 while the unit then dies ExecStartPre
# burst. Readback is the authority, same as start/restart.
    unit_active "$SVC" || { echo "error: unit not active after restart (service=$(systemctl is-active $SVC 2>/dev/null))" >&2; exit 7; }
    echo "APPLIED service=$(systemctl is-active $SVC 2>/dev/null)"
    ;;
  start)
    helper_apply_lock lighting || exit 5
   dirs_root_owned || exit 3
# the unit declares ReadWritePaths=/etc/tiny-dfr
# etc/t2center — if /etc/tiny-dfr was removed tiny-dfr deinstalled or
# hand-cleaned, systemctl start dies with 226/NAMESPACE and
# Restart=always flaps. set got this bootstrap in; the other
# starters were missed — same mktemp-era asymmetry class.
   install -d -m 755 /etc/tiny-dfr /etc/t2center
# without a saved profile the daemon falls back to
# Config::default and silently rewrites tiny-dfr + kernel dim params
# an unattended "Start" must not do that; use the Beleuchtung page
    [ -f "$CONF" ] || { echo "reject: no saved profile ($CONF missing) — use the Beleuchtung page first" >&2; exit 2; }
    if [ -L "$CONF" ]; then
# an ELOOP at the config path is proven tampering (schema-class defect
# per config_schema_ok's own errno split) — refuse with exit 2 like an
# invalid profile, not an IO excuse.
      echo "reject: $CONF is a symlink — config tampered?" >&2; exit 2
    elif { config_schema_ok "$CONF" 2>/dev/null; SC=$?; }; [ "$SC" != 0 ]; then
      if [ "$SC" = 2 ] || [ "$SC" = 127 ]; then
        echo "reject: saved profile unreadable/untestable ($CONF permissions or IO) — fix access, then retry" >&2
      else
        echo "reject: saved profile fails schema check ($CONF edited by hand?) — apply a valid profile in the Beleuchtung page" >&2
      fi
      exit 2
    fi
    systemctl enable "$SVC" >/dev/null 2>&1 || true
# same persistence readback for the start verb.
    systemctl is-enabled --quiet "$SVC" 2>/dev/null || echo "warning: enable FAILED — start works but autostart after reboot does not (systemctl enable $SVC)" >&2
# applying a profile / starting = explicit opt-in
    rm -f /etc/t2center/user-disabled 2>/dev/null || true
# after a StartLimitBurst flap (10/300 s) start/restart
# from the GUI stay dead for 5 minutes "start request repeated too
# quickly" with no self-heal. The verb IS user intent — clear first.
    systemctl reset-failed "$SVC" >/dev/null 2>&1 || true
# naked start in a set -u-only script exits 0 even when
# the systemd job fails (burst-capped unit, ExecStart ENOENT) — the GUI
# toasted "STARTED service=failed" as success. Job exit code + the
# is-active readback are the authority now.
    ( 9<&-; systemctl start "$SVC" ) || { echo "error: service failed to start (service=$(systemctl is-active $SVC 2>/dev/null))" >&2; exit 7; }
    unit_active "$SVC" || { echo "error: unit not active after start (service=$(systemctl is-active $SVC 2>/dev/null))" >&2; exit 7; }
    echo "STARTED service=$(systemctl is-active $SVC 2>/dev/null)"
    ;;
  restart)
    helper_apply_lock lighting || exit 5
    dirs_root_owned || exit 3
# the last unit-starting verb without the
# ReadWritePaths dir bootstrap (set/start/repair all have it): absent
# dirs make restart die 226/NAMESPACE and Restart=always flap.
    install -d -m 755 /etc/tiny-dfr /etc/t2center
    [ -f "$CONF" ] || { echo "reject: no saved profile ($CONF missing) — use the Beleuchtung page first" >&2; exit 2; }
    if [ -L "$CONF" ]; then
# an ELOOP at the config path is proven tampering (schema-class defect
# per config_schema_ok's own errno split) — refuse with exit 2 like an
# invalid profile, not an IO excuse.
      echo "reject: $CONF is a symlink — config tampered?" >&2; exit 2
    elif { config_schema_ok "$CONF" 2>/dev/null; SC=$?; }; [ "$SC" != 0 ]; then
      if [ "$SC" = 2 ] || [ "$SC" = 127 ]; then
        echo "reject: saved profile unreadable/untestable ($CONF permissions or IO) — fix access, then retry" >&2
      else
        echo "reject: saved profile fails schema check ($CONF edited by hand?) — apply a valid profile in the Beleuchtung page" >&2
      fi
      exit 2
    fi
    systemctl reset-failed "$SVC" >/dev/null 2>&1 || true
# same class as start — verify, never toast success on a dead unit.
    ( 9<&-; systemctl restart "$SVC" ) || { echo "error: service failed to restart (service=$(systemctl is-active $SVC 2>/dev/null))" >&2; exit 7; }
    unit_active "$SVC" || { echo "error: unit not active after restart (service=$(systemctl is-active $SVC 2>/dev/null))" >&2; exit 7; }
    echo "RESTARTED service=$(systemctl is-active $SVC 2>/dev/null)"
    ;;
  repair)
    helper_apply_lock lighting || exit 5
    dirs_root_owned || exit 3
# same bootstrap as start — repair is exactly the verb
# that runs after a 226/NAMESPACE flap, so it must create the
# ReadWritePaths dirs before restarting the unit.
    install -d -m 755 /etc/tiny-dfr /etc/t2center
# self-heal: fix unit state, restart daemon the daemon itself re-asserts
# the hid_appletb_kbd params on start, and make sure the config parses
# prints what it checked.
    ERR=0
    CFG_OK=0
# 0 ok / 1 proven schema defect / 2 unreadable or untestable. Without
# python3 the gate itself fails and used to count as "invalid" — the
# repair then DISABLED a daemon whose profile was never examined.
    if ! command -v python3 >/dev/null 2>&1; then
      SC=2
    else
      config_schema_ok "$CONF"; SC=$?
    fi
    if [ "$SC" = 0 ]; then CFG_OK=1
    elif [ "$SC" = 2 ]; then CFG_OK=2; echo "repair: config unreadable or untestable (not proven invalid)" >&2; ERR=1
    else CFG_OK=0; echo "repair: config fails schema check" >&2; ERR=1; fi
    systemctl reset-failed "$SVC" >/dev/null 2>&1 || true
    if [ "$CFG_OK" = 1 ]; then
# same readback authority rule as the other verbs — this verb
# exists precisely to self-heal a wedged daemon; believing exit 0 of a
# job whose unit then fails reports a clean restore for a dead unit.
      if ( 9<&-; systemctl restart "$SVC" ) && systemctl is-active --quiet "$SVC"; then
        echo "service=$(systemctl is-active $SVC 2>/dev/null)"
      else
        echo "repair: service failed to start" >&2; ERR=1
      fi
    elif [ "$CFG_OK" = 2 ]; then
# unreadable != corrupt: stop the unit so it cannot act on a half-read
# state, but do NOT disable it and do NOT write the user-disabled
# marker a chmod fix restores service without the app re-apply dance.
      ( 9<&-; systemctl stop "$SVC" ) 2>/dev/null || true
      echo "repair: daemon stopped but stays enabled (profile unreadable — fix perms, then Start)" >&2
    else
# restarting WITHOUT a valid profile activates
# Config::default = silent aggressive dimming — leave it stopped.
# stop alone left the unit ENABLED — the next reboot
# re-entered the profile-less boot wait-loop forever active, no
# progress. Same opt-out discipline as the stop verb; the GUI `set`
# verb removes the marker and re-enables on the next real apply.
# NEVER-configured machines (profile absent) are a legit bootstrap
# state (install.sh deliberately leaves them enabled+armed) — the
# opt-out applies only when a PRESENT config is schema-invalid.
      if [ -f "$CONF" ]; then
        ( 9<&-; systemctl disable "$SVC" ) >/dev/null 2>&1 || true
        install -d -m 755 /etc/t2center
        : > /etc/t2center/user-disabled || echo "warning: could not write user-disabled marker" >&2
        ( 9<&-; systemctl stop "$SVC" ) 2>/dev/null || true
        echo "repair: daemon stopped+disabled (saved profile invalid; apply one in the app)" >&2
      else
        ( 9<&-; systemctl stop "$SVC" ) 2>/dev/null || true
        echo "repair: daemon left stopped (no profile at all; apply one in the app)" >&2
      fi
    fi
# touch bar display stack: if tiny-dfr is wedged, restart it too.
# only on machines that HAVE a touch bar — 13"/15" T2
# models have kbd backlight but no appletb/tiny-dfr, and repair failed
# there forever. Same node-existence gate as the stop path uses.
    if [ -e /sys/class/backlight/appletb_backlight ]; then
      systemctl is-active tiny-dfr >/dev/null 2>&1 || {
        ( 9<&-; systemctl restart tiny-dfr ) >/dev/null 2>&1 || { echo "repair: tiny-dfr restart failed" >&2; ERR=1; }
      }
    fi
# sanity: input devices the daemon needs (model-independent by-id probe)
# daemon accepts kbd OR mouse nodes (candidate_paths): same union here
# the daemon itself falls back to /dev/input/by-path on
# kernels without by-id symlinks — repair must accept the same topology
# else it cries "node missing" forever on a perfectly healthy daemon.
    { ls /dev/input/by-id 2>/dev/null | grep -q "Apple_Internal_Keyboard.*-event-\(kbd\|mouse\)"; } || { ls /dev/input/by-path 2>/dev/null | grep -q "\-event-\(kbd\|mouse\)"; } || { echo "repair: keyboard input node missing (T2 kbd not enumerated)" >&2; ERR=1; }
# warnings were invisible (exit 0, app showed plain done)
    [ $ERR -eq 0 ] && echo "REPAIRED ok" || { echo "REPAIRED with warnings" >&2; exit 1; }
    ;;
  stop)
    helper_apply_lock lighting || exit 5
    dirs_root_owned || exit 3
# the daemon permanently flips tiny-dfr's config while on
# stopping restores the pre-daemon backup it made (opt-out has a way back).
# stop the writer FIRST: reverting while the daemon still runs lets it
# re-clobber the reverted keys
# WAS_RUNNING was read by the old outer gate that cdfe0ed
# removed — the value became dead. Removed the assignment. The 0-node
# handback rule below stays: while the daemon is RUNNING an F-key 0
# cannot survive (the wake leg re-lights on the very next 100 ms tick)
# so a node sitting at 0 is either daemon-parked crash class
# fixed: keyboard stayed dark forever or a deliberate 0 set
# AFTER a stop — the double-stop edge case is the accepted cost of
# never leaving a crash-parked keyboard dark.
    LED_ERR=0
    RESTORE_ERR=0
# the tiny-dfr revert lock used to be acquired only at the
# LAST leg — a busy lock then exited 5 AFTER disable+stop, leaving the
# unit disabled but the touchbar config still daemon-tuned half
# opt-out. Probe lock availability BEFORE any state change.
    LOCK_HELD=0
    if [ -f /etc/tiny-dfr/config.toml.t2center-daemon-bak ]; then
      dir_lock_ok || exit 3
      install -d -m 700 /var/lib/t2center
      [ -e /var/lib/t2center/tinydfr.lock ] || install -m 600 /dev/null /var/lib/t2center/tinydfr.lock
      chmod 600 /var/lib/t2center/tinydfr.lock 2>/dev/null || true
      command -v flock >/dev/null 2>&1 || { echo "reject: flock (util-linux) is missing — cannot take the touchbar writer lock" >&2; exit 5; }
      exec 8>/var/lib/t2center/tinydfr.lock
      flock -w 10 8 || { echo "reject: touchbar writer lock busy — refusing to stop, nothing changed" >&2; exit 5; }
      LOCK_HELD=1
    fi
# disable used to run BEFORE stop. A failed stop then
# left the established half opt-out: unit disabled, daemon still live
# regulating kernel params, restore skipped (exit 6) — and after any
# reboot the tuned kernel params stay forever with no daemon left to
# undo them. Same rule as the lock probe: no irreversible state
# change before the stop is VERIFIED.
    ( 9<&-; systemctl stop "$SVC" ) 2>/dev/null || true
# "|| true" also ate a REAL stop failure JobTimedOut
# D-state daemon. The restore legs then rewrote kernel params the live
# daemon still owned, rm -f'd the ONLY baseline backup, and reported
# success — the daemon kept regulating while the GUI said off. Verify.
    if systemctl is-active --quiet "$SVC" 2>/dev/null; then
      echo "error: daemon stop failed (unit still active) — no restore, nothing changed, backup kept" >&2
      exit 6
    fi
    ( 9<&-; systemctl disable "$SVC" ) >/dev/null 2>&1 || true
# structured state marker string-matching service= was
# fragile; any leg failing AFTER this still tells the app ambient is needed
# explicit opt-out marker — install.sh must not
# re-enable a daemon the user disabled on a machine that never had a
# profile written either.
# on a machine where /etc/t2center never existed
# daemon disabled before any profile, the marker write FAILED silently
# and install.sh re-armed the daemon — the user opt-out was lost. Create
# the dir (explicit 755, gate already refuses symlinked/foreign /etc/t2center).
    install -d -m 755 /etc/t2center
    : > /etc/t2center/user-disabled || echo "warning: could not write user-disabled marker — a later reinstall may re-enable the daemon" >&2
    echo "daemon_stopped=1"
# kernel-restore FIRST — a failing tiny-dfr revert below
# must not strand the bar on the daemon's aggressive timeouts
# restore kernel touch-bar params to the values captured before the daemon
# first touched them; without a capture, leave them alone
# mainline 60/15 is measurably wrong on the t2 fork
# screen_off_blanks may have parked the touch BAR at 0 too
# the daemon restores max_brightness when the feature is turned off at
# runtime — stop must do the same or the bar stays dark forever
# an already-stopped daemon + leftover backup used
# to blast 100% into both LEDs — a user who dimmed via F-keys got flashed.
# the LIVE-daemon half of that rule still
# blasted max_brightness over a real configured/user level. Unified rule
# hand back ONLY a node sitting at 0 (daemon-parked dark), and then to
# the configured profile level, never the raw hardware max.
# this used to be gated on WAS_RUNNING=active OR an
# existing tb-kernel.bak. On models WITHOUT a touch bar the bak never
# exists (kernel params absent), so after a daemon crash that parked
# the keyboard LED at 0, NOTHING ever handed it back. The loop below
# is already safe on its own: it only touches a node that verifiably
# sits at 0 (daemon-park signature) and only restores the CONFIGURED
# profile level, never a blast. The outer gate added
# risk without protection -> removed.
    for NODE in /sys/class/backlight/appletb_backlight /sys/class/leds/:white:kbd_backlight; do
      if [ -f "$NODE/brightness" ] && [ -f "$NODE/max_brightness" ]; then
        CURB=$(cat "$NODE/brightness" 2>/dev/null)
# an EMPTY CURB means the read failed — not "parked
# at 0". Only hand back when the daemon was live or the node really
# sits at 0; a failed read must never blast 100% over an unknown level.
# booked ACCEPTED, no change: a daemon that died
# mid-ramp leaves an intermediate level this gate ignores. Widening
# to "!= configured" cannot tell that leftover from a manual F-key
# level the user set on purpose — the "user got flashed" class
# protected deliberately through and. A non-zero leftover
# is visible and recovered by the next apply/start normalization
# an overwritten user level is silent data loss. 0-only stays.
        if [ -n "$CURB" ] && [ "$CURB" = 0 ]; then
          CFG_LV=$(profile_level "$NODE" 2>/dev/null)
          if [ -n "$CFG_LV" ]; then
# every other write in this file refuses a planted link; this shell
# redirect re-resolved the node at write time. The kernel never links
# its own class nodes, so -L only fires on tampering - refuse it here
# rather than write a level through someone else's target.
            if [ -L "$NODE/brightness" ]; then
              LED_ERR=1
            else
            printf '%s' "$CFG_LV" > "$NODE/brightness" 2>/dev/null || LED_ERR=1
# read-verify is the authority everywhere else in
# this codebase; a write that "succeeds" but never sticks
# write-gated driver, wedged I2C used to look like a clean
# hand-back while the LED stayed dark.
            if [ "$(cat "$NODE/brightness" 2>/dev/null)" != "$CFG_LV" ]; then
              LED_ERR=1
            fi
            fi
          else
# this used to cat
# max_brightness > brightness — a full-blast that breaks the
# "never the raw hardware max" rule stated above. On an
# unreadable/broken profile we do NOT know any safe level
# leave the node exactly where it is a daemon-parked 0 stays
# dark; a user-set level stays user-set and flag it.
            LED_ERR=1
          fi
        fi
      fi
    done
    KBAK=/etc/t2center/tb-kernel.bak
# the one root read in stop that re-resolved the path
# plain < follows a planted symlink. dirs_root_owned covers the dir
# but the file-level guard keeps the invariant uniform.
    if [ -L "$KBAK" ]; then
      echo "warning: $KBAK is a symlink — kernel-param restore skipped (kept)" >&2
      RESTORE_ERR=1
    elif [ -f "$KBAK" ]; then
      read -r ka kd ki < "$KBAK"
# validate before writing sysfs as root (Y/N + digits only)
# sysfs bool params READ as Y/N but the
# kernel parser also accepts 1/0/y/n — a hand-edited or future-format
# backup must not lose the restore over spelling.
      case "$ka" in Y|N|y|n|1|0) ;; *) ka="" ;; esac
# the param READS back as Y/N, so a
# 1/0/y backup wrote raw then failed the readback compare — clean
# restores reported "restore incomplete". Canonise BEFORE writing.
      case "$ka" in Y|y|1) ka="Y" ;; N|n|0) ka="N" ;; esac
# digit-whitelist alone would write ANY integer into
# the kernel module param as root a corrupt/hand-edited 0644 backup
# could pump 4 billion. Same ceilings the set-verb and the daemon
# clamp every other dim value to.
      case "$kd" in ""|*[!0-9]*) kd="" ;; esac
      case "$ki" in ""|*[!0-9]*) ki="" ;; esac
# ki is idle_timeout = dim_after+OFF_DELAY(30) which
# the daemon legitimately writes up to 3630 — a 3600 ceiling here
# refused the daemon's OWN baseline and stranded the kernel tuned
# after any crash between write and capture. Per-param ceilings.
      [ -n "$kd" ] && [ "$kd" -gt 3600 ] && kd=""
      [ -n "$ki" ] && [ "$ki" -gt 3630 ] && ki=""
# a hand-edited backup like "060" wrote fine but the
# kernel reads back canonical "60" — the compare then faked
# "restore incomplete" on a CORRECT restore. Canonise decimal-only
# no arithmetic: $060 would read octal.
# the old sed stripped
# ALL zeros, so the legal value "0000" became empty and faked an
# invalid backup. Keep one zero: only leading zeros BEFORE a digit
# are removed, an all-zero run collapses to "0".
      case "$kd" in 0|[1-9]*) : ;; ?*) kd=$(printf %s "$kd" | sed -E 's/^0+([0-9])/\1/; s/^0+$/0/') ;; esac
      case "$ki" in 0|[1-9]*) : ;; ?*) ki=$(printf %s "$ki" | sed -E 's/^0+([0-9])/\1/; s/^0+$/0/') ;; esac
      if [ -z "$ka" ] || [ -z "$kd" ] || [ -z "$ki" ]; then
# an invalid backup used to skip the restore SILENTLY
# skipping the restore silently while the verb reports a
# clean STOPPED hides that the kernel params stay daemon-tuned.
        echo "warning: kernel-param backup invalid, restore skipped (kept: $KBAK)" >&2
        RESTORE_ERR=1
      fi
      [ -n "$ka" ] && [ -n "$kd" ] && [ -n "$ki" ] && {
        echo "$ka" > /sys/module/hid_appletb_kbd/parameters/autodim 2>/dev/null || RESTORE_ERR=1
        echo "$kd" > /sys/module/hid_appletb_kbd/parameters/dim_timeout 2>/dev/null || RESTORE_ERR=1
        echo "$ki" > /sys/module/hid_appletb_kbd/parameters/idle_timeout 2>/dev/null || RESTORE_ERR=1
# keep the backup unless the restore actually stuck
        got=$(cat /sys/module/hid_appletb_kbd/parameters/autodim /sys/module/hid_appletb_kbd/parameters/dim_timeout /sys/module/hid_appletb_kbd/parameters/idle_timeout 2>/dev/null | tr '\n' ' ')
        if [ "$got" = "$ka $kd $ki " ]; then
          rm -f "$KBAK"
        else
          RESTORE_ERR=1
          echo "warning: kernel param restore incomplete (backup kept: $KBAK)" >&2
        fi
      }
    fi
    TBCONF=/etc/tiny-dfr/config.toml
    if [ -f "$TBCONF.t2center-daemon-bak" ]; then
# normally already held from the pre-stop probe; re-acquire
# only in the rare race where the daemon created the bak mid-stop.
      if [ "$LOCK_HELD" != 1 ]; then
        dir_lock_ok || { echo "warning: touchbar revert skipped (/var/lib/t2center fails the dir invariant; backup kept)" >&2; RESTORE_ERR=1; SKIP_REVERT=1; }
      fi
      if [ "$LOCK_HELD" != 1 ] && [ "${SKIP_REVERT:-0}" != 1 ]; then
        install -d -m 700 /var/lib/t2center
        [ -e /var/lib/t2center/tinydfr.lock ] || install -m 600 /dev/null /var/lib/t2center/tinydfr.lock
        chmod 600 /var/lib/t2center/tinydfr.lock 2>/dev/null || true
        exec 8>/var/lib/t2center/tinydfr.lock
# at THIS point the daemon is already disabled+stopped
# LEDs handed back and kernel params restored — exit 5 "nothing
# changed") lied. Report as partial restore (exit 1 + warning, backup
# kept, daemon_stopped=1 already in the state and let the UI re-arm.
        flock -w 10 8 || { RESTORE_ERR=1; SKIP_REVERT=1; echo "warning: touchbar revert skipped, tiny-dfr writer lock busy (backup kept; run stop again)" >&2; }
      fi
# a lock acquisition failure used to fall through and
# run the PYREV read-modify-rename UNLOCKED — exactly the race the
# lock exists to prevent — and a successful revert+restart then rm'd
# the backup the warning had just promised to keep. With the lock
# unheld: never touch the config, keep the backup; RESTORE_ERR set
# at the flock failure makes the tail report a partial restore.
      if [ "${SKIP_REVERT:-0}" = 1 ]; then
        echo "warning: touchbar config left daemon-tuned (writer lock busy); backup kept — run stop again" >&2
      else
# revert ONLY the two keys the daemon owns; user layout edits made after
# the backup stay intact whole-file mv
# silently destroyed newer touchbar layouts
      python3 -I - "$TBCONF" "$TBCONF.t2center-daemon-bak" <<'PYREV'
import re, sys, os, stat, time
conf, bak = sys.argv[1], sys.argv[2]
keys = ("AdaptiveBrightness", "ActiveBrightness")
orig = {}
try:
# the BACKUP gets the same top-level-only rule as the live
# config reader/writer: an AdaptiveBrightness inside [PrimaryLayerKeys]
# must never masquerade as the original top-level value phantom adaptive
# mode after Disable — the exact lesson applied to the bak reader.
    in_sec = False
# plain open(bak) followed symlinks — the one
# Root-Read on the revert path that broke the diff-wide O_NOFOLLOW +
# S_ISREG rule.
    try:
        import stat as _bst
        _bfd = os.open(bak, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        if not _bst.S_ISREG(os.fstat(_bfd).st_mode):
            sys.exit(1)
        _bfh = os.fdopen(_bfd, encoding="utf-8")
    except OSError:
        sys.exit(1)
    for line in _bfh:
        if line.strip().startswith("["):
            in_sec = True
            continue
        if in_sec:
            continue
        m = re.match(r"\s*(\w+)\s*=\s*(.+?)\s*$", line)
        if m and m.group(1) in keys:
            orig[m.group(1)] = m.group(2)
except OSError:
# exit 0 here made the caller rm -f the ONLY backup after
# restoring nothing — unlesable backup must keep it (backup-kept path)
    sys.exit(1)
try:
# plain open followed symlinks — the one Root-Read
# on the revert path breaking the diff-wide O_NOFOLLOW+S_ISREG rule.
    import os, stat as _st
    _fd = os.open(conf, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    if not _st.S_ISREG(_st.fstat(_fd).st_mode):
        sys.exit(1)
    with os.fdopen(_fd, encoding="utf-8") as _f:
        text = _f.read()
except OSError:
    sys.exit(1)
out, seen = [], set()
# keys live TOP-LEVEL; a same-named key in a [section] must
# not be touched, and restored keys go above the first section, not at EOF
in_sec, first_sec = False, None
for line in text.splitlines():
    if line.strip().startswith("["):
        if first_sec is None:
            first_sec = len(out)
        in_sec = True
    m = None if in_sec else re.match(r"\s*(\w+)\s*=", line)
    if m and m.group(1) in keys:
        k = m.group(1)
        if k in orig:
            out.append(f"{k} = {orig[k]}")
            seen.add(k)
        continue
    out.append(line)
add = [f"{k} = {v}" for k, v in orig.items() if k not in seen]
if add:
    pos = first_sec if first_sec is not None else len(out)
    out[pos:pos] = add
# der Trace-Fund 'daemon-injizierte Keys bleiben nach stop
# erhalten wenn bak sie nicht enthaelt' trifft auf unsere Fassung NICHT zu
# das continue im Hauptloop laesst jeden Top-Level-Key ohne orig-Eintrag
# fallen. Einziger realer Punkt hier: fester tmp-Name bei parallelen stops.
# the daemon validates ITS rewrite output; this revert path
# must not be the one unvalidated writer that bricks tiny-dfr. Same
# structural rules as the touchbar helper fallback sections balanced
# every non-comment line a key line or bracket continuation.
for ln, line in enumerate("\n".join(out).splitlines(), 1):
    st = line.strip()
    if not st or st[0] == "#":
        continue
    if st[0] == "[" and not st.endswith(","):
# parity: array continuation "[1,2]," is not a header.
        if not st.endswith("]"):
            sys.exit("line %d: unbalanced section header" % ln)
        continue
# honorable mention: open inline table / multi-line array
# element lines are legitimate continuations and must not be
# as "not a key line"; an unterminated inline table still fails below.
    if st[0] == "{":
# factory/touchbar
# spreads inline tables one-per-line ending in "}," — the bare
# endswith("}") check the ENTIRE factory layout and made
# stop's touchbar revert fail by design. Strip the trailing comma.
        if not st.rstrip(",").endswith("}"):
            sys.exit("line %d: unbalanced inline table" % ln)
        continue
# multi-line arrays continue with bare values
# "100,", "1," which have no "=" and no bracket — the old gate called
# them non-key lines and refused a legitimate revert fail-safe
# direction, but a false failure on non-factory layouts.
# the header
# gate above was widened but this key gate was not — "[1,2]," fell
# through the header branch and died here anyway. Same accept-set as
# the touchbar validators now.
# tightening: only exact continuation shapes quoted
# negative number, balanced "[..]," array, "{..}," inline table.
    if "=" not in st and st not in ("]", "}") \
            and not (st[0] in ('"', "'") or st[0].isdigit()
                     or (st[0] == "-" and len(st) > 1 and st[1].isdigit())
                     or (st[0] == "[" and st.rstrip(",").endswith("]"))
                     or (st[0] == "{" and st.rstrip(",").endswith("}"))):
        sys.exit("line %d: not a toml key line: %s" % (ln, st[:40]))
# parity: the daemon and both touchbar validators count
# UNESCAPED quotes outside inline comments; this fourth writer the stop
# revert had NO quote gate at all — a backup line cut mid-string or a
# hand-corrupted bak sailed through PYREV and got mv'd into tiny-dfr
# which then failed to start with the bad bytes installed. Same
# escape/comment-aware rule; escaped and comment quotes stay legal.
    q = 0
    in_s = False
    esc = False
    for ch in st:
        if esc:
            esc = False
        elif ch == "\\":
            esc = True
        elif ch == '"':
            in_s = not in_s
            q += 1
        elif ch == "#" and not in_s:
            break
    if q % 2:
        sys.exit("line %d: unbalanced quotes: %s" % (ln, st[:40]))
tmp = f"{conf}.t2center.{os.getpid()}.stop.tmp" # PID-unique, concurrent stops cannot clobber each other
# same O_NOFOLLOW|O_EXCL-class flags as the set path — a
# predictable name opened with plain open would follow a planted symlink.
# project invariant is predictable-name -> O_EXCL; a
# leftover from a crashed run must be refused-and-replaced, not silently
# truncated under a reused PID.
flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
try:
    fd = os.open(tmp, flags, 0o600)
except FileExistsError:
# the old unlink+reopen was the TOCTOU this gate is supposed to close:
# reopen WITHOUT O_EXCL followed a re-planted symlink (root write-
# through). But refusing on every EEXIST had its own failure mode:
# PIDs are recycled, so a leftover from a crashed run can block the
# very same name forever once a later process inherits that PID -
# a permanent self-DoS of this verb by its own old debris.
# Safe middle: reap only a provably dead leftover - regular file, our
# uid, older than any plausible live run - and keep O_EXCL on the
# reopen. unlink never follows links, and a re-plant in the window
# makes the reopen EEXIST again and refuse. Never write through
# anything we did not create.
    try:
        _st = os.lstat(tmp)
    except FileNotFoundError:
        _st = None
    if _st is not None and (not stat.S_ISREG(_st.st_mode)
                            or _st.st_uid != os.getuid()
                            or time.time() - _st.st_mtime < 3600):
        sys.exit("refusing: staged temp already exists (planted, foreign or live): " + tmp)
    if _st is not None:
        os.unlink(tmp)
    try:
        fd = os.open(tmp, flags, 0o600)
    except FileExistsError:
        sys.exit("refusing: staged temp reappeared after reaping a stale leftover: " + tmp)
with os.fdopen(fd, "w", encoding="utf-8") as f:
    f.write("\n".join(out) + "\n")
# os.replace inherits the TMP mode — 0600 here silently made
# etc/tiny-dfr/config.toml unreadable by the unprivileged GUI same class
# as the daemon-side fix that was missed on this stop path.
os.chmod(tmp, 0o644)
os.replace(tmp, conf)
PYREV
      if [ $? -eq 0 ]; then
# the rm used to run BEFORE the restart and `|| true`
# swallowed a failing restart — the user had reverted the file but
# lost the only backup and never saw the failure tiny-dfr kept
# running the daemon-injected config. Restart FIRST; drop the
# backup only once the service actually came back.
        if ( 9<&-; systemctl restart tiny-dfr ) 2>/dev/null; then
          rm -f "$TBCONF.t2center-daemon-bak"
        else
          RESTORE_ERR=1
          echo "warning: reverted touchbar config, but tiny-dfr restart failed (backup kept)" >&2
        fi
      else
# never delete the only backup after a failed revert
# service is already stopped — say so, the app re-arms
# GNOME ambient on that marker even though this verb exits 1
        echo "reject: touchbar revert failed, backup kept (service=$(systemctl is-active $SVC 2>/dev/null))" >&2
        exit 1
      fi
      fi
    fi
# a partial restore must not look like a clean disable — the app
# still sees daemon_stopped=1 (ambient re-armed) but now also a failure.
    if [ "$LED_ERR" = 1 ] || [ "$RESTORE_ERR" = 1 ]; then
      echo "warning: partial restore (LED hand-back or kernel params failed); daemon stays stopped" >&2
      echo STOPPED
      exit 1
    fi
    echo STOPPED
    ;;
  *)
    echo "usage: $0 status | set <src.json> | start | restart | repair | stop" >&2
    exit 2
    ;;
esac
