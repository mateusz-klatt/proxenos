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

fn is_unified_grok(line: &str) -> bool {
    line.strip_prefix("grok ").is_some_and(|rest| {
        rest.starts_with(|c: char| c.is_ascii_digit())
            && rest.split_whitespace().any(|token| token == "[unified]")
    })
}

/// Check distinctive signatures before accepting an ambiguous version.
pub(crate) fn identify(
    expected: Option<&VersionFormat>,
    line: &str,
) -> Result<(), VersionMismatch> {
    if expected.is_none_or(|format| format.product == "Grok") && is_unified_grok(line) {
        return Err(VersionMismatch::UnmeasuredGeneration);
    }
    if expected.is_some_and(|format| format.matches_signature(line)) {
        return Ok(());
    }
    if let Some(other) = super::ALL
        .iter()
        .filter_map(|provider| provider.version.as_ref())
        .find(|version| version.matches_signature(line))
    {
        return Err(VersionMismatch::OtherProduct(other.product));
    }
    if expected.is_none_or(|format| format.bare_semver && semver_shape(line)) {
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
