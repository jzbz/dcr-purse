// Copyright (c) 2016 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `dcrd` JSON-RPC API semver compatibility check (`chain/semver.go`,
//! `chain/semver_test.go`, Spec 15 §5.3).

use std::fmt;

/// Semantic version triple decoded from `dcrd`'s `version` reply
/// (`dcrdjsonrpcapi`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Semver {
    /// Major version number.
    pub major: u32,
    /// Minor version number.
    pub minor: u32,
    /// Patch version number.
    pub patch: u32,
}

/// Minimum required `dcrd` JSON-RPC API version (`chain/sync.go:33`: `8.3.0`).
pub const REQUIRED_API_VERSION: Semver = Semver {
    major: 8,
    minor: 3,
    patch: 0,
};

/// Returns whether `actual` is API-compatible with `required`
/// (`chain/semver.go:15-26`): same `major`, and `(actual.minor, actual.patch) >=
/// (required.minor, required.patch)`.
#[must_use]
pub const fn semver_compatible(required: Semver, actual: Semver) -> bool {
    if required.major != actual.major {
        return false;
    }
    if required.minor > actual.minor {
        return false;
    }
    if required.minor == actual.minor && required.patch > actual.patch {
        return false;
    }
    true
}

impl fmt::Display for Semver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod upstream_semver_tests {
    //! Verbatim port of upstream `chain/semver_test.go` (parity pin `54b85b33`).

    use super::*;

    #[test]
    fn test_semver_compatible() {
        let cases = [
            (
                "Equal Versions Case1",
                Semver {
                    major: 1,
                    minor: 2,
                    patch: 3,
                },
                Semver {
                    major: 1,
                    minor: 2,
                    patch: 3,
                },
                true,
            ),
            (
                "Equal Versions Case2",
                Semver {
                    major: 450,
                    minor: 378,
                    patch: 210,
                },
                Semver {
                    major: 450,
                    minor: 378,
                    patch: 210,
                },
                true,
            ),
            (
                "Equal Versions Case3",
                Semver {
                    major: 78,
                    minor: 94,
                    patch: 80,
                },
                Semver {
                    major: 78,
                    minor: 94,
                    patch: 80,
                },
                true,
            ),
            (
                "Different versions Case1",
                Semver {
                    major: 1,
                    minor: 2,
                    patch: 3,
                },
                Semver {
                    major: 2,
                    minor: 0,
                    patch: 0,
                },
                false,
            ),
            (
                "Different versions Case2",
                Semver {
                    major: 1,
                    minor: 2,
                    patch: 4,
                },
                Semver {
                    major: 1,
                    minor: 0,
                    patch: 2,
                },
                false,
            ),
            (
                "Different versions Case3",
                Semver {
                    major: 1,
                    minor: 3,
                    patch: 6,
                },
                Semver {
                    major: 1,
                    minor: 3,
                    patch: 2,
                },
                false,
            ),
            // Required API 8.3.0 edge cases
            (
                "Higher minor accepted",
                REQUIRED_API_VERSION,
                Semver {
                    major: 8,
                    minor: 4,
                    patch: 0,
                },
                true,
            ),
            (
                "Higher patch accepted",
                REQUIRED_API_VERSION,
                Semver {
                    major: 8,
                    minor: 3,
                    patch: 1,
                },
                true,
            ),
            (
                "Lower minor rejected",
                REQUIRED_API_VERSION,
                Semver {
                    major: 8,
                    minor: 2,
                    patch: 9,
                },
                false,
            ),
            (
                "Higher major rejected",
                REQUIRED_API_VERSION,
                Semver {
                    major: 9,
                    minor: 0,
                    patch: 0,
                },
                false,
            ),
        ];

        for (name, required, actual, expected) in cases {
            assert_eq!(semver_compatible(required, actual), expected, "case {name}");
        }
    }

    #[test]
    fn test_semver_to_string() {
        assert_eq!(
            Semver {
                major: 1,
                minor: 2,
                patch: 3,
            }
            .to_string(),
            "1.2.3"
        );
        assert_eq!(
            Semver {
                major: 2,
                minor: 0,
                patch: 1,
            }
            .to_string(),
            "2.0.1"
        );
    }
}
