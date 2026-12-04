#!/bin/sh
# Fill dsp/<model>/ with the FIR and graph data of the T2 Linux audio project.
# The repo carries no binaries: this script downloads one pinned upstream
# revision and keeps only the per-model config directories. Everything else
# (generated PipeWire confs under factory/) is checked in as plain text.
#
# dsp/ layout after a successful run, per model directory (8_1 8_2 9_1
# 15_1 15_2 15_4 16_2 16_3 16_4):
#   graph.json  mic.json        upstream graph description
#   *.wav                       FIR impulse responses
#   LICENSE.asahi-audio         present in some directories only
set -eu

# pinned so a rebuild of a released deb stays byte-reproducible
UPSTREAM=t2-apple-audio-dsp
OWNER=lemmyg
REVISION=1895a70350e9444a78c63be20830b4813c5eb0f6
DIRS="8_1 8_2 9_1 15_1 15_2 15_4 16_2 16_3 16_4"

cd "$(dirname "$0")/.."
DEST=$PWD/dsp
if [ "${1:-}" = "--verify" ]; then
    missing=0
    for d in $DIRS; do
        [ -f "$DEST/$d/graph.json" ] || { echo "DSP-MISSING: $d/graph.json"; missing=1; }
        [ "$(ls "$DEST/$d"/*.wav 2>/dev/null | wc -l)" -ge 1 ] || { echo "DSP-MISSING: $d wav"; missing=1; }
    done
    [ -f "$DEST/LICENSE.asahi-audio" ] || { echo "DSP-MISSING: license"; missing=1; }
    [ "$missing" = 0 ] && echo DSP_OK || exit 3
    exit 0
fi

if [ -f "$DEST/REVISION" ] && [ "$(cat "$DEST/REVISION")" = "$REVISION" ]; then
    echo "DSP-PRESENT: $REVISION"
    exit 0
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
TARBALL=$TMP/$OWNER-$UPSTREAM-$REVISION.tar.gz
curl -fsSL --retry 3 -o "$TARBALL" \
    "https://codeload.github.com/$OWNER/$UPSTREAM/tar.gz/$REVISION"
tar -xzf "$TARBALL" -C "$TMP"
SRC=$TMP/$UPSTREAM-$REVISION/configs
[ -d "$SRC" ] || { echo "DSP-FETCH-FAIL: no configs/ in the tarball"; exit 4; }

for d in $DIRS; do
    [ -d "$SRC/$d" ] || { echo "DSP-FETCH-FAIL: upstream has no configs/$d"; exit 4; }
    rm -rf "$DEST/$d"
    install -d -m 755 "$DEST/$d"
    # graphs, FIRs and any per-directory license, nothing else
    find "$SRC/$d" -maxdepth 1 -type f \( -name '*.wav' -o -name '*.json' \
        -o -name 'LICENSE*' \) -exec install -m 644 '{}' "$DEST/$d/" \;
    # upstream ships graph.json under a couple of spellings
    [ -f "$DEST/$d/graph.json" ] || { echo "DSP-FETCH-FAIL: $d has no graph.json"; exit 4; }
done
printf '%s\n' "$REVISION" > "$DEST/REVISION"
# the FIR data comes from the Asahi Linux contributors; upstream carries that
# license only inside some model directories, keep one copy at the data root
if [ ! -f "$DEST/LICENSE.asahi-audio" ]; then
    for d in $DIRS; do
        if [ -f "$DEST/$d/LICENSE.asahi-audio" ]; then
            install -m 644 "$DEST/$d/LICENSE.asahi-audio" "$DEST/LICENSE.asahi-audio"
            break
        fi
    done
fi
if [ -f "$TMP/$UPSTREAM-$REVISION/LICENSE" ]; then
    install -m 644 "$TMP/$UPSTREAM-$REVISION/LICENSE" "$DEST/LICENSE"
fi
echo "DSP-FETCHED: $REVISION"
