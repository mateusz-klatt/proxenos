pub(crate) struct VersionFormat {
    pub(crate) product: &'static str,
    pub(crate) signature: Option<VersionSignature>,
    pub(crate) bare_semver: bool,
}

impl VersionFormat {
    fn matches_signature(&self, line: &str) -> bool {
        self.signature
            .as_ref()
            .is_some_and(|signature| signature.matches(line))
    }
}

pub(crate) enum VersionSignature {
    Prefixes(&'static [&'static str]),
    AfterVersion(&'static str),
}

impl VersionSignature {
    fn matches(&self, line: &str) -> bool {
        match self {
            Self::Prefixes(prefixes) => prefixes.iter().any(|prefix| {
                line.strip_prefix(prefix)
                    .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
            }),
            Self::AfterVersion(marker) => line
                .split_once(marker)
                .is_some_and(|(version, _)| semver_shape(version)),
        }
    }
}

pub(crate) enum VersionMismatch {
    OtherProduct(&'static str),
    UnmeasuredGeneration,
    Unrecognised,
}

/// Unified builds older than the baseline that were measured one by one.
pub(crate) const GROK_UNIFIED_VERSIONS: &[&str] = &[
    "grok 2.0.7 (11c359439e88, public 1.0.98) [unified]",
    "grok 2.0.9 (a43f92cc35ed, public 1.0.100) [unified]",
];

/// The last measured Unified release. It and every later release are accepted (ADR 010).
const GROK_UNIFIED_BASELINE: [u32; 3] = [2, 0, 13];

/// The `X.Y.Z` release of a Unified Grok version line, such as `grok 2.0.13 (…) [unified]`.
fn grok_unified_release(line: &str) -> Option<[u32; 3]> {
    // A Unified line has a digit right after `grok `, so its first word always exists.
    let rest = line
        .strip_prefix("grok ")
        .filter(|_| is_unified_grok(line))?;
    let mut parts = rest
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .split('.');
    let mut release = [0; 3];
    for part in &mut release {
        // `parse` alone would accept a sign, as in `+14`.
        *part = parts
            .next()
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))?
            .parse()
            .ok()?;
    }
    parts.next().is_none().then_some(release)
}

/// Whether a Unified line's plain `X.Y.Z` release is 2.0.13 or later. The 2.0.7 and 2.0.9 builds
/// accepted on their exact lines are in `GROK_UNIFIED_VERSIONS`, not here.
pub(crate) fn grok_unified_from_baseline(line: &str) -> bool {
    grok_unified_release(line).is_some_and(|release| release >= GROK_UNIFIED_BASELINE)
}

fn is_unified_grok(line: &str) -> bool {
    line.strip_prefix("grok ").is_some_and(|rest| {
        rest.starts_with(|c: char| c.is_ascii_digit())
            && rest.split_whitespace().any(|token| token == "[unified]")
    })
}

/// Check distinctive signatures before accepting an ambiguous version.
pub(crate) fn identify(expected: &VersionFormat, line: &str) -> Result<(), VersionMismatch> {
    if expected.product == "Grok"
        && is_unified_grok(line)
        && !GROK_UNIFIED_VERSIONS.contains(&line)
        && !grok_unified_from_baseline(line)
    {
        return Err(VersionMismatch::UnmeasuredGeneration);
    }
    if expected.matches_signature(line) {
        return Ok(());
    }
    if let Some(other) = super::ALL
        .iter()
        .find(|provider| provider.version.matches_signature(line))
    {
        return Err(VersionMismatch::OtherProduct(other.version.product));
    }
    if expected.bare_semver && semver_shape(line) {
        return Ok(());
    }
    Err(VersionMismatch::Unrecognised)
}

fn semver_shape(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts = core.split('.');
    (0..3).all(|_| {
        parts
            .next()
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    }) && parts.next().is_none()
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
}

#[cfg(test)]
mod tests {
    use super::grok_unified_from_baseline;

    #[test]
    fn unified_releases_compare_by_number_from_the_baseline() {
        for (line, accepted) in [
            ("grok 2.0.13 (c886b8920efa, public 1.0.104) [unified]", true),
            ("grok 2.0.14 (0123456789ab, public 1.0.105) [unified]", true),
            ("grok 2.1.0 (0123456789ab, public 1.1.0) [unified]", true),
            // Compared as numbers: 10 > 2, though "10" sorts before "2" as text.
            ("grok 10.0.0 (0123456789ab, public 9.0.0) [unified]", true),
            (
                "grok 2.0.12 (0123456789ab, public 1.0.103) [unified]",
                false,
            ),
            ("grok 1.9.99 [unified]", false),
            // Not a Unified line, or not a plain X.Y.Z release.
            ("grok 2.0.14 (0123456789ab, public 1.0.105)", false),
            ("grok 2.0 [unified]", false),
            ("grok 2.0.13.1 [unified]", false),
            ("grok 2.0.x [unified]", false),
            ("grok 2.0.+14 [unified]", false),
            // An empty part, or a number past u32, is not a release.
            ("grok 2..13 [unified]", false),
            ("grok 2.0.4294967296 [unified]", false),
            // The builds accepted on their exact lines are not part of this check.
            ("grok 2.0.7 (11c359439e88, public 1.0.98) [unified]", false),
            ("grok 2.0.9 (a43f92cc35ed, public 1.0.100) [unified]", false),
        ] {
            assert_eq!(grok_unified_from_baseline(line), accepted, "{line}");
        }
    }
}
