//! Semver comparisons for updates and forge CLI features. Build metadata
//! (`+…`) has no effect on precedence.

use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    /// Dot-separated prerelease identifiers; empty for a release.
    pre: Vec<String>,
}

impl Version {
    /// Compare with a stable release, so its prereleases still sort below it.
    pub fn at_least(&self, major: u64, minor: u64, patch: u64) -> bool {
        self >= &Self {
            major,
            minor,
            patch,
            pre: Vec::new(),
        }
    }

    /// `1.2.3`, `v1.2.3`, `1.2.3-rc.1+build`. `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split_once('+').map_or(text, |(v, _)| v);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let mut number = || -> Option<u64> {
            let part = parts.next()?;
            (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse().ok())
                .flatten()
        };
        let (major, minor, patch) = (number()?, number()?, number()?);
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => {
                let ids: Vec<String> = pre.split('.').map(str::to_owned).collect();
                let valid = |id: &String| {
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                };
                if !ids.iter().all(valid) {
                    return None;
                }
                ids
            }
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

/// `text` if it is exactly a release version as this project tags them —
/// `1.2.3` or `1.2.3-rc.1`, no `v`, no build metadata, no space, no leading
/// zeros — and `None` otherwise. What the release API answers goes through
/// this before anything uses it: the text ends up in a URL, in a package
/// manager's argument and in the cache, where `latest`, a path or an npm
/// alias such as `npm:other@1.0.0` must never arrive.
pub fn release_version(text: &str) -> Option<&str> {
    let numeric = |id: &str| {
        !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit())
            && (id == "0" || !id.starts_with('0'))
            && id.parse::<u64>().is_ok()
    };
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|p| numeric(p)) {
        return None;
    }
    if let Some(pre) = pre {
        let valid = |id: &str| {
            !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && (!id.bytes().all(|b| b.is_ascii_digit()) || numeric(id))
        };
        if !pre.split('.').all(valid) {
            return None;
        }
    }
    Some(text)
}

fn compare_pre(a: &[String], b: &[String]) -> Ordering {
    // A release outranks any prerelease of the same version.
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    for (x, y) in a.iter().zip(b) {
        let ordering = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            // Numeric identifiers rank below alphanumeric ones.
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    a.len().cmp(&b.len())
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| compare_pre(&self.pre, &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Whether `current` is older than `latest`. An unparsable version on either
/// side answers `false`: a malformed answer must never claim an update exists.
pub fn is_outdated(current: &str, latest: &str) -> bool {
    match (Version::parse(current), Version::parse(latest)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_exact_release_versions() {
        for good in [
            "0.7.0",
            "1.22.333",
            "1.0.0-rc.1",
            "1.0.0-alpha-2.0",
            "10.0.0-0",
        ] {
            assert_eq!(release_version(good), Some(good), "{good}");
        }
        for bad in [
            "",
            "latest",
            "stable",
            "v1.2.3",
            " 1.2.3",
            "1.2.3\n",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.2.3-01",
            "1.2.3+build",
            "1.2.3-",
            "1.2.3-rc..1",
            "1.2.3-rc_1",
            "npm:evil@1.0.0",
            "1.2.3 --registry=https://x",
            "file:../x",
            "99999999999999999999.0.0",
        ] {
            assert_eq!(release_version(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn orders_like_semver() {
        let ordered = [
            "0.9.9",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.10.0",
            "2.0.0",
        ];
        for pair in ordered.windows(2) {
            assert!(is_outdated(pair[0], pair[1]), "{} < {}", pair[0], pair[1]);
            assert!(!is_outdated(pair[1], pair[0]), "{} > {}", pair[1], pair[0]);
        }
        assert!(!is_outdated("v1.2.3", "1.2.3+build"));
    }

    #[test]
    fn never_claims_an_update_from_garbage() {
        for bad in ["", "1.2", "1.2.3.4", "x.y.z", "1.2.3-", "01a.2.3", "latest"] {
            assert!(!is_outdated("0.1.0", bad), "{bad:?}");
            assert!(!is_outdated(bad, "9.9.9"), "{bad:?}");
        }
    }
}
