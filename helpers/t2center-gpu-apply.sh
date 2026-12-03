#!/bin/sh
# t2center dGPU toggle helper (run via pkexec, or directly when already root).
# Usage: t2center-gpu-apply.sh <on|off|status>
# Mechanism: flips /etc/modprobe.d/blacklist-amdgpu.conf + rebuilds initramfs.
# The real power state change needs a reboot (T2 gmux does POST in firmware)
# this helper NEVER reboots; the app tells the user to do it manually.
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
    card=${c%%-*} # card1-eDP-1 -> card1
    d="$card/device/driver"
    if [ -e "$d" ]; then
      basename "$(readlink "$d")"
      return
    fi
  done
  echo unknown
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
    mux_intel && echo "mux=intel" || echo "mux=other"
# A surviving pre-run snapshot means an earlier apply died mid-write: the
# boot config may be half-written until the next on/off run recovers it,
# and a reboot before that boots the damaged cfg. Surface the pending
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
      echo "warning: a previous grub.cfg regeneration was interrupted — the next gpu on/off run restores the snapshot automatically (or remove $GRUBCFG.t2center-bak after verifying grub.cfg by hand)" >&2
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
  off)
    dirs_root_owned || exit 3
    lock_gpu || exit 5
# Safety gates first, BEFORE any mutation (the on-route invariant):
# if the panel currently hangs on the AMD card, blacklisting the
# driver would black the screen on next boot. Refuse unless mux is
# confirmed Intel-first AND the panel is not driven by amdgpu. A
# damaged grub.cfg from an interrupted earlier 'on' still matters on
# this route (status reports grub_recovery_pending and the next
# permitted verb restores it), but a refusal must not have already
# mv'd the snapshot over the live file to get there.
    if ! mux_intel; then
      if [ "$(panel_drv)" = "amdgpu" ]; then
        echo "REFUSED: display is driven by the AMD dGPU; switching it off would black the screen. Set the Intel mux first (gpu-power-prefs), e.g. via T2 Center specs page or dgpu-intel4.sh." >&2
        exit 3
      fi
    fi
# symlink guard before anything reads or writes under $BL — cp -a
# preserves links, so a planted symlink at $BL would have been copied
# as-is into the undo backup.
    [ ! -L "$BL" ] || { echo "REFUSED: $BL is a symlink" >&2; exit 4; }
# off does not rewrite the grub defaults and the card gets blacklisted
# either way (no amdgpu = no phantom connector), so a flagged
# regeneration is not forced on this route — only restoring a
# half-written boot config matters, and only now that no gate refuses.
# EXCEPTION: if the live grub.cfg is STILL unsane after recovery (the
# both-damaged case — snapshot was damaged too and the mv consumed it),
# refusing off is the honest move: writing a blacklist on top of a
# broken boot config turns a recoverable mess into a machine whose boot
# menu nobody inspected. dGPU-off is a thermal request, not an
# emergency; update-grub first is a one-line ask.
    # both-damaged on the off route refuses WITHOUT touching the
    # snapshot: grub_recover 0 would mv the (also-damaged) snapshot
    # over the live file and consume the only recovery copy, and the
    # refusal below fires anyway — that is strictly worse than
    # refusing up front. Live unsane AND snapshot unsane -> refuse
    # now, both files stay exactly where they are.
    # the live-name symlink gate belongs HERE too: this is the first
    # read of $GRUBCFG on the off route, and a planted symlink would
    # steer the both-damaged verdict through the attacker's file before
    # grub_recover ever reaches its own gate below.
    if [ -L "$GRUBCFG" ]; then
      echo "error: $GRUBCFG is a symlink — remove it before applying" >&2
      exit 4
    fi
    if [ -r "$GRUBCFG" ] && ! grub_cfg_sane "$GRUBCFG" \
       && [ -f "$GRUBCFG.t2center-bak" ] && [ ! -L "$GRUBCFG.t2center-bak" ] \
       && ! grub_cfg_sane "$GRUBCFG.t2center-bak"; then
      echo "error: neither the live grub.cfg nor its snapshot looks like a complete boot config — refusing to blacklist the dGPU over a broken boot menu; run update-grub (or restore a known-good grub.cfg) and retry" >&2
      exit 4
    fi
    grub_recover 0 || exit 4
    if [ -r "$GRUBCFG" ] && ! grub_cfg_sane "$GRUBCFG"; then
      echo "error: grub.cfg still does not look like a complete boot config after recovery — refusing to blacklist the dGPU on top of a broken boot menu; run update-grub (or restore a known-good grub.cfg) and retry" >&2
      exit 4
    fi
# first-touch backup — the gpu helper was the last writer
# replacing its undo copy unconditionally on every toggle.
# cp -a writes THROUGH a symlink planted at the bak
# name (root write-through) AND [ -e ] follows links, silently skipping
# the backup so the pristine original is lost. fan got this guard in
# the gpu sites were missed.
    if [ -L "$BL.t2center-bak" ]; then
      echo "REFUSED: $BL.t2center-bak is a symlink — remove it before applying" >&2; exit 4
    fi
    if [ -f "$BL" ] && [ ! -e "$BL.t2center-bak" ]; then
      cp -a "$BL" "$BL.t2center-bak"
    fi
# cat > follows a planted symlink and truncates in
# place; write a temp and rename (atomic, no symlink target write).
# [ -L ] + rm -f + cat > at a PREDICTABLE name still had a
# re-plant window. mktemp creates atomically (O_EXCL) at a random name
# in the target dir — predictability and the window are gone together.
    BLTMP=$(mktemp "$BL.t2c.XXXXXX") || { echo "temp create failed" >&2; exit 4; }
    cat > "$BLTMP" <<'EOF'
# amd dGPU deaktiviert (Display laeuft an Intel; dgpu-intel4 muss gesetzt sein!)
blacklist amdgpu
blacklist amdxcp
EOF
    chmod 644 "$BLTMP" && mv -f "$BLTMP" "$BL" || { rm -f "$BLTMP"; echo "write failed" >&2; exit 4; }
    ;;
  on)
    dirs_root_owned || exit 3
    lock_gpu || exit 5
# EVERY refusal check of BOTH mutations runs before the FIRST mutation.
# A refusal at any point now leaves the system exactly as it was:
# no grub rewrite, no bootloader regeneration, no blacklist touch.
    [ ! -L /etc/default/grub ] || { echo "REFUSED: /etc/default/grub is a symlink" >&2; exit 4; }
    if [ -f "$BL" ]; then
      [ ! -L "$BL" ] || { echo "REFUSED: $BL is a symlink" >&2; exit 4; }
      [ ! -L "$BL.t2center-bak" ] || { echo "REFUSED: $BL.t2center-bak is a symlink — remove it before applying" >&2; exit 4; }
    fi
    [ ! -L /etc/default/grub.t2center-bak ] || { echo "REFUSED: /etc/default/grub.t2center-bak is a symlink" >&2; exit 4; }
# recovery runs AFTER those refusal guards: a guard exit 4 must not
# have already consumed the snapshot it would need.
    grub_recover || exit 4
# grub mitigation FIRST among the MUTATIONS: with the blacklist guards
# hoisted above, every grub failure still exits 4 while the blacklist
# is untouched — and now no grub work happens if the blacklist state
# would be refused at all (the old order committed grub, then refused
# on the symlinked blacklist = half-applied 'on').
# Phantom connector guard: after the gmux routes eDP to Intel, amdgpu
# still reports a connected eDP-2 with no EDID (commit-fail spam).
# Forced regeneration after interrupted-run recovery must happen even
# when the mitigation line is already present: the restored cfg
# predates it, so skipping on the mitigation alone would boot
# unmitigated — the exact state this block exists to prevent.
    if ! grep -q 'video=eDP-2:d' /etc/default/grub || [ "$GRUB_NEEDS_REGEN" = 1 ]; then
      if ! grep -q 'video=eDP-2:d' /etc/default/grub; then
# the /etc/default/grub symlink guard now runs BEFORE the grep
# sed -i re-resolves the path and
# writes in place. Edit a temp copy, atomic rename — same discipline
# as the blacklist write in the `off` verb.
# same mktemp rule for the grub temp check-then-rm-then-cp
# at a predictable name; sed -i then re-resolved the path. First
# touch backup: toggling gpu on/off must not replace the pristine
# grub backup with the already-tuned file (TLP/fan class).
# the mktemp ran BEFORE these guards, so a refused
# state (symlinked grub backup) left a stray /etc/default/grub.t2c.*
# behind. Every other temp in this diff is created only after all
# guards pass — same rule here.
      if [ -L /etc/default/grub.t2center-bak ]; then
        echo "REFUSED: /etc/default/grub.t2center-bak is a symlink" >&2; exit 4
      fi
      if [ ! -e /etc/default/grub.t2center-bak ]; then
        cp -a /etc/default/grub /etc/default/grub.t2center-bak
      fi
      GRTMP=$(mktemp /etc/default/grub.t2c.XXXXXX) || { echo "grub temp create failed" >&2; exit 4; }
      cp -P -p /etc/default/grub "$GRTMP" || { rm -f "$GRTMP"; echo "grub temp copy failed" >&2; exit 4; }
# a blind chmod 644 would weaken a hardened
# 640/600 grub to world-readable. Preserve the source mode.
      GMODE=$(stat -c '%a' /etc/default/grub 2>/dev/null || echo 644)
      case "$GMODE" in ''|*[!0-7]*) GMODE=644 ;; esac
      sed -i '/^GRUB_CMDLINE_LINUX_DEFAULT=/ s/"$/ video=eDP-2:d"/' "$GRTMP"
# a sed with no match exits 0: if the GRUB_CMDLINE_LINUX_DEFAULT line
# is missing or does not end in a quote, the mitigation was NEVER
# written yet the verb reported APPLIED and un-blacklisted the card
# (the exact phantom-connector commit-fail the mitigation exists for).
# Verify the mitigation is actually IN the staged file before
# committing it and before update-grub.
      grep -q 'video=eDP-2:d' "$GRTMP" || { rm -f "$GRTMP"; echo "error: GRUB_CMDLINE_LINUX_DEFAULT line missing or unquoted in /etc/default/grub — refusing to un-blacklist without the mitigation" >&2; exit 4; }
      chmod "$GMODE" "$GRTMP" && mv -f "$GRTMP" /etc/default/grub || { rm -f "$GRTMP"; echo "grub write failed" >&2; exit 4; }
      fi
# set -e let a failing update-grub abort with NO message
# after /etc/default/grub was already renamed — config edited, boot
# loader stale, nobody told. Actionable error instead.
# The regeneration runs for BOTH entry reasons: mitigation newly written,
# or forced after an interrupted run (GRUB_NEEDS_REGEN).
# update-grub regenerates /boot/grub/grub.cfg via 'cat $cfg.new > $cfg':
# truncate-then-write, NOT atomic. A hard budget kill landing inside
# that window leaves a half-written grub.cfg and the machine may not
# boot. Snapshot the working config aside first: the failure branch
# restores it, and after a timeout kill (which runs no handler at all)
# the snapshot is the one-line recovery instead of a root inventur.
# Same backup-symlink discipline as $BL.t2center-bak and the grub
# default: cp follows a planted symlink at the DESTINATION and writes
# through it as root, so the link must be refused before the snapshot.
# FIRST-TOUCH, not overwrite: after a budget kill the half-written
# grub.cfg and the intact snapshot coexist, and the snapshot is then
# the only bootable copy left. Blindly cp-overwriting it on the next
# run would replace the last good config with the damaged one and
# restore THAT on the next failure. A surviving backup therefore stays
# untouched; only a successful regeneration retires it. The snapshot
# itself lands via temp+rename: a kill inside a direct cp would leave a
# half-written snapshot standing in for the good config.
# refusal FIRST, first-touch skip second: -f follows links, so the old
# condition silently skipped the snapshot whenever a symlink at the bak
# name pointed at a regular file. The guards must fire regardless of
# the link target. (grub_recover above already refuses any symlink at
# these names; this is the same discipline repeated at the write site.)
      [ ! -L "$GRUBCFG" ] || { echo "REFUSED: $GRUBCFG is a symlink" >&2; exit 4; }
      [ ! -L "$GRUBCFG.t2center-bak" ] || { echo "REFUSED: $GRUBCFG.t2center-bak is a symlink" >&2; exit 4; }
      [ ! -L "$GRUBCFG.t2center-bak.new" ] || { echo "REFUSED: $GRUBCFG.t2center-bak.new is a symlink" >&2; exit 4; }
      if [ -f "$GRUBCFG" ] && [ ! -e "$GRUBCFG.t2center-bak" ]; then
        # remember whether what we are snapshotting passed sanity: the
        # forced-regeneration branches may have just restored an
        # ALSO-damaged copy (both-damaged), and if update-grub then
        # fails, this very copy goes back live. The restore message
        # must not call that a good config — an operator reading it
        # would stop looking.
        if grub_cfg_sane "$GRUBCFG"; then _recap_sane=1; else _recap_sane=0; fi
        cp -p "$GRUBCFG" "$GRUBCFG.t2center-bak.new" \
          && mv -f "$GRUBCFG.t2center-bak.new" "$GRUBCFG.t2center-bak" \
          || { rm -f "$GRUBCFG.t2center-bak.new"; echo "error: cannot snapshot grub.cfg before regenerating it" >&2; exit 4; }
      fi
      # the ( 9<&-; ... ) form closes the inherited lock fd in the
      # CHILD before exec: flock lives on our own open file
      # description, so this cannot weaken the lock, but it stops
      # update-grub's stragglers (mkconfig leftovers, backgrounded
      # helpers) from carrying the descriptor and parking the inode
      # flock long after this apply exited.
      ( 9<&-; update-grub ) || {
# the restore must not repeat the very pattern this snapshot exists
# for: cp truncates the destination before writing (a second interrupt
# here leaves both files half-written), and a check-then-cp pair has a
# swap window. rename is atomic, and rename does not follow a planted
# destination symlink — it replaces the link itself. Report honestly:
# distinguish the three outcomes, and never point at a backup that was
# never taken (no grub.cfg before this run = no snapshot existed).
# And never send the operator down a path that cannot work: the grub
# defaults file already carries the video= mitigation at this point, so a plain
# re-run of the verb skips the grub block (its guard sees the mitigation
# present) and grub.cfg is NEVER regenerated — the exact
# phantom-connector state the verb exists to prevent. Say what to do.
        if [ ! -f "$GRUBCFG.t2center-bak" ]; then
          echo "error: update-grub failed — no pre-run snapshot of grub.cfg existed to restore; regenerate with update-grub once the cause is fixed" >&2
        elif [ -L "$GRUBCFG.t2center-bak" ]; then
# mv does not follow the link, it REPLACES grub.cfg with it: the boot
# config would become a pointer to whatever the planted link names.
          echo "error: update-grub failed AND $GRUBCFG.t2center-bak is a symlink — not restoring through it; remove the link and recover manually" >&2
        elif mv -f "$GRUBCFG.t2center-bak" "$GRUBCFG"; then
          if [ "${_recap_sane:-1}" = 0 ]; then
            echo "error: update-grub failed — the pre-run copy put back is the one a damaged recovery had restored, and it FAILS the sanity check: the live grub.cfg is not proven bootable; run update-grub manually and verify the boot menu" >&2
          else
            echo "error: update-grub failed — grub.cfg restored from the pre-run snapshot; /etc/default/grub ALREADY has the new video= setting: find and fix the update-grub cause, then re-run the verb (the recovery path compares defaults vs live cfg and regenerates) and verify grub.cfg carries video=eDP-2:d" >&2
          fi
        else
          echo "error: update-grub failed AND restoring grub.cfg failed — recover manually from $GRUBCFG.t2center-bak or regenerate with update-grub" >&2
        fi
        exit 4
      }
# re-assert the link guard HERE too: update-grub's own write goes through
# whatever inode sits at $GRUBCFG, and a swapped-in symlink would make the
# sanity verdict read the attacker's target instead of the boot config.
# The else branch's mv -f replaces the link itself atomically, so a link
# found here lands in the restore path rather than retiring the snapshot.
# the same bar as the recovery side: a regenerated cfg that lost its
# preamble (or its stanzas) to a partial write must not retire the
# snapshot — the verdict reads the live file, not just update-grub's
# exit code.
      # update-grub EXITED 0: the write completed, so this file is not
      # an interrupted tail cut (that state only ever shows up in the
      # pre-run recovery checks, which run their own count gate).
      # sane+preamble+video= on a completed write is proof of a good
      # config; a lower entry count than the snapshot is then the
      # expected kernel-autopurge prune. Say so and retire the
      # safety copy — keeping it forever against a legitimate prune
      # only leaves noise and a stale copy that a later recovery could
      # resurrect purged entries from.
      if [ ! -L "$GRUBCFG" ] && [ -f "$GRUBCFG" ] && grub_cfg_sane "$GRUBCFG" && grub_preamble_ok "$GRUBCFG" && grep -q 'video=eDP-2:d' "$GRUBCFG"; then
        if [ "$(grub_entry_count "$GRUBCFG")" -lt "$(grub_entry_count "$GRUBCFG.t2center-bak")" ]; then
          echo "note: regenerated grub.cfg has fewer entries than before the run — treated as a package prune (update-grub completed cleanly); snapshot retired" >&2
        fi
        rm -f "$GRUBCFG.t2center-bak"
      else
# update-grub said success but the regenerated cfg is empty, has no
# bootable menu, or never picked up the video= mitigation from the
# defaults file — a partial write or a dropped cmdline. Exit code alone
# is not proof of a bootable AND mitigated config, so put the snapshot
# back (same atomic rename as the failure branch) instead of leaving a
# broken or unmitigated cfg as the live one.
        if [ -f "$GRUBCFG.t2center-bak" ] && [ ! -L "$GRUBCFG.t2center-bak" ] && mv -f "$GRUBCFG.t2center-bak" "$GRUBCFG"; then
          if [ "${_recap_sane:-1}" = 0 ]; then
            echo "error: update-grub exited 0 but wrote a grub.cfg without a bootable menu or without the video= mitigation — put the pre-run copy back, but that copy itself FAILED the sanity check (it came from a damaged recovery): the live config is not proven bootable, run update-grub manually and verify the boot menu" >&2
          else
            echo "error: update-grub exited 0 but wrote a grub.cfg without a bootable menu or without the video= mitigation — restored from the snapshot; run update-grub manually once the cause is fixed" >&2
          fi
        elif [ -f "$GRUBCFG.t2center-bak" ]; then
          echo "error: update-grub exited 0 but wrote a grub.cfg without a bootable menu or without the video= mitigation — recover manually from $GRUBCFG.t2center-bak" >&2
        else
          echo "error: update-grub exited 0 but wrote a grub.cfg without a bootable menu or without the video= mitigation — no snapshot existed (no grub.cfg before this run); regenerate with update-grub once the cause is fixed" >&2
        fi
        exit 4
      fi
    fi
    if [ -f "$BL" ]; then
# cp -a preserves a planted symlink into the undo
# backup, so restoring would recreate the link instead of the real
# file. The `off` verb refuses this since; `on` lacked the guard.
      [ ! -L "$BL" ] || { echo "REFUSED: $BL is a symlink" >&2; exit 4; }
# first-touch the off-verb stores the ORIGINAL blacklist
# 'on' must not clobber it with the already-blacklisted-turned state
      if [ -L "$BL.t2center-bak" ]; then
        echo "REFUSED: $BL.t2center-bak is a symlink — remove it before applying" >&2; exit 4
      fi
      if [ ! -e "$BL.t2center-bak" ]; then
        cp -a "$BL" "$BL.t2center-bak"
      fi
      rm -f "$BL"
    fi

# Self-guard: any leftover switcheroo-off unit would switch the card OFF
# again at boot (external outputs dead despite the un-blacklist).
    if systemctl is-enabled amdgpu-off.service 2>/dev/null | grep -qx enabled; then
      ( 9<&-; systemctl disable --now amdgpu-off.service ) >/dev/null 2>&1 || true
      rm -f /etc/systemd/system/amdgpu-off.service
      ( 9<&-; systemctl mask amdgpu-off.service ) >/dev/null 2>&1 || true
    fi

    ;;
  *)
    echo "usage: $0 <on|off|status>" >&2
    exit 2
    ;;
esac

# same for the trailing initramfs rebuild — a bare set -e abort
# after the verb succeeded would look like a silent success/failure mix.
( 9<&-; update-initramfs -u ) || { echo "error: update-initramfs failed (config applied; regenerate manually)" >&2; exit 4; }
echo "APPLIED $ACT (reboot required)"
