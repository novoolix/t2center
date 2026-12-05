#!/bin/sh
# Shared per-verb apply lock for every privileged helper.
# Sourced (never exec'd) by t2center-{gpu,power,fan,backlight,touchbar}-apply.sh.
#
# Why this exists as ONE file: the daemon serialises a verb only inside
# itself (its per-command mutex). The pkexec fallback and manual root
# runs bypass that mutex entirely: two applies of the SAME verb can
# then interleave on the very config files they rewrite. The gpu verb
# had a shell flock covering every route; the five daemon-routed
# NOTE on tag isolation: lighting and touchbar lock SEPARATELY by
# design: they write disjoint config files, and the daemon's
# per-command lock already serialises their routed runs. Both may
# systemctl-restart tiny-dfr; two restarts racing are idempotent
# (each leaves the service running with the freshest config), so no
# shared tag is needed for that overlap.
# verbs did not, which left the same documented race open for them.
# One shared function closes the gap uniformly: whoever holds the flock
# is the only apply of that verb running, on every route.
#
# Sourced by dash helpers (gpu/power/fan) and bash helpers
# (backlight/touchbar) alike; the local keyword below is supported by
# both (dirs_root_owned in the gpu helper already relies on it).

helper_apply_lock() {
# $1 = short verb tag used as the lock file name (gpu, power, fan,
# lighting, touchbar). Kept per-verb on purpose: unrelated verbs share
# no files and must not block each other.
# every name below is local: this file is SOURCED into five helpers and
# a leaked _bal_* global could collide with a host variable. dash and
# bash both support local (dirs_root_owned already uses it).
  local _bal_verb _bal_qd _bal_lock _bal_owner _bal_holders _bal_acl _bal_gout
  _bal_verb=$1
# the tag builds a path under /run/lock and lands in refusal messages.
# every caller passes a hardcoded literal today; keep a future caller
# from turning an unsanitised value into a traversal under root exec.
  case "$_bal_verb" in
    ''|*[!a-z]*)
      echo "reject: invalid apply verb tag" >&2
      return 1;;
  esac
  # mkdir WITHOUT -p is the arbiter between CONCURRENT root helpers.
  # The old order (check foreign -> quarantine -> mkdir) raced against a
  # second helper doing the same thing at the same moment: different
  # verbs run in parallel (the daemon's per-verb mutex does not cover
  # cross-verb, the polkit route not at all), so B could pass the
  # missing/foreign check while A had just created the live dir, then
  # mv A's fresh root-owned dir into its quarantine and unlink A's lock
  # file mid-run: both proceeding with divergent lock states. Exactly
  # one mkdir succeeds; a process whose mkdir FAILED may quarantine only
  # a path that is STILL foreign on re-read, so a just-created live dir
  # is never moved.
  if ! mkdir -m 700 /run/lock/t2center 2>/dev/null; then
    # mkdir failed: the path exists or /run is unwritable. Serialise the
    # inspect/reclaim step behind a bootstrap flock: two helpers doing a
    # fresh-boot reclaim at the same instant can otherwise quarantine
    # and recreate past each other between every pair of steps. The fd
    # is opened <> (create, NEVER truncate) and its content is never
    # read: a pre-planted symlink there merely advisory-locks some
    # other inode, which cannot corrupt anything, and no write ever
    # follows. A hostile NON-root user holding this lock forever used
    # to be a reason to refuse: refusing here would be a user-DoS on
    # the reclaim itself, so a lock timeout falls through to the
    # best-effort re-checked path below: narrower, never worse.
    if [ "$(id -u)" = 0 ]; then
      # The bootstrap lock must sit where a hostile local user cannot
      # plant ANYTHING: /run/lock is 1777, and every shape planted
      # there (a file they hold flock'd forever, a directory that
      # makes open fail EISDIR, a symlink onto their own inode)
      # defeats a lock that merely opens the path: while every
      # root-side "clear it and recreate" fix races the very
      # concurrent-helper case the lock exists for (renaming a live
      # lock away makes the two helpers flock DIFFERENT inodes, the
      # serialisation silently gone). The private 0700 dir therefore
      # goes under the root-owned state dir: a non-root user cannot
      # create anything there, so there is nothing to reclaim and no
      # rename race: one stable inode, forever. It also stays
      # writable inside the daemon's ProtectSystem=strict sandbox
      # (/run would be read-only there, only its own dedicated dirs
      # are not). mkdir failing just means the dir already exists
      # (created earlier this boot or by a concurrent root helper).
      # Which IS THEN VERIFIED below: only a root-owned 0700 dir
      # gets opened; a foreign pre-seed is never touched and the
      # reclaim falls through to the re-checked best-effort path.
      # The old /run/lock/.t2c-bootstrap is abandoned: never opened
      # again, it can hold nothing hostage.
      mkdir -m 700 /var/lib/t2center/lock 2>/dev/null || true
      # the defence rests on this dir being root-owned (nothing
      # hostile can exist under it). mkdir succeeding proves that
      # (its parent is root-owned); mkdir FAILING does not: a
      # pre-existing foreign dir would be silently accepted. Verify
      # instead: a non-root dir gets no flock at all and falls
      # through to the re-checked best-effort path below.
      if [ -d /var/lib/t2center/lock ] && [ ! -L /var/lib/t2center/lock ] \
         && [ "$(stat -c '%u %a' /var/lib/t2center/lock)" = "0 700" ]; then
        # The braces are REQUIRED: `exec <redirs>` without a command makes
        # its own redirections PERMANENT for the whole script, so a bare
        # `exec 8<>... 2>/dev/null` sends every later error message of
        # every verb into /dev/null (silent rc=1). A group scopes the
        # stderr silencer to the open attempt and keeps fd 8 open.
        if { exec 8<>/var/lib/t2center/lock/bootstrap; } 2>/dev/null; then
          if [ -e /proc/self/fd/8 ]; then flock -w 5 8 || true; fi
        fi
      fi
    fi
    if [ -L /run/lock/t2center ] || [ ! -d /run/lock/t2center ] || [ "$(stat -c '%u' /run/lock/t2center)" != "0" ]; then
# /run/lock is 1777: on a fresh box (or after /run/lock was cleared) any
# local user may pre-seed this path: either as a directory they own or
# as a plain symlink: and an owner gate alone would then refuse the
# verb FOREVER. That is a trivial persistent DoS on the whole verb, and
# it must be reclaimed, not reported: this runs as root.
# Check-then-act on an attacker-writable parent is its own race, so the
# reclaim never rm's the checked path: rename it away first. rename(2)
# never FOLLOWS the final component, so a planted symlink is moved as a
# link with nothing inside it touched, and a root-owned live dir can
# never land here because the sticky bit bars a user from renaming it.
# mktemp -d (O_EXCL): the quarantine name is unguessable AND its
# creation fails if anything is already there: an attacker can never
# pre-plant a symlink at the destination. mv then moves the foreign
# tree (or link) INTO the fresh private dir, and the whole dir goes
# away below the live path, out of every later check. A concurrent
# helper's mv may race this one: exactly one mv finds the path, the
# other's mv simply fails (guarded) and its mkdir below then either
# wins or loses to the winner's dir: the final recheck decides.
    if [ "$(id -u)" = 0 ]; then
      _bal_qd=$(mktemp -d /run/lock/.t2c-quar.XXXXXXXX 2>/dev/null) || _bal_qd=""
      [ -n "$_bal_qd" ] && { if mv -f /run/lock/t2center "$_bal_qd/t2center" 2>/dev/null; then
          echo "note: /run/lock/t2center was foreign-owned or a symlink: it was quarantined into $_bal_qd and removed; every apply verb recreates it root-owned" >&2
        fi; rm -rf "$_bal_qd" 2>/dev/null || true; }
    fi
    fi
    mkdir -m 700 /run/lock/t2center 2>/dev/null || true
    # the bootstrap lock only guards the inspect/reclaim steps above:
    # release it before the verb's own fd 9 acquire so it is never
    # inherited by children or held across the whole apply.
    if [ -e /proc/self/fd/8 ]; then { exec 8>&-; } 2>/dev/null || true; fi
  fi
  if [ -L /run/lock/t2center ] || [ ! -d /run/lock/t2center ] || [ "$(stat -c '%u' /run/lock/t2center)" != "0" ]; then
# reclaim above failed (not root, or /run unwritable): refuse rather
# than run under a path someone else can steer.
    echo "reject: /run/lock/t2center missing, not root-owned, or a symlink: refusing to change anything" >&2
    return 1
  fi
# the whole anti-plant defence rests on this dir being 0700, but
# mkdir -m only applies at creation: a dir left behind 0755/0777 by an
# older version would reopen the plant-symlink window. Normalise the
# mode instead of assuming it, and refuse if normalisation failed.
# octal 700 alone is not the whole story: a POSIX ACL can grant write
# to others while %a still reads 700. Strip any ACL first (a no-op
# when none exists) so the mode check means what it says.
# the strip silently collapses on a box without the acl package:
# an ACL-granted write would then survive a clean-looking 700. If
# setfacl exists, strip and verify. Without it, fall back to getfacl
# (same package, but be explicit): and when even that is missing,
# refuse rather than trust the bare mode bits.
  # the documented contract is "refuse rather than trust the bare mode
  # bits" when ACL state cannot be inspected: without BOTH tools an ACL
  # could be present (created earlier, or by another tool) and invisible
  # to the mode gate. The acl package is a hard dependency of this
  # defence: no tools, no mutating verb runs.
  if ! command -v setfacl >/dev/null 2>&1 || ! command -v getfacl >/dev/null 2>&1; then
    echo "reject: setfacl/getfacl (acl package) are required to audit /run/lock/t2center: refusing to change anything; install the acl package (install.sh warns about this at install time)" >&2
    return 1
  fi
# -bk, not -b: POSIX says -b removes ACCESS entries only and leaves
# DEFAULT (inherited) entries alone: a leftover writable default: mask
# would then survive every strip and refuse this verb forever through
# the audit below. -k clears the default list together with -b.
  # strip-then-audit is ONE invariant pair and runs unconditionally:
  # a re-applied default: mask or access entries from an earlier system
  # state (package upgrades, admin tooling, an older build) get cleared
  # on every verb instead of being trusted away. The cost is one
  # syscall-pair on a path that already spawns root helpers; the
  # alternative: auditing first and only stripping on a hit: would
  # make the audit the only thing standing between a stale writable
  # mask and a locked-out apply, and every future lock file would
  # inherit whatever the strip skipped. Deliberately unconditional.
  setfacl -bk /run/lock/t2center 2>/dev/null || true
# verify whenever getfacl can see the ACL (also covers setfacl having
# failed its strip, and ACLs -b could not remove). Both tools ship in
# the acl package, but the strip path must never be its own proof.
# audit NAMED entries AND the mask: a mask line can grant write even
# after entries were stripped, and setfacl -b runs under || true (a
# silent strip failure would otherwise hide behind a clean-looking
# 700). Named read-only entries are benign and do NOT refuse; the
# message only claims what is true: a strip left something writable
# visible, whatever it was.
# exit status decides, not output: empty could mean a clean dir OR a
# failed getfacl (vanished path, unreadable). Failure refuses: the
# contract is "refuse rather than trust the bare mode bits". default:
# lines join the audit too: -bk strips them, so a surviving
# writable DEFAULT entry means the strip failed and every future lock
# file would inherit it.
  # the assignment IS the simple command: under the sourcing helper's
  # `set -e` a failing $(...) exits the script before any $? capture:
  # the if form keeps the refusal's classification (rc 1, reject) alive.
  if ! _bal_gout=$(getfacl -p /run/lock/t2center 2>/dev/null); then
    echo "reject: getfacl cannot audit /run/lock/t2center: refusing to change anything" >&2
    return 1
  fi
  # an effective write through an ACL needs a NAMED entry carrying w:
  # the mask line is the upper bound (mask::rwx with only read-only
  # named entries grants nothing), so refusing on mask alone would shut
  # out every healthy ACL'd directory, and refusing on a raw text grep
  # would refuse forever over a user simply named ...w... (show,
  # newton): the exact permanent lockout this audit exists to catch. awk strips the default: prefix and reports only named
  # user/group entries whose PERMISSIONS column carries w; the base
  # user::/group::/other:: lines stay out of this audit because the
  # mode-700 gate below governs them directly.
  _bal_acl=$(printf '%s\n' "$_bal_gout" | awk -F: '
    { line=$0; sub(/^default:/,"",line) }
    # named user/group entries come out of getfacl as `group:staff:rw-`
    # (3 fields, perms last); the double-colon form seen in some manual
    # setfacl spellings splits wider but still keeps the permissions
    # in the FINAL field. Testing a fixed index (4) missed every real
    # entry: match on the last field instead, which is the permission
    # column in both spellings.
    # mask:: joins the audit, other:: deliberately does not: the base
    # user::/group::/other:: lines exist on EVERY dir, ACL or not, so
    # auditing other:: would reject every healthy one: its write bits
    # are exactly the mode bits the 0700 gate below governs. mask:: is
    # different: getfacl only prints it when an EXTENDED ACL is in
    # effect, and after the unconditional -bk strip none should remain
    # at all: a surviving mask:: (or a stripped default:mask::, which
    # the sub above normalises into the same shape) proves the strip
    # did not take and is the upper bound every named entry acts
    # through, so it must refuse.
    (line ~ /^(user|group):[^:]+:/ || line ~ /^mask::/) {
      n=split(line,f,":")
      if (n >= 3 && f[n] ~ /w/) print line
    }')
  case "$_bal_acl" in
    *[w]*)
      echo "reject: /run/lock/t2center shows a writable POSIX ACL (strip did not clear it): refusing to change anything" >&2
      return 1;;
  esac
  # read-only named entries are benign but worth naming; they live in
  # the raw output because the writable filter above drops them.
  if [ -z "$_bal_acl" ] && printf '%s\n' "$_bal_gout" | grep -qE '^(default:)?(user|group):[A-Za-z0-9_.-]+:'; then
    echo "note: $_bal_verb lock dir keeps read-only named ACL entries after stripping; mode gate still applies" >&2
  fi
  if [ "$(stat -c '%a' /run/lock/t2center)" != "700" ]; then
    chmod 700 /run/lock/t2center 2>/dev/null || true
    if [ "$(stat -c '%a' /run/lock/t2center)" != "700" ]; then
      echo "reject: /run/lock/t2center is not mode 700: refusing to change anything" >&2
      return 1
    fi
  fi
# already holding this verb's lock in THIS process: succeed without
# re-opening fd 9. While 9 stays open on our own OFD a reopen would
# merely re-point the same descriptor, but a helper that ever closed
# 9 mid-run would EBUSY itself on a fresh OFD with no other runner
# around. The verb tag is validated [a-z]+ above, so matching it
# inside a space-separated marker list needs no eval; ${VAR:-} keeps
# set -u happy on a first acquire.
  case " ${_BAL_HELD:-} " in *" $_bal_verb "*) return 0;; esac
# fd 9 carries WHICHEVER verb was acquired first: a second, DIFFERENT
# verb in the same process would exec 9<> onto a new lock and silently
# DROP the flock still credited in _BAL_HELD: a later call for the
# first verb would then early-return believing a lock it no longer
# holds. Today every helper is single-verb, but this file is
# documented as shared: refuse loudly instead of losing a lock.
  if [ -n "${_BAL_HELD:-}" ]; then
    echo "reject: $_bal_verb lock refused: this process already holds another apply lock ($_BAL_HELD) on the same fd" >&2
    return 1
  fi
  _bal_lock=/run/lock/t2center/$_bal_verb.apply.lock
  if [ -L "$_bal_lock" ]; then
    echo "reject: $_bal_lock is a symlink: refusing to change anything" >&2
    return 1
  fi
# dash exits the script on a failed exec redirection, so verify the
# open in a subshell first: the reject then comes out as a message.
# 9<> (O_RDWR, NO truncation), not 9> (O_TRUNC): the flock lives on the
# INODE so either open serialises fine, but the holder stamp below is
# informational content INSIDE the file: a truncating open by a busy
# second caller would erase the very name the refusal wants to print.
  # fd 9 must be OURS. If the sourcing environment already holds a
  # descriptor there, exec silently re-points it, flock lands on the
  # foreign inode and _BAL_HELD credits a lock that guards nothing.
  # This library owns fd 9 exclusively (every apply lock in every
  # helper routes through here; the helpers open no fds themselves:
  # staged-payload opens happen inside subprocesses), so a live fd 9
  # here can only be inherited garbage. The probe is a /proc lookup,
  # NOT a `: 9<&9` dup test: dupping a CLOSED fd reports success in
  # both bash 5.2 and dash (probed live), so the dup form would refuse
  # every healthy apply. /proc/self/fd/9 exists exactly when the
  # descriptor is live in either shell.
  if [ -e /proc/self/fd/9 ]; then
    echo "reject: fd 9 already open in this environment: apply lock would clobber it; refusing to change anything" >&2
    return 1
  fi
  if ! ( exec 9<>"$_bal_lock" ) 2>/dev/null; then
    echo "reject: cannot open the apply lock: refusing to change anything" >&2
    return 1
  fi
# flock (util-linux) IS the lock: without the binary the busy check
# below would answer with rc 127 (command not found), every apply
# would fall into the "another run is active" refusal and the message
# would send the operator hunting for a concurrent process that never
# existed. Name the real cause, same as the acl-tools check above.
  if ! command -v flock >/dev/null 2>&1; then
    echo "reject: flock (util-linux) is missing: the apply lock cannot exist without it; refusing to change anything" >&2
    exec 9<&-
    return 1
  fi
# if the REAL open fails after the subshell test passed (EMFILE, or the
# path changed between the two opens), the bare exec trips the CALLER's
# set -e: under fan's set -eu the script aborts with the shell's rc=2
# instead of the helper's exit 5. Accepted deliberately: the abort
# happens BEFORE any mutation (the caller's gate ordering), so it is
# fail-closed with a less precise code, and no || guard here could
# distinguish a refusal from a plant anyway.
  exec 9<>"$_bal_lock"
# INHERITANCE DISCIPLINE: read before adding any spawn below.
# bash has no way to mark fd 9 FD_CLOEXEC: a helper process (python,
# perl, …) that fcntl-s its own inherited copy only flags the COPY in
# its own fd table: the parent shell's descriptor, and every LATER
# child of the shell, stay unflagged. (An earlier `python3 -c` fcntl
# call sat here; it changed nothing and has been removed rather than
# left as a false comfort.)
# The working pattern is the explicit subshell close: any LONG-LIVED
# child (update-grub, mkinitramfs, systemctl restart jobs, service
# starts) must be spawned as `( 9<&-; cmd )` so it never carries the
# flocked descriptor: otherwise it parks the inode until IT exits and
# the next apply is refused while the holder scan names a dead PID.
# Short-lived children (echo, stat, validators) inherit harmlessly:
# they exit before anyone waits on the lock.
# If a straggler still holds an inherited fd 9, the case errs
# conservative: a later apply is refused instead of two racing. To keep the conservative case ACTIONABLE rather than
# mystifying, the holder records itself in the lock file right after
# acquisition (content is informational only: the lock lives on the
# inode), and a busy refusal names the recorded holder so the operator
# can find and deal with a stuck root process instead of guessing.
  if ! flock -n 9; then
    # the stamp names the LAST acquirer: if it exited but left an
    # inherited fd 9 in a live grandchild (update-grub stragglers),
    # the named PID is dead and the operator can act on nothing.
    # Name the CURRENT holders instead: any live process with this
    # lock path open on any fd is one. One /proc glob on the refusal
    # path only; a missing or stale hit falls back to the stamp.
    # close OUR fd 9 FIRST: the flock just failed, so the lock is not
    # ours, and an open fd 9 would make this very scan list the just-
    # refused process as a holder: pointing the operator at the wrong
    # PID. After the close the scan names only other processes; $$ is
    # filtered as belt and braces for the forking scanner.
    exec 9<&-
    # find walks each /proc/<pid>/fd itself: the glob yields ONE
    # argument per process (not per fd: a per-fd glob can exceed
    # ARG_MAX on a busy box and silently produce an empty list), and
    # -lname matches the symlink target exactly, without parsing ls
    # columns whose layout varies between implementations. Matching the
    # path string rather than the inode is complete here: every holder
    # opens this lock through this one path, and the lock lives in a
    # root-owned 0700 directory, no other process can plant a
    # hardlink or a relative alias to it, so no second open path
    # exists to miss.
    _bal_holders=$(find /proc/[0-9]*/fd -lname "$_bal_lock" 2>/dev/null | awk -F/ '{print $3}' | grep -vw "$$" | sort -u | tr '\n' ' ')
    # || -assignment: a plain failing command substitution here would
    # trip the sourcing helper's set -e and end the verb with the
    # shell's generic rc instead of the intended refusal below (the
    # lock file CAN vanish between our open and this read).
    _bal_owner=$(sed -n '1s/[[:space:]]*$//p' "$_bal_lock" 2>/dev/null) || _bal_owner=
    if [ -n "$_bal_holders" ]; then
      # live holder PIDs beat the stamp: the stamp may name a process
      # that exited while an inherited fd 9 stayed alive downstream
      echo "reject: another $_bal_verb apply run is active (fd held by pid(s): ${_bal_holders% }): refusing to change anything" >&2
    elif [ -n "$_bal_owner" ]; then
      echo "reject: another $_bal_verb apply run is active ($_bal_owner): refusing to change anything" >&2
    else
      echo "reject: another $_bal_verb apply run is active: refusing to change anything" >&2
    fi
    # fd 9 was already closed above before the holder scan; the lock
    # itself was never taken on this path, so a same-process retry
    # starts from the clean probe state.
    return 1
  fi
# stamp on the held fd: the previous holder's line may be LONGER than
# ours, and a bare printf at offset 0 would leave its tail behind on
# line 1 (a corrupted-looking holder in the next refusal). Shell has no
# portable ftruncate and a path reopen would race the next waiter, so
# pad every stamp to a fixed 120 bytes: the write fully overwrites any
# previous stamp (all are written by this same rule), and the refusal
# reader strips trailing spaces.
  printf '%-120s\n' "$(printf '%s pid %s' "$_bal_verb" "$$")" >&9 2>/dev/null || true
# the marker lives in the HOST script's namespace, not the local set:
# it must survive the function return so a second helper_apply_lock
# call for the same verb in the same process sees it.
  _BAL_HELD="${_BAL_HELD:-} $_bal_verb"
  return 0
}