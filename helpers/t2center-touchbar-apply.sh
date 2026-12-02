#!/bin/bash
# T2 Center — Touch Bar (tiny-dfr) helper. Run via pkexec (or sudo -n in QA).
# status: key=value summary of /etc/tiny-dfr/config.toml + service state
# set: $1=src file world-readable tmp file streamed by the app holding the
# full new config.toml. Backs up the old conf, installs, restarts.
# tiny-dfr's unit is STATIC: restart, never enable.
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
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
PATH=/usr/sbin:/usr/bin:/sbin:/bin
CONF=/etc/tiny-dfr/config.toml

# the backlight sister helper gained dirs_root_owned in
# because every O_EXCL/O_NOFOLLOW guard in here assumes the PARENT dir is not
# writable by unprivileged users (predictable PID temp names). Same invariant
# same message: root-owned AND not group/world-writable.
# one shared apply lock for every route (daemon, pkexec, manual root):
# the daemon's per-command mutex only serialises daemon requests, so a
# parallel pkexec/manual apply would interleave on the tiny-dfr config
# and its restart. status reads stay lock-free.
# the apply lock is not optional: without the library every verb of
# this helper runs UNLOCKED and reopens the cross-route race the lock
# closes. This helper has no 'set -e', so a missing '.' would fail
# silently — fail closed and loud with the lock's own refusal code.
LOCK_LIB="$(dirname "$0")/t2center-apply-lock.sh"
[ -r "$LOCK_LIB" ] || { echo "fatal: apply-lock library $LOCK_LIB is missing or unreadable — refusing to apply unlocked" >&2; exit 5; }
. "$LOCK_LIB"

dirs_root_owned() {
  local d u m
# set/reset write the tiny-dfr lock under
# var/lib/t2center, but only the LEAF was guarded — a symlinked or
# world-writable /var or /var/lib re-opens the plant path one level up
# same chain walk the backlight dir_lock_ok gained in.
# var/lib/t2center stays unconditional here unlike backlight where it
# is guarded only where its lock opens — this list was already
# verb-wide since, the chain just closes the gap above the leaf.
  for d in /etc /var /var/lib /etc/tiny-dfr /var/lib/t2center; do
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

# restore $CONF from $CONF.t2center-bak after a
# failed tiny-dfr restart fan pattern: one O_NOFOLLOW python read no
# link-following on either end, project cap 262144, private temp + atomic
# rename. First-touch semantics: the undo reaches the state that predates
# writes - same contract as the backup itself.
tb_rollback() {
# a LATER apply that
# failed restart used to restore the PRISTINE first-touch copy — silently
# destroying every layout the user built since first contact. Both verbs
# now snapshot the pre-apply config; prefer that, keep first-touch only as
# the fallback for the very first apply.
  RB_SRC="$CONF.t2center-rollback-bak"
  [ -f "$RB_SRC" ] || RB_SRC="$CONF.t2center-bak"
  if [ ! -f "$RB_SRC" ] || [ -L "$RB_SRC" ]; then
    echo "rollback skipped (no usable $RB_SRC) - new config stays installed" >&2
    return 1
  fi
  RB=$(mktemp "$CONF.t2c.rollback.XXXXXX") || { echo "rollback: temp create failed - new config stays installed" >&2; return 1; }
  if ! python3 -I -c "
import os,stat,sys
src,dst = sys.argv[1],sys.argv[2]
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
" "$RB_SRC" "$RB"; then
    rm -f "$RB"
    echo "rollback refused (backup unreadable/symlinked) - new config stays installed" >&2
    return 1
  fi
  if chmod 644 "$RB" && mv -f "$RB" "$CONF"; then
# the rollback's whole purpose is a WORKING daemon again. The restart is
# best-effort here (we are already inside a failure arm), but its result
# must not be silently folded into a success return: the caller's exit
# code stays non-zero, yet the message tells the operator whether the
# restored config actually brought tiny-dfr back up.
    ( 9<&-; systemctl restart tiny-dfr ) >/dev/null 2>&1 || true
    if systemctl is-active --quiet tiny-dfr; then
      echo "rollback: previous config restored from $RB_SRC (tiny-dfr active)" >&2
    else
      echo "rollback: config restored from $RB_SRC BUT tiny-dfr is not active — inspect the unit before retrying" >&2
    fi
    return 0
  fi
  rm -f "$RB"
  echo "rollback: rename failed - new config stays installed" >&2
  return 1
}

case "${1:-}" in
  status)
    echo "service=$(systemctl is-active tiny-dfr 2>/dev/null)"
# status was the one verb reading $CONF through plain
# grep/awk — a symlinked config would dump an arbitrary root-readable
# file into the GUI. set/reset already refuse symlinks; status now does
# too (dumps nothing, keeps the GUI side safe rather than pretty).
    if [ -L "$CONF" ]; then
      echo "conf=symlink_rejected"
    elif [ -f "$CONF" ]; then
# grep/awk each re-open $CONF after the -L gate — TOCTOU
# window x3. Read exactly once via O_NOFOLLOW, parse the bytes.
# single O_NOFOLLOW read; capture rc the elif compound is
# not guarded by set -e — an unchecked python failure must be visible.
      CONF_DATA=$(python3 -I -c "
import os,stat,sys
try:
    fd=os.open(sys.argv[1],os.O_RDONLY|os.O_NOFOLLOW)
    if not stat.S_ISREG(os.fstat(fd).st_mode): sys.exit(4)
# parity with the set-cap — a 262145-byte file was
# never installable; report it instead of claiming conf=found.
# loop the read; a short read truncated the profile the GUI shows.
    d=b''
    while True:
        c=os.read(fd,262145-len(d))
        if not c: break
        d+=c
        if len(d)>262144: sys.exit(5)
    sys.stdout.buffer.write(d)
except OSError as e:
# exit 0 on ENOENT/EACCES printed conf=found with
# an empty body — "found" must only fire when bytes were read.
    if e.errno==40: print("unreadable",file=sys.stderr); sys.exit(4)
    print("unreadable",file=sys.stderr); sys.exit(3)
" "$CONF"); rc=$?
      if [ "$rc" = "0" ]; then
        echo "conf=found"
        printf '%s\n' "$CONF_DATA" | grep -E '^(MediaLayerDefault|DoublePressSwitchLayers)' || true
        printf '%s\n' "$CONF_DATA" | awk '/^PrimaryLayerKeys/,/^\]/' | grep -c '{' | sed 's/^/primary_buttons=/'
        printf '%s\n' "$CONF_DATA" | awk '/^MediaLayerKeys/,/^\]/' | grep -c '{' | sed 's/^/media_buttons=/'
      else
# rc=4 = ELOOP refusal or non-regular file; rc=5 = over the 262144
# install cap; rc=3 or anything else = vanished/unreadable in the
# race window.
        if [ "$rc" = "4" ]; then echo "conf=symlink_rejected"
        elif [ "$rc" = "5" ]; then echo "conf=too_large"
        else echo "conf=unreadable"; fi
      fi
    else
      echo "conf=missing"
    fi
    ;;
  set)
    helper_apply_lock touchbar || exit 5
    dirs_root_owned || exit 3
    SRC="${2:?missing src file}"
# root must not copy arbitrary files — same hardening
# as the backlight helper: fixed staging shape, no symlink, owner check
# fd-based copy (no path re-resolution between check and install)
    case "$SRC" in
      /tmp/t2center-touchbar-[-0-9]*.toml) ;;
      *) echo "reject: unexpected source path" >&2; exit 2 ;;
    esac
# bash case '*' matches '/' — basename alone must be flat
    case "$(basename -- "$SRC")" in
      t2center-touchbar-[-0-9]*.toml) ;;
      *) echo "reject: path traversal in source name" >&2; exit 2 ;;
    esac
    [ "$SRC" = "/tmp/$(basename -- "$SRC")" ] || { echo "reject: not a flat /tmp path" >&2; exit 2; }
    [ -f "$SRC" ] || { echo "cannot read $SRC" >&2; exit 3; }
    [ -L "$SRC" ] && { echo "reject: symlink" >&2; exit 2; }
    UID_OK=${PKEXEC_UID:-${SUDO_UID:-}}
    [ -n "$UID_OK" ] || { echo "reject: no invoking uid available" >&2; exit 2; }
    [ "$(stat -c %u "$SRC")" = "$UID_OK" ] || { echo "reject: wrong owner" >&2; exit 2; }
# minor: '<>' never blocks on an attacker-held FIFO the -p
# check only ran AFTER the open, which hangs pkexec forever
# switched this to 9< and REINTRODUCED the FIFO
# hang — a read-only open blocks forever when the (authorising user's own)
# staged file is a FIFO. '9<>' (O_RDWR) never blocks on FIFOs; keep it and
# reject FIFOs up front instead. the fd/9 dance below was
# replaced by an O_CREAT-free python open — see the note there.
    [ -p "$SRC" ] && { echo "reject: source is a FIFO" >&2; exit 2; }
# bash
# `exec 9<>` forces O_CREAT, which fs.protected_regular=2 denies for
# root on foreign /tmp files. Open moved into the validator: O_RDONLY
# without O_CREAT, O_NOFOLLOW, O_NONBLOCK; checks on the opened fd.
# content validation is the real boundary here — a
# malformed TOML bricks tiny-dfr for every later start
# validate AND install from ONE read see backlight
# helper: the old split validate-then-install let the owner swap bytes
# TTMP lives INSIDE /etc/tiny-dfr; on a fresh TB model where
# tiny-dfr was never installed the dir is absent and os.open raised an
# uncaught FileNotFoundError misreported as "invalid toml". Create it
# first (empty dir harmless; mirrors the backlight helper).
    install -d -m 755 /etc/tiny-dfr
    TTMP="$CONF.$$.t2center.tmp"
    python3 -I - "$TTMP" "$SRC" "$UID_OK" <<'TOMCHK' || { rm -f "$TTMP"; echo "invalid toml" >&2; exit 2; }
import os, stat, sys, time
tmp, src, uid = sys.argv[1], sys.argv[2], int(sys.argv[3])

def _legal_cont(s):
# continuation lines are only legal in their exact TOML
# shapes — quoted string, (negative) number, balanced "[..]," nested
# array, or "{..}," inline table. "-o flag" style garbage stays.
    if s[0] in ('"', "'"):
        return True
    if s[0].isdigit():
        return True
    if s[0] == "-" and len(s) > 1 and s[1].isdigit():
        return True
    if s[0] == "[" and s.rstrip(",").endswith("]"):
        return True
    if s[0] == "{" and s.rstrip(",").endswith("}"):
        return True
    return False

# single fd-based open (no O_CREAT), checks on the opened inode.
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
# cap enforced HERE, on the fd, size included.
    data = b''
    while True:
        chunk = os.read(fd, 262145 - len(data))
        if not chunk:
            break
        data += chunk
        if len(data) > 262144:
            sys.stderr.write("open: source too large\n")
            sys.exit(2)
finally:
    os.close(fd)
try:
    import tomllib
except ImportError:
    try:
        import tomli as tomllib
    except ImportError:
        tomllib = None
if tomllib is not None:
    tomllib.loads(data.decode("utf-8"))
else:
# structural fallback 22.04 has neither tomllib nor
# tomli: reject anything that is not a comment, a section header or a
# key = value line — enough to stop gross corruption bricking tiny-dfr
    try:
# 'replace' let invalid UTF-8 pass validation while tiny-dfr
# strict parser then fails to load it — exactly the brick we screen
        text = data.decode("utf-8")
    except UnicodeDecodeError as e:
        sys.exit("invalid utf-8: %s" % e)
    for ln, line in enumerate(text.splitlines(), 1):
        s = line.strip()
        if not s or s[0] == "#":
            continue
        if s[0] == "[" and not s.endswith(","):
# a section header must actually close its brackets.
# follow-through: "[1,2]," is an array continuation
# never a section header (headers never carry a trailing comma).
            if not s.endswith("]"):
                sys.exit("line %d: unbalanced section header: %s" % (ln, s[:40]))
            continue
# factory/touchbar.toml spreads its key arrays over many
# lines; the bare closing "]" has no "=" and is a valid continuation.
# parity with the backlight PYREV validator
# multi-line arrays continue with BARE scalars "a", 12, -3
# [sub], {..}; rejecting those refused configs the daemon itself
# can write. Allow quote/digit/minus/bracket starts only.
        if "=" not in s and s not in ("]", "}") \
                and not _legal_cont(s):
            sys.exit("line %d: not a toml key line: %s" % (ln, s[:40]))
# an unterminated string still contains = and
# slipped the gross-corruption gate; tiny-dfr then failed on
# restart with the validated bytes already installed. Odd double
# quote count means a broken string: reject BEFORE installing.
# bare count('"') legal TOML with escaped
# quotes ('Title = "a\"b"' -> 3) and quotes inside comments
# 'k = "v" # sagte "hi' -> 3. Count only unescaped quotes outside
# an inline comment that starts outside a string.
        q = 0
        in_s = False
        esc = False
        cut = len(s)
        for i2, c in enumerate(s):
            if esc:
                esc = False
            elif c == "\\":
                esc = True
            elif c == '"':
                in_s = not in_s
                q += 1
            elif c == "#" and not in_s:
                cut = i2
                break
        if q % 2:
            sys.exit("line %d: unbalanced quotes: %s" % (ln, s[:40]))
# predictable name -> O_EXCL per the project invariant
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
TOMCHK
# lock FIRST, backup INSIDE it — before the lock the daemon can
# rewrite the file and the backup would not match what mv replaces
# lock moved out of RuntimeDirectory /run/t2center is
# deleted on every daemon stop/restart -> fresh inode -> broken mutex.
    install -d -m 700 /var/lib/t2center
    [ -e /var/lib/t2center/tinydfr.lock ] || install -m 600 /dev/null /var/lib/t2center/tinydfr.lock
    chmod 600 /var/lib/t2center/tinydfr.lock 2>/dev/null || true # tighten stale 0644
    exec 8>/var/lib/t2center/tinydfr.lock
    flock -w 10 8 || { rm -f "$CONF.$$.t2center.tmp" 2>/dev/null || true; echo "reject: tiny-dfr writer lock busy" >&2; exit 5; }
# this cp used to run on EVERY apply — once a bad
# layout was installed, the only undo copy held exactly that bad state.
# Keep the first-touch backup (same rule as the daemon's tb-kernel.bak)
# undo always reaches a state that predates writes.
# if the daemon already keeps an OLDER first-touch copy
# t2center-daemon-bak, seed undo from IT — an editor backup made
# after the daemon wrote AdaptiveBrightness=false into the config would
# otherwise hand back the daemon-modified state, not the user's layout.
# fan/gpu/power refuse a symlink at the backup
# name before the first-touch copy class - [ ! -f ] follows
# links AND cp writes THROUGH a planted target. touchbar had neither.
# TOMCHK already created
# $CONF.$$.t2center.tmp by here — these exits left that root-owned temp
# orphaned in /etc/tiny-dfr (the flock path cleans up; symmetry now).
    if [ -L "$CONF.t2center-bak" ]; then
        echo "REFUSED: $CONF.t2center-bak is a symlink - remove it before applying" >&2; rm -f "$CONF.$$.t2center.tmp"; exit 4
    fi
    if [ -L "$CONF.t2center-daemon-bak" ]; then
        echo "REFUSED: $CONF.t2center-daemon-bak is a symlink - remove it before applying" >&2; rm -f "$CONF.$$.t2center.tmp"; exit 4
    fi
    if [ -f "$CONF" ] && [ ! -f "$CONF.t2center-bak" ]; then
        if [ -f "$CONF.t2center-daemon-bak" ]; then
            cp "$CONF.t2center-daemon-bak" "$CONF.t2center-bak"
        else
            cp "$CONF" "$CONF.t2center-bak"
        fi
    fi
# rolling pre-apply snapshot this verb's undo point; the
# first-touch backup below stays the explicit-undo anchor untouched.
# the SOURCE was guarded, the TARGET was not — cp writes
# THROUGH a symlink planted at the rollback-bak name (root write-through)
# and tb_rollback's own -L guard then refuses the restore it just poisoned.
# Guard both ends; a planted link skips the snapshot, never a blind write.
# rolling pre-apply snapshot this verb's undo point; the
# first-touch backup below stays the explicit-undo anchor untouched.
# the SOURCE was guarded, the TARGET was not — cp writes
# THROUGH a symlink planted at the rollback-bak name (root write-through)
# A FAILED SNAPSHOT MUST ABORT THE APPLY: tb_rollback falls back to the
# pristine first-touch copy when the snapshot is absent, so a swallowed
# cp failure (|| true) meant a later failed restart reverted EVERY
# layout the user built since first contact — the exact data loss the
# snapshot mechanism exists to prevent. CONF present = not first
# contact = snapshot mandatory.
    if [ -f "$CONF" ] && [ ! -L "$CONF" ]; then
      [ -L "$CONF.t2center-rollback-bak" ] && { echo "REFUSED: $CONF.t2center-rollback-bak is a symlink" >&2; rm -f "$CONF.$$.t2center.tmp"; exit 4; }
# plain cp writes THROUGH a symlink planted at the target name after the
# -L guard (root write-through) and leaves a half-written backup if it
# dies mid-copy. Same discipline as every other root write here: read
# the source via O_NOFOLLOW, write a private O_EXCL temp, rename onto
# the target. rename does not follow a planted link; the link is
# replaced by our regular file instead of being fed through it.
      python3 -I -c "
import os, stat, sys, time
src, dst, tmp = sys.argv[1], sys.argv[2], sys.argv[3]
fd=os.open(src,os.O_RDONLY|os.O_NOFOLLOW)
if not stat.S_ISREG(os.fstat(fd).st_mode): sys.exit(3)
data=b''
while True:
    chunk=os.read(fd,262145-len(data))
    if not chunk: break
    data+=chunk
    if len(data)>262144: sys.exit(4)
os.close(fd)
flags=os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW
try:
    fd=os.open(tmp,flags,0o600)
except FileExistsError:
    try:
        _st=os.lstat(tmp)
    except FileNotFoundError:
        _st=None
    if _st is not None and (not stat.S_ISREG(_st.st_mode)
                            or _st.st_uid!=os.getuid()
                            or time.time()-_st.st_mtime<3600):
        sys.exit('refusing: snapshot temp already exists (planted, foreign or live): ' + tmp)
    if _st is not None:
        os.unlink(tmp)
    try:
        fd=os.open(tmp,flags,0o600)
    except FileExistsError:
        sys.exit('snapshot temp reappeared after reaping a stale leftover: ' + tmp)
while data:
    data=data[os.write(fd,data):]
os.chmod(fd,0o644)
os.close(fd)
os.replace(tmp,dst)
" "$CONF" "$CONF.t2center-rollback-bak" "$CONF.t2center-rollback-bak.$$.snap" || { echo "REFUSED: cannot snapshot pre-apply config — refusing to install (rollback would restore the pristine first-touch copy)" >&2; rm -f "$CONF.t2center-rollback-bak.$$.snap" "$CONF.$$.t2center.tmp"; exit 4; }
    fi
    chmod 644 "$TTMP" && mv -f "$TTMP" "$CONF" || { rm -f "$TTMP"; echo "install failed" >&2; exit 1; }
# never report success when the restart failed — the config
# would sit applied but inert
# fan restores its backup on restart
# failure; touchbar used to leave the just-installed config in place
# over a dead tiny-dfr. Roll back to the first-touch backup.
    ( 9<&-; systemctl restart tiny-dfr ) || { echo "config installed, but tiny-dfr restart failed (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; tb_rollback; exit 1; }
# exit 0 from a systemd job is NOT proof — the
# is-active readback is the authority.
    unit_active tiny-dfr || { echo "error: tiny-dfr not active after restart (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; tb_rollback; exit 7; }
    echo "APPLIED service=$(systemctl is-active tiny-dfr 2>/dev/null)"
    ;;
  reset)
    helper_apply_lock touchbar || exit 5
    dirs_root_owned || exit 3
# Reset = load the FULL T2 Center default layout into /etc copy, never
# delete). factory/touchbar.toml has the complete set (F1-F12 + Print +
# Sleep + clock + battery; 11 media icons + clock — the distro template
# alone (bare F-keys) reads as "incomplete" to users.
    FACTORY=/usr/local/lib/t2center/factory/touchbar.toml
    [ -f "$FACTORY" ] || FACTORY=/usr/share/tiny-dfr/config.toml
    [ -f "$FACTORY" ] || { echo "factory config missing" >&2; exit 4; }
# lock moved out of RuntimeDirectory /run/t2center is
# deleted on every daemon stop/restart -> fresh inode -> broken mutex.
    install -d -m 700 /var/lib/t2center
    [ -e /var/lib/t2center/tinydfr.lock ] || install -m 600 /dev/null /var/lib/t2center/tinydfr.lock
    chmod 600 /var/lib/t2center/tinydfr.lock 2>/dev/null || true # tighten stale 0644
    exec 8>/var/lib/t2center/tinydfr.lock
    flock -w 10 8 || { rm -f "$CONF.$$.t2center.tmp" 2>/dev/null || true; echo "reject: tiny-dfr writer lock busy" >&2; exit 5; }
# this cp used to run on EVERY apply — once a bad
# layout was installed, the only undo copy held exactly that bad state.
# Keep the first-touch backup (same rule as the daemon's tb-kernel.bak)
# undo always reaches a state that predates writes.
# fan/gpu/power refuse a symlink at the backup
# name before the first-touch copy class - [ ! -f ] follows
# links AND cp writes THROUGH a planted target. touchbar had neither.
# TOMCHK already created
# $CONF.$$.t2center.tmp by here — these exits left that root-owned temp
# orphaned in /etc/tiny-dfr (the flock path cleans up; symmetry now).
    if [ -L "$CONF.t2center-bak" ]; then
        echo "REFUSED: $CONF.t2center-bak is a symlink - remove it before applying" >&2; rm -f "$CONF.$$.t2center.tmp"; exit 4
    fi
    if [ -L "$CONF.t2center-daemon-bak" ]; then
        echo "REFUSED: $CONF.t2center-daemon-bak is a symlink - remove it before applying" >&2; rm -f "$CONF.$$.t2center.tmp"; exit 4
    fi
    if [ -f "$CONF" ] && [ ! -f "$CONF.t2center-bak" ]; then
        if [ -f "$CONF.t2center-daemon-bak" ]; then
            cp "$CONF.t2center-daemon-bak" "$CONF.t2center-bak"
        else
            cp "$CONF" "$CONF.t2center-bak"
        fi
    fi
# the factory file is a distro-owned root input we mv onto the
# live config — run the same owner/size/TOML gate `set` applies.
    [ -L "$FACTORY" ] && { echo "reject: factory is a symlink" >&2; exit 2; }
    [ "$(stat -L -c %U "$FACTORY" 2>/dev/null)" = "root" ] || { echo "reject: factory not root-owned" >&2; exit 2; }
    [ "$(stat -L -c %s "$FACTORY" 2>/dev/null)" -le 262144 ] || { echo "reject: factory too large" >&2; exit 2; }
# unlike set, reset never bootstrapped the dir - on a
# machine without /etc/tiny-dfr the tmp open raised an uncaught
# FileNotFoundError masked as factory-TOML-invalid.
    install -d -m 755 /etc/tiny-dfr
    python3 -I - "$CONF.$$.t2center.tmp" "$FACTORY" <<'FACTCHK' || { rm -f "$CONF.$$.t2center.tmp"; echo "reject: factory TOML invalid" >&2; exit 2; }
import os, stat, sys, time
tmp, src = sys.argv[1], sys.argv[2]

def _legal_cont(s):
# continuation lines are only legal in their exact TOML
# shapes — quoted string, (negative) number, balanced "[..]," nested
# array, or "{..}," inline table. "-o flag" style garbage stays.
    if s[0] in ('"', "'"):
        return True
    if s[0].isdigit():
        return True
    if s[0] == "-" and len(s) > 1 and s[1].isdigit():
        return True
    if s[0] == "[" and s.rstrip(",").endswith("]"):
        return True
    if s[0] == "{" and s.rstrip(",").endswith("}"):
        return True
    return False

# touchbar:202: reset validated $FACTORY by path, then `install`
# RE-RESOLVED the same path — the two steps could disagree. Single open
# validated bytes == installed bytes.
try:
    fd = os.open(src, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
except OSError as e:
    sys.stderr.write("open: %s\n" % e)
    sys.exit(2)
try:
# the -L/-U/-s shell prechecks are a separate stat — verify on
# the OPENED inode (the established invariant), factory must be regular
# and root-owned.
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode):
        sys.stderr.write("open: not a regular file\n")
        sys.exit(2)
    if st.st_uid != 0:
        sys.stderr.write("open: not root-owned\n")
        sys.exit(2)
    data = b''
    while True:
        chunk = os.read(fd, 262145 - len(data))
        if not chunk:
            break
        data += chunk
        if len(data) > 262144:
            sys.stderr.write("open: source too large\n")
            sys.exit(2)
finally:
    os.close(fd)
try:
    import tomllib
except ImportError:
    try:
        import tomli as tomllib
    except ImportError:
        tomllib = None
if tomllib is not None:
    tomllib.loads(data.decode("utf-8"))
else:
# set has this guard since; reset was the unsynced
# twin - keep both fallback blocks identical.
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError as e:
        sys.exit("invalid utf-8: %s" % e)
    for ln, line in enumerate(text.splitlines(), 1):
        s = line.strip()
        if not s or s[0] == "#":
            continue
        if s[0] == "[" and not s.endswith(","):
# parity: array continuation "[1,2]," is not a header.
            if not s.endswith("]"):
                sys.exit("line %d: unbalanced section header" % ln)
            continue
# validator divergence / parity: same grammar as
# the set-path validator — bare quoted/numeric/array continuation
# lines are legal multi-line value syntax, not corruption.
        if "=" not in s and s not in ("]", "}") \
                and not _legal_cont(s):
            sys.exit("line %d: not a toml key line" % ln)
# an unterminated string still contains = and
# slipped the gross-corruption gate; tiny-dfr then failed on
# restart with the validated bytes already installed. Odd double
# quote count means a broken string: reject BEFORE installing.
# bare count('"') legal TOML with escaped
# quotes ('Title = "a\"b"' -> 3) and quotes inside comments
# 'k = "v" # sagte "hi' -> 3. Count only unescaped quotes outside
# an inline comment that starts outside a string.
        q = 0
        in_s = False
        esc = False
        cut = len(s)
        for i2, c in enumerate(s):
            if esc:
                esc = False
            elif c == "\\":
                esc = True
            elif c == '"':
                in_s = not in_s
                q += 1
            elif c == "#" and not in_s:
                cut = i2
                break
        if q % 2:
            sys.exit("line %d: unbalanced quotes: %s" % (ln, s[:40]))
# validated bytes go out exactly as read (DESIGNED 0644 like `set`)
# predictable name -> O_EXCL per the project invariant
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
FACTCHK
# os.open mode is umask-clamped (pkexec root shell can run 0077)
# make the 0644 design explicit like `set` does.
# same rolling snapshot before `reset` overwrites the live layout.
# the SOURCE was guarded, the TARGET was not — cp writes
# THROUGH a symlink planted at the rollback-bak name (root write-through)
# and tb_rollback's own -L guard then refuses the restore it just poisoned.
# Guard both ends; a planted link skips the snapshot, never a blind write.
# rolling pre-apply snapshot this verb's undo point; the
# first-touch backup below stays the explicit-undo anchor untouched.
# the SOURCE was guarded, the TARGET was not — cp writes
# THROUGH a symlink planted at the rollback-bak name (root write-through)
# A FAILED SNAPSHOT MUST ABORT THE APPLY: tb_rollback falls back to the
# pristine first-touch copy when the snapshot is absent, so a swallowed
# cp failure (|| true) meant a later failed restart reverted EVERY
# layout the user built since first contact — the exact data loss the
# snapshot mechanism exists to prevent. CONF present = not first
# contact = snapshot mandatory.
    if [ -f "$CONF" ] && [ ! -L "$CONF" ]; then
      [ -L "$CONF.t2center-rollback-bak" ] && { echo "REFUSED: $CONF.t2center-rollback-bak is a symlink" >&2; rm -f "$CONF.$$.t2center.tmp"; exit 4; }
# plain cp writes THROUGH a symlink planted at the target name after the
# -L guard (root write-through) and leaves a half-written backup if it
# dies mid-copy. Same discipline as every other root write here: read
# the source via O_NOFOLLOW, write a private O_EXCL temp, rename onto
# the target. rename does not follow a planted link; the link is
# replaced by our regular file instead of being fed through it.
      python3 -I -c "
import os, stat, sys, time
src, dst, tmp = sys.argv[1], sys.argv[2], sys.argv[3]
fd=os.open(src,os.O_RDONLY|os.O_NOFOLLOW)
if not stat.S_ISREG(os.fstat(fd).st_mode): sys.exit(3)
data=b''
while True:
    chunk=os.read(fd,262145-len(data))
    if not chunk: break
    data+=chunk
    if len(data)>262144: sys.exit(4)
os.close(fd)
flags=os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW
try:
    fd=os.open(tmp,flags,0o600)
except FileExistsError:
    try:
        _st=os.lstat(tmp)
    except FileNotFoundError:
        _st=None
    if _st is not None and (not stat.S_ISREG(_st.st_mode)
                            or _st.st_uid!=os.getuid()
                            or time.time()-_st.st_mtime<3600):
        sys.exit('refusing: snapshot temp already exists (planted, foreign or live): ' + tmp)
    if _st is not None:
        os.unlink(tmp)
    try:
        fd=os.open(tmp,flags,0o600)
    except FileExistsError:
        sys.exit('snapshot temp reappeared after reaping a stale leftover: ' + tmp)
while data:
    data=data[os.write(fd,data):]
os.chmod(fd,0o644)
os.close(fd)
os.replace(tmp,dst)
" "$CONF" "$CONF.t2center-rollback-bak" "$CONF.t2center-rollback-bak.$$.snap" || { echo "REFUSED: cannot snapshot pre-apply config — refusing to install (rollback would restore the pristine first-touch copy)" >&2; rm -f "$CONF.t2center-rollback-bak.$$.snap" "$CONF.$$.t2center.tmp"; exit 4; }
    fi
    chmod 644 "$CONF.$$.t2center.tmp" && mv -f "$CONF.$$.t2center.tmp" "$CONF" || { rm -f "$CONF.$$.t2center.tmp"; echo "reject: factory install failed" >&2; exit 1; }
# reset was the last success-lying path under pkexec
# same rollback as `set` when the restart dies.
    ( 9<&-; systemctl restart tiny-dfr ) || { echo "factory config installed, but tiny-dfr restart failed (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; tb_rollback; exit 1; }
# same is-active authority rule as `set`/`restart`
    unit_active tiny-dfr || { echo "error: tiny-dfr not active after restart (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; tb_rollback; exit 7; }
    echo "RESET factory config loaded (backup: $CONF.t2center-bak)"
    ;;
  restart)
# Emergency restart of the daemon (e.g. bar black/frozen). Config untouched.
# same class as the backlight helper: a failed systemd
# job used to exit 0 and the GUI toasted success on a dead tiny-dfr.
# shared verb lock: systemd serialises the unit's restart job, but this
# keeps the verb atomic against the daemon route too (a concurrent set
# writes the config then restarts; the lock orders the whole sequence).
    helper_apply_lock touchbar || exit 5
    ( 9<&-; systemctl restart tiny-dfr ) || { echo "error: tiny-dfr failed to restart (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; exit 7; }
    unit_active tiny-dfr || { echo "error: tiny-dfr not active after restart (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; exit 7; }
    echo "RESTARTED service=$(systemctl is-active tiny-dfr 2>/dev/null)"
    ;;
  repair)
# The OLED panel itself can wedge kernel: appletbdrm "Failed to send
# message 110". Restarting tiny-dfr does NOT fix that: the USB
# function must be re-enumerated (config 0 -> 2, the udev rule's trick)
# then the backlight is re-enabled and the daemon restarted.
# shared verb lock (same reasoning as restart): re-enumeration and the
# restart after it must not interleave with a concurrent set/restart.
    helper_apply_lock touchbar || exit 5
    DEV=""
    for d in /sys/bus/usb/devices/*/; do
      if [ "$(cat "$d/idVendor" 2>/dev/null)" = "05ac" ] && \
         [ "$(cat "$d/idProduct" 2>/dev/null)" = "8302" ]; then DEV=${d%/}; break; fi
    done
    [ -n "$DEV" ] || { echo "repair: touch bar usb device not found" >&2; exit 3; }
    echo 0 > "$DEV/bConfigurationValue" || true
    sleep 1
    echo 2 > "$DEV/bConfigurationValue" || exit 4
    sleep 2
# NOTE: on this driver bl_power uses VESA semantics (0=ON, 1=OFF) — writing
# 1 there KILLS the bar. Only raise brightness (0..max), never bl_power.
    BL=/sys/class/backlight/appletb_backlight
    if [ -f "$BL/brightness" ] && [ -f "$BL/max_brightness" ]; then
      cat "$BL/max_brightness" > "$BL/brightness" || true
    fi
    ( 9<&-; systemctl restart tiny-dfr ) || { echo "error: tiny-dfr failed to restart (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; exit 7; }
    unit_active tiny-dfr || { echo "error: tiny-dfr not active after repair (service=$(systemctl is-active tiny-dfr 2>/dev/null))" >&2; exit 7; }
    echo "REPAIRED usb=re-enumerated service=$(systemctl is-active tiny-dfr 2>/dev/null)"
    ;;
  *)
    echo "usage: $0 status | set <src.toml> | reset | restart | repair" >&2
    exit 2
    ;;
esac
