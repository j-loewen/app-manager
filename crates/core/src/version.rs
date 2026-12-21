//! Lenient version comparison for the messy versions found in the wild:
//! `v1.2.3`, `1.2.3.4`, `2024.10.1b`, `1.0.0-beta.2`, `1.2.3+build5`.

use std::cmp::Ordering;

#[derive(Debug, PartialEq, Eq)]
enum Token<'a> {
    Num(&'a str),
    Alpha(String),
}

/// Strips a leading `v`, surrounding spaces and build metadata (`+…`).
pub fn normalize(v: &str) -> &str {
    let v = v.trim();
    let v = v.strip_prefix(['v', 'V']).filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit())).unwrap_or(v);
    match v.find('+') {
        Some(i) => &v[..i],
        None => v,
    }
}

fn tokens(v: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let bytes = v.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push(Token::Num(&v[start..i]));
        } else if c.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            out.push(Token::Alpha(v[start..i].to_ascii_lowercase()));
        } else {
            i += 1;
        }
    }
    out
}

fn cmp_num(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Compares two versions. Missing trailing zero parts are equal
/// (`1.0 == 1.0.0`) and a pre-release suffix sorts before the release
/// (`1.0-beta < 1.0`).
pub fn compare(a: &str, b: &str) -> Ordering {
    let ta = tokens(normalize(a));
    let tb = tokens(normalize(b));
    let mut i = 0;
    loop {
        match (ta.get(i), tb.get(i)) {
            (None, None) => return Ordering::Equal,
            (Some(x), None) => return tail_order(x, &ta[i..]),
            (None, Some(y)) => return tail_order(y, &tb[i..]).reverse(),
            (Some(Token::Num(x)), Some(Token::Num(y))) => match cmp_num(x, y) {
                Ordering::Equal => {}
                o => return o,
            },
            (Some(Token::Alpha(x)), Some(Token::Alpha(y))) => match x.cmp(y) {
                Ordering::Equal => {}
                o => return o,
            },
            // A number beats a pre-release tag at the same position: 1.0.1 > 1.0.beta
            (Some(Token::Num(_)), Some(Token::Alpha(_))) => return Ordering::Greater,
            (Some(Token::Alpha(_)), Some(Token::Num(_))) => return Ordering::Less,
        }
        i += 1;
    }
}

/// Ordering of a version that has extra tokens compared with one that ended.
fn tail_order(first: &Token<'_>, rest: &[Token<'_>]) -> Ordering {
    match first {
        Token::Alpha(_) => Ordering::Less,
        Token::Num(_) => {
            if rest.iter().all(|t| matches!(t, Token::Num(n) if n.trim_start_matches('0').is_empty())) {
                Ordering::Equal
            } else {
                Ordering::Greater
            }
        }
    }
}

/// True when the version can be compared at all (contains a digit).
pub fn is_comparable(v: &str) -> bool {
    v.chars().any(|c| c.is_ascii_digit())
}

/// True when `available` is a newer version than `installed`. Unknown
/// installed versions never report an update, to avoid false positives.
pub fn is_newer(available: &str, installed: &str) -> bool {
    is_comparable(available) && is_comparable(installed) && compare(available, installed) == Ordering::Greater
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_ordering() {
        assert_eq!(compare("1.2.3", "1.2.3"), Ordering::Equal);
        assert_eq!(compare("1.2.10", "1.2.9"), Ordering::Greater);
        assert_eq!(compare("0.6.18", "0.6.0"), Ordering::Greater);
        assert_eq!(compare("v0.6.0", "0.6.0"), Ordering::Equal);
        assert_eq!(compare("1.0", "1.0.0.0"), Ordering::Equal);
        assert_eq!(compare("1.0.1", "1.0"), Ordering::Greater);
    }

    #[test]
    fn prereleases() {
        assert_eq!(compare("1.0.0-beta.2", "1.0.0"), Ordering::Less);
        assert_eq!(compare("1.0.0-beta.2", "1.0.0-beta.10"), Ordering::Less);
        assert_eq!(compare("1.0.0-alpha", "1.0.0-rc.1"), Ordering::Less);
        assert_eq!(compare("1.0.1", "1.0.beta"), Ordering::Greater);
    }

    #[test]
    fn messy_versions() {
        assert_eq!(compare("2024.10.1b", "2024.10.1a"), Ordering::Greater);
        assert_eq!(compare("1.2.3+build5", "1.2.3"), Ordering::Equal);
        assert_eq!(compare("6.11.1.1.9", "6.11.1.1.10"), Ordering::Less);
        assert_eq!(compare("00012", "12"), Ordering::Equal);
        assert_eq!(compare("123456789012345678901234567890", "9"), Ordering::Greater);
    }

    #[test]
    fn newer_ignores_unknown() {
        assert!(is_newer("0.6.18", "0.6.0"));
        assert!(!is_newer("0.6.0", "0.6.0"));
        assert!(!is_newer("1.0", "Unknown"));
        assert!(!is_newer("", "1.0"));
    }

    #[test]
    fn normalize_keeps_non_version_v_words() {
        assert_eq!(normalize("v1.2"), "1.2");
        assert_eq!(normalize("version"), "version");
    }
}
