//! Perl version selectors and how they resolve to concrete releases.
//!
//! A selector is either an exact release (`5.40.2`), used as given, or a
//! release series (`5.40`), which resolves to the newest release of that
//! series in [`SERIES`]. The table is compiled in, so resolution needs no
//! network and a given version of CIP2 always resolves a selector the same way.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserialize, Deserializer, Visitor};
use serde::{Serialize, Serializer};

/// Newest known `(minor, patch)` of each series: every stable series since
/// 5.6, and the current development series. Checked against MetaCPAN on
/// 2026-12-22.
const SERIES: &[(u32, u32)] = &[
    (6, 2),
    (8, 9),
    (10, 1),
    (12, 5),
    (14, 4),
    (16, 3),
    (18, 4),
    (20, 3),
    (22, 4),
    (24, 4),
    (26, 3),
    (28, 3),
    (30, 3),
    (32, 1),
    (34, 3),
    (36, 3),
    (38, 5),
    (40, 5),
    (42, 3),
    (44, 0),
    (45, 6),
];

/// A concrete Perl 5 release, e.g. `5.40.2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release {
    pub minor: u32,
    pub patch: u32,
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "5.{}.{}", self.minor, self.patch)
    }
}

impl Serialize for Release {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// A Perl version as the user wrote it: a series or an exact release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selector {
    minor: u32,
    patch: Option<u32>,
}

impl Selector {
    /// The newest stable series, used when no authoring Perl is configured.
    pub fn latest_stable() -> Self {
        let minor = SERIES
            .iter()
            .map(|&(minor, _)| minor)
            .filter(|minor| minor % 2 == 0)
            .max()
            .expect("the release table has a stable series");
        Selector { minor, patch: None }
    }

    /// Resolve to a concrete release. An exact release is not checked against
    /// the table, which may be older than the release.
    pub fn resolve(self) -> Result<Release, String> {
        let minor = self.minor;
        if let Some(patch) = self.patch {
            return Ok(Release { minor, patch });
        }
        SERIES
            .iter()
            .find(|&&(known, _)| known == minor)
            .map(|&(minor, patch)| Release { minor, patch })
            .ok_or_else(|| {
                format!(
                    "Perl series {self} is not known to this version of upt-cip2; \
                     give an exact release such as {self}.0"
                )
            })
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "5.{}", self.minor)?;
        match self.patch {
            Some(patch) => write!(f, ".{patch}"),
            None => Ok(()),
        }
    }
}

impl Serialize for Selector {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// A decimal component with no sign and no leading zeros, so that each release
/// has one spelling (`5.8.4`, never `5.008004`).
pub fn component(text: &str) -> Option<u32> {
    let canonical =
        text.bytes().all(|b| b.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
    canonical.then(|| text.parse().ok()).flatten()
}

impl FromStr for Selector {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let parts: Option<Vec<u32>> = text.split('.').map(component).collect();
        match parts.as_deref() {
            Some(&[5, minor]) => Ok(Selector { minor, patch: None }),
            Some(&[5, minor, patch]) => Ok(Selector {
                minor,
                patch: Some(patch),
            }),
            _ => Err(format!(
                "invalid Perl version '{text}': expected a series such as 5.40 \
                 or an exact release such as 5.40.2"
            )),
        }
    }
}

impl<'de> Deserialize<'de> for Selector {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SelectorVisitor;

        impl Visitor<'_> for SelectorVisitor {
            type Value = Selector;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a Perl version string such as \"5.40\"")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Selector, E> {
                text.parse().map_err(E::custom)
            }

            // Unquoted, 5.40 is the number 5.4: a different Perl.
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Selector, E> {
                Err(E::custom(
                    "a Perl version must be a quoted string such as \"5.40\"; \
                     an unquoted 5.40 is the number 5.4",
                ))
            }
        }

        deserializer.deserialize_any(SelectorVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(text: &str) -> Result<String, String> {
        text.parse::<Selector>()?.resolve().map(|r| r.to_string())
    }

    #[test]
    fn series_resolves_to_newest_known_release() {
        assert_eq!(resolve("5.8").unwrap(), "5.8.9");
        assert_eq!(resolve("5.40").unwrap(), "5.40.5");
    }

    #[test]
    fn exact_release_is_used_as_given() {
        assert_eq!(resolve("5.8.4").unwrap(), "5.8.4");
        assert_eq!(resolve("5.46.1").unwrap(), "5.46.1");
    }

    #[test]
    fn unknown_series_is_an_error() {
        assert!(resolve("5.4").unwrap_err().contains("exact release"));
    }

    #[test]
    fn malformed_versions_are_rejected() {
        for text in [
            "",
            "5",
            "5.",
            "5.008004",
            "v5.40",
            "5.+8",
            "6.0",
            "5.40.1.2",
            "5.40-threads",
        ] {
            assert!(text.parse::<Selector>().is_err(), "accepted {text:?}");
        }
    }

    #[test]
    fn default_authoring_perl_is_stable() {
        let release = Selector::latest_stable().resolve().unwrap();
        assert_eq!(release.minor % 2, 0);
    }
}
