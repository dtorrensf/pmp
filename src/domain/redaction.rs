// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rules for hiding credential values in text shown or stored by PMP.

/// Shortest secret value that is redacted. Shorter values would hide ordinary
/// words in logs, CLI output and transcripts.
pub const MIN_SECRET_LEN: usize = 4;

/// Replacement written in place of a redacted secret.
pub const REDACTED: &str = "***";

/// Replaces every secret value of at least [`MIN_SECRET_LEN`] bytes in `text`
/// with [`REDACTED`]. Shorter values are left untouched.
pub fn redact_secrets<'a>(text: &str, secrets: impl IntoIterator<Item = &'a str>) -> String {
    let mut redacted = text.to_string();
    for secret in secrets {
        if secret.len() >= MIN_SECRET_LEN && redacted.contains(secret) {
            redacted = redacted.replace(secret, REDACTED);
        }
    }
    redacted
}

#[cfg(test)]
mod tests {
    use super::redact_secrets;

    #[test]
    fn redacts_long_secrets_and_leaves_short_values_alone() {
        let secrets = ["super-secret", "abc"];
        assert_eq!(
            redact_secrets("super-secret and abc stay", secrets),
            "*** and abc stay"
        );
    }

    #[test]
    fn replaces_every_occurrence_of_every_secret() {
        let secrets = ["token-one", "token-two"];
        assert_eq!(
            redact_secrets("token-one token-two token-one", secrets),
            "*** *** ***"
        );
    }

    #[test]
    fn no_secrets_returns_the_text_unchanged() {
        assert_eq!(redact_secrets("plain text", [] as [&str; 0]), "plain text");
        assert_eq!(redact_secrets("plain text", [""]), "plain text");
    }
}
