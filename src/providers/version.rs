use super::Provider;

pub(crate) struct VersionFormat {
    pub(crate) product: &'static str,
    pub(super) signature: Option<VersionSignature>,
    pub(super) bare_semver: bool,
}

pub(super) enum VersionSignature {
    Prefixes(&'static [&'static str]),
    AfterVersion(&'static str),
    DateHash,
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
            Self::DateHash => date_hash(line),
        }
    }
}

/// A date-hash can also look like a bare semver with a prerelease suffix.
/// Check distinctive signatures before accepting an ambiguous version.
pub(crate) fn identify(expected: &Provider, line: &str) -> Result<(), Option<&'static str>> {
    let identified = super::ALL.iter().find(|provider| {
        provider
            .version
            .signature
            .as_ref()
            .is_some_and(|signature| signature.matches(line))
    });
    match identified {
        Some(provider) if provider.name == expected.name => Ok(()),
        Some(provider) => Err(Some(provider.version.product)),
        None if expected.version.bare_semver && semver_shape(line) => Ok(()),
        None => Err(None),
    }
}

fn semver_shape(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    decimal_triplet(core, |_, _| true)
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
}

fn date_hash(line: &str) -> bool {
    let version = line.split_whitespace().next().unwrap_or_default();
    let Some((date, build)) = version.split_once('-') else {
        return false;
    };
    let hash = build.split(['-', '+']).next().unwrap_or_default();
    decimal_triplet(date, |index, part| part.len() == [4, 2, 2][index])
        && !hash.is_empty()
        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn decimal_triplet(text: &str, component: impl Fn(usize, &str) -> bool) -> bool {
    let mut parts = text.split('.');
    (0..3).all(|index| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && component(index, part)
        })
    }) && parts.next().is_none()
}
