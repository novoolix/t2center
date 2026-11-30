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
    curl -fsS --compressed https://adityagarg8.github.io/t2-ubuntu-repo/KEY.gpg \
      | gpg --dearmor -o /etc/apt/trusted.gpg.d/t2-ubuntu-repo.gpg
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
