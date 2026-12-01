pub(crate) struct VersionFormat {
    pub(crate) product: &'static str,
    pub(super) signature: Option<VersionSignature>,
    pub(super) bare_semver: bool,
}

impl VersionFormat {
    pub(crate) const fn prefixed(product: &'static str, prefixes: &'static [&'static str]) -> Self {
        Self {
            product,
            signature: Some(VersionSignature::Prefixes(prefixes)),
            bare_semver: false,
        }
    }

    fn matches_signature(&self, line: &str) -> bool {
        self.signature
            .as_ref()
            .is_some_and(|signature| signature.matches(line))
    }
}

pub(super) enum VersionSignature {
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

/// Check distinctive signatures before accepting an ambiguous version.
pub(crate) fn identify(
    expected: Option<&VersionFormat>,
    line: &str,
) -> Result<(), Option<&'static str>> {
    if expected.is_some_and(|format| format.matches_signature(line)) {
        return Ok(());
    }
    if let Some(other) = super::ALL
        .iter()
        .filter_map(|provider| provider.version.as_ref())
        .find(|version| version.matches_signature(line))
    {
        return Err(Some(other.product));
    }
    if expected.is_none_or(|format| format.bare_semver && semver_shape(line)) {
        return Ok(());
    }
    Err(None)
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
