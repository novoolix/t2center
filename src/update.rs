//! Update checker: compares CARGO_PKG_VERSION against the repo VERSION file.
//! Uses curl (system) with a short timeout so a dead network never blocks
//! the UI; all failures are silent (checked on a worker thread).
use std::process::Command;

pub const REPO: &str = "https://github.com/novoolix/t2center";
pub const AUTHOR_URL: &str = "https://github.com/novoolix";
/// Release page — the place to grab the packaged .deb for Ubuntu.
pub const RELEASES_URL: &str = "https://github.com/novoolix/t2center/releases";
pub const VERSION_URL: &str = "https://raw.githubusercontent.com/novoolix/t2center/main/VERSION";

pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// semver triple parse (x.y.z, ignores pre-release suffixes). Pre-release
/// builds compare equal to their stable release; we publish no -rc channels
/// so prerelease users are expected to use the manual check.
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
// a bare lexicographic tag compare broke semver
// precedence for multi-digit tags — rc10 vs rc9 compared "1" < "9"
// and hid a NEWER release. semver splits pre-release tags on '.' and
// compares identifiers numerically where numeric, lexically otherwise.
        (false, false) => Some(pre_ident_gt(&pl, &pc)),
    }
}

/// semver pre-release precedence: is `a` strictly newer than `b`?
/// Dot-separated identifiers; numeric ones compare as integers, others
/// lexically; numeric sorts below alphanumeric; a longer tag wins when all
/// shared identifiers are equal..
/// Pragmatic extension: an alphanumeric identifier is split into its
/// letter prefix + trailing digit run (rc10 vs rc9 -> ("rc",10) vs ("rc",9))
/// so the "beta2 < beta11" class of tags compares numerically too — the
/// exact case 's rc10-vs-rc9 example demands.
fn pre_ident_gt(a: &str, b: &str) -> bool {
    let ia: Vec<Ident<'_>> = a.split('.').map(classify).collect();
    let ib: Vec<Ident<'_>> = b.split('.').map(classify).collect();
    for (x, y) in ia.iter().zip(ib.iter()) {
        let ord = ident_cmp(x, y);
        if ord != std::cmp::Ordering::Equal {
            return ord == std::cmp::Ordering::Greater;
        }
    }
    ia.len() > ib.len()
}

/// One pre-release identifier in one of three shapes.
/// the old split_ident cut at the FIRST digit run, so "a1b" and "a2b" both
/// collapsed to prefix-only ("a", None) and compared EQUAL, and bare "rc" vs
/// "rc2" inverted via the (None, Some) arm. Strict semver is only relaxed
/// for FULLY canonical letters-then-digits identifiers ("rc10"); everything
/// else keeps semver's lexical rule over the WHOLE identifier.
enum Ident<'a> {
/// pure digits: compared numerically, ranks below alphanumeric (semver)
    Num(u64),
/// canonical letters+DIGITS, e.g. "rc10": whole, letter prefix, number
    Tag(&'a str, u64),
/// everything else ("rc", "a1b"): alphanumeric, strictly lexical
    Alpha(&'a str),
}

fn classify(s: &str) -> Ident<'_> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return Ident::Num(s.parse().unwrap_or(u64::MAX));
    }
    if let Some(cut) = s.find(|c: char| c.is_ascii_digit()) {
        let (p, d) = s.split_at(cut);
        if !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_alphabetic())
            && !d.is_empty()
            && d.bytes().all(|b| b.is_ascii_digit())
        {
            if let Ok(n) = d.parse::<u64>() {
                return Ident::Tag(p, n);
            }
        }
    }
    Ident::Alpha(s)
}

fn ident_cmp(x: &Ident<'_>, y: &Ident<'_>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (x, y) {
        (Ident::Num(a), Ident::Num(b)) => a.cmp(b),
// semver: numeric identifiers always rank BELOW alphanumeric ones
        (Ident::Num(_), _) => Ordering::Less,
        (_, Ident::Num(_)) => Ordering::Greater,
// every alphanumeric identifier maps to the SAME sort key:
// (prefix, numeric-part-or-None). Lexicographic key comparison is a
// total order, which kills the old mixing: Tag-vs-Tag ranked by
// number while Tag-vs-Alpha ranked by whole string, so
// a10>a2 and a2>a1b yet a10<a1b — non-transitive, shape-dependent
// "newer" answers. Now: a bare alpha ranks below every numbered tag
// of its prefix, alphas compare lexically among themselves.
        (Ident::Tag(pa, na), Ident::Tag(pb, nb)) => pa.cmp(pb).then(na.cmp(nb)),
        (Ident::Tag(pa, _), Ident::Alpha(sb)) => pa.cmp(sb).then(Ordering::Greater),
        (Ident::Alpha(sa), Ident::Tag(pb, _)) => sa.cmp(pb).then(Ordering::Less),
        (Ident::Alpha(sa), Ident::Alpha(sb)) => sa.cmp(sb),
    }
}

/// fetch the VERSION file (curl, 4 s cap); None on any network/parse failure
/// strip stray leading/trailing dots ("0.7.1-." -> "").
/// filter+trim FIRST, then cap at 16: the old order let a run
/// of dots eat the whole budget and silently collapse the tag
/// "0.9.0-................abc" -> "0.9.0". Redundant round-trips removed.
pub fn sanitize_pre(t: &str) -> String {
// dot RUNS survived ("a..b") and reached the toast
// verbatim; an empty identifier also skewed pre_ident_gt. Collapse runs
// the sanitizer now round-trips on dots.
    t.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect::<String>()
        .split('.')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(".")
        .chars()
// two distinct long tags truncated at 16 compared
// EQUAL -> silent "no update". 64 keeps toast hygiene and makes a
// collision require 64 identical leading chars.
        .take(64)
        .collect::<String>()
}

pub fn fetch_latest() -> Option<String> {
// absolute path: no PATH search in a GUI-launched process
// no signature/pin for the bare VERSION file is a
// DELIBERATE decision: the value only ever feeds a toast, never an
// auto-download or executed code. If that ever changes, pin + sign HERE.
// max-filesize caps a hostile mirror's payload (VERSION is <100 B).
    let out = Command::new("/usr/bin/curl")
// L was unbounded, a hostile mirror could chain
// redirects through arbitrary hosts. Two hops cover any legitimate
// CDN move; payload stays capped and parse-gated regardless.
// proto-redir =https,https keeps
// every hop on HTTPS (no https->http downgrade via redirect)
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
// parse validated only the core but Some(s) returned the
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
// VERSION (the update source) must never drift
// Cargo.toml — cargo test runs with the crate root as cwd
        let v = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/VERSION"))
            .unwrap_or_default();
        assert_eq!(v.trim(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn prerelease_precedence() {
// the exact cases the triple-only compare got wrong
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
// non-canonical identifiers
// with an INTERIOR digit must not collapse to their prefix — strict
// semver lexical over the whole identifier keeps them apart.
        assert!(pre_ident_gt("a2b", "a1b"));
        assert!(!pre_ident_gt("a1b", "a2b"));
// bare prefix vs pref+digits — semver lexical
// "rc2" > "rc" (NOT inverted by the old (None, Some) arm).
        assert!(pre_ident_gt("rc2", "rc"));
        assert!(!pre_ident_gt("rc", "rc2"));
    }

    #[test]
    fn ident_cmp_is_a_total_order() {
// The compare mixes shape-specific arms, so the property that
// actually matters is TOTALITY: antisymmetry + transitivity over
// every pair, independent of argument order. A shape-dependent
// compare silently makes sort_by input-order dependent, i.e. the
// "newest release" answer would depend on the fetch order.
        fn same_key(a: &Ident<'_>, b: &Ident<'_>) -> bool {
            match (a, b) {
                (Ident::Num(m), Ident::Num(n)) => m == n,
                (Ident::Tag(pa, na), Ident::Tag(pb, nb)) => pa == pb && na == nb,
                (Ident::Alpha(sa), Ident::Alpha(sb)) => sa == sb,
                _ => false,
            }
        }
        let names = [
            "rc", "rc1", "rc2", "rc9", "rc10", "a1b", "a2b", "b", "1", "42",
            "alpha", "beta2", "x", "0", "rc0", "rc00", "beta02", "beta10",
        ];
        use std::cmp::Ordering::*;
        for x in names {
            for y in names {
                let (cx, cy) = (classify(x), classify(y));
                let f = ident_cmp(&cx, &cy);
                let r = ident_cmp(&cy, &cx);
                assert_eq!(f.reverse(), r, "antisymmetry {x} vs {y}");
                // Equal means the SAME sort key, not the same bytes:
                // beta2 and beta02 are distinct strings but one numeric
                // identifier, exactly how semver precedence compares them.
                assert_eq!(f == Equal, same_key(&cx, &cy), "equality {x} vs {y}");
                for z in names {
                    let g = ident_cmp(&classify(y), &classify(z));
                    if f == g {
                        assert_eq!(ident_cmp(&cx, &classify(z)), f, "transitivity {x},{y},{z}");
                    }
                }
            }
        }
// the concrete mixing case the old compare cycled on: rc10>rc2,
// rc2>rc1b (lexical), yet rc10<rc1b — three pairwise answers, no
// chain. Under the single sort key the same inputs form ONE chain:
// rc2 < rc10 < rc1b, matching the loop-proved total order.
        assert_eq!(ident_cmp(&classify("rc2"), &classify("rc10")), Less);
        assert_eq!(ident_cmp(&classify("rc10"), &classify("rc1b")), Less);
        assert_eq!(ident_cmp(&classify("rc2"), &classify("rc1b")), Less);
// bare alpha ranks below its own numbered tags
        assert_eq!(ident_cmp(&classify("rc"), &classify("rc0")), Less);
    }

    #[test]
    fn sanitize_collapses_dot_runs() {
        assert_eq!(sanitize_pre("a..b"), "a.b");
// NOTE: sanitize_pre only ever sees the tag AFTER the first '-'
// and the hyphen filter folds any stray '-' into a dot separator.
        assert_eq!(sanitize_pre(".....rc2"), "rc2");
        assert_eq!(sanitize_pre("rc.1..2"), "rc.1.2");
        assert_eq!(sanitize_pre("...."), "");
    }

    #[test]
    fn dot_run_keeps_tag() {
// filter+trim BEFORE the cap, or a dot run eats the 16-char budget.
        assert_eq!(sanitize_pre("................abc"), "abc");
        assert_eq!(sanitize_pre("rc.1"), "rc.1");
        assert_eq!(sanitize_pre("-.-"), "");
// the cap exists for toast hygiene only; it moved
// 16 -> 64 so distinct long tags cannot collide as "no update".
        assert_eq!(sanitize_pre("abcdefghijklmnopqrstuvwxyz").len(), 26);
        assert_eq!(sanitize_pre(&"a".repeat(100)).len(), 64);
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
