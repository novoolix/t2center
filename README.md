![T2 Center](assets/social-preview.png)

# T2 Center

**A control center for Apple T2 Macs running Linux.**

T2 Center puts the machine-specific knobs that T2-era Macs need under
Linux into one GTK4/libadwaita window: live sensors, GPU mux repair, fan
curve, CPU power presets, Touch Bar layout, keyboard backlight with
ambient-light auto-dim, Touch ID enrollment, touchpad tuning and the T2
audio pipeline — each with one click, each privileged action routed
through a small auditable helper script.

Built for a real problem: a 2019 MacBook Pro (T2, Radeon Pro 5500M) that
runs hot, loud and misrouted under Linux. Everything in this app is
driven by that one machine's measurements.

![Overview](docs/screenshots/01-overview.png)

## Download

Get the packaged **.deb** for Ubuntu 24.04 (amd64) from the
[releases page](https://github.com/novoolix/t2center/releases):

```sh
sudo apt install ./t2center_<version>_amd64.deb
```

That installs the app, both daemons with their systemd units, the
privileged helpers, the polkit policy and the menu entry. Update the
same way with a newer .deb, or rebuild from source (see
[Build & install](#build--install)). Requires a T2-patched kernel
([t2linux](https://t2linux.org)) — a T2 Mac without it is the only
deal-breaker.

---

## Why

Linux on T2 Macs works — thanks to the [t2linux](https://t2linux.org)
kernel — but the pieces macOS used to do silently are spread across sysfs
files, TLP drop-ins, grub snippets, efivars and D-Bus bridges. T2 Center
wraps exactly that layer:

- **The dGPU problem.** On the 16" 2019 model, if the display panel ends
  up wired to the AMD card, the dGPU idles at full power on the shared
  heatsink. The firmware variable `gpu-power-prefs` decides the wiring —
  and macOS or a failed boot can silently flip it back. T2 Center
  verifies and repairs the Intel-first routing, then pins the efivar
  immutable so nothing flips it behind your back.
- **The heat problem.** The 16" chassis cannot shed the chip's factory
  45 W budget. T2 Center ships power presets (TLP + intel_pstate + RAPL)
  tuned on this exact machine, and fan profiles for the T2 fan daemon.
- **The "where do I even set this" problem.** Touch Bar layout,
  ALS-driven backlight dimming, fingerprint re-enrollment, audio DSP —
  all in one window, in 16 languages.

## Pages

### GPU / dGPU
Live view of the actual wiring: mux state (Intel-first / AMD-first /
unknown), amdgpu driver state, detected GPUs. The **Repair** action
writes the Intel-first value into the `gpu-power-prefs` efivar —
attribute header taken from the live variable, full 4-byte value verified
by read-back, an undo copy kept first-touch, and the variable pinned
immutable (`chattr +i`) afterwards. A strict 8-byte shape gate refuses to
write anything if the variable does not measure exactly what this
firmware is supposed to hold.

![GPU / dGPU](docs/screenshots/02-gpu.png)

### Hardware
Full spec sheet probed live: model and board, CPU, RAM, battery wear /
cycles / charge time, dGPU presence and state, T2 bridge service states.

![Hardware](docs/screenshots/03-specs.png)

### Fan curve
Presets for the T2 fan daemon: Quiet (70→95 °C, logarithmic), Standard
(65→85 °C), Maximum (50→70 °C, linear), plus a custom curve editor.
Apply is one privileged action with an explicit confirmation step.

![Fan curve](docs/screenshots/04-fan.png)

### Power
Three presets measured on the hot 16" chassis:

| Preset | Turbo | Clock cap | RAPL PL1 / PL2 |
|---|---|---|---|
| Cool | off | ~1.6 GHz (70 %) | 20 W / 25 W |
| Balanced | off | ~2 GHz (90 %) | 35 W / 45 W |
| Performance | on | none | unlimited |

Each writes the TLP drop-in, `intel_pstate` and RAPL limits in one
privileged step; the previous drop-in is backed up and factory state is
one click away.

![Power](docs/screenshots/05-power.png)

### Touch Bar
Layout editor for the T2 Touch Bar: assign F-keys and system controls,
apply, or reset to the factory layout (your layout is kept as a backup).

![Touch Bar](docs/screenshots/06-touchbar.png)

### Lighting
Keyboard and Touch Bar backlight with real ambient-light sensing:
auto-dim profiles per AC/battery, dim-after timeouts, a night cap
window, and a GNOME ambient handover that gives your own setting back
when disabled.

![Lighting](docs/screenshots/07-lighting.png)

### Touch ID
Fingerprint re-enrollment for the T2 sensor: if your finger is already
enrolled in macOS, Linux needs one single touch to bind it. Also shows —
and can connect — the T2 bridge network the sensor hangs off.

![Touch ID](docs/screenshots/08-touchid.png)

### Touchpad
Pointer acceleration profile (system default / flat 1:1 / adaptive),
tap-to-click and natural scrolling, kept in one libinput config with a
restore-defaults action.

![Touchpad](docs/screenshots/09-touchpad.png)

### Audio DSP
The T2 audio bridge: speaker modes, ANC state and the T2 audio service
states — the DSP pipeline is not reachable through normal Linux audio
tools.

![Audio DSP](docs/screenshots/10-audio.png)

### Setup
One-time environment check: T2 kernel, bridge services, fan daemon,
polkit policy — every line says what is missing, and Setup installs and
enables what it can.

![Setup](docs/screenshots/11-setup.png)

## How privileged actions work

No setuid binaries, no "root mode". Every action that touches
root-owned state runs through a small, readable shell helper:

```
UI → control daemon (t2centerd) → polkit → helpers/t2center-<area>-apply.sh
```

- The helpers are plain shell, one verb set each
  (`status | repair | apply | reset`).
- Every helper re-validates its targets before writing: root ownership
  of every config directory it touches, symlink refusal on every path it
  opens, size/shape gates on firmware variables, config staging via
  `O_EXCL` + atomic rename.
- Every write is verified by read-back afterwards and every change keeps
  an undo copy — a failed write restores the previous state instead of
  leaving a half-applied one.
- The `gpu-power-prefs` repair additionally guards its write window
  against signals and abnormal exits, so the immutable pin is never
  silently dropped mid-flight.

## Architecture

```
src/
  app.rs        GTK4/libadwaita shell, navigation, page rebuilds
  ui/           one module per page (dashboard, gpu, specs, fan, ...)
  sensors.rs    live sysfs / power-supply / fan / GPU probes
  hwprobe.rs    hardware feature detection (dGPU, Touch Bar, Touch ID…)
  ctld.rs       control daemon (private socket, peer-uid checks)
  privexec.rs   action broker (polkit / staged helpers)
  i18n.rs       16-language pipeline with English fallback
helpers/        privileged shell helpers + systemd units
locales/        de, en, es, fr, hi, it, ja, ko, nl, pl, pt, ru, tr, uk, zh-CN, zh-TW
```

## Requirements

- A T2 Mac (MacBookPro15,x / 16,1, MacBookAir9,1, Mac mini 2020) running
  a T2-patched kernel (e.g. the [t2linux](https://t2linux.org) kernel).
- Ubuntu 24.04 or a derivative with GTK 4 + libadwaita development
  headers, and `polkit`.
- The usual t2linux backend services for the respective features (fan
  daemon, touchbar stack, t2audio, bridge network).

## Build & install

Grab the packaged **.deb** from the
[releases page](https://github.com/novoolix/t2center/releases) —
`sudo apt install ./t2center_<version>_amd64.deb` is all it takes
(binaries, helpers, polkit policy, systemd units, icon and menu entry).

Building from source:

```sh
cargo build --release
sudo ./install.sh          # same file layout as the .deb
bash scripts/make-deb.sh   # optional: package the tree as a .deb
```

## Translations

UI strings live in `locales/*.toml` (16 languages, English fallback). A
test enforces key parity in both directions plus non-empty values, so a
new string must be added to every locale file in the same change.

## Ecosystem

T2 Center does not reimplement any T2 driver. It drives the stack the
[t2linux](https://t2linux.org) community already builds and maintains —
the Setup page installs and checks exactly these upstream components:

| Component | Used for | Upstream |
|---|---|---|
| `linux-t2` kernel | T2 hardware support (BCE, SMC, audio, mux) | [t2linux/kernel](https://github.com/t2linux/kernel) · maintained by [AdityaGarg8](https://github.com/AdityaGarg8) |
| t2 APT repo | all packages below install from it | [AdityaGarg8/t2-ubuntu-repo](https://github.com/AdityaGarg8/t2-ubuntu-repo) |
| `t2fanrd` | fan control daemon; the Fan page writes its config | [GnomedDev/T2FanRD](https://github.com/GnomedDev/T2FanRD) |
| `tiny-dfr` | Touch Bar renderer; the Touch Bar page edits its config | [AsahiLinux/tiny-dfr](https://github.com/AsahiLinux/tiny-dfr) |
| `t2-touchid` | fingerprint verification via the SEP | [kaiT2en/KaiT2en-Fedora](https://github.com/kaiT2en/KaiT2en-Fedora) (André Eikmeyer) |
| `apple-t2-audio-config` | T2 audio device config | [kekrby/t2-better-audio](https://github.com/kekrby/t2-better-audio) |
| factory DSP configs | speaker/mic filter chains for the MBP 16" 2019 | derived from [lemmyg/t2-apple-audio-dsp](https://github.com/lemmyg/t2-apple-audio-dsp) (T2 Linux team, MIT) |
| `t2-ncm` | NetworkManager config for the T2 bridge network | [t2-ubuntu-repo](https://github.com/AdityaGarg8/t2-ubuntu-repo) |
| `tlp` | CPU power presets written by the Power page | [linrunner/tlp](https://github.com/linrunner/TLP) |
| `apfs-dkms` | optional APFS driver for reading the macOS volume | [linux-apfs/linux-apfs-rw](https://github.com/linux-apfs/linux-apfs-rw) |

GPU mux repair uses the efivarfs interface (`gpu-power-prefs`) as
documented in the [t2linux wiki](https://wiki.t2linux.org/guides/hybrid-graphics/).
If this app is useful, the credit belongs to the upstream maintainers —
T2 Center only puts a GUI on their work.

## License

MIT — see [LICENSE](LICENSE).

<p align="center"><img src="docs/logo.png" width="96" height="96" alt="T2 Center logo"></p>
