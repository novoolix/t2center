#!/bin/sh
# t2center dGPU health helper (run via the control daemon, or directly when already root).
# Usage: t2center-gpu-apply.sh <status|repair>
# status reads live state only. repair fixes a GPU setup broken by an earlier
# change: it recovers the boot config from its snapshot, removes a dGPU
# blacklist that contradicts the display wiring, keeps the connector
# mitigation in the grub defaults, and rebuilds every installed kernel's
# initrd — then verifies each one actually carries the storage driver the
# root device needs.
# A toggle that never finishes writing its initramfs bricked a real MacBookPro16,1 this
# way (33 MB initrd with ZERO modules -> 'ALERT! UUID=... does not exist'); repair is
# the way back out of that state, and it verifies instead of trusting update-initramfs.
set -eu
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin
BL="/etc/modprobe.d/blacklist-amdgpu.conf"
ACT="${1:-}"

# consistency: gpu writes /etc/modprobe.d and /etc/default/grub
# without the dir-integrity gate the other helpers got.
dirs_root_owned() {
  local d u m
# etc itself joined the list — both conf writes go
# through it and fan/backlight/touchbar already guard it; a symlinked /etc
# made the two dirs' root-ownership check meaningless.
  for d in /etc /etc/modprobe.d /etc/default /boot /boot/grub; do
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
# the boot config FILE itself, not just its dirs: dir gates stop a user
# from planting files inside root-owned dirs, but a misinstalled or
# hand-chowned grub.cfg (e.g. owned by an update tool's service user,
# or group-writable) is rewritten, snapshotted and mv'd by this verb
# without ever being an "inode someone planted". Same owner/write bar.
  if [ -e "$GRUBCFG" ] && [ ! -L "$GRUBCFG" ]; then
    if [ "$(stat -c '%u' "$GRUBCFG" 2>/dev/null)" != "0" ]; then
      echo "reject: $GRUBCFG is not root-owned — fix ownership before applying" >&2
      return 1
    fi
    if find "$GRUBCFG" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$GRUBCFG"; then
      echo "reject: $GRUBCFG is group/world-writable — chmod go-w before applying" >&2
      return 1
    fi
  fi
  return 0
}

# EFI gpu-power-prefs: 4-byte attribute header + value; 1 = Intel-first.
# rc: 0 = confirmed Intel, 1 = confirmed a value that is NOT Intel,
# 2 = nothing readable (no efivar, or a corrupt one). An existing file
# whose bytes cannot be read must NOT count as "confirmed not Intel" —
# it proves nothing, and acting on it could silently undo a chosen
# dGPU-off state.
# the canonical Intel-first routing value as the od decimal token
# string (";1;0;0;0"): EVERY verdict in this helper — probe, write
# verification, signal handler — compares against this one definition,
# so no drift between copies can silently split the truth standard.
mux_canonical() {
  printf '\001\000\000\000' | od -A n -t u1 | tr -s ' ' ';'
}
mux_intel() {
  # the WHOLE 4-byte value must equal the canonical Intel-first
  # little-endian 01 00 00 00 — a value with the low byte set but
  # anything else non-zero is corrupt, and corrupt counts as
  # non-Intel so the repair rewrites the canonical form.
  _muxe=$(mux_canonical)
  _muxv=""
  for f in /sys/firmware/efi/efivars/gpu-power-prefs-*; do
    [ -f "$f" ] || continue
    _muxv=$(od -A n -t u1 -j 4 -N 4 "$f" 2>/dev/null | tr -s ' ' ';')
    case "$_muxv" in
      '') continue ;; # unreadable/corrupt entry: keep searching
      "$_muxe") return 0 ;;
      *) return 1 ;;
    esac
  done
  return 2
}

panel_drv() {
  for c in /sys/class/drm/card*-eDP-*; do
    [ -e "$c" ] || continue
    card=${c%%-*} # card1-eDP-1 -> card1
    d="$card/device/driver"
    if [ -e "$d" ]; then
      basename "$(readlink "$d")"
      return
    fi
  done
  echo unknown
}
# Resolve the block backing the mounted root to the storage DRIVERS it
# needs — nvme here, ahci/sd_mod/virtio_blk on other machines, every
# layer of an LVM/md stack at once. A correct initrd must carry each of
# them or that boot drops to 'ALERT! UUID=... does not exist', so the
# repair must demand exactly what THIS machine's root requires instead
# of hard-coding nvme (t2 machines have shipped non-nvme roots too).
# Walks each block device's sysfs parents for a driver link;
# device-mapper/md layers have none, so their physical members are
# queued as well. Prints one driver name per line; when sysfs says
# nothing the output is empty and the caller switches to the
# undetermined-root rule: the initrd must carry at least one
# well-known storage driver, because demanding nvme here would
# punish a SATA machine while demanding nothing waves a
# module-free initrd through.
root_drv() {
  _src=$(findmnt -no SOURCE / 2>/dev/null) || return 1
  [ -b "$_src" ] || return 1
  _mm=$(stat -c '%t:%T' "$_src" 2>/dev/null) || return 1
# %t/%T are hex; anything but plain hex would poison the arithmetic
case "$_mm" in
  *[!0-9a-fA-F:]*|'') return 1 ;;
esac
  _q=$(readlink -f "/sys/dev/block/$((0x${_mm%%:*})):$((0x${_mm##*:}))") || return 1
  _seen=0
  while [ -n "$_q" ] && [ "$_seen" -lt 32 ]; do
    _blk=${_q%% *}
    if [ "$_q" = "$_blk" ]; then _q=""; else _q=${_q#* }; fi
    _seen=$((_seen+1))
    _cur=$_blk
    _i=0
    while [ "$_i" -lt 8 ]; do
      if [ -e "$_cur/device/driver" ]; then
        basename "$(readlink -f "$_cur/device/driver")"
        break
      fi
      [ "$_cur" = /sys ] && break
      _cur=$(dirname "$_cur")
      _i=$((_i+1))
    done
    # device-mapper / md layers have no driver of their own: queue
    # their physical members and resolve those too.
    for _s in "$_blk"/slaves/*/; do
      [ -d "$_s" ] || continue
      _q="$_q $(readlink -f "$_s")"
    done
  done
# Members still queued when the bound was hit: the driver list is
# demonstrably incomplete. Returning nothing switches the caller to
# the undetermined-root rule instead of trusting a truncated stack.
  [ -n "$_q" ] && return 1
  return 0
}
# True when a kernel carries this storage driver built in: then a
# correct initrd holds NO module for it and demanding one would fail a
# healthy machine forever. The t2 kernels keep their root storage as a
# module, but the check must not assume that about every install. The
# builtin list writes bare module names on some kernels and .ko (with
# optional compression) on others, so accept both.
drv_builtin() {
  local _f=$1 _d=$2
  [ -f "$_f" ] || return 1
  grep -qE "/${_d}(\.ko(\.(zst|xz|gz))?)?$" "$_f"
}
# mux_restore's unlock window, tracked so an unexpected shell death
# (a set -e abort — no signal, so no trap handler runs) still re-pins
# the firmware variable through the repair route's EXIT trap. The
# signal handlers below re-pin directly; this guard is the catch-all
# for every route that arms it — mux_restore is only ever called from
# the repair route, which is exactly such a caller. The per-call reset
# of the window flags at mux_restore entry is safe for the same
# reason: the helper process is single-purpose, one repair, one
# mux_restore call, so no earlier call in the same process can own an
# open physical window when the reset runs.
_mux_open=0
_muxfile=""
_mwarned=0
_mwrote=0
mux_repin_guard() {
  [ "$_mux_open" = 1 ] || return 0
  if chattr +i "$_muxfile" 2>/dev/null; then
    _mux_open=0
    return 0
  fi
  # a failed re-pin leaves the flag set on purpose: the variable IS
  # still physically unpinned, so any later exit path may try again —
  # the flag tracks the physical state, not whether a pin was attempted.
  # One warning per run: a signal handler that already reported the
  # failure stays reported once, the guard still retries the pin.
  if [ "$_mwarned" != 1 ]; then
    _mwarned=1
    echo "note: the mux variable could not be re-pinned after an abnormal exit — re-pin it (chattr +i) before the next boot" >&2
  fi
  return 0
}
# Restore the Intel-first display routing in the gpu-power-prefs efivar.
# This hardware routes the internal panel by firmware default through the
# AMD card; every macOS boot and every failed-boot recovery silently
# resets the variable back to that default, and with the panel on the AMD
# card the dGPU idles at full power on the shared heatsink — the hot
# machine this box measured. The repair's target wiring is Intel-first
# (value 01), so a CONFIRMED non-Intel value gets written back. An
# unknown mux (no readable efivar) proves nothing and is never written.
# The 4-byte attribute header is copied from the live variable so other
# firmware generations keep their own flags; the payload becomes the
# little-endian value 01. The old raw bytes (header + value) are kept
# first-touch under /root as the undo copy, size-gated: a truncated undo
# source would put half-written firmware bytes back on the failure path.
# rc: 0 = Intel-first now confirmed, 2 = left untouched (with the reason
# already on stderr).
mux_restore() {
  _mf=""
  # per-call warning state: a previous call that failed to re-pin must
  # not silence this one's guard warning.
  _mwarned=0
  _mwrote=0
  _mkbusy=0
  _mux_open=0
  _muxfile=""
  for f in /sys/firmware/efi/efivars/gpu-power-prefs-*; do
    [ -f "$f" ] || continue
    if [ -n "$_mf" ]; then
      echo "note: more than one gpu-power-prefs efivar — the mux is left alone; set it manually" >&2
      return 2
    fi
    _mf="$f"
  done
  [ -n "$_mf" ] || return 2
  if [ -L "$_mf" ]; then
    echo "note: the gpu-power-prefs efivar is a symlink — the mux is left alone" >&2
    return 2
  fi
  # header bytes straight off the live variable, BEFORE anything is
  # unlocked or staged: od -t o1 prints each byte as exactly 3 octal
  # digits, so four well-formed tokens are the only accepted shape.
  # Anything else (short read, unrecognised od output) aborts the whole
  # operation WITHOUT touching the variable — a header that cannot be
  # read is never replaced by a default one, because the default
  # belongs to this firmware generation and can be wrong on another.
  _mfmt=""; _mtok=0
  for _mb in $(od -A n -t o1 -N 4 "$_mf" 2>/dev/null); do
    case "$_mb" in
      [0-7][0-7][0-7]) _mfmt="$_mfmt\\$_mb"; _mtok=$((_mtok+1)) ;;
      *) _mtok=0; break ;;
    esac
  done
  if [ "$_mtok" != 4 ]; then
    echo "note: the gpu-power-prefs attribute header could not be read as four known bytes — the mux is left alone; set it manually" >&2
    return 2
  fi
  # /root holds the undo copy: same dir-integrity bar dirs_root_owned
  # applies to the other snapshot locations.
  if [ -L /root ]; then
    echo "note: /root is a symlink — no safe place for the mux backup; the mux is left alone" >&2
    return 2
  fi
  if [ "$(stat -c '%u' /root 2>/dev/null)" != "0" ] \
     || find /root -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq /root; then
    echo "note: /root is not a clean root-owned directory — no safe place for the mux backup; the mux is left alone" >&2
    return 2
  fi
  _mbak=/root/gpu-power-prefs.pre-t2center.bak
  if [ -L "$_mbak" ]; then
    echo "note: $_mbak is a symlink — refusing to use it as the mux backup" >&2
    return 2
  fi
  if [ ! -e "$_mbak" ]; then
    # O_EXCL temp + mv like every other snapshot here (a fixed staging
    # name could be pre-planted and cat would write through it), plus an
    # EXACT size gate: gpu-power-prefs on this firmware is exactly 8
    # bytes (4-byte attribute header + 4-byte little-endian value,
    # measured live). A shorter or longer variable is truncated or a
    # foreign format — the write below emits exactly 8 bytes and would
    # silently shorten a longer one while the undo would restore a
    # half-written firmware state, so anything but 8 is never acted on.
    _mbtmp=$(mktemp /root/gpu-power-prefs.t2c.XXXXXX) \
      || { echo "note: cannot create the mux backup temp in /root — the mux is left alone" >&2; return 2; }
    _bak_ok=0
    if cat "$_mf" > "$_mbtmp" 2>/dev/null; then
      _srcb=$(wc -c < "$_mf" 2>/dev/null || true)
      _bakb=$(wc -c < "$_mbtmp" 2>/dev/null || true)
      if [ -n "$_srcb" ] && [ "$_srcb" = "$_bakb" ] && [ "$_bakb" -eq 8 ]; then _bak_ok=1; fi
    fi
    if [ "$_bak_ok" != 1 ]; then
      rm -f "$_mbtmp"
      echo "note: could not capture a complete 8-byte backup of the mux efivar — the mux is left alone" >&2
      return 2
    fi
    mv -f "$_mbtmp" "$_mbak" \
      || { rm -f "$_mbtmp"; echo "note: cannot move the mux backup into place — the mux is left alone" >&2; return 2; }
  fi
  # Arm the signal trap BEFORE dropping the pin, so no signal can land
  # in the gap between arming and unlocking. From the unlock until the
  # re-pin below, HUP/INT/TERM (systemctl stop, an interrupt) would
  # otherwise leave the firmware variable unpinned with no diagnostic;
  # the handler re-pins and warns if that itself fails. Be honest about
  # the limit: a SIGKILL — which is exactly how the daemon's timeout
  # kills its process group — is uncatchable by any handler, so on that
  # death the variable stays unpinned until the next repair run, which
  # verifies and re-pins it idempotently. Each signal exits with its
  # own 128+signum status, so the caller sees which one interrupted
  # the repair; the EXIT trap of the repair route still fires and says
  # whether a reboot is required regardless.
  _mkill() {
    # keep the traps armed for the WHOLE handler: a second signal
    # lands as another (synchronous) invocation which the busy flag
    # below returns from at once. Disarming first instead would make
    # any later signal a default death, and a shell killed by an
    # uncaught signal does NOT run its EXIT trap — the guard retry
    # would be skipped exactly when the re-pin failed.
    if [ "$_mkbusy" = 1 ]; then return; fi
    _mkbusy=1
    if chattr +i "$_mf" 2>/dev/null; then
      _mux_open=0
    else
      # keep the window open so the repair route's EXIT guard gets one
      # more attempt at the pin on the way out; the warning itself is
      # stated once — the guard stays quiet about a repeat.
      _mwarned=1
      echo "note: the mux variable could not be re-pinned after a signal — re-pin it (chattr +i) before the next boot" >&2
    fi
    # mux_restore only ever runs after mux_intel CONFIRMED a non-Intel
    # value, so if the routing byte reads Intel now, this run's write
    # landed: the panel wiring is firmware-changed and only a reboot
    # activates it. The repair route's own reboot note keys on
    # _mux_set, which a signalled run never reaches — say it here.
    # A byte that cannot be read at all must NOT silence the boot check
    # WHILE A WRITE WAS IN FLIGHT: it may have landed before the
    # signal, and a silent boot-file change is the exact risk class
    # this helper refuses elsewhere. With no write started there is
    # nothing that could have landed, and the inner gate below keeps
    # the note honest instead of demanding a boot check for nothing.
    _mkb=$(od -A n -t u1 -j 4 -N 4 "$_mf" 2>/dev/null | tr -s ' ' ';')
    if [ "$_mkb" = "$_mkbe" ]; then
      echo "note: the Intel-first mux value is already in place — the panel switches over at the next reboot" >&2
    elif [ -z "$_mkb" ]; then
      # Only while a write is genuinely in flight: a signal BEFORE the
      # printf changed nothing, and a transient read failure there must
      # not demand a boot check for a change that never started.
      if [ "$_mwrote" = 1 ]; then
        echo "note: it could not be read whether the Intel-first mux write landed before the signal — verify gpu-power-prefs before the next boot" >&2
      fi
    else
      # a readable value that is NOT Intel-first. While a write was in
      # flight this is not proof of a clean non-write (the same reason
      # the refusal branch compares full bytes), so demand a boot
      # check; without a write in flight the verdict is solid.
      if [ "$_mwrote" = 1 ]; then
        echo "note: the mux variable does not read as Intel-first after an interrupted write — verify gpu-power-prefs before the next boot" >&2
      else
        echo "note: the mux variable does not read as Intel-first — the panel routing was not switched by this interrupted run" >&2
      fi
    fi
    # the window is closed by the re-pin above: only now leave the
    # traps, so no later signal can default-kill the shell before it
    # exits (which would skip the EXIT guard).
    trap - HUP INT TERM QUIT USR1 USR2 PIPE ALRM
    exit "$1"
  }
  # Every catchable signal terminates this shell by default (dash's
  # default action for all of them is exit), so each must be armed
  # explicitly to re-pin the mux inside the unlock window. Re-pinning costs
  # one syscall; the per-signal exit codes keep the interrupt identifiable.
  # constant computed once, OUTSIDE the handler: the verdict compares
  # the routing value against this without forking more per signal.
  _mkbe=$(mux_canonical)
  trap '_mkill 129' HUP
  trap '_mkill 130' INT
  trap '_mkill 143' TERM
  trap '_mkill 131' QUIT
  trap '_mkill 138' USR1
  trap '_mkill 140' USR2
  trap '_mkill 141' PIPE
  trap '_mkill 142' ALRM
  # The window flag opens BEFORE the unlock attempt, not after it: a
  # signal landing in the instant after chattr -i succeeded — before
  # any later line could run — must still find the flag set, so the
  # handler's re-pin failure leaves the EXIT guard armed. On a FAILED
  # unlock the flag is only cleared when lsattr verifies the attribute
  # is still on; an unverifiable state keeps the guard armed.
  _muxfile="$_mf"
  _mux_open=1
  if ! chattr -i "$_mf" 2>/dev/null; then
    # do NOT assume the attribute is still on: a failing chattr can be
    # transient and land after the pin already came off. Verify with
    # lsattr — verifiably immutable closes the window (the guard stays
    # out of a state this run never opened); anything else keeps it
    # open so the guard re-pins on the way out.
    _mattr=$(lsattr "$_mf" 2>/dev/null | awk '{print $1}')
    case "$_mattr" in
      *i*) _mux_open=0 ;;
    esac
    trap - HUP INT TERM QUIT USR1 USR2 PIPE ALRM
    echo "note: cannot unlock the gpu-power-prefs efivar — the mux is left alone; set it manually" >&2
    return 2
  fi
  # From here until the re-pin below the variable is UNPINNED: track that
  # so the repair route's EXIT guard also covers a set -e abort, which
  # carries no signal at all and would otherwise die with the firmware
  # variable left mutable.
  # the exact bytes as they stand BEFORE this run's write: the refused
  # write check compares against these, not against the persistent
  # first-touch backup, which may predate this run's state entirely.
  _mpre=$(od -A n -t u1 "$_mf" 2>/dev/null | tr -s ' ')
  if [ -z "$_mpre" ]; then
    # the before/after verification needs a readable baseline; without
    # it the write cannot be verified at all, so do not write.
    if chattr +i "$_mf" 2>/dev/null; then _mux_open=0; else \
      _mwarned=1
      echo "note: the unreadable mux value left the variable UNPINNED — re-pin it (chattr +i) before the next boot" >&2; fi
    trap - HUP INT TERM QUIT USR1 USR2 PIPE ALRM
    echo "note: the mux value could not be read before writing — no write was attempted; set the mux manually" >&2
    return 2
  fi
  # in-flight marker armed ONLY for the write itself: a signal before
  # the printf — including one during the pre-read above — changed
  # nothing, and must not get the handler's conservative in-flight
  # wording. The flag lets the signal handler's unknown-landing note
  # fire ONLY when a write was genuinely in flight.
  # %b keeps the escape sequence a DATA argument so firmware bytes
  # never reach printf as a format string (probed in dash, the declared
  # interpreter, and in bash).
  _mwrote=1
  if ! printf '%b' "$_mfmt\\001\\000\\000\\000" > "$_mf" 2>/dev/null; then
    # Do not trust the write's atomicity — read the value back and
    # compare against this run's pre-write bytes. Identical proves
    # nothing landed; a difference demands the boot check; unreadable
    # gets its own honest note instead of being mislabelled "changed"
    # (the same three-state shape the signal handler uses). The
    # in-flight marker clears only once the check has completed: a
    # signal landing mid-check still gets the conservative in-flight
    # wording from the handler rather than a clean verdict.
    _mpost=$(od -A n -t u1 "$_mf" 2>/dev/null | tr -s ' ')
    if [ -z "$_mpost" ]; then
      echo "note: the mux value could not be read after the refused write — verify gpu-power-prefs before the next boot" >&2
    elif [ "$_mpost" != "$_mpre" ]; then
      echo "note: the mux value changed although the write was refused — verify gpu-power-prefs before the next boot" >&2
    fi
    _mwrote=0
    if chattr +i "$_mf" 2>/dev/null; then _mux_open=0; else \
      _mwarned=1
      echo "note: the refused mux write left the variable UNPINNED — re-pin it (chattr +i) before the next boot" >&2; fi
    trap - HUP INT TERM QUIT USR1 USR2 PIPE ALRM
    echo "note: efivarfs refused the Intel-first mux write — the mux is left alone; set it manually" >&2
    return 2
  fi
  # read the FULL attribute back, not just the routing flag bytes:
  # the variable must still measure exactly 8 bytes (nothing truncated
  # or left over) AND carry the complete little-endian value 01. Any
  # other shape means the write did not land — undo it from the backup
  # instead of leaving a half-applied firmware change, and re-pin the
  # variable on EVERY path after this point, also when the undo itself
  # fails: an unpinned firmware variable is the protection this
  # function must not silently drop.
  # read back, and on a DENIAL re-read once before acting on it: a
  # single transient efivarfs read hiccup right after a good write must
  # not undo a landed Intel-first value back to the AMD backup — the
  # undo is the destructive decision and gets the second sample.
  _mexp=$_mkbe  # reuse the call's hoisted canonical value
  _mtot=$(wc -c < "$_mf" 2>/dev/null || true)
  _mv=$(od -A n -t u1 -j 4 -N 4 "$_mf" 2>/dev/null | tr -s ' ' ';')
  _vrc=0; mux_intel || _vrc=$?
  if [ "$_mtot" != 8 ] || [ "$_vrc" != 0 ] || [ "$_mv" != "$_mexp" ]; then
    _mtot=$(wc -c < "$_mf" 2>/dev/null || true)
    _mv=$(od -A n -t u1 -j 4 -N 4 "$_mf" 2>/dev/null | tr -s ' ' ';')
    _vrc=0; mux_intel || _vrc=$?
  fi
  if [ "$_mtot" != 8 ] || [ "$_vrc" != 0 ] || [ "$_mv" != "$_mexp" ]; then
    if ! cat "$_mbak" > "$_mf" 2>/dev/null; then
      echo "note: the Intel-first mux write did not verify AND the undo failed — verify gpu-power-prefs before the next boot (old bytes in $_mbak)" >&2
    else
      echo "note: the Intel-first mux write did not survive the read-back — the previous value was restored from $_mbak" >&2
    fi
    if chattr +i "$_mf" 2>/dev/null; then _mux_open=0; else \
      _mwarned=1
      echo "note: the mux variable could not be re-pinned immutable after the failed write/undo — re-pin it (chattr +i) before the next boot" >&2; fi
    trap - HUP INT TERM QUIT USR1 USR2 PIPE ALRM
    return 2
  fi
  if chattr +i "$_mf" 2>/dev/null; then _mux_open=0; else \
    _mwarned=1
    echo "note: the mux was written but could not be pinned immutable again — re-pin it (chattr +i) before the next boot" >&2; fi
  trap - HUP INT TERM QUIT USR1 USR2 PIPE ALRM
  return 0
}

# Put a pre-rebuild initrd snapshot back after a rebuild that failed
# or landed another unverified file: the boot menu then points at
# exactly what it pointed at before this run. Repair must never leave
# a newer-but-still-broken file as the only copy — that is how the
# machine bricked once already.
restore_initrd() {
# $1 = initrd path, $2 = snapshot name
  if [ -L "$2" ]; then
    echo "error: the snapshot $2 is a symlink — refusing to put it back; regenerate $1 manually and verify the boot chain" >&2
    return 0
  fi
  if [ ! -f "$2" ]; then
    echo "error: no snapshot $2 exists to restore — the unverified $1 stays live; regenerate manually and verify the boot chain" >&2
    return 0
  fi
  mv -f "$2" "$1" \
    && echo "note: $1 put back from the pre-run snapshot — the rebuild did not land a verified initrd" >&2 \
    || echo "error: cannot put $2 back at $1 — regenerate manually and verify the boot chain" >&2
}

# Cross-route serialization: the daemon holds a per-command lock, but
# the pkexec fallback and manual root runs have none — two gpu applies
# racing the same blacklist/snapshot paths is exactly the interleaving
# the snapshot exists to survive. One flock, every route.
# /run/lock is 1777: a local user can pre-plant a symlink there and
# root's open(O_TRUNC) would truncate the link TARGET (ld.so.preload,
# crontab, ...). A root-owned 0700 subdir of it is not writable by
# unprivileged users, so nothing can be planted inside. NOT /run/t2center:
# that is the backlight daemon's RuntimeDirectory and systemd empties it
# whenever that unit stops — a deleted lock file makes the next two
# flocks land on different inodes and serialize nothing.
# The lock itself lives in the shared apply-lock helper so every verb and
# every route (daemon, pkexec, manual root) takes the same flock on the
# same inode — the daemon's own per-command mutex only serialises daemon
# requests, and gpu is currently the pkexec route, so the shell lock IS
# the cross-route serialiser.
# explicit guard (like backlight/touchbar): under this helper's
# set -eu a missing library would abort with the bare shell error;
# name the cause and use the lock's own refusal code instead.
LOCK_LIB="$(dirname "$0")/t2center-apply-lock.sh"
[ -r "$LOCK_LIB" ] || { echo "fatal: apply-lock library $LOCK_LIB is missing or unreadable — refusing to apply unlocked" >&2; exit 5; }
. "$LOCK_LIB"

lock_gpu() { helper_apply_lock gpu; }

# a grub.cfg that update-grub exit code says SUCCESS for can still be
# truncated (it is written via 'cat $cfg.new > $cfg'). The snapshot is
# only retired when the regenerated config actually looks bootable.
grub_cfg_sane() {
# an early menuentry header survives a truncation right after it, so a
# bare menuentry grep passes half-written configs. The proof that
# matters is ONE COMPLETE BOOTABLE STANZA ANYWHERE: a menuentry block
# carrying its kernel line AND its initrd line before its closing
# brace (a kernel without its initramfs loads and dies at root-mount).
# NOT the first block only — real grub.cfgs legitimately open with a
# "System setup"/EFI entry or a memtest stanza that has no initrd of
# its own, and entries live inside submenus; demanding the shape in
# block #1 rejects those intact configs, and the on-route failure
# branch would then mv the OLD snapshot back over a perfectly good
# fresh config, silently undoing a successful regeneration. Depth walk
# over menuentry/submenu blocks (braces nest); function blocks sit
# before the first menu entry and their stray closing brace is ignored
# at depth 0. A truncation that leaves NO closed kernel+initrd stanza
# anywhere still fails the check — that is the case this guard exists
# for. multiboot carries its payload inside the kernel line, so no
# initrd is required for that command alone.
  [ -s "$1" ] && awk '
    # comments carry no structure: a closing brace inside a comment
    # (the generated grub header and the per-entry notes are full of
    # prose) must not decrement depth, and an opening brace must not
    # open anything. But the strip must respect quotes: a hash inside
    # a quoted title belongs to the title, and blindly cutting at the
    # first hash would drop the opening brace of a title like
    # "Foo # bar" and make the whole stanza vanish from the walk.
    # grub hashes comment at start-of-line or after whitespace, so a
    # hash outside double quotes at such a boundary starts a comment.
    {
      # both quote styles carry titles: grub titles may be single- or
      # double-quoted, and a hash inside either belongs to the title.
      # Track each quote state independently.
      cs = 0; inq = 0; sq = 0
      for (ci = 1; ci <= length($0); ci++) {
        ch = substr($0, ci, 1)
        if (ch == "\"" && !sq) inq = 1 - inq
        else if (ch == "\047" && !inq) sq = 1 - sq
        else if (ch == "#" && !inq && !sq && (ci == 1 || substr($0, ci - 1, 1) ~ /[[:space:]]/)) { cs = ci; break }
      }
      if (cs) $0 = substr($0, 1, cs - 1)
    }
    /^[[:space:]]*$/ { next }
    /^[[:space:]]*(menuentry|submenu)[[:space:]]/ {
      # a stanza that opens AND closes on one line (legal grub syntax)
      # would otherwise open a depth that no standalone } line ever
      # closes: the whole config reads as tail-cut damage and a good
      # live file gets rolled back to a stale snapshot. Judge such a
      # stanza inline instead: it counts as complete when it carries a
      # kernel command and its initramfs (initrd= argument, .efi image
      # or multiboot payload) on that same line.
      # $NF == "}" and not a bare \} substring: a title may legally
      # contain a brace (menuentry "Windows } Boot" {) and that line
      # opens a body, it is not a closed one-line stanza.
      if ($NF == "}" && $0 ~ /\{/) {
        kpos = 0; kpath = ""; has_init = 0; mb = 0
        for (fi = 1; fi <= NF; fi++) {
          t = $fi
          if (t == "linux" || t == "linux16" || t == "linuxefi") { kpos = fi; kpath = $(fi + 1) }
          else if (t == "multiboot") { kpos = fi; kpath = $(fi + 1); mb = 1 }
          else if (t ~ /^initrd=/ || t == "initrd") has_init = 1
        }
        # same completion rule as the multi-line walk: a kernel command
        # plus its initramfs — separate initrd command, initrd= kernel
        # argument, .efi-image suffix (UKI) or multiboot payload
        if (kpos && (mb || has_init || kpath ~ /\.efi$/)) found = 1
        next
      }
      depth++
      kind[depth] = ($1 == "submenu") ? "s" : "m"
      kern[depth] = 0; needs_init[depth] = 0; initrd[depth] = 0
      next
    }
    depth > 0 && /^[[:space:]]*initrd/ { initrd[depth] = 1; next }
    depth > 0 && /^[[:space:]]*(linux|linux16|linuxefi|multiboot)[[:space:]]/ {
      kern[depth] = 1
      # multiboot and UKI images (linux /efi/.../*.efi: Fedora GRUB_ENABLE_LINUX_UKI,
      # systemd-boot-style, Arch UKI) carry the initramfs inside the
      # image — demanding an initrd line would call a perfectly bootable
      # config broken and roll a fresh generation back to a stale snapshot.
      # [[:space:]] not \s: this parser runs under whatever awk the
      # #!/bin/sh resolves to and \s is a GNU extension.
      # $2 is the path token alone (awk splits on whitespace, kernel
      # args land in later fields), so anchoring the whole path at
      # \.efi$ is exact: a merely .efi-SUFFIXED ordinary kernel name
      # cannot masquerade as a UKI.
      if ($1 !~ /^multiboot/ && $2 !~ /\.efi$/) needs_init[depth] = 1
      # a kernel line may carry the initramfs ITSELF as an initrd=
      # argument (grub honours this form); that satisfies the initrd
      # requirement without a separate initrd command — without this,
      # such a perfectly bootable stanza reads as damage and a good
      # live config would be rolled back to a stale snapshot.
      if ($0 ~ /(^|[[:space:]])initrd=/) initrd[depth] = 1
      next
    }
    /^[[:space:]]*\}/ {
      if (depth > 0) {
        if (kind[depth] == "m" && kern[depth] && (!needs_init[depth] || initrd[depth])) found = 1
        depth--
      }
      next
    }
    # EOF with blocks still open = the file was cut mid-body: entry
    # HEADERS of the cut entries survive a tail truncation, so equal
    # header counts against the snapshot hide exactly this case. One
    # complete stanza can coexist with dangling open blocks behind it.
    END { exit (found && depth == 0 ? 0 : 1) }
  ' "$1"
}

# grub.cfg without its preamble boots the wrong entry (or none, or
# without the fonts/theme the menu assumes): every generated config
# carries set default=/set timeout= AND at least one insmod/loadfont
# line before the first entry, so their absence marks a header
# truncation that stanza sanity alone cannot see.
# the write bar for the LIVE boot config inode: root-owned, not a
# symlink, not group/world-writable. Every path that puts a file IN
# PLACE as $GRUBCFG (update-grub's write, a snapshot mv) must face the
# same bar dirs_root_owned checks up front — otherwise a snapshot
# captured from a mis-owned config gets restored as the boot config
# past the gate, and the next run only notices by refusing.
# bootable-entry count with a numeric default: grep -c prints NOTHING
# for a missing file, and [ "" -lt N ] is a test ERROR (rc=2) that
# silently biases the branch instead of comparing numbers. A missing
# snapshot counts as 0, which simply never claims a drop.
grub_entry_count() {
  local n
  n=$(grep -cE '^[[:space:]]*(menuentry|submenu) ' "$1" 2>/dev/null || true)
  [ -n "$n" ] || n=0
  echo "$n"
}

grubcfg_bar_ok() {
  local f="$1"
  [ -e "$f" ] || return 0
  if [ -L "$f" ]; then
    echo "reject: $f is a symlink — remove it before applying" >&2
    return 1
  fi
  if [ "$(stat -c '%u' "$f" 2>/dev/null)" != "0" ]; then
    echo "reject: $f is not root-owned — fix ownership before applying" >&2
    return 1
  fi
  if find "$f" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$f"; then
    echo "reject: $f is group/world-writable — chmod go-w $f before applying" >&2
    return 1
  fi
  return 0
}

grub_preamble_ok() {
# the header markers that MUST survive: the boot defaults stanza.
# insmod/loadfont are NOT universal: EFI images frequently have the
# needed modules built in and emit no column-0 insmod line at all, and
# indented variants are legal — requiring them reverted intact configs
# to stale snapshots (a false-damage verdict). Accept them as extra
# evidence wherever they appear, but the defaults lines decide.
# the defaults lines are indented THERE TOO: the stock Ubuntu
# 00_header template emits `set default=` and `set timeout=` inside
# if/fi blocks (3-4 leading spaces), never at column 0 on a normal
# install. A column-0 bar here called every intact Ubuntu config
# damaged — status screamed grub_recovery_pending forever and the
# on-route post-write verify would have rolled a successful
# regeneration back to the pre-run snapshot.
# BOTH defaults lines are required, each as its own probe: grub-mkconfig
# writes GRUB_DEFAULT and GRUB_TIMEOUT from the same header section, so
# a config carrying only one of them IS a partial header — accepting
# either alone lets a half-truncated preamble read as intact.
# the search is REGIONAL, matching the name: only the region BEFORE the
# first menu entry is the preamble. A header truncated right after the
# first entry keeps every defaults line that grub-mkconfig emits for
# fallback and recovery stanzas further down, so an unanchored probe
# reads a truncated header as intact. Verified against the live Ubuntu
# config: every `set default=`/`set timeout=` line it generates sits
# before the first entry, so the region costs nothing on real files.
# A file whose FIRST line already opens a menu entry lost its header
# entirely: that is damage, and the probe must fail it, not re-read
# the whole file — later fallback and recovery stanzas carry defaults
# lines, so an unanchored second pass would call a header-less config
# intact and defeat the regional cut. The entry delimiter matches
# grub_cfg_sane: whitespace, not a literal space, so a tab-separated
# `menuentry<TAB>"title"` bounds the region too.
# The probe is SELF-CONTAINED, not caller-ordered: awk also fails when
# NO entry line exists anywhere (empty file, unreadable file, header
# truncated right before the first entry). grub_cfg_sane rejects those
# shapes too, but the callers pair the two checks in different orders
# and a future caller must not be able to take a preamble verdict from
# a file with no entries at all. The || _probe_rc capture is required:
# under set -e a failing command substitution in an assignment aborts
# the whole helper, and "no entry here" is a verdict, not a crash.
  local region _probe_rc=0
  region=$(awk '/^[[:space:]]*(menuentry|submenu)[[:space:]]/{seen=1; exit} {print} END{if (!seen) exit 2}' "$1") || _probe_rc=$?
  if [ "$_probe_rc" -ne 0 ] || [ -z "$region" ]; then
    return 1
  fi
  printf '%s\n' "$region" | grep -qE '^[[:space:]]*set default=' \
    && printf '%s\n' "$region" | grep -qE '^[[:space:]]*set timeout='
}

# AUTO-RECOVERY from an interrupted regeneration: a hard budget kill
# during update-grub runs no handler, so no failure branch ever restores.
# Every mutating verb inspects a surviving snapshot before touching
# anything: damaged live cfg + intact snapshot -> rename it back and
# flag a forced regeneration (the defaults file already carries the
# mitigation, so the plain mitigation guard would never rerun
# update-grub and the restored stale cfg would boot unmitigated);
# live cfg sane + stale snapshot (killed after success, before
# retirement) -> retire it. Returns 1 when recovery itself failed.
# Shared by on and off: a half-written boot config breaks the machine
# no matter which verb the user reaches for next.
GRUBCFG=/boot/grub/grub.cfg
GRUB_NEEDS_REGEN=0
grub_recover() {
# $1 = 1 (default) lets the defaults-vs-live comparison force a
# regeneration (the `on` route); 0 (the `off` route) only inspects and
# restores — off never rewrites the grub defaults, so an unrelated
# symlinked defaults file must not block its safe blacklist toggle.
  local REGEN_DECISION=${1:-1}
# an interrupted snapshot staging (kill between the cp and the mv)
# leaves a regular .t2center-bak.new behind that nothing ever reads.
# It always predates any update-grub run, so the live cfg is intact
# when it is found: drop it. A symlink at that name is a refusal, the
# same guard the snapshot block applies.
  if [ -L "$GRUBCFG.t2center-bak.new" ]; then
    echo "error: $GRUBCFG.t2center-bak.new is a symlink — remove it before applying" >&2
    return 1
  fi
  rm -f "$GRUBCFG.t2center-bak.new"
# a symlink at the snapshot name is never a snapshot: refuse outright.
# Silently skipping (as the combined -f/-L condition used to) hides the
# plant, and an mv through it would make grub.cfg itself the link.
  if [ -L "$GRUBCFG.t2center-bak" ]; then
    echo "error: $GRUBCFG.t2center-bak is a symlink — remove it before applying" >&2
    return 1
  fi
# same bar for the LIVE name: the sanity walk, preamble probe and the
# video= grep below all READ $GRUBCFG, and a planted symlink there
# steers the whole recovery decision through the attacker's file.
# dirs_root_owned gates directories only — a regular file swapped in
# passes it — so the link gate must sit HERE, before the first read.
  if [ -L "$GRUBCFG" ]; then
    echo "error: $GRUBCFG is a symlink — remove it before applying" >&2
    return 1
  fi
  if [ -f "$GRUBCFG.t2center-bak" ] && [ ! -L "$GRUBCFG" ]; then
# the snapshot was captured FIRST-TOUCH from a live config that an
# earlier interrupted run may already have half-written, so it is not
# automatically the good copy. But this branch only runs when the LIVE
# file already failed sanity: between two damaged boot configs the
# chronologically older snapshot is still the lesser evil — restore it,
# flag a forced regeneration (the on route then rebuilds via
# update-grub), and tell the operator plainly that both looked damaged.
# Silent trust in the snapshot was the flaw; silent refusal would just
# pick the other damaged file.
    if ! grub_cfg_sane "$GRUBCFG.t2center-bak"; then
      echo "warning: $GRUBCFG.t2center-bak does not look like a complete boot config either — restoring it as the older copy AND forcing a regeneration; verify the boot menu after update-grub" >&2
    fi
    if ! grub_cfg_sane "$GRUBCFG"; then
      # check the snapshot against the write bar BEFORE the mv: a
      # planted mis-owned backup must never become the live boot file
      # even for the moment between restore and refusal
      grubcfg_bar_ok "$GRUBCFG.t2center-bak" || return 1
      if mv -f "$GRUBCFG.t2center-bak" "$GRUBCFG"; then
        echo "note: previous grub.cfg regeneration was interrupted — restored from the snapshot" >&2
        GRUB_NEEDS_REGEN=1
      else
        echo "error: grub.cfg was damaged by an interrupted regeneration and restoring the snapshot failed — recover manually from $GRUBCFG.t2center-bak before touching the dGPU" >&2
        return 1
      fi
    elif ! grub_preamble_ok "$GRUBCFG"; then
      grubcfg_bar_ok "$GRUBCFG.t2center-bak" || return 1
      # the live file only lost its preamble; the snapshot might be a
      # COMPLETELY broken boot config. The unsane branch above warns
      # about a both-damaged state — this branch must not silently
      # prefer a worse file over a merely preamble-less one.
      if ! grub_cfg_sane "$GRUBCFG.t2center-bak"; then
        # a route that never regenerates must not swap a merely
        # preamble-less (bootable) config for a known-broken snapshot:
        # it would consume the recovery copy AND leave the damaged
        # file live. The regenerating route accepts the tradeoff
        # because its update-grub run rebuilds from the defaults.
        if [ "$REGEN_DECISION" = 0 ]; then
          echo "error: the live grub.cfg only lost its preamble but $GRUBCFG.t2center-bak looks like an incomplete boot config — not restoring a worse copy on a route that cannot regenerate; run update-grub and verify the boot menu" >&2
          return 1
        fi
        echo "warning: $GRUBCFG.t2center-bak does not look like a complete boot config either — restoring the older copy anyway; verify the boot menu after update-grub" >&2
      fi
      if mv -f "$GRUBCFG.t2center-bak" "$GRUBCFG"; then
        echo "note: previous grub.cfg regeneration lost its boot preamble — restored from the snapshot" >&2
        GRUB_NEEDS_REGEN=1
      else
        echo "error: grub.cfg lost its boot preamble to an interrupted regeneration and restoring the snapshot failed — recover manually from $GRUBCFG.t2center-bak before touching the dGPU" >&2
        return 1
      fi
    elif [ "$(grub_entry_count "$GRUBCFG")" -lt "$(grub_entry_count "$GRUBCFG.t2center-bak")" ]; then
# FEWER entries than the snapshot is NOT damage on its own: kernel
# autopurge and manual cleanup prune old entries legitimately, and
# this branch only sees files that already passed grub_cfg_sane AND
# grub_preamble_ok. The tail-cut this guard exists for leaves a block
# open at EOF, which grub_cfg_sane now rejects outright (depth-0
# rule). So do not revert a sane, pruned config to a stale snapshot:
# flag a forced regeneration and KEEP the snapshot (retirement needs
# a count that did not drop, so the recovery copy survives one run
# for the operator to inspect).
# The flag and its message are only true on a route that REGENERATES:
# the off route calls grub_recover with REGEN_DECISION=0, never
# consumes GRUB_NEEDS_REGEN, and must not promise a regeneration that
# will never run — there, keep the snapshot and say plainly that
# nothing is being forced.
      if [ "$REGEN_DECISION" = 1 ]; then
        GRUB_NEEDS_REGEN=1
        echo "note: live grub.cfg carries fewer entries than the snapshot — may be a legitimate prune or a lost tail; forcing a regeneration and keeping the snapshot for this run; it retires only if the regeneration lands a complete config, and the snapshot is restored if it does not" >&2
      else
        echo "note: live grub.cfg carries fewer entries than the snapshot — may be a legitimate prune or a lost tail; keeping the snapshot untouched, this route performs no regeneration" >&2
      fi
    else
      rm -f "$GRUBCFG.t2center-bak"
    fi
  fi
# the kill window is not only inside update-grub: a kill AFTER the
# mitigation was written to the grub defaults and BEFORE the snapshot
# leaves no snapshot at all, and the mitigation guard below then sees
# the mitigation present and skips the whole block — the stale cfg
# boots unmitigated, the exact phantom-connector state this exists to
# prevent. So compare against the defaults file directly: mitigation
# asked for but absent from the live cfg -> regenerate.
# the defaults read below decides a forced regeneration; the mutation
# sites refuse a symlinked defaults file, and the read path keeps the
# same discipline so a plant cannot steer the decision either.
  if [ -L /etc/default/grub ] && [ "$REGEN_DECISION" = 1 ]; then
# the defaults read decides a FORCED regeneration; the mutation sites
# refuse a symlinked defaults file, and the read path keeps the same
# discipline so a plant cannot steer that decision either. The `off`
# route never forces a regeneration, so on that route a symlinked
# defaults file must not block the safe blacklist toggle: skipping the
# decision leaves GRUB_NEEDS_REGEN untouched, which is exactly what off
# does when the comparison finds nothing to do.
    echo "error: /etc/default/grub is a symlink — refusing to decide regeneration" >&2
    return 1
  fi
  if [ "$REGEN_DECISION" = 1 ] && ! grep -q 'video=eDP-2:d' "$GRUBCFG" 2>/dev/null && grep -q 'video=eDP-2:d' /etc/default/grub; then
    GRUB_NEEDS_REGEN=1
  fi
  # a damaged live config whose text still mentions video= slips past
  # the defaults-vs-live comparison above: the on route would then
  # skip the grub block entirely (mitigation present, no regen flag)
  # and un-blacklist over a broken boot menu. The on route MAY rewrite
  # the config (it owns the defaults), so force a regeneration here;
  # a failing update-grub still rolls back through the snapshot below.
  if [ "$REGEN_DECISION" = 1 ] && [ -r "$GRUBCFG" ] && ! grub_cfg_sane "$GRUBCFG"; then
    GRUB_NEEDS_REGEN=1
  fi
  return 0
}

case "$ACT" in
  status)
    [ -f "$BL" ] && echo "blacklisted=1" || echo "blacklisted=0"
    [ -d /sys/module/amdgpu ] && echo "loaded=1" || echo "loaded=0"
    echo "panel=$(panel_drv)"
    _muxst=0; mux_intel || _muxst=$?
    case $_muxst in
      0) echo "mux=intel" ;;
      2) echo "mux=unknown" ;;
      *) echo "mux=other" ;;
    esac
# A surviving pre-run snapshot means an earlier apply died mid-write: the
# boot config may be half-written until the next gpu repair run recovers
# it, and a reboot before that boots the damaged cfg. Surface the pending
# state on the read path so it is visible without running a verb.
# -f only needs the directory's x bit, so this stays readable for any
# user even though the snapshot itself is mode 600.
# -e follows links and misses dangling ones, so a plant at the
# snapshot name would report pending=0 through -e alone; -L catches
# both shapes. A LINK there is not a pending recovery — it is a plant:
# every mutating verb will refuse on it (grub_recover), so say which
# case it is instead of conflating the two into one "pending".
    if [ -L "$GRUBCFG.t2center-bak" ]; then
      echo "grub_recovery_pending=1"; echo "warning: $GRUBCFG.t2center-bak is a symlink — a mutating verb will refuse until it is removed manually" >&2
    elif [ -e "$GRUBCFG.t2center-bak" ]; then
      echo "grub_recovery_pending=1"
      echo "warning: a previous grub.cfg regeneration was interrupted — the next gpu repair run restores the snapshot automatically (or remove $GRUBCFG.t2center-bak after verifying grub.cfg by hand)" >&2
    elif [ -L "$GRUBCFG" ]; then
      # the mutating routes refuse a planted link at the live name
      # before reading through it; status keeps the same discipline
      # so its verdict cannot be steered by an attacker's file either
      echo "grub_recovery_pending=1"; echo "warning: $GRUBCFG is a symlink — a mutating verb will refuse until it is removed manually" >&2
    elif [ -r "$GRUBCFG" ] && { ! grub_cfg_sane "$GRUBCFG" || ! grub_preamble_ok "$GRUBCFG"; }; then
      # the readability guard matters: a non-root invocation (or a
      # 0600 cfg this reader cannot open) would make awk see an empty
      # file and report a damaged config that may be perfectly fine
# a both-damaged recovery CONSUMES the snapshot (mv IS the restore),
# so the bak-based signal goes silent exactly when the live file may
# still be the damaged one — read the live config itself as a second
# pending source instead of trusting the marker's existence.
# status never takes the apply lock (reads stay lock-free and a
# status call must never block behind a 100 s apply). update-grub
# writes grub.cfg truncate-then-write, so a status landing mid-write
# sees a half file and would report a FALSE damaged verdict. A real
# state survives; a mid-write window does not: re-read after a
# moment and only report damage when BOTH samples agree.
      # one extra fixed sleep is not a bound: update-grub's
      # truncate-then-write window has no upper bound on a loaded box,
      # and both samples could land inside it. Sample until the file
      # QUIESCES instead — mtime unchanged across a settle interval —
      # then judge the settled state. A write in progress keeps
      # touching the file, so the loop waits it out (bounded), while a
      # genuinely damaged file has a stable mtime and is judged
      # immediately after the first settle check.
      # %y not %Y: whole-second mtime granularity plus 0.5s samples
      # would call two writes inside one second "stable" and miss a
      # regeneration still mid-write. %y carries sub-second precision.
      # `|| _gs_*=` guards: this helper runs under set -eu and a bare
      # failing $() in a top-level assignment ABORTS the script — a
      # grub.cfg mid-write (or briefly gone) would turn the status
      # verb into a hard rc=2 exit before the empty-string check below
      # ever runs, exactly the transient state this loop tolerates.
      _gs_prev=$(stat -c %y "$GRUBCFG" 2>/dev/null) || _gs_prev=
      _gs_stable=0
      _gs_i=0
      while [ "$_gs_i" -lt 4 ]; do
        sleep 0.5
        _gs_now=$(stat -c %y "$GRUBCFG" 2>/dev/null) || _gs_now=
        # a vanished file reads as two empty strings comparing equal:
        # that is not quiesced, it is gone — never call it stable.
        if [ -n "$_gs_now" ] && [ "$_gs_now" = "$_gs_prev" ]; then _gs_stable=1; break; fi
        _gs_prev="$_gs_now"; _gs_i=$((_gs_i+1))
      done
      if grub_cfg_sane "$GRUBCFG" && grub_preamble_ok "$GRUBCFG"; then
        echo "grub_recovery_pending=0"
        echo "note: the first grub.cfg sample looked incomplete but a later one did not — a regeneration was mid-write; status re-checked" >&2
      elif [ "$_gs_stable" = 0 ]; then
        # still being written after the whole wait: report pending but
        # say WHY, so the operator sees regeneration-in-progress rather
        # than an accusation of damage.
        echo "grub_recovery_pending=1"
        echo "note: grub.cfg is being written as this status runs — verdict sampled from a file still changing; re-check after the write completes" >&2
      else
      echo "grub_recovery_pending=1"
      echo "warning: the live grub.cfg does not look like a complete boot config — run update-grub and verify the boot menu" >&2
      fi
    else
      echo "grub_recovery_pending=0"
    fi
    exit 0
    ;;
  repair)
    dirs_root_owned || exit 3
    lock_gpu || exit 5
# The repair route owns NO toggle: it never BLACKLISTS the dGPU. It
# removes a blacklist that contradicts the display wiring, RESTORES the
# Intel-first display routing in the firmware mux (this hardware's
# default routes the panel through the AMD card and every macOS boot
# resets it there — the panel then pins the dGPU at full power on the
# shared heatsink), keeps the connector mitigation in the grub defaults
# where the wiring needs it, restores the boot config from its snapshot,
# rebuilds every initrd and verifies the results. Every step is
# idempotent: running it on a healthy system changes nothing observable.
# Refuse to decide anything through a planted symlink at any name this
# route reads, restores or writes.
    for _rp in "$BL" "$BL.t2center-bak" "$BL.t2center-bak.new" \
                /etc/default/grub \
                /etc/default/grub.t2center-bak "$GRUBCFG" \
                "$GRUBCFG.t2center-bak" "$GRUBCFG.t2center-bak.new"; do
      if [ -L "$_rp" ]; then
        echo "error: $_rp is a symlink — remove it before repairing" >&2
        exit 4
      fi
    done
    rm -f "$GRUBCFG.t2center-bak.new"
# 1) Boot config recovery FIRST: an interrupted update-grub may have
#    left a half-written grub.cfg; the snapshot is the only bootable
#    copy. grub_recover restores it (or retires it when the live file
#    is fine). rc=1 here means a symlink plant already refused above,
#    or a snapshot that cannot be put back — the repair must not
#    continue over a boot config it cannot vouch for.
    grub_recover 1 || exit 4
# 2) dGPU driver config: only the contradictory state gets touched.
#    The dangerous one is a blacklist while the mux does NOT route the
#    display to Intel: the panel hangs on the AMD card and next boot
#    the driver it needs is blocked — a black panel, same class of
#    damage this route exists to undo. The current panel owner does
#    not matter for the decision: if the blacklist already took effect
#    the panel reads as 'unknown' (no driver at all) and the state is
#    still fatal, so the live driver only picks the wording. A
#    consistent blacklist (mux Intel) or no blacklist at all is the
#    user's chosen state and stays exactly as it is.
    _bl_removed=0; _grub_regen=0; _svc_off=0; _rebuilt=0; _mux_set=0
warn_note() {
# A failure after this route already mutated boot files must still say
# so: the changes take effect at the next boot, and the caller only
# sees stderr on failure — silence here would hide that a reboot is
# now required no matter how the repair ended. A verified initrd
# rebuild counts too: that new initrd IS the live boot file now. A
# mux write counts as well: the panel only switches at the next POST.
  [ "$_bl_removed$_grub_regen$_svc_off$_mux_set" = 0000 ] && [ "$_rebuilt" -eq 0 ] && return 0
  echo "note: earlier repair steps DID change boot-effective files — a reboot is required even though this run failed; fix the cause and run repair again" >&2
}
# One trap covers EVERY exit of this branch — planned refusals and an
# unexpected set -e abort alike (a bare abort would otherwise die in
# silence after files were already changed). warn_note itself stays
# silent while nothing was mutated, so arming it early is harmless;
# the success path exits 0 and the trap only fires on non-zero.
# mux_repin_guard closes the same hole for the mux: a set -e abort
# inside mux_restore's unlock window carries no signal, so no trap
# handler runs — the guard re-pins through this EXIT path instead
# (it no-ops unless the window is actually open).
    trap '_rexs=$?; mux_repin_guard; [ "$_rexs" -ne 0 ] && warn_note' EXIT

    if [ -f "$BL" ]; then
# Removing a user's deliberate blacklist needs EVIDENCE that it is the
# black-screen contradiction, not absence of data. Two signals count:
# the mux efivar present and confirmed non-Intel, or the panel
# demonstrably driven by amdgpu right now. Mux unreadable AND panel not
# on AMD (rc 2 + no amdgpu) is undetermined: keep the blacklist and
# say so — silently destroying a chosen dGPU-off state is the damage
# class this verb must not join.
      _muxrc=0; mux_intel || _muxrc=$?
      _panel=$(panel_drv)
      if [ "$_muxrc" = 1 ] || [ "$_panel" = "amdgpu" ]; then
        if [ ! -e "$BL.t2center-bak" ]; then
# O_EXCL temp, not a fixed .new name: a pre-planted symlink at a
# predictable staging path would turn cp into a root write-through.
          _bltmp=$(mktemp "$BL.t2c.XXXXXX") \
            || { echo "error: cannot create snapshot temp in /etc/modprobe.d" >&2; exit 4; }
          cp -p "$BL" "$_bltmp" \
            && mv -f "$_bltmp" "$BL.t2center-bak" \
            || { rm -f "$_bltmp"; echo "error: cannot snapshot $BL before removing it" >&2; exit 4; }
        fi
        rm -f "$BL" || { echo "error: cannot remove $BL" >&2; exit 4; }
        _bl_removed=1
        if [ "$_panel" = "amdgpu" ]; then
          echo "note: dGPU blacklisted while the panel hangs on the AMD card — blacklist removed; it would black the screen at next boot" >&2
        else
          echo "note: dGPU blacklisted while the mux routes the display through it — blacklist removed; it would black the screen at next boot" >&2
        fi
      else
        if [ "$_muxrc" = 0 ]; then
          echo "note: dGPU blacklisted and the mux is confirmed Intel-first — consistent dGPU-off state, blacklist kept" >&2
        else
          echo "note: dGPU blacklisted but the display routing cannot be determined (no gpu-power-prefs efivar, panel not on AMD) — blacklist kept; it may be the user's chosen dGPU-off state" >&2
        fi
      fi
    fi
# 2b) Intel-first display routing: this hardware's firmware default puts
#     the panel on the AMD card, and every macOS boot (and failed-boot
#     recovery) silently resets gpu-power-prefs back to that — measured
#     on this machine as the hot dGPU-at-full-power state. The repair's
#     wiring target is Intel-first, so a CONFIRMED non-Intel value is
#     written back (full attribute incl. header, efivarfs semantics,
#     backed up and read-verified inside mux_restore). A mux that merely
#     cannot be READ proves nothing and is never written, and an
#     already-Intel mux is left exactly as it is — idempotent.
    _muxrc=0; mux_intel || _muxrc=$?
    if [ "$_muxrc" = 1 ]; then
      _mrc=0; mux_restore || _mrc=$?
      if [ "$_mrc" = 0 ]; then
        _mux_set=1
        echo "note: gpu-power-prefs was AMD-first — restored the Intel-first routing; the panel switches over at the next reboot" >&2
      fi
    elif [ "$_muxrc" = 2 ]; then
      echo "note: the gpu-power-prefs efivar could not be read — the display routing was left alone" >&2
    fi
# 3) Phantom-connector mitigation: with the panel on Intel and the
#    driver loaded, amdgpu keeps reporting a connected eDP-2 with no
#    EDID (commit-fail spam) unless the bootloader hides that connector
#    via video=eDP-2:d. Missing line + matching state -> add it (staged
#    temp + atomic rename + verify, same discipline as everywhere else
#    in this helper) and let the boot-menu step regenerate the config.
    _need_grub=0
    if ! grep -q 'video=eDP-2:d' /etc/default/grub \
       && [ "$(panel_drv)" = "i915" ] && [ -d /sys/module/amdgpu ] && [ ! -f "$BL" ]; then
      if [ ! -e /etc/default/grub.t2center-bak ]; then
# O_EXCL temp before the copy, same discipline as the blacklist and
# grub.cfg snapshots: a bare cp to a fixed name would write through a
# symlink planted between the guard pass and this line.
        _gdbak=$(mktemp /etc/default/grub.t2c.XXXXXX) \
          || { echo "error: cannot create grub defaults snapshot temp" >&2; exit 4; }
        cp -p /etc/default/grub "$_gdbak" \
          && mv -f "$_gdbak" /etc/default/grub.t2center-bak \
          || { rm -f "$_gdbak"; echo "error: cannot snapshot /etc/default/grub" >&2; exit 4; }
      fi
      GRTMP=$(mktemp /etc/default/grub.t2c.XXXXXX) || { echo "grub temp create failed" >&2; exit 4; }
      cp -P -p /etc/default/grub "$GRTMP" || { rm -f "$GRTMP"; echo "grub temp copy failed" >&2; exit 4; }
      GMODE=$(stat -c '%a' /etc/default/grub 2>/dev/null || echo 644)
      case "$GMODE" in ''|*[!0-7]*) GMODE=644 ;; esac
      sed -i '/^GRUB_CMDLINE_LINUX_DEFAULT=/ s/"$/ video=eDP-2:d"/' "$GRTMP"
      grep -q 'video=eDP-2:d' "$GRTMP" || { rm -f "$GRTMP"; echo "error: GRUB_CMDLINE_LINUX_DEFAULT line missing or unquoted in /etc/default/grub — cannot add the connector mitigation" >&2; exit 4; }
      chmod "$GMODE" "$GRTMP" && mv -f "$GRTMP" /etc/default/grub || { rm -f "$GRTMP"; echo "grub write failed" >&2; exit 4; }
      echo "note: added video=eDP-2:d connector mitigation to /etc/default/grub" >&2
      _need_grub=1
    fi
# 4) The self-guard: a leftover switcheroo unit would switch the card
#    off again at boot no matter what the blacklist says.
    if systemctl is-enabled amdgpu-off.service 2>/dev/null | grep -qx enabled; then
      ( 9<&-; systemctl disable --now amdgpu-off.service ) >/dev/null 2>&1 || true
      rm -f /etc/systemd/system/amdgpu-off.service
      ( 9<&-; systemctl mask amdgpu-off.service ) >/dev/null 2>&1 || true
      _svc_off=1
      echo "note: leftover amdgpu-off.service disabled and masked" >&2
    fi
# 5) Boot menu: regenerate when the live cfg is missing, damaged, when
#    grub_recover flagged a forced regeneration (restored snapshot or
#    defaults-vs-live divergence), or when the mitigation step just
#    wrote new defaults. The snapshot round-trip (first-touch,
#    temp+rename) guards update-grub's truncate-then-write exactly like
#    the old toggle route did.
    if [ ! -f "$GRUBCFG" ] || ! grub_cfg_sane "$GRUBCFG" || ! grub_preamble_ok "$GRUBCFG" \
       || [ "$GRUB_NEEDS_REGEN" = 1 ]; then
      _need_grub=1
    fi
    if [ "$_need_grub" = 1 ]; then
      if [ ! -e "$GRUBCFG.t2center-bak" ] && [ -f "$GRUBCFG" ]; then
# O_EXCL temp, same reason as the blacklist snapshot above.
        _grbak=$(mktemp "$GRUBCFG.t2c.XXXXXX" 2>/dev/null \
          || mktemp /tmp/grubcfg-t2c.XXXXXX) \
          || { echo "error: cannot create grub.cfg snapshot temp" >&2; exit 4; }
        cp -p "$GRUBCFG" "$_grbak" \
          && mv -f "$_grbak" "$GRUBCFG.t2center-bak" \
          || { rm -f "$_grbak"; echo "error: cannot snapshot grub.cfg before regenerating it" >&2; exit 4; }
      fi
      ( 9<&-; update-grub ) || {
        if [ -f "$GRUBCFG.t2center-bak" ] && [ ! -L "$GRUBCFG.t2center-bak" ] && mv -f "$GRUBCFG.t2center-bak" "$GRUBCFG"; then
          if grub_cfg_sane "$GRUBCFG" && grub_preamble_ok "$GRUBCFG"; then
            echo "error: update-grub failed — grub.cfg restored from the pre-run snapshot and verified sane; fix the update-grub cause and run repair again" >&2
          else
            echo "error: update-grub failed — the pre-run copy put back FAILS the sanity check: the live grub.cfg is not proven bootable; run update-grub manually and verify the boot menu" >&2
          fi
        elif [ -e "$GRUBCFG.t2center-bak" ]; then
          echo "error: update-grub failed — recover grub.cfg manually from $GRUBCFG.t2center-bak" >&2
        else
          echo "error: update-grub failed — no pre-run snapshot of grub.cfg existed to restore; regenerate with update-grub once the cause is fixed" >&2
        fi
        exit 4
      }
      if [ ! -L "$GRUBCFG" ] && [ -f "$GRUBCFG" ] && grub_cfg_sane "$GRUBCFG" && grub_preamble_ok "$GRUBCFG" \
         && { ! grep -q 'video=eDP-2:d' /etc/default/grub 2>/dev/null || grep -q 'video=eDP-2:d' "$GRUBCFG"; }; then
        rm -f "$GRUBCFG.t2center-bak"
      else
        if [ -f "$GRUBCFG.t2center-bak" ] && [ ! -L "$GRUBCFG.t2center-bak" ] && mv -f "$GRUBCFG.t2center-bak" "$GRUBCFG"; then
          echo "error: update-grub exited 0 but wrote a grub.cfg without a bootable menu or without the connector mitigation the defaults ask for — restored from the snapshot; run update-grub manually once the cause is fixed" >&2
        else
          echo "error: update-grub exited 0 but wrote a grub.cfg without a bootable menu or without the connector mitigation the defaults ask for — recover manually from $GRUBCFG.t2center-bak" >&2
        fi
        exit 4
      fi
      echo "note: boot menu regenerated" >&2
      _grub_regen=1
    fi
# 6) Initramfs for EVERY installed kernel + the verification whose
#    absence let a 33 MB module-free initrd brick this machine: an
#    interrupted or failed generation leaves a file that LOOKS present
#    but holds no storage driver, and the next boot drops to the
#    initramfs shell with 'ALERT! UUID=... does not exist'.
#    update-initramfs writes its temp INSIDE /boot and renames it in
#    (observed: 'other/temp*initrd*' + 'mv' in the strace of a full
#    run), so a crash mid-write cannot half-overwrite the live name;
#    a crash mid-build leaves no temp and the old file intact. The
#    per-kernel verify closes the remaining gap: an old-but-intact
#    file is never worse than a new-but-empty one.
    _bad=""; _missing=""
    if [ ! -x /usr/bin/lsinitramfs ]; then
      echo "error: /usr/bin/lsinitramfs is missing — install initramfs-tools-tools or initramfs-tools before repairing the boot chain" >&2
      exit 4
    fi
# Which modules the initrd must carry comes from the live root device:
# nvme here, ahci/sd_mod on other machines, every layer of an LVM/md
# stack at once. Hard-coding nvme would demand a module a SATA-root
# kernel cannot even build and fail a healthy machine forever. sysfs
# says nothing -> assume nvme. The sysfs SCSI disk driver is named
# 'sd' but its loadable module is sd_mod.ko, and a driver compiled
# into the kernel needs NO module in the initrd at all — demanding one
# would fail a healthy machine the same way. The grep accepts any path
# layout (lsinitramfs prefixes vary with initramfs-tools versions) and
# only the trailing module name.
    _rootdrvs=$(root_drv) || _rootdrvs=""
    _drvlist=""
    for _d in $_rootdrvs; do
      case "$_d" in sd) _d=sd_mod ;; esac
      case " $_drvlist " in *" $_d "*) ;; *) _drvlist="$_drvlist $_d" ;; esac
    done
# When sysfs named no storage driver at all (unreadable root, exotic
# layout), demanding nvme would punish a SATA machine and demanding
# nothing would wave a module-free initrd through. Fall back to the
# rule "the initrd must carry AT LEAST ONE well-known storage module".
    _unknown=0
    if [ -z "$_drvlist" ]; then _unknown=1; fi
    _kok='\.ko(\.(zst|xz|gz))?$'
    for _v in /boot/vmlinuz-*; do
      [ -e "$_v" ] || continue
      _k=${_v#/boot/vmlinuz-}
      if [ ! -d "/lib/modules/$_k" ]; then
        # vmlinuz without its module tree: a half-removed kernel install.
        # update-initramfs cannot build for it and the kernel cannot boot,
        # so do not fail the whole repair over it — say what to remove.
        echo "note: /boot/vmlinuz-$_k has no /lib/modules/$_k — orphaned kernel skipped; remove it with apt purge" >&2
        continue
      fi
# Which drivers THIS kernel needs as modules: a driver built into one
# kernel needs no module in ITS initrd, but a different installed
# kernel may ship it modularly — the built-in test must run per
# kernel or the mixed case silently skips the check that matters.
# A resolved name that is neither built-in nor a module of this kernel
# (a bridge or pseudo-driver the walk picked up) must not be demanded
# either: it could never be satisfied and would rebuild the initrd on
# every run. With the depfiles not yet generated (freshly installed
# kernel) the safe side is to demand the module.
      _mods=""; _bi=0
      for _d in $_drvlist; do
        if drv_builtin "/lib/modules/$_k/modules.builtin" "$_d"; then _bi=1; continue; fi
        if [ -f "/lib/modules/$_k/modules.dep" ] \
           && ! grep -Eq "(^|/)${_d}\.ko(\.(zst|xz|gz))?:?" "/lib/modules/$_k/modules.dep"; then
          echo "note: $_d names no module of kernel $_k — not demanded of its initrd" >&2
          continue
        fi
        _mods="$_mods $_d"
      done
# Nothing left to demand: fine when the stack is built into THIS
# kernel, but if none of the resolved names was built-in, the walk
# resolved only pseudo-drivers and no real check would run at all.
# Fall back to the at-least-one-storage-module rule so a module-free
# initrd cannot pass on an unverified stack.
      _vun=$_unknown
      if [ -z "$_mods" ] && [ "$_bi" = 0 ]; then _vun=1; fi
      _lst=$(/usr/bin/lsinitramfs "/boot/initrd.img-$_k" 2>/dev/null || true)
      _lack=""
      if [ "$_vun" = 1 ]; then
        printf '%s\n' "$_lst" | grep -Eq "lib/modules/.*/kernel/drivers/.*(nvme|ahci|sd_mod|virtio_blk|libata|mpt3sas|mpi3mr|megasas|uas|usb-storage)[_a-z0-9]*${_kok}" \
          || _lack=" storage"
      else
        for _m in $_mods; do
          printf '%s\n' "$_lst" | grep -Eq "lib/modules/.*/kernel/.*/${_m}${_kok}" || _lack="$_lack $_m"
        done
      fi
      if [ -n "$_lack" ]; then
        echo "note: /boot/initrd.img-$_k lacks the storage driver(s):$_lack — regenerating" >&2
        if [ -L "/boot/initrd.img-$_k" ]; then
          echo "error: /boot/initrd.img-$_k is a symlink — remove it before repairing" >&2
          exit 4
        fi
# Snapshot the old initrd through an O_EXCL temp (a fixed staging name
# could be pre-planted as a symlink and cp would write through it).
# If the rebuild fails or lands another unverified file, the snapshot
# goes back: the machine boots what it booted before this run instead
# of a newer-but-still-broken file.
        _irbak="/boot/initrd.img-$_k.t2center-old"
        if [ -L "$_irbak" ] || { [ -e "$_irbak" ] && [ ! -f "$_irbak" ]; }; then
          echo "error: $_irbak is not a regular file — remove it before repairing" >&2
          exit 4
        fi
        if [ ! -e "$_irbak" ]; then
# First-touch like every other snapshot: an older one already there
# is the oldest known copy and must not be overwritten by a possibly
# already-broken current file.
          _irtmp=$(mktemp "/boot/initrd-$_k.t2c.XXXXXX") \
            || { echo "error: cannot create snapshot temp in /boot (disk full?)" >&2; exit 4; }
          if ! cp -p "/boot/initrd.img-$_k" "$_irtmp" || ! mv -f "$_irtmp" "$_irbak"; then
            rm -f "$_irtmp"
            echo "error: cannot snapshot /boot/initrd.img-$_k before regenerating it (disk space in /boot?)" >&2
            exit 4
          fi
        fi
        ( 9<&-; update-initramfs -u -k "$_k" ) || { restore_initrd "/boot/initrd.img-$_k" "$_irbak"; _bad="$_bad $_k"; continue; }
        _lst=$(/usr/bin/lsinitramfs "/boot/initrd.img-$_k" 2>/dev/null || true)
        _lack=""
        if [ "$_vun" = 1 ]; then
          printf '%s\n' "$_lst" | grep -Eq "lib/modules/.*/kernel/drivers/.*(nvme|ahci|sd_mod|virtio_blk|libata|mpt3sas|mpi3mr|megasas|uas|usb-storage)[_a-z0-9]*${_kok}" \
            || _lack=" storage"
        else
          for _m in $_mods; do
            printf '%s\n' "$_lst" | grep -Eq "lib/modules/.*/kernel/.*/${_m}${_kok}" || _lack="$_lack $_m"
          done
        fi
        if [ -n "$_lack" ]; then
          restore_initrd "/boot/initrd.img-$_k" "$_irbak"
          _bad="$_bad $_k"
        else
          rm -f "$_irbak"
          _rebuilt=$((_rebuilt+1))
        fi
      fi
      [ -f "/boot/initrd.img-$_k" ] || _missing="$_missing $_k"
    done
# 7) Verdict. A failed or unverified regeneration for ANY installed
#    kernel fails the repair: a half-repaired boot chain is the state
#    this verb exists to end, and a kernel that shows up in the boot
#    menu must be bootable.
    if [ -n "$_bad" ]; then
      echo "error: repair could NOT produce a complete initrd for:$_bad — regenerate manually (update-initramfs -u -k <version>) and check disk space (/boot) and /lib/modules" >&2
      exit 4
    fi
    if [ -n "$_missing" ]; then
      echo "error: kernels without any initrd in /boot:$_missing — install the matching linux-modules package or remove the kernel" >&2
      exit 4
    fi
# 8) Verdict. Every change this route can make takes effect only at the
#    next boot: a removed blacklist, a regenerated boot menu, a masked
#    power-off unit and rebuilt initrds alike. So a reboot is offered
#    whenever ANY of them happened, not just for initrd rebuilds.
    _reboot=0
    if [ "$_rebuilt" -gt 0 ] || [ "$_bl_removed" = 1 ] || [ "$_grub_regen" = 1 ] || [ "$_svc_off" = 1 ] || [ "$_mux_set" = 1 ]; then
      _reboot=1
    fi
    echo "APPLIED repair (rebuilt=$_rebuilt reboot_required=$_reboot)"
    exit 0
    ;;
  *)
    echo "usage: $0 <status|repair>" >&2
    exit 2
    ;;
esac
