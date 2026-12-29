//! Redaction helpers: no wire-derived or error detail may ever contain the
//! configured credential (LM-011 secret-handling requirement).

use crate::config::Secret;

/// Replacement inserted wherever a credential value is found.
pub(crate) const REDACTED: &str = "[REDACTED]";

/// Maximum number of characters kept from any wire-derived detail string.
/// Bounds log and error sizes regardless of endpoint behaviour.
pub(crate) const MAX_DETAIL_CHARS: usize = 500;

/// Replaces every occurrence of the credential value with [`REDACTED`].
///
/// When no secret is configured (or it is empty) the text is returned
/// unchanged apart from truncation control by the caller.
pub(crate) fn redact_secret(text: &str, secret: Option<&Secret>) -> String {
    match secret {
        Some(secret) if !secret.is_empty() => text.replace(secret.expose(), REDACTED),
        _ => text.to_owned(),
    }
}

/// Truncates `text` to at most `max_chars` characters on a char boundary,
/// appending an ellipsis marker when truncated. Newlines are collapsed so a
/// single failure detail stays on one line.
pub(crate) fn truncate_detail(text: &str, max_chars: usize) -> String {
    let collapsed: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut truncated: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_credential_everywhere() {
        let secret = Secret::new("sk-abc123");
        let text = "auth failed for sk-abc123 at endpoint sk-abc123";
        let redacted = redact_secret(text, Some(&secret));
        assert_eq!(
            redacted,
            "auth failed for [REDACTED] at endpoint [REDACTED]"
        );
        assert!(!redacted.contains("sk-abc123"));
    }

    #[test]
    fn no_secret_leaves_text_alone() {
        assert_eq!(redact_secret("plain text", None), "plain text");
        assert_eq!(
            redact_secret("plain text", Some(&Secret::new(""))),
            "plain text"
        );
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        let text = "a".repeat(600);
        let truncated = truncate_detail(&text, 100);
        assert_eq!(truncated.chars().count(), 100);
        assert!(truncated.ends_with('…'));

        // Multi-byte characters are not split.
        let text = "ä".repeat(600);
        let truncated = truncate_detail(&text, 50);
        assert!(truncated.chars().all(|c| c == 'ä' || c == '…'));

        // Short text passes through unchanged.
        assert_eq!(truncate_detail("short", 100), "short");
    }

    #[test]
    fn truncation_collapses_newlines() {
        assert_eq!(truncate_detail("line1\nline2", 100), "line1 line2");
    }
}
