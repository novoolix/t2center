#!/usr/bin/env python3
"""Offline check of the issue report rules against realistic issue bodies.

Mirrors the JS logic in .github/workflows/issue-report-check.yml. Run:
    python3 scripts/check-issue-rules.py
Exits non-zero when any scenario's verdict differs from the expected one.
"""
import re
import sys

BUG_SECTIONS = ["What happened?", "Steps to reproduce", "What did you expect instead?", "Diagnostic report"]


def sect(body, title):
    m = re.search(r"###\s*" + re.escape(title) + r"\s*\n([\s\S]*?)(?=\n###\s|$)", body)
    return m.group(1).strip() if m else None


def clean(s):
    return re.sub(r"```[\s\S]*?```", "", s or "").strip()


def verdict_for(body):
    is_bug = "### What happened?" in body
    is_feat = "### What are you trying to do" in body
    verdict = []
    if is_bug:
        what = clean(sect(body, "What happened?"))
        steps = clean(sect(body, "Steps to reproduce"))
        expected = clean(sect(body, "What did you expect instead?"))
        report = re.search(r"T2 Center v\d[\s\S]*?(--- app log \(tail\) ---|product[:\s])", body)
        if not what or len(what) < 40:
            verdict.append("what")
        if not steps or len(steps) < 20:
            verdict.append("steps")
        if not expected or len(expected) < 10:
            verdict.append("expected")
        if not report:
            verdict.append("report")
    elif is_feat:
        problem = clean(sect(body, "What are you trying to do, and where does T2 Center stop you?"))
        idea = clean(sect(body, "Your idea"))
        if not problem or len(problem) < 30:
            verdict.append("problem")
        if not idea or len(idea) < 40:
            verdict.append("idea")
        if re.search(r"\b(crash|segfault|stack trace|error toast|doesn.?t (start|work)|broken|kaputt|abgest[üu]rzt|funktioniert nicht)\b", body, re.I):
            verdict.append("sounds-like-bug")
    else:
        verdict.append("no-form")
    return verdict


GOOD_BUG = """### What happened?
The Power page shows an error toast when I press the Balanced preset.
This started after updating the package to 0.14.1 yesterday.

### Steps to reproduce
1. Open T2 Center from the app grid
2. Go to the Power page
3. Press the Balanced preset and confirm

### What did you expect instead?
The preset applies and the confirmation banner appears.

### Diagnostic report
```
T2 Center v0.14.1
product: MacBookPro16,1
kernel: 7.3.7-1-t2-noble

--- app log (tail) ---
2026-12-05T09:10:02 [error] power apply: helper refused (rc=4)
```
"""

NO_REPORT_BUG = GOOD_BUG.split("### Diagnostic report")[0] + """### Diagnostic report
(empty, I could not find it)
"""

SHORT_BUG = """### What happened?
broken

### Steps to reproduce
x

### What did you expect instead?
work

### Diagnostic report
T2 Center v0.14.1
product: MacBookPro13,2
"""

FEATURE_OK = """### What are you trying to do, and where does T2 Center stop you?
I would like a way to keep the fan quiet while compiling but still cap the
temperature somewhere between the Quiet and Standard presets.

### Your idea
A slider for the fan target temperature, similar to the power presets but
continuous, that writes a custom t2fanrd curve in one step.
"""

FEATURE_BUGGY = FEATURE_OK + """
By the way the app doesn't work anymore, it crashes every time I open it.
"""

FREE_TEXT = """Hello, my mac is overheating please help fast.
"""

SCENARIOS = [
    ("good bug", GOOD_BUG, []),
    ("bug without diagnostic report", NO_REPORT_BUG, ["report"]),
    ("bug too short but with report stub", SHORT_BUG, ["what", "steps", "expected"]),
    ("feature request proper", FEATURE_OK, []),
    ("feature that is actually a crash", FEATURE_BUGGY, ["sounds-like-bug"]),
    ("free text no form", FREE_TEXT, ["no-form"]),
]


def main():
    failed = 0
    for name, body, expected in SCENARIOS:
        got = verdict_for(body)
        ok = got == expected
        print(("PASS" if ok else "FAIL"), name, "->", got or "GREEN")
        failed += 0 if ok else 1
    if failed:
        print(f"{failed} scenario(s) mismatch")
        return 1
    print("all scenarios match the workflow rules")
    return 0


if __name__ == "__main__":
    sys.exit(main())
