//! D15 role names and their embedded guidance.

const EMBEDDED: [(&str, &str); 3] = [
    (
        "code_reviewer",
        include_str!("../data/roles/code_reviewer.md"),
    ),
    ("debugger", include_str!("../data/roles/debugger.md")),
    (
        "claim_verifier",
        include_str!("../data/roles/claim_verifier.md"),
    ),
];

pub fn names() -> [&'static str; EMBEDDED.len()] {
    EMBEDDED.map(|(name, _)| name)
}

pub fn text(name: &str) -> Option<&'static str> {
    EMBEDDED
        .iter()
        .find_map(|&(id, guidance)| (id == name).then_some(guidance.trim()))
}
