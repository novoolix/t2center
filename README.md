![T2 Center](assets/social-preview.png)

# T2 Center

**A control center for Apple T2 Macs running Linux.**

T2 Center puts the machine-specific knobs that T2-era Macs need under
Linux into one GTK4/libadwaita window: live sensors, GPU mux repair, fan
curve, CPU power presets, Touch Bar layout, keyboard backlight with
ambient-light auto-dim, Touch ID enrollment, touchpad tuning and a full
audio DSP editor. One click per action, every privileged action routed
through a small auditable helper script.

Built for a real problem: a 2019 MacBook Pro (T2, Radeon Pro 5500M) that
runs hot, loud and misrouted under Linux. Everything in this app is
driven by that machine's measurements, and power, fan and audio settings
scale per model instead of hardcoding one machine's numbers.

![Overview](docs/screenshots/01-overview.png)

## Platform support: built for Ubuntu, tested on Ubuntu only

T2 Center is built for **Ubuntu 24.04 LTS (Noble)**, and everything that
ships here is only tested there: the .deb, the Setup assistant, both
daemons, the helper scripts, the DSP seeding. Development and measurement
happen on a MacBookPro16,1 (16" 2019) and a 13" T2 MacBook Pro, both on
Ubuntu 24.04 with the t2linux kernel.

In theory the app core also runs on other Linux distributions: it is
plain GTK4/libadwaita, it needs only systemd, polkit and a T2-patched
kernel, and `install.sh` calls no package manager at all. Two pieces
do assume a Debian/Ubuntu base, and they will not work elsewhere:

- the **.deb packaging** (dpkg/apt bookkeeping),
- the **Setup page**: its package checks run `dpkg-query`, its install
  actions run `apt-get` and add the t2 APT repo. On another distro those
  rows report "Missing" and the Fix buttons cannot work. You would
  install kernel, fan daemon, touch bar stack and audio config from your
  own distro first, then use T2 Center as the control layer on top.

So on Fedora, Arch and friends: the GUI, both daemons and the privileged
helper scripts should work once the upstream t2 stack exists for your
distro, but nobody has run them there, and Setup's install verbs stay
apt-only. The app detects a non-Ubuntu base and shows an advisory on the
Hardware page (`hw-env-body` names the tested environment); `install.sh`
prints a matching note before it installs anything. Bug reports from
other distributions are welcome, patches even more so.

The one hard requirement everywhere: a T2-patched kernel
([t2linux](https://t2linux.org)). A T2 Mac without it is the only
deal-breaker.

## Download

Get the packaged **.deb** for Ubuntu 24.04 (amd64) from the
[releases page](https://github.com/novoolix/t2center/releases):

```sh
sudo apt install ./t2center_<version>_amd64.deb
```

That installs the app, both daemons with their systemd units, the
privileged helpers, the polkit policy and the menu entry. Update the
same way with a newer .deb, or rebuild from source (see
[Build & install](#build--install)).

---

## Why

Linux on T2 Macs works, thanks to the [t2linux](https://t2linux.org)
kernel, but the pieces macOS used to do silently are spread across sysfs
files, TLP drop-ins, grub snippets, efivars and D-Bus bridges. T2 Center
wraps exactly that layer:

- **The dGPU problem.** On the 16" 2019 model, if the display panel ends
  up wired to the AMD card, the dGPU idles at full power on the shared
  heatsink. The firmware variable `gpu-power-prefs` decides the wiring,
  and macOS or a failed boot can silently flip it back. T2 Center
  verifies and repairs the Intel-first routing, then pins the efivar
  immutable so nothing flips it behind your back. Models without a
  discrete GPU do not show that page at all.
- **The heat problem.** The 16" chassis cannot shed the chip's factory
  45 W budget. T2 Center ships power presets (TLP + intel_pstate + RAPL)
  that scale to each CPU's own power ceiling, plus fan profiles for the
  T2 fan daemon.
- **The "where do I even set this" problem.** Touch Bar layout,
  ALS-driven backlight dimming, fingerprint re-enrollment, audio DSP:
  all in one window, in 16 languages.

## Pages

### Overview
Live tiles, one per sensor group: CPU temperature, fan speed
(the headline is the mean of both fans, marked `1 Ø 2`), package power,
CPU clock, battery, throttling and the dGPU; the default set is
temperature, fan, power, battery and dGPU, and tiles can be shown, hidden
and reordered in **Edit tiles**. Every tile carries a 5-minute
graph: the newest minute is stretched on the right so recent movement stays
readable, and the minute grid plus `now / 1 min` up to `4 min` labels are
there from the first frame. Each chart keeps the primary value on the left
axis and the secondary on the right (rpm, load percent, the temperature
overlay), and the temperature axis always sits right. A chevron on each
tile expands it to a full chart with both axes labelled; the compact strip
stays a sparkline.

![Overview, all tiles expanded](docs/screenshots/12-overview-expanded.png)

### GPU / dGPU
Live view of the actual wiring: mux state (Intel-first / AMD-first /
unknown), amdgpu driver state, detected GPUs. The **Repair** action
writes the Intel-first value into the `gpu-power-prefs` efivar:
attribute header taken from the live variable, full 4-byte value
verified by read-back, an undo copy kept first-touch, and the variable
pinned immutable (`chattr +i`) afterwards. A strict 8-byte shape gate
refuses to write anything if the variable does not measure exactly what
this firmware is supposed to hold.

![GPU / dGPU](docs/screenshots/02-gpu.png)

### Hardware
Full spec sheet probed live: model and board, CPU, RAM, battery wear /
cycles / charge time, dGPU presence and state, T2 bridge service states.

![Hardware](docs/screenshots/03-specs.png)

### Fan curve
Presets for the T2 fan daemon: Quiet (70 to 95 °C, logarithmic), Standard
(65 to 85 °C, logarithmic), Maximum (50 to 70 °C, linear, and full speed
permanently), plus a custom curve editor per fan. Apply is one privileged
action with an explicit confirmation step.

![Fan curve](docs/screenshots/04-fan.png)

### Power
Three presets that scale to the chip's own RAPL ceiling
(`constraint_0_max_power_uw`) instead of hardcoded watts, so the same
preset means the same share of the budget on an 8 W MacBook Air and on a
45 W 16" i9. Values are snapped to the kernel's 1/8 W RAPL grid and
verified by read-back:

| Preset | Turbo | Clock cap | RAPL PL1 / PL2 |
|---|---|---|---|
| Cool | off | 70 % max_perf_pct | 44 % / 55 % of ceiling |
| Balanced | off | 90 % max_perf_pct | 78 % / 100 % of ceiling |
| Performance | on | none | uncap (kernel default) |

Measured on the two test machines: MacBookPro16,1 (45 W ceiling) Cool =
19.75 W / 24.75 W; 13" (28 W ceiling) Cool = 12.25 W / 15.4 W, Balanced =
21.75 W / 28 W. Each preset writes the TLP drop-in, `intel_pstate` and
RAPL limits in one privileged step; the previous drop-in is backed up and
factory state is one click away.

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
enrolled in macOS, Linux needs one single touch to bind it. Also shows,
and can connect, the T2 bridge network the sensor hangs off.

![Touch ID](docs/screenshots/08-touchid.png)

### Touchpad
Pointer acceleration profile (system default / flat 1:1 / adaptive),
tap-to-click and natural scrolling, kept in one libinput config with a
restore-defaults action.

![Touchpad](docs/screenshots/09-touchpad.png)

### Audio DSP
A full editor for the T2 speaker and mic DSP chain that PipeWire runs
through filter-chain. Every node of every chain gets slider rows that
span that control's own metadata range: speaker modes, FIR filters,
per-band EQ, preamp, compressor, limiter, sidechain and crossover
frequencies, on every supported T2 model. The factory curves from the
upstream DSP project are seeded per model, and "Restore factory
defaults" brings them back. A raw output sink sits next to the DSP sink
for A/B comparison, and switching between them needs no root.

This page exists so each user can tune the sound they like. There is no
single "correct" setting, and the app does not pretend there is one: the
point is access, not a preset somebody else decided on.

![Audio DSP](docs/screenshots/10-audio.png)

### Setup
One-time environment check: T2 kernel, bridge services, fan daemon,
polkit policy, audio config. Every line says what is missing, and Setup
installs and enables what it can. That install path is apt/dpkg-based
(Ubuntu only); on other distributions the rows report "Missing" and you
bring the packages from your own distro.

![Setup](docs/screenshots/11-setup.png)

### Settings, Diagnostics, Updates
The Settings dialog holds the everyday preferences:

- **Theme**: automatic (follows the GNOME light/dark setting), light or
  dark.
- **Accent color**: applied live to switches, sliders, progress bars and
  suggested-action buttons in both modes, with a custom color picker and
  a reset back to the GNOME accent.
- **Language**: 16 interface languages, English fallback.
- **Temperature unit**: Celsius or Fahrenheit, Celsius by default. The
  switch applies everywhere: tile headlines, axis scales, axis labels,
  fan and power thresholds and the diagnostic report.

![Settings: Appearance](docs/screenshots/20-settings-appearance.png)

- **Error logging**: the app records its own warnings and helper failures
  to `~/.local/state/t2center/app.log` (rotated at ~256 KB). Pick the log
  level (off / errors / verbose), open the log, or press **Create
  diagnostic report**: it bundles this machine's specs plus the app log,
  puts it on the clipboard and saves it to disk. Nothing is uploaded
  automatically, and the **Open issue form** button only hands the
  prefilled form to your browser.

![Settings: Diagnostics](docs/screenshots/21-settings-diagnostics.png)

- **Updates**: **disabled by default.** Turn it on (or press "Check now")
  and the app reads one small VERSION file from this repository at start
  (max 4 s, silent when offline) and shows a toast naming the newer
  version. It never downloads, installs or replaces anything by itself:
  you decide, on the releases page. No silent auto-updates, nothing gets
  force-patched onto your machine.

![Settings: About](docs/screenshots/22-settings-about.png)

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
  an undo copy: a failed write restores the previous state instead of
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
  hwprobe.rs    hardware feature detection (dGPU, Touch Bar, Touch ID)
  ctld.rs       control daemon (private socket, peer-uid checks)
  privexec.rs   action broker (polkit / staged helpers)
  i18n.rs       16-language pipeline with English fallback
helpers/        privileged shell helpers + systemd units
dsp/            upstream DSP graphs + FIR wav data (vendored, licensed)
factory/        per-model PipeWire confs, generated from dsp/ by scripts
locales/        ar, de, en, es, fr, hi, it, ja, ko, nl, pl, pt, ru, tr, uk, zh
```

## Requirements

- A T2 Mac (MacBookPro15,x, MacBookPro16,x, MacBookAir9,1, Macmini8,1)
  running a T2-patched kernel (the [t2linux](https://t2linux.org)
  kernel).
- Ubuntu 24.04 or a derivative, with GTK 4 + libadwaita development
  headers and `polkit`.
- The usual t2linux backend services for the features you want (fan
  daemon, touch bar stack, t2audio, bridge network). The Setup page
  installs all of them from the t2 APT repo.

Coverage note: the per-model tables (fan, power, DSP) cover the T2
lineup, but two machines are physically measured so far (MacBookPro16,1
and one 13" T2 model). Everything else follows upstream definitions and
is untested on real hardware.

## Build & install

Grab the packaged **.deb** from the
[releases page](https://github.com/novoolix/t2center/releases):
`sudo apt install ./t2center_<version>_amd64.deb` is all it takes
(binaries, helpers, polkit policy, systemd units, icon and menu entry).

Building from source (on Ubuntu 24.04: `sudo apt install build-essential
pkg-config libgtk-4-dev libadwaita-1-dev polkitd`, plus rust/cargo):

```sh
cargo build --release
sudo ./install.sh          # same file layout as the .deb
bash scripts/make-deb.sh   # optional: package the tree as a .deb
```

`install.sh` lays down exactly what the .deb does; dpkg bookkeeping is
the only thing the .deb adds. That means install.sh has no apt calls and
can run on any systemd + polkit system, but it is only tested on Ubuntu,
and the Setup page's install buttons remain apt-only.

## Translations

UI strings live in `locales/*.toml` (16 languages, English fallback). A
test enforces key parity in both directions plus non-empty values, so a
new string must be added to every locale file in the same change.

## Report a bug

Use the [bug report form](https://github.com/novoolix/t2center/issues/new?template=bug_report.yml):
it asks for the reproduction steps and the built-in diagnostic report, and
an automated check verifies new issues against exactly those rules (see
[CONTRIBUTING](CONTRIBUTING.md)). Short version:

1. Open **Settings → Diagnostics** and set the log level to Errors (or
   Verbose while reproducing).
2. Reproduce the problem, then press **Create report**. The report
   (hardware specs plus the app log) lands on the clipboard and is saved
   on disk; the toast shows the path.
3. Fill the form and paste the report. If something is missing, the
   automated check closes the issue with a list of what was missing, and
   reopens it automatically once you edit it in.

Why the rules: the same symptom on a 13" and on a 16" Mac has different
root causes, so only reports naming model, kernel and log can be
reproduced and prioritised. Feature ideas use the separate feature request
form. Nothing leaves your machine on its own: the report exists only after
you create it, and sending it is your step.

## What this project adds, and whose work it builds on

T2 Center does not reimplement any T2 driver. The kernel, daemons and
audio config are upstream work, and credit for them belongs to their
maintainers:

| Component | Used for | Upstream |
|---|---|---|
| `linux-t2` kernel | T2 hardware support (BCE, SMC, audio, mux) | [t2linux/kernel](https://github.com/t2linux/kernel) · maintained by [AdityaGarg8](https://github.com/AdityaGarg8) |
| t2 APT repo | all packages below install from it | [AdityaGarg8/t2-ubuntu-repo](https://github.com/AdityaGarg8/t2-ubuntu-repo) |
| `t2fanrd` | fan control daemon; the Fan page writes its config | [GnomedDev/T2FanRD](https://github.com/GnomedDev/T2FanRD) |
| `tiny-dfr` | Touch Bar renderer; the Touch Bar page edits its config | [AsahiLinux/tiny-dfr](https://github.com/AsahiLinux/tiny-dfr) |
| `t2-touchid` | fingerprint verification via the SEP | [kaiT2en/KaiT2en-Fedora](https://github.com/kaiT2en/KaiT2en-Fedora) |
| `apple-t2-audio-config` | T2 audio device config | [kekrby/t2-better-audio](https://github.com/kekrby/t2-better-audio) |
| factory DSP curves | speaker/mic filter chains per model | derived from [lemmyg/t2-apple-audio-dsp](https://github.com/lemmyg/t2-apple-audio-dsp) (T2 Linux team, MIT) |
| `t2-ncm` | NetworkManager config for the T2 bridge network | [t2-ubuntu-repo](https://github.com/AdityaGarg8/t2-ubuntu-repo) |
| `tlp` | CPU power limits written by the Power page | [linrunner/tlp](https://github.com/linrunner/TLP) |
| `apfs-dkms` | optional APFS driver for reading the macOS volume | [linux-apfs/linux-apfs-rw](https://github.com/linux-apfs/linux-apfs-rw) |

GPU mux repair uses the efivarfs interface (`gpu-power-prefs`) as
documented in the [t2linux wiki](https://wiki.t2linux.org/guides/hybrid-graphics/).

What this project contributes on top of that stack is the layer that
makes the whole thing usable and safe to operate:

- the **installer** (`install.sh`) and the .deb packaging: stale-binary
  gates, daemon-unit conflict and mask handling, tmpfiles rescue, and
  backup plus rollback for every config file it writes
- the **privileged helper scripts** for all areas (GPU mux, power, fan,
  touch bar, lighting, audio seeding, setup, apply-lock): symlink
  refusal, shape gates, read-back verification, undo copies, and a
  single verb set per script
- the **polkit policy and control daemon** that route every root action
  through one auditable script instead of a blanket root mode
- the **Setup assistant**: detects, installs and repairs the entire
  upstream stack from one page (kernel repo, fan daemon, touch bar
  bring-up including its module and boot-target quirks, PipeWire DSP
  plugin chains, APFS)
- the **per-model layer**: model tables for fan, power and DSP, power
  presets scaled to each CPU's own RAPL ceiling on the kernel's 1/8 W
  grid, per-model DSP conf generation from upstream graphs, and a
  complete per-node DSP editor on every model instead of one hand-tuned
  preset
- **16 languages**, light/dark theming with a live accent color, built-in
  diagnostics with a one-click report, and an opt-in update notice
- all of it wrapped in a **GTK4/libadwaita GUI** a user can operate
  without reading a single config file

## License

MIT: see [LICENSE](LICENSE).

<p align="center"><img src="docs/logo.png" width="96" height="96" alt="T2 Center logo"></p>
