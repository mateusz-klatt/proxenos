//! Heuristic detection and all-or-nothing withholding of sign-in material in failure fields.
//!
//! Detection is a best-effort filter over failure messages, diagnostics, version probes, and
//! session-save diagnostics, never a guarantee: unknown token formats pass verbatim,
//! `reported.content` of turns without `reported.failure` is not filtered, files written on disk by
//! provider CLIs remain untouched, and conservative triggers (such as `"error code EACCES"`, text
//! near `"code"`/`"enter"`, or any failed turn with a truncated capture) withhold the entire text
//! field with a fixed explanation instead of redacting substrings in place.

use std::borrow::Cow;

use crate::providers::Report;

use super::{AUTHENTICATION_FAILURE_MESSAGE, Failure, FailureKind};

pub(super) const AUTHENTICATION_DIAGNOSTIC: &str = "The provider CLI is not signed in. Its sign-in output was omitted because it can contain one-time login URLs or codes.";
const WITHHELD_FAILURE_MESSAGE: &str = "The provider's failure text was withheld because it may contain sign-in material; run the CLI directly to see it.";
const WITHHELD_DIAGNOSTIC: &str = "The provider CLI's diagnostic output was withheld because it may contain sign-in material; run the CLI directly to see it.";
const WITHHELD_OBSERVED_FAILURE_MESSAGE: &str = "Failure details were withheld because they matched a sign-in or secret pattern; check the configuration and environment directly.";
const WITHHELD_SESSION_SAVE_MESSAGE: &str = "Session-save failure details were withheld because they may contain sign-in or secret material; inspect the state directory directly.";
const WITHHELD_PROBE_VERSION: &str = "Provider version output was withheld because it may contain sign-in material; run the CLI directly to see it.";
const DIAGNOSTIC_LIMIT: usize = 2048;
const DEVICE_CODE_CONTEXT_BYTES: usize = 160;

// Longest prefixes first so `sk-ant-` matches before `sk-`.
/// Bytes visited by the detector scans on this thread, for the linear-time test. Each scan adds
/// the span it walked. Work outside those spans is bounded by a constant multiple of them, so a
/// scan that revisits its input shows as growth faster than the input. Release builds count
/// nothing.
#[cfg(feature = "test-tools")]
pub(super) mod work {
    use std::cell::Cell;

    thread_local! {
        static VISITED: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn add(bytes: usize) {
        VISITED.with(|visited| visited.set(visited.get() + bytes));
    }

    pub(in crate::envelope) fn take() -> usize {
        VISITED.with(|visited| visited.replace(0))
    }
}

#[cfg(feature = "test-tools")]
use work::add as count_work;

#[cfg(not(feature = "test-tools"))]
fn count_work(_bytes: usize) {}

const SECRET_PREFIXES: &[&str] = &[
    "sk-ant-",
    "github_pat_",
    "sk-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "xai-",
    "AIza",
];

pub(super) fn redact_report(report: &mut Report) -> bool {
    if let Some(failure) = &mut report.failure
        && failure.kind == FailureKind::Authentication
    {
        failure.message = AUTHENTICATION_FAILURE_MESSAGE.to_owned();
        failure.reset_at = None;
        report.diagnostic = Some(match report.authentication_hint {
            Some(hint) => format!("{AUTHENTICATION_DIAGNOSTIC} {hint}"),
            None => AUTHENTICATION_DIAGNOSTIC.to_owned(),
        });
        report.content = None;
        return true;
    }
    let failure_matched = report
        .failure
        .as_ref()
        .is_some_and(|failure| matches_detector(&failure.message, true));
    let reset_at_matched = report.failure.as_ref().is_some_and(|failure| {
        failure.reset_at_from_text
            && failure
                .reset_at
                .as_deref()
                .is_some_and(|reset| matches_detector(reset, false))
    });
    let diagnostic_matched = !report.diagnostic_scanned
        && report.diagnostic.as_mut().is_some_and(|diagnostic| {
            let (excerpt, withheld) =
                diagnostic_excerpt(diagnostic, DIAGNOSTIC_LIMIT, report.from_truncated_capture);
            *diagnostic = excerpt;
            withheld
        });
    let tainted = report.from_truncated_capture
        || report.diagnostic_redacted
        || failure_matched
        || reset_at_matched
        || diagnostic_matched;
    if tainted {
        let mut omitted = false;
        if let Some(failure) = &mut report.failure {
            failure.message = WITHHELD_FAILURE_MESSAGE.to_owned();
            if failure.reset_at_from_text {
                failure.reset_at = None;
            }
            omitted = true;
        }
        if let Some(diagnostic) = &mut report.diagnostic {
            *diagnostic = WITHHELD_DIAGNOSTIC.to_owned();
            omitted = true;
        }
        return omitted;
    }
    report.diagnostic_scanned = true;
    false
}

pub(crate) fn redact_observed_failure(failure: &mut Failure) -> bool {
    failure.message_redacted.unwrap_or_else(|| {
        redact_failure_message(&mut failure.message, WITHHELD_OBSERVED_FAILURE_MESSAGE)
    })
}

pub(super) fn redact_session_save_failure(failure: &mut Failure) -> bool {
    redact_failure_message(&mut failure.message, WITHHELD_SESSION_SAVE_MESSAGE)
}

#[cfg(unix)]
impl super::Envelope {
    pub(crate) fn session_durability_warning(&mut self, mut message: String) -> String {
        self.redacted |= redact_failure_message(&mut message, WITHHELD_SESSION_SAVE_MESSAGE);
        self.observed["session_save_failure"] = serde_json::json!({
            "kind": "durability_unconfirmed",
            "message": message,
        });
        message
    }
}

fn redact_failure_message(message: &mut String, replacement: &str) -> bool {
    if !matches_detector(message, true) {
        return false;
    }
    *message = replacement.to_owned();
    true
}

/// Checks the captured text and its plain-text form before taking a UTF-8-safe excerpt.
pub(crate) fn diagnostic_excerpt(
    input: &str,
    max_bytes: usize,
    capture_truncated: bool,
) -> (String, bool) {
    if !capture_truncated
        && !matches_detector(input, true)
        && let Some(plain) = checked_plain_diagnostic(input)
    {
        (
            plain[..plain.floor_char_boundary(max_bytes)].to_owned(),
            false,
        )
    } else {
        (WITHHELD_DIAGNOSTIC.to_owned(), true)
    }
}

/// Excerpts a zero-exit probe's version line after inspecting the full selected stream.
/// A truncated capture or a detector match withholds the excerpt.
pub(crate) fn probe_version_excerpt(
    raw: &str,
    stripped: &str,
    line: &str,
    max_bytes: usize,
    capture_truncated: bool,
) -> (String, bool) {
    if !capture_truncated
        && !matches_detector(raw, true)
        && (raw == stripped || !matches_detector(stripped, true))
        && checked_plain_diagnostic(stripped).is_some()
    {
        let line = plain_diagnostic(line);
        (
            line[..line.floor_char_boundary(max_bytes)].to_owned(),
            false,
        )
    } else {
        (WITHHELD_PROBE_VERSION.to_owned(), true)
    }
}

fn checked_plain_diagnostic(input: &str) -> Option<Cow<'_, str>> {
    let plain = plain_diagnostic(input);
    (plain.as_ref() == input || !matches_detector(&plain, true)).then_some(plain)
}

fn plain_diagnostic(mut input: &str) -> Cow<'_, str> {
    let removable = |ch: char| ch.is_control() && ch != '\n' && ch != '\t';
    let Some(mut offset) = input.find(removable) else {
        count_work(input.len());
        return Cow::Borrowed(input);
    };
    let mut plain = String::new();
    loop {
        plain.push_str(&input[..offset]);
        let control = input[offset..].chars().next().expect("matched control");
        count_work(offset + control.len_utf8());
        input = &input[offset + control.len_utf8()..];
        input = match control {
            '\u{9b}' => after_csi(input).unwrap_or(input),
            '\u{9d}' => after_osc(input),
            '\x1b' => {
                if let Some(suffix) = input.strip_prefix('[').and_then(after_csi) {
                    suffix
                } else if let Some(payload) = input.strip_prefix(']') {
                    after_osc(payload)
                } else {
                    input
                }
            }
            _ => input,
        };
        let Some(next) = input.find(removable) else {
            count_work(input.len());
            break;
        };
        offset = next;
    }
    plain.push_str(input);
    Cow::Owned(plain)
}

/// A CSI has optional parameter and intermediate bytes, then one final byte.
pub(crate) fn after_csi(sequence: &str) -> Option<&str> {
    let intermediate = sequence.trim_start_matches(|ch| matches!(ch, '\x30'..='\x3f'));
    let rest = intermediate.trim_start_matches(|ch| matches!(ch, '\x20'..='\x2f'));
    // Each trim reads one more character to stop, and the final-byte check reads the first
    // remaining character again.
    let first = |text: &str| text.chars().next().map_or(0, char::len_utf8);
    count_work(sequence.len() - rest.len() + first(intermediate) + 2 * first(rest));
    rest.strip_prefix(|ch| matches!(ch, '\x40'..='\x7e'))
}

fn after_osc(mut payload: &str) -> &str {
    while let Some(offset) = payload.find(['\x07', '\x1b', '\u{9c}']) {
        let marker = &payload[offset..];
        let delimiter = marker.chars().next().map_or(0, char::len_utf8);
        count_work(offset + delimiter);
        if let Some(suffix) = marker.strip_prefix(['\x07', '\u{9c}']) {
            return suffix;
        }
        if let Some(suffix) = marker.strip_prefix("\x1b\\") {
            count_work(1);
            return suffix;
        }
        // A bare escape inside the payload is a single byte.
        payload = &marker[1..];
    }
    // An unterminated OSC consumes the remainder of the captured diagnostic.
    count_work(payload.len());
    ""
}

fn matches_detector(input: &str, require_code_cue: bool) -> bool {
    let bytes = input.as_bytes();
    let mut url_reject_until = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let matched = match b {
            b's' | b'g' | b'x' => match_prefixed_secret_at(bytes, i),
            b'A' => match_prefixed_secret_at(bytes, i)
                .or_else(|| match_device_code_at(bytes, i, require_code_cue)),
            b'b' => match_bearer_at(bytes, i),
            b'B' => match_bearer_at(bytes, i)
                .or_else(|| match_device_code_at(bytes, i, require_code_cue)),
            b'h' => match_auth_url_at(input, i, &mut url_reject_until),
            b'H' => match_auth_url_at(input, i, &mut url_reject_until)
                .or_else(|| match_device_code_at(bytes, i, require_code_cue)),
            b'C'..=b'Z' | b'0'..=b'9' => match_device_code_at(bytes, i, require_code_cue),
            _ => None,
        };
        if matched.is_some() {
            count_work(i + 1);
            return true;
        }
    }
    count_work(bytes.len());
    false
}

fn is_token_start(bytes: &[u8], i: usize) -> bool {
    i == 0 || !bytes[i - 1].is_ascii_alphanumeric()
}

fn starts_with_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .get(..needle.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle))
}

fn match_prefixed_secret_at(bytes: &[u8], i: usize) -> Option<usize> {
    if !is_token_start(bytes, i) {
        return None;
    }
    let rest = &bytes[i..];
    let prefix = SECRET_PREFIXES
        .iter()
        .find(|prefix| rest.starts_with(prefix.as_bytes()))?;
    let mut end = i + prefix.len();
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_'))
    {
        end += 1;
    }
    count_work(end - i);
    (end > i + prefix.len()).then_some(end)
}

fn match_bearer_at(bytes: &[u8], i: usize) -> Option<usize> {
    if !is_token_start(bytes, i) || !starts_with_ignore_ascii_case(&bytes[i..], b"bearer") {
        return None;
    }
    let mut ws = i + 6;
    while ws < bytes.len() && matches!(bytes[ws], b' ' | b'\t') {
        ws += 1;
    }
    if ws == i + 6 {
        return None;
    }
    let mut end = ws;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric()
            || matches!(bytes[end], b'-' | b'_' | b'.' | b'+' | b'/' | b'~'))
    {
        end += 1;
    }
    while end < bytes.len() && bytes[end] == b'=' {
        end += 1;
    }
    count_work(end - i);
    // Avoid matching `Bearer realm="example"` key=value challenges.
    if end > ws
        && bytes[end - 1] == b'='
        && bytes
            .get(end)
            .is_some_and(|&b| matches!(b, b'"' | b'\'') || b.is_ascii_alphanumeric())
    {
        return None;
    }
    while end > ws && bytes[end - 1] == b'.' {
        end -= 1;
    }
    let token = &bytes[ws..end];
    let has_digit_or_punct = token.iter().any(|&b| {
        b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=' | b'~')
    });
    let has_non_title_mixed_case = token.len() >= 4
        && token[1..].iter().any(u8::is_ascii_uppercase)
        && token.iter().any(u8::is_ascii_lowercase);
    let is_long_upper = token.len() >= 6 && token.iter().all(u8::is_ascii_uppercase);
    let is_long_opaque = token.len() >= 16;
    (token.len() >= 4
        && token.iter().any(u8::is_ascii_alphanumeric)
        && (is_long_opaque || has_digit_or_punct || has_non_title_mixed_case || is_long_upper))
        .then_some(end)
}

fn is_ascii_url_byte(b: u8) -> bool {
    b > 0x20
        && b != 0x7f
        && !matches!(
            b,
            b'<' | b'>' | b'"' | b'\'' | b'`' | b'{' | b'}' | b'|' | b'\\' | b'^'
        )
}

fn has_auth_marker(path_and_query: &[u8]) -> bool {
    for (idx, &b) in path_and_query.iter().enumerate() {
        if b == b'?' {
            count_work(idx + 1);
            return true;
        }
        let rest = &path_and_query[idx..];
        let matched = match b.to_ascii_lowercase() {
            b'a' => starts_with_ignore_ascii_case(rest, b"auth"),
            b'l' => starts_with_ignore_ascii_case(rest, b"login"),
            b'o' => starts_with_ignore_ascii_case(rest, b"oauth"),
            b'd' => starts_with_ignore_ascii_case(rest, b"device"),
            b't' => starts_with_ignore_ascii_case(rest, b"token"),
            b'c' => starts_with_ignore_ascii_case(rest, b"code"),
            b's' => starts_with_ignore_ascii_case(rest, b"session"),
            b'v' => starts_with_ignore_ascii_case(rest, b"verify"),
            _ => false,
        };
        if matched {
            count_work(idx + 1);
            return true;
        }
    }
    count_work(path_and_query.len());
    false
}

fn match_auth_url_at(input: &str, i: usize, reject_until: &mut usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if i < *reject_until || !is_token_start(bytes, i) {
        return None;
    }
    let rest = &bytes[i..];
    let scheme_len = if starts_with_ignore_ascii_case(rest, b"https://") {
        8
    } else if starts_with_ignore_ascii_case(rest, b"http://") {
        7
    } else {
        return None;
    };
    let scheme_end = i + scheme_len;
    if scheme_end >= bytes.len() || matches!(bytes[scheme_end], b'/' | b'?' | b'#') {
        return None;
    }
    let mut end = scheme_end;
    let mut auth_start = None;
    let mut hash_pos = None;
    let mut parens = (0usize, 0usize);
    let mut brackets = (0usize, 0usize);
    // The byte or character that ends the URL is read too.
    let mut stop = 0;
    while end < bytes.len() {
        let b = bytes[end];
        if b < 0x80 {
            if !is_ascii_url_byte(b) {
                stop = 1;
                break;
            }
            if b == b'#' && hash_pos.is_none() {
                hash_pos = Some(end);
                if !auth_start.is_some_and(|start| has_auth_marker(&bytes[start..end])) {
                    count_work(end + 1 - i);
                    *reject_until = end;
                    return None;
                }
            }
            if auth_start.is_none() && matches!(b, b'/' | b'?') {
                auth_start = Some(end);
            }
            match b {
                b'(' => parens.0 += 1,
                b')' => parens.1 += 1,
                b'[' => brackets.0 += 1,
                b']' => brackets.1 += 1,
                _ => {}
            }
            end += 1;
        } else {
            let ch = input[end..].chars().next().expect("valid UTF-8 boundary");
            if ch.is_whitespace() {
                stop = ch.len_utf8();
                break;
            }
            end += ch.len_utf8();
        }
    }
    let raw_end = end;
    count_work(raw_end - i + stop);
    while end > scheme_end {
        match bytes[end - 1] {
            b'.' | b',' | b';' | b':' | b'!' | b'?' => end -= 1,
            b')' if parens.1 > parens.0 => {
                parens.1 -= 1;
                end -= 1;
            }
            b']' if brackets.1 > brackets.0 => {
                brackets.1 -= 1;
                end -= 1;
            }
            _ => break,
        }
    }
    // Each trimmed byte was read, and so was the byte that stopped the trim, if any.
    count_work(raw_end - end + usize::from(end > scheme_end));
    let is_auth = hash_pos.is_some()
        || auth_start.is_some_and(|start| start < end && has_auth_marker(&bytes[start..end]));
    if is_auth {
        Some(end)
    } else {
        *reject_until = raw_end;
        None
    }
}

fn is_code_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

fn is_upper_alnum(b: &u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

fn is_device_code_shape(tok: &[u8]) -> bool {
    let is_four_four = tok.len() == 9
        && tok[4] == b'-'
        && tok[..4].iter().all(is_upper_alnum)
        && tok[5..].iter().all(is_upper_alnum);
    let is_six_to_nine = (6..=9).contains(&tok.len()) && tok.iter().all(is_upper_alnum);
    is_four_four || is_six_to_nine
}

fn is_blank_line(line: &[u8]) -> bool {
    line.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r'))
}

fn contains_code_or_enter_word(window: &[u8]) -> bool {
    window
        .split(|b| !b.is_ascii_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case(b"code") || word.eq_ignore_ascii_case(b"enter"))
}

fn has_keyword_before_blank<'a>(mut lines: impl Iterator<Item = &'a [u8]>) -> bool {
    if lines.next().is_some_and(contains_code_or_enter_word) {
        return true;
    }
    for line in lines {
        if is_blank_line(line) {
            return false;
        }
        if contains_code_or_enter_word(line) {
            return true;
        }
    }
    false
}

fn has_adjacent_keyword(bytes: &[u8], start: usize, end: usize) -> bool {
    let mut before_min = start.saturating_sub(DEVICE_CODE_CONTEXT_BYTES);
    if before_min > 0 && bytes[before_min - 1].is_ascii_alphanumeric() {
        while before_min < start && bytes[before_min].is_ascii_alphanumeric() {
            before_min += 1;
        }
    }
    let mut after_max = (end + DEVICE_CODE_CONTEXT_BYTES).min(bytes.len());
    if after_max < bytes.len() && bytes[after_max].is_ascii_alphanumeric() {
        while after_max > end && bytes[after_max - 1].is_ascii_alphanumeric() {
            after_max -= 1;
        }
    }
    count_work(start - before_min + after_max - end);
    has_keyword_before_blank(bytes[before_min..start].split(|&b| b == b'\n').rev())
        || has_keyword_before_blank(bytes[end..after_max].split(|&b| b == b'\n'))
}

fn match_device_code_at(bytes: &[u8], i: usize, require_cue: bool) -> Option<usize> {
    if i > 0 && is_code_word_char(bytes[i - 1]) {
        return None;
    }
    let mut end = i;
    while end < bytes.len() && is_code_word_char(bytes[end]) {
        end += 1;
    }
    count_work(end - i);
    let tok = &bytes[i..end];
    if !is_device_code_shape(tok) || (require_cue && !has_adjacent_keyword(bytes, i, end)) {
        return None;
    }
    Some(end)
}

#[cfg(all(test, feature = "test-tools"))]
mod tests {
    use super::{after_csi, match_auth_url_at, plain_diagnostic, work};

    fn charged<T>(scan: impl FnOnce() -> T) -> (T, usize) {
        work::take();
        let result = scan();
        (result, work::take())
    }

    #[test]
    fn url_rejected_at_its_first_hash_charges_through_the_hash() {
        let mut reject_until = 0;
        let (matched, bytes) = charged(|| match_auth_url_at("https://x#y", 0, &mut reject_until));
        assert_eq!((matched, bytes, reject_until), (None, 10, 9));
    }

    #[test]
    fn url_trimmed_to_its_scheme_charges_each_trimmed_byte_once() {
        let mut reject_until = 0;
        let (matched, bytes) = charged(|| match_auth_url_at("http://...", 0, &mut reject_until));
        // 10 bytes walked to the end of the input, then 3 trimmed without a stopping read.
        assert_eq!((matched, bytes, reject_until), (None, 13, 10));
    }

    #[test]
    fn matched_url_charges_its_stop_byte_trim_probe_and_marker_scan() {
        let input = "see https://a.example/login?x=1 now";
        let mut reject_until = 0;
        let (matched, bytes) = charged(|| match_auth_url_at(input, 4, &mut reject_until));
        // 27 URL bytes and the space, 1 trim probe, and `/l` read by the marker scan.
        assert_eq!((matched, bytes, reject_until), (Some(31), 31, 0));
    }

    #[test]
    fn exhausted_csi_charges_its_parameters_and_no_final_byte() {
        let (plain, bytes) = charged(|| plain_diagnostic("a\x1b[12"));
        // `a` and ESC, the parameters `12`, then the remaining `[12` searched again.
        assert_eq!((plain.as_ref(), bytes), ("a[12", 7));
    }

    #[test]
    fn csi_charges_both_trim_stops_and_the_final_byte_check() {
        // `12` and the stop at the space, the space and the stop at `m`, then `m` checked.
        assert_eq!(charged(|| after_csi("12 mx")), (Some("x"), 6));
        // The same reads end on a character that cannot be a final byte.
        assert_eq!(charged(|| after_csi("12 \u{e9}x")), (None, 8));
        // A sequence with only a final byte reads it at each of the three steps.
        assert_eq!(charged(|| after_csi("m")), (Some(""), 3));
    }

    #[test]
    fn input_without_controls_charges_one_search() {
        let (plain, bytes) = charged(|| plain_diagnostic("plain text\n"));
        assert_eq!((plain.as_ref(), bytes), ("plain text\n", 11));
        assert!(matches!(plain, std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn osc_terminators_charge_their_own_width() {
        for (input, bytes) in [
            ("\x1b]0;t\x07b", 6),
            ("\x1b]0;t\x1b\\b", 7),
            ("\x1b]0;t\u{9c}b", 7),
        ] {
            assert_eq!(
                charged(|| plain_diagnostic(input).into_owned()),
                ("b".to_owned(), bytes),
                "{input:?}"
            );
        }
    }

    #[test]
    fn unterminated_osc_charges_the_rest_of_the_input() {
        let (plain, bytes) = charged(|| plain_diagnostic("\x1b]0;title"));
        assert_eq!((plain.as_ref(), bytes), ("", 8));
    }
}
