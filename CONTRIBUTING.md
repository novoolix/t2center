# Contributing

Thanks for using T2 Center on your T2 Mac. This file is short on purpose:
the rules below exist so reports get fixed instead of stalling, and an
automated check enforces exactly these rules on every issue.

## Reporting a bug

Use the **bug report** form (the free-text issue box is disabled). The form
asks for four things, and the automated check verifies all four:

1. **What happened** in a few sentences (what, which page, since when).
2. **Steps to reproduce**, the exact clicks in order.
3. **What you expected instead.**
4. **The diagnostic report.** This is the one nobody should skip: open
   **Settings > Diagnostics** in T2 Center, set the log level to Errors
   (or Verbose while reproducing), reproduce the problem, press **Create
   report**. The text (it starts with `T2 Center v...`) bundles this
   machine's specs and the app log. Paste it into the form.

Why so strict: T2 Center runs on a whole family of T2 models (8", 13",
16", Air, mini) with different chips, fans and DSP chains. The same
symptom has different root causes per model, and the diagnostic report is
the only thing that shows which model, kernel and helper call are
involved. Reports without it cannot be reproduced, so they are closed
automatically with a pointer to this page, and reopened automatically as
soon as the missing part is edited in.

Feature ideas go into the **feature request** form (problem first, then
your idea; no diagnostic report needed). Broken current behaviour is a
bug, not a feature request.

## Questions

Check the README and the existing (also closed) issues first. Closed
`needs-info` issues are not refusals: the person just never supplied the
report, and the comment in each one explains exactly what was missing.

## Pull requests

- `cargo test --lib` must pass (the lib tests cover the helpers, model tables
  and locale parity).
- UI strings: add the key to **all 16** `locales/*.toml` files in the same
  commit; a test fails otherwise.
- Privileged actions go through `helpers/t2center-<area>-apply.sh`, never
  direct root access from the UI code. Keep the read-back + undo pattern.
- Keep the generated factory confs in sync: edit `dsp/` or
  `scripts/gen-dsp-confs.py`, then run the generator; `make-deb.sh`
  verifies byte-identity.
