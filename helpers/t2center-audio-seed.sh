#!/bin/sh
# t2center audio DSP seeding (run as root: postinst, install.sh, setup helper).
# PipeWire only reads ~/.config/pipewire/pipewire.conf.d, so the T2 speaker/
# mic confs have to live in every human user's home. Seed the factory
# snapshot for each user that does not have the files yet. Never overwrite a
# user's own conf, never follow a planted symlink anywhere in the path.
#
# Model gate: the DSP profile per model comes from the table in this script,
# which mirrors the conf directories under /usr/local/lib/t2center/factory
# (and upstream t2-apple-audio-dsp). A model with no row has no profile
# anywhere: nothing to do, not a failure. The 16_1 confs are measured by this
# project (the speakers161 package wavs, /usr/share paths baked in); every
# other profile renders from upstream FIRs under
# /usr/local/share/t2center/dsp/<dir> and is labelled unmeasured in the UI.
#
# Hard precondition — the FULL filter-chain plugin set the profile's confs
# instantiate must be present. Each half was measured on a fresh install and
# each one alone is fatal:
#  - pipewire built without LV2 support (stock Ubuntu 24.04 1.0.5, built with
#    -Dlv2=disabled) aborts with "can't load plugin type 'lv2'" and
#    "could not load mandatory module libpipewire-module-filter-chain" ->
#    pipewire.service crash-loops, no audio at all.
#  - the FIR convolvers reference wav files; without them the DSP node loads
#    but fails at start ("start node error -2").
#  - the mic conf instantiates LADSPA amp_1181/sc4_1882 and a lookahead
#    limiter (all from swh-plugins); the upstream-profile speaker confs
#    additionally name the bankstown.lv2, lsp-plugins.lv2 and
#    fast_lookahead_limiter-swh.lv2 bundles.
# A half-proven plugin install must NOT be seeded: the Setup UI repairs the
# prerequisites (audio-dsp verb) and then calls this script again.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin

FACTORY=/usr/local/lib/t2center/factory
DSPDATA=/usr/local/share/t2center/dsp
product=$(cat /sys/devices/virtual/dmi/id/product_name 2>/dev/null \
  || cat /sys/class/dmi/id/product_name 2>/dev/null || true)
dir=""
verified=0
case "$product" in
  MacBookPro16,1) dir=16_1; verified=1 ;;
  MacBookPro16,2) dir=16_2 ;;
  MacBookPro16,3) dir=16_3 ;;
  MacBookPro16,4) dir=16_4 ;;
  MacBookPro15,1) dir=15_1 ;;
  MacBookPro15,2) dir=15_2 ;;
  MacBookPro15,4) dir=15_4 ;;
  MacBookAir8,1)  dir=8_1 ;;
  MacBookAir8,2)  dir=8_2 ;;
  MacBookAir9,1)  dir=9_1 ;;
  *)
    echo "AUDIO_SEED_SKIP: ${product:-unknown model} has no DSP profile" >&2
    exit 0 ;;
esac

# conf names: 16_1 keeps the upstream package names (161, no underscore);
# the generated profiles use the profile dir verbatim. Every profile's
# factory confs live under $FACTORY/<dir>/.
if [ "$verified" = 1 ]; then
    spk=10-t2_161_speakers.conf
    micc=11-t2_161_mic.conf
else
    spk=10-t2_${dir}_speakers.conf
    micc=11-t2_${dir}_mic.conf
fi
reason=""
lv2found=""
for m in /usr/lib/*/pipewire-0.3/libpipewire-module-filter-chain-lv2.so; do
    if [ -e "$m" ]; then lv2found=1; break; fi
done
[ -n "$lv2found" ] || reason="pipewire has no LV2 filter-chain module (needs the pipewire-upstream PPA)"
# gate on EXACTLY what this profile's confs reference, read from the
# per-profile requirements.txt the generator writes (and the 16_1 measured
# conf carries by hand). The plugin set differs per profile — e.g. the swh
# LV2 limiter only appears in 15_1/16_4 — so a fixed table would either
# over-block (skip a profile that does not need a bundle) or under-check.
reqf="$FACTORY/$dir/requirements.txt"
if [ -z "$reason" ] && [ ! -f "$reqf" ]; then
    reason="requirements.txt missing under $FACTORY/$dir"
fi
if [ -z "$reason" ]; then
    while IFS= read -r line; do
        kind=${line%% *}
        arg=${line#* }
        [ -n "$kind" ] || continue
        case "$kind" in
            lv2)
                [ -f "/usr/lib/lv2/$arg/manifest.ttl" ] \
                  || { reason="LV2 bundle $arg missing"; break; } ;;
            ladspa)
                [ -e "/usr/lib/ladspa/$arg.so" ] \
                  || { reason="LADSPA plugin $arg missing (swh-plugins)"; break; } ;;
            wav)
                # @DSPDIR@ in the requirement resolves to this profile's
                # FIR directory; the 16_1 line is already an absolute path.
                arg=$(printf '%s' "$arg" | sed "s|@DSPDIR@|$DSPDATA/$dir|")
                # shellcheck disable=SC2086  # glob in $arg is intended
                ls $arg >/dev/null 2>&1 \
                  || { reason="FIR impulse files missing ($arg)"; break; } ;;
            *)
                # a kind this script does not know must fail the gate —
                # silently skipping it would seed against unmet prerequisites
                reason="unknown requirement kind '$kind' in $reqf"; break ;;
        esac
    done < "$reqf"
fi
if [ -n "$reason" ]; then
    echo "AUDIO_SEED_SKIP: $reason" >&2
    exit 4
fi
if [ ! -d "$FACTORY" ] || [ ! -f "$FACTORY/$dir/$spk" ] || [ ! -f "$FACTORY/$dir/$micc" ]; then
    echo "AUDIO_SEED_SKIP: factory confs missing under $FACTORY/$dir" >&2
    exit 5
fi
spk=$dir/$spk; micc=$dir/$micc

# The generated confs carry @T2PCI@ (ALSA node name tag) and @DSPDIR@ (FIR
# wav directory) — the same facts the app probes: the 16,1 card sits on PCI
# 04:00.3, the 16,2 on e6:00.3, and PipeWire names every ALSA node after the
# function hosting it. A hardcoded tag matches nothing on the other model.
tag=""
if [ "$verified" != 1 ]; then
    tag=$(python3 - <<'PY'
import glob
for d in sorted(glob.glob('/sys/bus/pci/devices/*')):
    try:
        v = open(d + '/vendor').read().strip()
        c = open(d + '/class').read().strip()
    except OSError:
        continue
    if v == '0x106b' and c.startswith('0x04'):
        print('pci-' + d.rsplit('/', 1)[1].replace(':', '_'))
        break
PY
) || tag=""
    if [ -z "$tag" ]; then
        echo "AUDIO_SEED_SKIP: no Apple T2 audio PCI function found (needed for ALSA node names)" >&2
        exit 4
    fi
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
    for f in "$spk" "$micc"; do
        t=$d/$(basename "$f")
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
        if sed -e "s|@T2PCI@|$tag|g" -e "s|@DSPDIR@|$DSPDATA/$dir|g" "$FACTORY/$f" > "$tmpf" 2>/dev/null; then
            chmod 644 "$tmpf"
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
