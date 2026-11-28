#!/usr/bin/env bash
# T2 Center — Touch Bar (tiny-dfr) helper. Run via pkexec (or sudo -n in QA).
# status : key=value summary of /etc/tiny-dfr/config.toml + service state
# set    : $1=src file (world-readable tmp file streamed by the app holding the
#          full new config.toml). Backs up the old conf, installs, restarts.
# tiny-dfr's unit is STATIC: restart, never enable.
set -u
CONF=/etc/tiny-dfr/config.toml

case "${1:-}" in
  status)
    echo "service=$(systemctl is-active tiny-dfr 2>/dev/null)"
    if [ -f "$CONF" ]; then
      echo "conf=found"
      grep -E '^(MediaLayerDefault|DoublePressSwitchLayers)' "$CONF" || true
      awk '/^PrimaryLayerKeys/,/^\]/' "$CONF" | grep -c '{' | sed 's/^/primary_buttons=/'
      awk '/^MediaLayerKeys/,/^\]/' "$CONF" | grep -c '{' | sed 's/^/media_buttons=/'
    else
      echo "conf=missing"
    fi
    ;;
  set)
    SRC="${2:?missing src file}"
    [ -r "$SRC" ] || { echo "cannot read $SRC" >&2; exit 3; }
    [ -f "$CONF" ] && cp "$CONF" "$CONF.t2center-bak"
    install -m 644 "$SRC" "$CONF"
    systemctl restart tiny-dfr 2>/dev/null || true
    echo "APPLIED service=$(systemctl is-active tiny-dfr 2>/dev/null)"
    ;;
  reset)
    if [ -f "$CONF" ]; then
      mv "$CONF" "$CONF.t2center-reset"
    fi
    systemctl restart tiny-dfr 2>/dev/null || true
    echo "RESET personal conf removed (fallback /usr/share)"
    ;;
  *)
    echo "usage: $0 status | set <src.toml> | reset" >&2
    exit 2
    ;;
esac
