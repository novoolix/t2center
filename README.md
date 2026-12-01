# T2 Center

Control center for Linux on Apple T2 Macs (GTK4 / libadwaita).

T2 Center puts the machine-specific knobs that Apple silicon-era Macs need
under Linux into one window: keyboard and touch bar backlight with ambient
light sensing, fan profiles, CPU power presets (TLP + intel_pstate + RAPL),
GPU switching, touch bar layout, audio, and a system overview — with one
click each and an explicit privileged action for everything that touches
root-owned state.

## Features

- **Beleuchtung / Lighting** — kbd + touch bar auto-dim, ambient light
  sensing (ALS) per AC/battery profile, night cap window, GNOME ambient
  handover that restores your own setting when disabled.
- **Lüfter / Fan** — profile presets and restore for the T2 fan daemon.
- **Energie / Power** — cool / balanced / performance presets: TLP drop-in,
  intel_pstate turbo and perf caps, RAPL PL1/PL2 limits; factory reset.
- **Grafik / GPU** — dGPU off/on via kernel blacklist + grub mitigation,
  with undo backups for every file it edits.
- **Touch Bar** — layout editor and reset to the factory layout.
- **Information** — hardware probe, model matrix, service states.

All privileged actions run through small auditable helper scripts
(`helpers/*.sh`) via polkit, and every one of them verifies root-ownership
and symlink-safety of the paths it touches before writing.

## Requirements

- A T2 Mac (MacBookPro15,x / 16,1, MacBookAir9,1, Mac mini 2020) running a
  T2-patched Linux kernel (e.g. the t2linux kernel), Ubuntu 24.04 or a
  derivative.
- GTK 4 and libadwaita development headers to build.
- `polkit` for the privileged helper actions.

## Build

```sh
cargo build --release
sudo ./install.sh
```

`install.sh` installs the app, the backlight daemon, its systemd unit and
the helper scripts, then restarts what is running.

## Translations

UI strings live in `locales/*.toml` (16 languages, English fallback). A
test enforces key parity in both directions plus non-empty values, so a
new string must be added to every locale file in the same change.

## License

MIT — see [LICENSE](LICENSE).
