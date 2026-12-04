#!/bin/sh
# t2center setup-assistant helper (pkexec). Installs missing T2 components
# from the t2-ubuntu-repo and starts their services. Only allowlisted
# package/service names pass — never arbitrary apt/systemd argv.
set -eu
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin

usage() { echo "usage: $0 <add-repo|install <pkg...>|enable <service...>>" >&2; exit 2; }

# run the shared touch bar bring-up (single implementation:
# helpers/t2center-touchbar-init.sh, never inlined here). A hard
# bring-up failure is not swallowed: it is echoed as an error and
# raised in the verb's exit status (rc=5) so the Setup UI must show
# it instead of a green OK over a dead bar. A SKIPPED unit (not
# installed, or masked by the admin) is informational only.
TB_RC=0
# bring_up_tiny_dfr reports through the TB_RC global and returns 0 on
# every path (the marker case owns the verdict): callers MUST consult
# TB_RC after each call — never test the shell return of this function.
bring_up_tiny_dfr() {
# each call reflects its own attempt: bring-up is idempotent and
# self-retrying, so with a repeated tiny-dfr argument the LAST call's
# state is the real one — a stale failure from an earlier attempt must
# not outlive a later success (or vice versa).
  TB_RC=0
  ti=/usr/local/lib/t2center/helpers/t2center-touchbar-init.sh
  if [ ! -x "$ti" ] || [ -L "$ti" ]; then
    echo "warning: $ti missing — run install.sh or reinstall the package first" >&2
    TB_RC=5
    return 0
  fi
  out=$(timeout -k 10 150 "$ti" || true)
# 150s is generous over the script's own worst case (~60s of bounded
# retries) and still hard-bounds a wedged systemctl under pkexec. The
# child handles TERM itself (revert + report in its own trap) — an
# unhandled-signal kill would NOT run a shell's EXIT trap; -k escalates
# to KILL at 160s as the last resort if even that handler stalls.
# the marker is matched as a substring: systemctl's own chatter
# ("Created symlink ...") shares stdout with the marker line, an
# exact-match case would read the SUCCESS path as a failure
  case "$out" in
    *TOUCHBAR_READY*)   echo TOUCHBAR_READY ;;
    *TOUCHBAR_SKIPPED*) if [ "$CMD" = enable ]; then
# an EXPLICIT enable that does nothing (unit absent or masked) is a
# failed request, not a note: the Setup UI must not green-light it
                        echo "error: tiny-dfr not enabled (unit absent or masked)" >&2
                        TB_RC=5
                      else
                        echo "note: touchbar bring-up skipped (tiny-dfr absent or masked)" >&2
                      fi ;;
    *)                  echo "error: touchbar bring-up failed — the bar stays keyboard-only" >&2
                        TB_RC=5 ;;
  esac
}

CMD="${1:-}"
[ -n "$CMD" ] || usage

PKGS_OK="linux-t2 linux-t2-lts t2fanrd tlp tiny-dfr t2-touchid apple-t2-audio-config apfs-dkms"
SVCS_OK="t2fanrd tlp tiny-dfr kait2en-t2-touchid"

allow() {
# $1 = name, $2 = space-separated allowlist
  for ok in $2; do [ "$1" = "$ok" ] && return 0; done
  echo "refused name: $1" >&2
  exit 2
}

case "$CMD" in
  add-repo)
# Ubuntu release of this box, validated against the t2-ubuntu-repo set
# before it is interpolated into any URL or file.
    codename=$(. /etc/os-release && echo "${VERSION_CODENAME:-}")
    case " focal jammy noble oracular " in
      *" $codename "*) ;;
      *) echo "unsupported Ubuntu release: ${codename:-unknown}" >&2; exit 2 ;;
    esac
# the key landed in the APT trust store unchecked
# and curl ran without the hardening update.rs documents in the same
# diff (no caps/proto pin). Fetch capped, dearmor, verify the key
# FINGERPRINT against the upstream t2-ubuntu-repo identity BEFORE
# installing; the fpr matches the key this project has always shipped
# so rotation upstream = deliberate stop.
    KTMP=$(mktemp) || { echo "temp create failed" >&2; exit 4; }
    if ! curl -fsS --compressed --proto =https --proto-redir =https,https --max-redirs 2 \
         --max-time 20 --max-filesize 65536 \
         https://adityagarg8.github.io/t2-ubuntu-repo/KEY.gpg -o "$KTMP"; then
      rm -f "$KTMP"; echo "repo key fetch failed" >&2; exit 4
    fi
    DRTMP=$(mktemp) || { rm -f "$KTMP"; echo "temp create failed" >&2; exit 4; }
# mktemp
# pre-creates DRTMP; plain gpg --dearmor then either prompts
# "File exists. Overwrite?" on /dev/tty no tty under pkexec/GUI ->
# rc=2, the repo-add verb died EVERY run or refuses outright under
# batch. --yes makes the overwrite silent; invalid input still
# fails (checksum/parse error -> rc!=0), and the fingerprint gate
# below stays authoritative.
    if ! gpg --batch --yes --no-tty --dearmor -o "$DRTMP" "$KTMP"; then
      rm -f "$KTMP" "$DRTMP"; echo "repo key dearmor failed" >&2; exit 4
    fi
    rm -f "$KTMP"
# the old gate checked only the FIRST
# fingerprint, then installed the WHOLE keyring — a mirror prefixing the
# genuine key with one attacker key passed the gate and got that key
# into APT's trust store (apt honours every key in a.gpg file). Now
# EVERY fingerprint in the file must be one of the two pinned upstream
# ones pub 9F98...BFD4 + sub 7C22...3FAF, live-verified against the
# upstream KEY.gpg on 01.12, and the keyring must contain at least one
# key (an empty/garbage ring must not pass vacuously).
    kf=$(gpg --show-keys --with-colons "$DRTMP" 2>/dev/null | awk -F: '
      $1=="fpr"{n++; if($10!="9F9873A566A73E27CFF0294FE2E496114ACDBFD4" && $10!="7C22844512DAEA8E8B44D85348DC9F9CC66D3FAF") c++}
      END{printf "%d,%d", n+0, c+0}')
    if [ "${kf%%,*}" = "0" ] || [ "${kf##*,}" != "0" ]; then
      rm -f "$DRTMP"
      echo "REFUSED: repo keyring fingerprints unexpected ($kf = total,unpinned) — key rotation upstream needs an explicit update" >&2
      exit 4
    fi
# every other helper got
# dirs_root_owned; the APT trust-store write had none. A group/world
# writable /etc/apt/trusted.gpg.d OR a planted symlink at the exact
# destination = attacker-supplied key signs future apt packages.
    for d in /etc/apt/trusted.gpg.d /etc/apt/sources.list.d; do
# stat -c %u FOLLOWS a directory symlink and the
# per-target check only sees the final file — a symlinked trust dir
# would carry the install -m 644 write through the link.
      if [ -L "$d" ]; then rm -f "$DRTMP"; echo "reject: $d is a symlink — remove it before adding the repo" >&2; exit 4; fi
      u=$(stat -c '%u' "$d" 2>/dev/null)
      [ "$u" = "0" ] || { rm -f "$DRTMP"; echo "reject: $d not root-owned (uid=$u)" >&2; exit 3; }
      if find "$d" -maxdepth 0 -perm /g+w,o+w 2>/dev/null | grep -Fxq "$d"; then
        rm -f "$DRTMP"
        echo "reject: $d mode $(stat -c '%a' "$d") is group/world-writable — chmod go-w $d" >&2; exit 3
      fi
    done
    for t_ in /etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg /etc/apt/sources.list.d/t2.list; do
      [ -L "$t_" ] || continue
      rm -f "$DRTMP"
      echo "REFUSED: $t_ is a symlink — remove it before adding the repo" >&2; exit 4
    done
# install re-resolves the DESTINATION at write
# time — a symlink planted after the sweep above is written THROUGH.
# Same temp + atomic rename the t2.list got in mv unlinks a planted
# link instead of following it.
    KEYTMP=$(mktemp /etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg.t2c.XXXXXX) || { rm -f "$DRTMP"; echo "temp create failed" >&2; exit 4; }
    if ! cp -p "$DRTMP" "$KEYTMP"; then rm -f "$DRTMP" "$KEYTMP"; echo "key temp copy failed" >&2; exit 4; fi
    chmod 644 "$KEYTMP" && mv -f "$KEYTMP" /etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg || { rm -f "$KEYTMP"; echo "keyring install failed" >&2; exit 4; }
    rm -f "$DRTMP"
# `> t2.list` re-resolves the destination at write
# time — a symlink planted AFTER the sweep above sends root's write to an
# arbitrary file. Temp + atomic rename (the established pattern); mv -f
# unlinks a planted link instead of writing through it.
# LSTTMP was created BEFORE
# the dearmor, fingerprint and directory guards and every rejection path
# only reaped KTMP/DRTMP — each refusal leaked a root-owned temp file
# into /etc/apt/sources.list.d. Create it once all earlier guards passed.
    LSTTMP=$(mktemp /etc/apt/sources.list.d/t2.list.t2c.XXXXXX) || { echo "temp create failed" >&2; exit 4; }
    {
      echo "deb [signed-by=/etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg] https://adityagarg8.github.io/t2-ubuntu-repo ./"
      echo "deb [signed-by=/etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg] https://github.com/AdityaGarg8/t2-ubuntu-repo/releases/download/$codename ./"
    } > "$LSTTMP"
    mv -f "$LSTTMP" /etc/apt/sources.list.d/t2.list || { rm -f "$LSTTMP"; echo "t2.list install failed" >&2; exit 4; }
# under set -eu a failing apt-get update offline, DNS
# another apt lock holder aborted with apt's raw stderr but no
# t2center context — the operator could not tell repo-add failure
# "helper broken". Explicit diagnostic + rc=4.
    apt-get update -qq || { echo "error: apt-get update failed after adding the t2 repo — network or apt lock? (repo file installed; retry later)" >&2; exit 4; }
    echo "REPO-ADDED $codename"
    ;;
  install)
    shift
    [ $# -ge 1 ] || usage
    for p in "$@"; do allow "$p" "$PKGS_OK"; done
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -- "$@"
# tiny-dfr needs the Touch Bar USB device on configuration 2, the
# appletbdrm module bound and a boot target before its start survives:
# one shared script does the whole bring-up, same as the .deb postinst.
    for p in "$@"; do
      [ "$p" = tiny-dfr ] || continue
# the marker echo belongs to the init script's own stdout contract;
# the install verb's contract is INSTALLED only — notes and errors
# from bring-up go to stderr and survive this redirect
      bring_up_tiny_dfr >/dev/null
    done
# the success token comes LAST: a UI grepping stdout for INSTALLED must
# never see it on a run that ends rc=5 over a dead bar
    [ "$TB_RC" = 0 ] || exit "$TB_RC"
    echo "INSTALLED $*"
    ;;
  enable)
    shift
    [ $# -ge 1 ] || usage
    for s in "$@"; do allow "$s" "$SVCS_OK"; done
# tiny-dfr ships STATIC (postinst only starts it once, no [Install]
# section): plain systemctl enable is a no-op and the bar dies after
# every reboot. The shared bring-up script places the drop-in, enables
# and (re)starts it with re-enumeration retries — same code path as
# install. It already fully owns tiny-dfr, so the generic enable below
# must NOT touch it a second time (a second start races the script's
# own retry against the BindsTo= device).
    for s in "$@"; do
      [ "$s" = tiny-dfr ] || continue
# same stdout contract as the install verb: this verb's stdout carries
# ENABLED only — bring-up notes and errors live on stderr
      bring_up_tiny_dfr >/dev/null
    done
    rest=""
    for s in "$@"; do
      [ "$s" = tiny-dfr ] && continue
      rest="$rest $s"
    done
    rc_rest=0
    if [ -n "$rest" ]; then
# shellcheck disable=SC2086  # word-splitting rest is intended
        systemctl enable --now $rest || rc_rest=$?
    fi
    if [ "$rc_rest" != 0 ]; then
# the ENABLED token must not cover services whose enable failed either:
# the success line only ever lands over an all-green run
        echo "error: failed to enable: ${rest# } (systemctl rc=$rc_rest)" >&2
    fi
# both failures are reported (bring_up already echoed the touch bar
# reason); the exit code prefers the bring-up failure so a dead bar
# is never hidden behind an unrelated service error
    rc_final=$rc_rest
    [ "$TB_RC" = 0 ] || rc_final=$TB_RC
    [ "$rc_final" = 0 ] || exit "$rc_final"
    echo "ENABLED $*"
    ;;
  *)
    usage
    ;;
esac
