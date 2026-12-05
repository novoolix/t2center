#!/usr/bin/env bash
# Build a .deb from the compiled release tree (run after cargo build --release).
# Layout mirrors install.sh 1:1 so both paths land the same files; the deb
# just adds dpkg bookkeeping (version, deps, conffiles, systemd enable).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$(pwd)

BIN=target/release/t2center
CTL=target/release/t2centerd
BLD=target/release/backlightd
[ -x "$BIN" ] && [ -x "$CTL" ] && [ -x "$BLD" ] || {
    echo "FATAL: release binaries missing: run cargo build --release first" >&2; exit 1; }

VER=$(cat VERSION)
# the binary embeds CARGO_PKG_VERSION for the About box while the deb
# names itself after VERSION: divergent files would ship a package and
# an About screen that disagree: assert lock-step like the postrm
# literals above
if ! awk -v v="$VER" '/^\[package\]/{inpkg=1;next} /^\[/{inpkg=0} inpkg && $0 == "version = \"" v "\"" {found=1} END{exit !found}' Cargo.toml; then
    echo "FATAL: VERSION ($VER) and Cargo.toml version disagree: bump both" >&2
    exit 1
fi
# the staged binary embeds CARGO_PKG_VERSION at ITS compile time, so a stale
# target/release (compiled before the bump) would ship a package named
# $VER showing an older About/version to the user. Assert the number is
# really inside the binary that goes into the deb.
# grep WITHOUT -q reads to EOF: with pipefail a -q early exit SIGPIPEs
# strings and the pipeline fails even when the version matched.
if ! strings "$BIN" | grep -cE "(^|[^0-9.])${VER}([^0-9.]|$)" > /dev/null; then
    echo "FATAL: $BIN does not embed version $VER: run cargo build --release after the bump" >&2
    exit 1
fi
# The FIR data is not in the repo, so staging needs it on disk: fetch the
# pinned upstream revision if it is absent and refuse to build a deb whose
# profiles would ship an empty convolver.
bash scripts/fetch-dsp.sh
for d in 16_2 16_3 16_4 15_1 15_2 15_4 8_1 8_2 9_1; do
    ls dsp/$d/*.wav > /dev/null 2>&1 || {
        echo "FATAL: dsp/$d has no FIR wav: cannot package that profile" >&2; exit 1; }
done
[ -f dsp/LICENSE.asahi-audio ] || {
    echo "FATAL: dsp/LICENSE.asahi-audio missing: the FIR data needs its license" >&2; exit 1; }

ARCH=$(dpkg --print-architecture)
STAGE=$(mktemp -d /tmp/t2center-deb.XXXXXX)
trap 'rm -rf "$STAGE"' EXIT
install -d "$STAGE/DEBIAN"

install -Dm 755 "$BIN" "$STAGE/usr/local/bin/t2center"
install -Dm 755 "$CTL" "$STAGE/usr/local/bin/t2centerd"
install -Dm 755 "$BLD" "$STAGE/usr/local/bin/t2center-backlightd"
install -d "$STAGE/usr/local/lib/t2center/helpers" "$STAGE/usr/local/lib/t2center/factory"
install -m 755 helpers/t2center-apply-lock.sh      "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-backlight-apply.sh "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-fan-apply.sh       "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-gpu-apply.sh       "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-power-apply.sh     "$STAGE/usr/local/lib/t2center/helpers/"
install -Dm 644 helpers/99-t2center-power.rules    "$STAGE/usr/lib/udev/rules.d/99-t2center-power.rules"
install -m 755 helpers/t2center-setup-apply.sh     "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-audio-seed.sh      "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-touchbar-init.sh   "$STAGE/usr/local/lib/t2center/helpers/"
install -m 755 helpers/t2center-touchbar-apply.sh  "$STAGE/usr/local/lib/t2center/helpers/"
install -m 644 factory/touchbar.toml           "$STAGE/usr/local/lib/t2center/factory/"
# DSP profiles: the measured 16_1 pair plus one generated pair per
# upstream profile dir; each dir must ship exactly the speakers+mic conf
# the seed table names. FIR wavs travel under /usr/local/share/t2center/dsp.
for d in 16_1 16_2 16_3 16_4 15_1 15_2 15_4 8_1 8_2 9_1; do
    install -d "$STAGE/usr/local/lib/t2center/factory/$d"
    install -m 644 factory/$d/*.conf "$STAGE/usr/local/lib/t2center/factory/$d/"
    install -m 644 factory/$d/requirements.txt "$STAGE/usr/local/lib/t2center/factory/$d/"
done
for d in 16_2 16_3 16_4 15_1 15_2 15_4 8_1 8_2 9_1; do
    install -d "$STAGE/usr/local/share/t2center/dsp/$d"
    install -m 644 dsp/$d/*.wav "$STAGE/usr/local/share/t2center/dsp/$d/"
    install -m 644 dsp/$d/*.json "$STAGE/usr/local/share/t2center/dsp/$d/"
    [ -f dsp/$d/LICENSE.asahi-audio ] && install -m 644 dsp/$d/LICENSE.asahi-audio "$STAGE/usr/local/share/t2center/dsp/$d/" || true
done
install -m 644 dsp/LICENSE.asahi-audio "$STAGE/usr/local/share/t2center/dsp/"
install -m 644 dsp/LICENSE "$STAGE/usr/local/share/t2center/dsp/LICENSE.upstream"
install -Dm 644 helpers/t2centerd-rollout      "$STAGE/usr/local/lib/t2center/factory/daemon-rollout"
install -Dm 644 helpers/de.t2center.App.policy "$STAGE/usr/share/polkit-1/actions/de.t2center.App.policy"
install -Dm 644 assets/de.t2center.App.desktop "$STAGE/usr/share/applications/de.t2center.App.desktop"
install -Dm 644 assets/hicolor/scalable/apps/de.t2center.App.svg \
        "$STAGE/usr/share/icons/hicolor/scalable/apps/de.t2center.App.svg"
shopt -s nullglob
for svg in assets/hicolor/scalable/actions/*.svg; do
    install -Dm 644 "$svg" "$STAGE/usr/share/icons/hicolor/scalable/actions/$(basename "$svg")"
done
install -Dm 644 helpers/t2centerd.service \
        "$STAGE/etc/systemd/system/t2centerd.service"
install -Dm 644 helpers/t2center-backlightd.service \
        "$STAGE/etc/systemd/system/t2center-backlightd.service"

# control: hard deps = what the BINARY and every apply route need. tlp is a
# RECOMMENDS, not a hard dep: tlp Conflicts with power-profiles-daemon, which
# gnome-shell merely Recommends, and a hard Depends makes apt refuse the whole
# deb install on stock desktop boxes (pkgProblemResolver::Resolve, measured
# live). Skipping the Recommends only costs the Power page its backend, which
# the Setup page installs explicitly. The other t2linux feature daemons stay
# Recommends as well (Setup page installs them). The two LV2 hosts the
# shipped DSP confs instantiate (calf BassEnhancer, lsp mb_compressor) are
# Recommends too: apple-t2-audio-config only drops the confs, and without
# the plugin binaries pipewire's filter-chain aborts ("can't load plugin
# type 'lv2'") and pipewire.service crash-loops on status 254: measured
# live on a fresh second machine.
cat > "$STAGE/DEBIAN/control" <<EOF
Package: t2center
Version: $VER
Section: utils
Priority: optional
Architecture: $ARCH
Depends: libc6 (>= 2.35), libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.4), policykit-1, python3, acl, curl
Recommends: tlp, t2fanrd, tiny-dfr, t2-touchid, apple-t2-audio-config, t2-ncm, calf-plugins, lsp-plugins-lv2
Maintainer: novoolix <novoolix@users.noreply.github.com>
Homepage: https://github.com/novoolix/t2center
Description: control center for Apple T2 Macs on Linux
 GPU mux repair, fan curves, CPU power presets, Touch Bar layout,
 keyboard backlight with ambient auto-dim, Touch ID enrollment,
 touchpad tuning and the T2 audio DSP pipeline - one GTK4/libadwaita
 window, every privileged action through an auditable shell helper.
EOF

cat > "$STAGE/DEBIAN/conffiles" <<EOF
/etc/systemd/system/t2centerd.service
/etc/systemd/system/t2center-backlightd.service
EOF

cat > "$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
systemctl daemon-reload || true
# the power-source udev rule is a package file: load it without a reboot
udevadm control --reload-rules || true
# /etc/t2center must exist BEFORE any unit starts: both daemons list it
# in ReadWritePaths, and ReadWritePaths= on a missing directory aborts
# the exec with status 226/NAMESPACE (measured on a fresh deb install:
# t2center-backlightd flap-looped on restart). install.sh creates it on
# the manual path; the deb path needs the same guarantee here.
mkdir -p /etc/t2center
chmod 0755 /etc/t2center
# enable but do not force-start on a fresh box: t2centerd idles on a
# socket (safe), the backlight daemon only earns its keep with a profile
# applied in the Lighting page (the GUI starts it there).
systemctl enable t2centerd || true
systemctl enable t2center-backlightd || true
systemctl restart t2centerd || true
# Apply verbs (fan, lighting, gpu, power, touchbar) route through the
# daemon's unix socket when /etc/t2center/daemon-rollout exists; without
# the marker every click falls back to pkexec and asks for a password
# (measured: fresh deb installs prompted on the fan page, install.sh
# arms the marker itself but the deb path never did). Arm it only over
# a restart that stayed healthy across one RestartSec window: same
# intent as install.sh's proof: a crash-looping daemon must not leave
# the GUI probing a dead socket. An existing marker (user withdrew or
# armed it) is never overwritten.
mkdir -p /etc/t2center
if [ ! -e /etc/t2center/daemon-rollout ]; then
    nr0=$(systemctl show -p NRestarts --value t2centerd 2>/dev/null || echo x)
    sleep 5
    nr1=$(systemctl show -p NRestarts --value t2centerd 2>/dev/null || echo y)
    if systemctl is-active --quiet t2centerd && [ "$nr0" = "$nr1" ] \
       && command -v python3 >/dev/null 2>&1 && command -v setfacl >/dev/null 2>&1; then
        install -m 644 /usr/local/lib/t2center/factory/daemon-rollout /etc/t2center/daemon-rollout
    fi
fi
# --- Audio DSP per-user seeding ------------------------------------------------
# PipeWire only reads ~/.config/pipewire/pipewire.conf.d, so the T2 speaker/
# mic confs have to live in every human user's home: on a machine that never
# ran the manual t2linux audio steps the Audio page shows "conf missing"
# (measured on a fresh deb install). One shared script seeds it: same code
# path as the Setup assistant's audio-dsp verb and install.sh. It refuses to
# seed unless the FULL filter-chain plugin set is present (LV2-capable
# pipewire, calf + lsp bundles, the T2 FIR wavs, swh LADSPA plugins): a conf
# without any one of them makes pipewire's filter-chain abort or the DSP node
# fail at start ("start node error -2"): measured, no audio at all. rc=4/5
# is that refusal: informational only, the Setup page repairs and re-seeds.
if [ -x /usr/local/lib/t2center/helpers/t2center-audio-seed.sh ] \
   && ! [ -L /usr/local/lib/t2center/helpers/t2center-audio-seed.sh ]; then
# never exec through a planted symlink: anti-follow stance at every call site
    timeout -k 10 60 /usr/local/lib/t2center/helpers/t2center-audio-seed.sh \
      || echo "note: audio DSP confs NOT seeded: prerequisites incomplete (reason above); the Setup page can repair this" >&2
fi
# Touch Bar: the composite USB device only exposes its DRM display on
# configuration 2, the DRM driver is a module on kernel 6.15+, and the
# distro's tiny-dfr unit is static. All of that is handled by exactly one
# script: the same one the Setup helper runs, never inlined here.
if [ -x /usr/local/lib/t2center/helpers/t2center-touchbar-init.sh ] && ! [ -L /usr/local/lib/t2center/helpers/t2center-touchbar-init.sh ]; then
# never exec through a planted symlink: mirror the helper's and
# postrm's anti-follow stance at every call site
    # timeout mirrors the setup helper's call: a wedged systemctl must
    # not hang dpkg through the postinst; the helper's TERM handler
    # reverts the bus and exits before the KILL lands
    timeout -k 10 150 /usr/local/lib/t2center/helpers/t2center-touchbar-init.sh \
      || echo "note: touch bar bring-up reported a problem: the bar may stay keyboard-only (reason above, also in journalctl)" >&2
fi
update-desktop-database /usr/share/applications || true
gtk-update-icon-cache -q /usr/share/icons/hicolor || true
EOF

cat > "$STAGE/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = remove ]; then
    systemctl --no-reload disable --now t2centerd || true
    systemctl --no-reload disable --now t2center-backlightd || true
fi
EOF

# byte-exactness assertion for the postrm contract below: the drop-in
# literal the init script writes must appear verbatim here, or an
# evolving helper would silently orphan its boot hold on purge.
HB=helpers/t2center-touchbar-init.sh
# postrm retires drop-ins only when they byte-for-byte equal the
# literals below. Assert the helper carries the same VALUES: compare
# whole multi-line constants, not the printf spelling, which is freely
# refactorable while the written bytes are the real contract.
helper_src=$(cat "$HB")
if [[ "$helper_src" != *"DROPIN_CONTENT='[Install]
WantedBy=multi-user.target'"* ]]; then
    echo "FATAL: $HB DROPIN_CONTENT no longer holds the drop-in bytes postrm retires: update postrm together with the helper" >&2
    exit 1
fi
if [[ "$helper_src" != *"DROPIN_CONTENT_OLD='[Unit]
WantedBy=multi-user.target'"* ]]; then
    echo "FATAL: $HB DROPIN_CONTENT_OLD no longer holds the legacy drop-in bytes postrm retires: update postrm together with the helper" >&2
    exit 1
fi
# names as well as bytes: a renamed drop-in with unchanged content
# would pass the value checks yet orphan its boot hold on purge
for lit in "99-t2center-boot.conf" "enable.conf"; do
    if ! grep -qF "$lit" "$HB"; then
        echo "FATAL: $HB no longer names $lit which postrm retires: update postrm together with the helper" >&2
        exit 1
    fi
done
# the trailing newline IS part of the byte contract: postrm's cmp
# literals end in \n, so the helper's write must append exactly one.
# Pin the write form (the constant VALUES are asserted above; this
# pins the newline semantics that a printf '%s' refactor would break)
if ! grep -qF "printf '%s\\n' \"\$DROPIN_CONTENT\" > \"\$t\"" "$HB"; then
    echo "FATAL: $HB no longer writes DROPIN_CONTENT with a trailing newline: postrm's byte-exact cmp would orphan the drop-in" >&2
    exit 1
fi

# the seeding script must be shipped: the postinst above and the setup
# helper's audio-dsp verb both exec this exact path
if [ ! -f "$STAGE/usr/local/lib/t2center/helpers/t2center-audio-seed.sh" ]; then
    echo "FATAL: audio seed helper not staged: postinst and setup page cannot seed the DSP confs" >&2
    exit 1
fi

cat > "$STAGE/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = remove ] || [ "$1" = purge ]; then
# undo our [Install] drop-in for the static tiny-dfr unit so removing
# t2center leaves no boot-time hold on a foreign service. Only a
# drop-in that is byte-for-byte ours is touched: user-edited ones stay.
# The static unit is only enable-able through that drop-in, so the
# multi-user.target.wants symlink it produced is ours to remove too.
# CONTRACT: the cmp literals below must stay byte-identical to what
# helpers/t2center-touchbar-init.sh writes; make-deb.sh asserts that
# at build time because postrm runs after package files are gone and
# cannot source the helper.
    d=/etc/systemd/system/tiny-dfr.service.d
    ours=0
    f=$d/99-t2center-boot.conf
    # never follow symlinks: [ -f ] would let cmp read a planted
    # symlink's target and rm would delete the link while claiming the
    # drop-in as ours: mirror the init script's anti-follow stance
    # (the directory itself included: a symlinked $d redirects every
    # rm/cmp/rmdir below through the link)
    if [ -L "$d" ]; then
        echo "t2center postrm: $d is a symlink, leaving the drop-in tree alone" >&2
    elif [ -f "$f" ] && ! [ -L "$f" ] && printf '[Install]\nWantedBy=multi-user.target\n' | cmp -s - "$f"; then
        rm -f "$f"; ours=1
    fi
# an older release used a plain name (and both an [Unit] and an
# [Install] header version): each is retired byte-exactly and
# INDEPENDENTLY of the other: a machine that only ever saw the old
# file must not keep it behind the new one's existence check
    o=$d/enable.conf
    # [ ! -L "$d" ]: [ -f "$o" ] would traverse a symlinked drop-in DIR
    # and rm the target through it, breaking the "leave the tree alone"
    # promise the branch above just made
    if [ ! -L "$d" ] && [ -f "$o" ] && ! [ -L "$o" ] && {
        printf '[Install]\nWantedBy=multi-user.target\n' | cmp -s - "$o" ||
        printf '[Unit]\nWantedBy=multi-user.target\n' | cmp -s - "$o"; }; then
        rm -f "$o"; ours=1
    fi
    if [ "$ours" = 1 ]; then
# the wants symlink is removed only when it actually points at the
# unit file itself: a hand-made symlink of the same name but
# different target stays untouched
        w=/etc/systemd/system/multi-user.target.wants/tiny-dfr.service
        # readlink -f: a --root/chroot enable can leave a RELATIVE wants
        # link; resolve it so the same four absolute targets are matched
        case "$(readlink -f "$w" 2>/dev/null)" in
            /etc/systemd/system/tiny-dfr.service|/usr/lib/systemd/system/tiny-dfr.service|/lib/systemd/system/tiny-dfr.service|/run/systemd/system/tiny-dfr.service)
                rm -f "$w" ;;
        esac
        rmdir "$d" 2>/dev/null || true
    fi
fi
systemctl daemon-reload || true
udevadm control --reload-rules || true
gtk-update-icon-cache -q /usr/share/icons/hicolor || true
EOF
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/prerm" "$STAGE/DEBIAN/postrm"

OUT="t2center_${VER}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT"
echo "DEB: $OUT ($(stat -c %s "$OUT") bytes)"
