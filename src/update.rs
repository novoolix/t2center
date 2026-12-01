//! Update checker: compares CARGO_PKG_VERSION against the repo VERSION file.
//! Uses curl (system) with a short timeout so a dead network never blocks
//! the UI; all failures are silent (checked on a worker thread).
use std::process::Command;

pub const REPO: &str = "https://github.com/novoolix/t2center";
pub const AUTHOR_URL: &str = "https://github.com/novoolix";
pub const VERSION_URL: &str = "https://raw.githubusercontent.com/novoolix/t2center/main/VERSION";

pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// semver triple parse (x.y.z, ignores pre-release suffixes). Pre-release
/// builds compare equal to their stable release; we publish no -rc channels,
/// prerelease users are expected to use the manual check .
pub fn parse(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim().trim_start_matches('v');
    let core = s.split('-').next()?;
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next()?.parse().ok()?;
    let c = it.next().unwrap_or("0").parse().ok()?;
    // fail closed on x.y.z.w instead of silently truncating
    if it.next().is_some() {
        return None;
    }
    Some((a, b, c))
}

/// Some(true) = an update exists (latest > current). Some(false) = current.
/// None = either side unparsable.
pub fn is_update(cur: &str, latest: &str) -> Option<bool> {
    let c = parse(cur)?;
    let l = parse(latest)?;
    if l != c {
        return Some(l > c);
    }
    // same-triple comparisons were blind in BOTH
    // directions: 0.8.5-rc1 never saw 0.8.5 advertised (l > c false) and a
    // stable user saw a -rc as "current". On an equal triple a release
    // outranks any pre-release (semver precedence), pre-vs-pre compares
    // the sanitized tag lexicographically.
    let pc = cur.split_once('-').map(|(_, t)| sanitize_pre(t)).unwrap_or_default();
    let pl = latest.split_once('-').map(|(_, t)| sanitize_pre(t)).unwrap_or_default();
    match (pc.is_empty(), pl.is_empty()) {
        (false, true) => Some(true), // on an rc, the stable release lands
        (true, false) => Some(false), // never "update" into an rc
        (true, true) => Some(false), // same stable triple = current
        // bare lexicographic tag compare broke semver
        // precedence for multi-digit tags — rc10 vs rc9 compared "1" < "9"
        // and hid a NEWER release. semver splits pre-release tags on '.' and
        // compares identifiers numerically where numeric, lexically otherwise.
        (false, false) => Some(pre_ident_gt(&pl, &pc)),
    }
}

/// semver pre-release precedence: is `a` strictly newer than `b`?
/// Dot-separated identifiers; numeric ones compare as integers, others
/// lexically; numeric sorts below alphanumeric; a longer tag wins when all
/// shared identifiers are equal. .
/// Pragmatic extension: an alphanumeric identifier is split into its
/// letter prefix + trailing digit run (rc10 vs rc9 -> ("rc",10) vs ("rc",9))
/// so the "beta2 < beta11" class of tags compares numerically too — the
/// exact case 's rc10-vs-rc9 example demands.
fn pre_ident_gt(a: &str, b: &str) -> bool {
    let ia: Vec<(&str, Option<u64>)> = a.split('.').map(split_ident).collect();
    let ib: Vec<(&str, Option<u64>)> = b.split('.').map(split_ident).collect();
    for ((px, nx), (py, ny)) in ia.iter().zip(ib.iter()) {
        // empty prefix = pure numeric identifier: ranks below alphanumeric
        let ord = match (px.is_empty(), py.is_empty()) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => match px.cmp(py) {
                std::cmp::Ordering::Equal => match (nx, ny) {
                    (Some(m), Some(n)) => m.cmp(&n),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                },
                o => o,
            },
        };
        if ord != std::cmp::Ordering::Equal {
            return ord == std::cmp::Ordering::Greater;
        }
    }
    ia.len() > ib.len()
}

/// Split one identifier into (letter prefix, trailing digits). "rc10" ->
/// ("rc", 10); "10" -> ("", 10); "rc" -> ("rc", None).
fn split_ident(s: &str) -> (&str, Option<u64>) {
    let cut = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
    let (p, d) = s.split_at(cut);
    (p, if d.is_empty() { None } else { d.parse().ok() })
}

/// fetch the VERSION file (curl, 4 s cap); None on any network/parse failure
/// strip stray leading/trailing dots ("0.7.1-." -> "").
/// filter+trim FIRST, then cap at 16: the old order let a run
/// of dots eat the whole budget and silently collapse the tag
/// ("0.9.0-................abc" -> "0.9.0"). Redundant round-trips removed.
pub fn sanitize_pre(t: &str) -> String {
    t.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect::<String>()
        .trim_matches('.')
        .chars()
        .take(16)
        .collect::<String>()
}

pub fn fetch_latest() -> Option<String> {
    // absolute path: no PATH search in a GUI-launched process
    // no signature/pin for the bare VERSION file
    // DELIBERATE decision: the value only ever feeds a toast, never an
    // auto-download or executed code. If that ever changes, pin + sign HERE.
    // --max-filesize caps a hostile mirror's payload (VERSION is <100 B).
    let out = Command::new("/usr/bin/curl")
        // L was unbounded, a hostile mirror could chain
        // redirects through arbitrary hosts. Two hops cover any legitimate
        // CDN move; payload stays capped and parse-gated regardless.
        // proto-redir =https,https keeps
        // every hop on HTTPS (no https->http downgrade via redirect) —
        // combined with the cap+parse gate the payload cannot be steered
        // onto cleartext by a malicious or broken CDN hop.
        .args(["-fsSL", "--max-time", "4", "--max-filesize", "4096", "--max-redirs", "2", "--proto-redir", "=https,https", VERSION_URL])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (a, b, c) = parse(&s)?;
    // parse validated only the core but Some(s) returned
    // RAW fetched string — a mirror could smuggle 4 KiB of junk into the
    // toast behind a valid "0.9.0" prefix. Rebuild canonically; a
    // pre-release tag is kept only sanitized and short.
    let pre = s.split_once('-').map(|(_, t)| sanitize_pre(t)).unwrap_or_default();
    Some(if pre.is_empty() {
        format!("{a}.{b}.{c}")
    } else {
        format!("{a}.{b}.{c}-{pre}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_marker_matches_package() {
        // VERSION (the update source) must never drift from
        // Cargo.toml — cargo test runs with the crate root as cwd
        let v = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/VERSION"))
            .unwrap_or_default();
        assert_eq!(v.trim(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn prerelease_precedence() {
        // the exact cases the triple-only compare got wrong:
        assert_eq!(is_update("0.8.5-rc1", "0.8.5"), Some(true));
        assert_eq!(is_update("0.8.5", "0.8.5-rc1"), Some(false));
        assert_eq!(is_update("0.8.5-rc1", "0.8.5-rc2"), Some(true));
        assert_eq!(is_update("0.8.5", "0.8.5"), Some(false));
        assert_eq!(is_update("0.8.4", "0.8.5"), Some(true));
        // multi-digit tags broke the old lex compare
        assert_eq!(is_update("0.8.5-rc9", "0.8.5-rc10"), Some(true));
        assert_eq!(is_update("0.8.5-rc10", "0.8.5-rc9"), Some(false));
        assert_eq!(is_update("0.8.5-rc.2", "0.8.5-rc.10"), Some(true));
    }

    #[test]
    fn pre_ident_semver_rules() {
        assert!(pre_ident_gt("rc10", "rc9"));
        assert!(!pre_ident_gt("rc9", "rc10"));
        assert!(pre_ident_gt("rc.10", "rc.2"));
        // numeric ranks below alphanumeric (semver rule 11)
        assert!(!pre_ident_gt("1", "rc"));
        assert!(pre_ident_gt("rc", "1"));
        // longer tag with equal prefix is newer
        assert!(pre_ident_gt("rc.1.1", "rc.1"));
        assert!(!pre_ident_gt("rc.1", "rc.1.1"));
        assert!(!pre_ident_gt("rc1", "rc1"));
    }

    #[test]
    fn dot_run_keeps_tag() {
        // filter+trim BEFORE the cap, or a dot run eats the 16-char budget.
        assert_eq!(sanitize_pre("................abc"), "abc");
        assert_eq!(sanitize_pre("rc.1"), "rc.1");
        assert_eq!(sanitize_pre("-.-"), "");
        assert_eq!(sanitize_pre("abcdefghijklmnopqrstuvwxyz").len(), 16);
    }

    #[test]
    fn parse_and_compare() {
        assert_eq!(parse("0.6.1"), Some((0, 6, 1)));
        assert_eq!(parse("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse("1.2"), Some((1, 2, 0)));
        assert_eq!(parse("junk"), None);
        assert_eq!(parse("1.2.3.4"), None);
        assert_eq!(is_update("0.6.1", "0.6.2"), Some(true));
        // numeric compare, NOT lexical (0.10 > 0.6)
        assert_eq!(is_update("0.6.1", "0.10.0"), Some(true));
        assert_eq!(is_update("0.6.1", "0.6.1"), Some(false));
        assert_eq!(is_update("0.7.0", "0.6.9"), Some(false));
        assert_eq!(is_update("x", "0.6.0"), None);
    }

    #[test]
    fn current_parses() {
        assert!(parse(current()).is_some());
    }
}
