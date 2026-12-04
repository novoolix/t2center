#!/bin/sh
# t2center audio DSP seeding (run as root: postinst, install.sh, setup helper).
# PipeWire only reads ~/.config/pipewire/pipewire.conf.d, so the T2 speaker/
# mic confs have to live in every human user's home. Seed the factory
# snapshot for each user that does not have the files yet. Never overwrite a
# user's own conf, never follow a planted symlink anywhere in the path.
#
# Hard precondition — the FULL filter-chain plugin set the confs instantiate
# must be present. Each half was measured on a fresh install and each one
# alone is fatal:
#  - pipewire built without LV2 support (stock Ubuntu 24.04 1.0.5, built with
#    -Dlv2=disabled) aborts with "can't load plugin type 'lv2'" and
#    "could not load mandatory module libpipewire-module-filter-chain" ->
#    pipewire.service crash-loops, no audio at all.
#  - the FIR convolvers reference /usr/share/pipewire/devices/apple/*.wav
#    (shipped by t2-apple-audio-dsp-speakers161); without them the DSP node
#    loads but fails at start with "start node error -2".
#  - the mic conf instantiates LADSPA amp_1181/sc4_1882 and the speaker
#    conf fast_lookahead_limiter_1913 (all from swh-plugins).
# A half-proven plugin install must NOT be seeded: the Setup UI repairs the
# prerequisites (audio-dsp verb) and then calls this script again.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin

FACTORY=/usr/local/lib/t2center/factory
# The bundled confs and the FIR wavs (macbook_pro_t2_16_1_*) are measured
# for the 16-inch 2019 only. A 13-inch (MacBookPro16,2) has a different
# speaker topology and its T2 card sits on a different PCI slot — seeding
# the 16-inch chain there maps channels onto hardware that does not exist.
# No DSP profile for that model = nothing to do, not a failure.
product=$(cat /sys/devices/virtual/dmi/id/product_name 2>/dev/null \
  || cat /sys/class/dmi/id/product_name 2>/dev/null || true)
if [ "$product" != "MacBookPro16,1" ]; then
    echo "AUDIO_SEED_SKIP: ${product:-unknown model} has no DSP profile (confs are measured for MacBookPro16,1 only)" >&2
    exit 0
fi
reason=""
lv2found=""
for m in /usr/lib/*/pipewire-0.3/libpipewire-module-filter-chain-lv2.so; do
    if [ -e "$m" ]; then lv2found=1; break; fi
done
[ -n "$lv2found" ] || reason="pipewire has no LV2 filter-chain module (needs the pipewire-upstream PPA)"
if [ -z "$reason" ]; then
    [ -f /usr/lib/lv2/calf.lv2/manifest.ttl ] \
      || reason="calf LV2 bundle missing"
fi
if [ -z "$reason" ]; then
    [ -f /usr/lib/lv2/lsp-plugins.lv2/manifest.ttl ] \
      || reason="lsp-plugins LV2 bundle missing"
fi
if [ -z "$reason" ]; then
    [ -f /usr/share/pipewire/devices/apple/macbook_pro_t2_16_1_tweeters_4-44k.wav ] \
      || reason="T2 FIR impulse files missing (t2-apple-audio-dsp-speakers161)"
fi
if [ -z "$reason" ]; then
    for l in amp_1181 sc4_1882 fast_lookahead_limiter_1913; do
        [ -e "/usr/lib/ladspa/$l.so" ] || { reason="LADSPA plugin $l missing (swh-plugins)"; break; }
    done
fi
if [ -n "$reason" ]; then
    echo "AUDIO_SEED_SKIP: $reason" >&2
    exit 4
fi
if [ ! -d "$FACTORY" ] || [ ! -f "$FACTORY/10-t2_161_speakers.conf" ] \
   || [ ! -f "$FACTORY/11-t2_161_mic.conf" ]; then
    echo "AUDIO_SEED_SKIP: factory confs missing under $FACTORY" >&2
    exit 5
fi

# getent through a temp file, not a pipe: a piped while-loop runs in a
# subshell and its counters would never reach the exit below.
gtmp=$(mktemp) || { echo "AUDIO_SEED_SKIP: temp create failed" >&2; exit 5; }
getent passwd > "$gtmp" 2>/dev/null
ok=0; fail=0; touched=0
while IFS=: read -r sname _ suid sgid _ shome _; do
    case "$suid" in ''|*[!0-9]*) continue;; esac
    [ "$suid" -ge 1000 ] && [ "$suid" -lt 60000 ] || continue
    case "$shome" in /home/*|/root) ;; *) continue;; esac
    [ -d "$shome" ] || continue
    touched=1
    c=$shome/.config
    if [ -L "$c" ] || [ -L "$c/pipewire" ] || [ -L "$c/pipewire/pipewire.conf.d" ]; then
        echo "note: symlinked pipewire conf path under $shome — seeding skipped for $sname" >&2
        continue
    fi
    for part in "$c" "$c/pipewire" "$c/pipewire/pipewire.conf.d"; do
        # a component that exists but is not a real directory (planted
        # symlink, device, fifo) stops this user — never resolve through
        # it. A missing component is fine: the mkdir below creates it.
        if [ -L "$part" ] || { [ -e "$part" ] && [ ! -d "$part" ]; }; then
            echo "note: $part is not a real directory — seeding skipped for $sname" >&2
            fail=1
            continue 2
        fi
        if [ ! -e "$part" ]; then
            mkdir "$part" 2>/dev/null || break
            chmod 700 "$part"
            chown "$suid:$sgid" "$part" 2>/dev/null || true
        fi
    done
    d=$c/pipewire/pipewire.conf.d
    [ -d "$d" ] || continue
    for f in 10-t2_161_speakers.conf 11-t2_161_mic.conf; do
        t=$d/$f
        # a symlink pointing at a real file = the user's own conf, present.
        # only a DANGLING link is broken: nothing can be seeded under it
        # without replacing what the user set up deliberately.
        if [ -L "$t" ]; then
            if [ -e "$t" ]; then ok=1; else fail=1; fi
            continue
        fi
        if [ -f "$t" ]; then ok=1; continue; fi
# atomic placement: install follows a destination symlink planted after
# the check above, so write a temp file in the SAME directory and mv it
# into place — rename replaces a planted link instead of writing through
# it. Same hardening the add-repo verb applies to /etc/apt.
        tmpf=$(mktemp "$d/.t2c-seed.XXXXXX") || { fail=1; continue; }
        if install -m 644 "$FACTORY/$f" "$tmpf" 2>/dev/null; then
            chown "$suid:$sgid" "$tmpf" 2>/dev/null || true
            if [ ! -L "$t" ]; then mv -n "$tmpf" "$t" 2>/dev/null || true; fi
        fi
        # mv -n leaves the temp in place when the target appeared meanwhile
        if [ -e "$tmpf" ]; then rm -f "$tmpf"; fi
        if [ -f "$t" ] && ! [ -L "$t" ]; then ok=1; else fail=1; fi
    done
done < "$gtmp"
rm -f "$gtmp"
if [ "$fail" = 1 ]; then
    echo "AUDIO_SEED_SKIP: at least one conf could not be placed" >&2
    exit 5
fi
if [ "$touched" = 0 ] || [ "$ok" = 0 ]; then
    echo "AUDIO_SEED_SKIP: no human user under /home (or /root) was seeded" >&2
    exit 5
fi
echo "AUDIO_SEED_OK"
