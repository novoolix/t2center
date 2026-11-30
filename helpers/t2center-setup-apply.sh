#!/bin/sh
# t2center setup-assistant helper (pkexec). Installs missing T2 components
# from the t2-ubuntu-repo and starts their services. Only allowlisted
# package/service names pass — never arbitrary apt/systemd argv.
set -eu
# pkexec inherits the caller's env incl. PATH — as root
# here, never resolve commands through it
PATH=/usr/sbin:/usr/bin:/sbin:/bin

usage() { echo "usage: $0 <add-repo|install <pkg...>|enable <service...>>" >&2; exit 2; }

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
    # key landed in the APT trust store unchecked
    # and curl ran without the hardening update.rs documents in the same
    # diff (no caps/proto pin). Fetch capped, dearmor, verify the key
    # FINGERPRINT against the upstream t2-ubuntu-repo identity BEFORE
    # installing; the fpr matches the key this project has always shipped
    # (live-verified on this box), so rotation upstream = deliberate stop.
    KTMP=$(mktemp) || { echo "temp create failed" >&2; exit 4; }
    if ! curl -fsS --compressed --proto =https --max-time 20 --max-filesize 65536 \
         https://adityagarg8.github.io/t2-ubuntu-repo/KEY.gpg -o "$KTMP"; then
      rm -f "$KTMP"; echo "repo key fetch failed" >&2; exit 4
    fi
    DRTMP=$(mktemp) || { rm -f "$KTMP"; echo "temp create failed" >&2; exit 4; }
    if ! gpg --dearmor -o "$DRTMP" "$KTMP"; then
      rm -f "$KTMP" "$DRTMP"; echo "repo key dearmor failed" >&2; exit 4
    fi
    rm -f "$KTMP"
    fpr=$(gpg --show-keys --with-colons "$DRTMP" 2>/dev/null | awk -F: '/^fpr:/{print $10; exit}')
    if [ "$fpr" != "9F9873A566A73E27CFF0294FE2E496114ACDBFD4" ]; then
      rm -f "$DRTMP"
      echo "REFUSED: repo key fingerprint unexpected (got: ${fpr:-none}) — key rotation upstream needs an explicit update" >&2
      exit 4
    fi
    install -m 644 "$DRTMP" /etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg
    rm -f "$DRTMP"
    {
      echo "deb [signed-by=/etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg] https://adityagarg8.github.io/t2-ubuntu-repo ./"
      echo "deb [signed-by=/etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg] https://github.com/AdityaGarg8/t2-ubuntu-repo/releases/download/$codename ./"
    } > /etc/apt/sources.list.d/t2.list
    apt-get update -qq
    echo "REPO-ADDED $codename"
    ;;
  install)
    shift
    [ $# -ge 1 ] || usage
    for p in "$@"; do allow "$p" "$PKGS_OK"; done
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -- "$@"
    # tiny-dfr needs the Touch Bar USB device on configuration 2 before its
    # DRM driver binds; without this the bar stays keyboard-only after install.
    for p in "$@"; do
      [ "$p" = tiny-dfr ] || continue
      for d in /sys/bus/usb/devices/*/idVendor; do
        [ "$(cat "$d" 2>/dev/null)" = "05ac" ] || continue
        pdir=$(dirname "$d")
        [ "$(cat "$pdir/idProduct" 2>/dev/null)" = "8302" ] || continue
        echo 0 > "$pdir/bConfigurationValue" 2>/dev/null || true
        echo 2 > "$pdir/bConfigurationValue" 2>/dev/null || true
      done
    done
    echo "INSTALLED $*"
    ;;
  enable)
    shift
    [ $# -ge 1 ] || usage
    for s in "$@"; do allow "$s" "$SVCS_OK"; done
    systemctl enable --now "$@"
    echo "ENABLED $*"
    ;;
  *)
    usage
    ;;
esac
