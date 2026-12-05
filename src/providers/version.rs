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

pub(crate) const GROK_UNIFIED_VERSIONS: &[&str] = &[
    "grok 2.0.7 (11c359439e88, public 1.0.98) [unified]",
    "grok 2.0.9 (a43f92cc35ed, public 1.0.100) [unified]",
    "grok 2.0.13 (c886b8920efa, public 1.0.104) [unified]",
];

fn is_unified_grok(line: &str) -> bool {
    line.strip_prefix("grok ").is_some_and(|rest| {
        rest.starts_with(|c: char| c.is_ascii_digit())
            && rest.split_whitespace().any(|token| token == "[unified]")
    })
}

/// Check distinctive signatures before accepting an ambiguous version.
pub(crate) fn identify(expected: &VersionFormat, line: &str) -> Result<(), VersionMismatch> {
    if expected.product == "Grok" && is_unified_grok(line) && !GROK_UNIFIED_VERSIONS.contains(&line)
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
