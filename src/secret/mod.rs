//! `${env:VAR}` placeholder expansion and UI secret masking helpers.

use std::env;

/// Expands `${env:VAR_NAME}` placeholders using the current process environment when probing MCPs.
/// Unset variables expand to an empty string without panicking or leaking neighboring text.
pub fn expand_env_placeholders(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${env:") {
        out.push_str(&rest[..start]);
        let after_prefix = &rest[start + 6..];
        if let Some(end) = after_prefix.find('}') {
            let var_name = after_prefix[..end].trim();
            if !var_name.is_empty()
                && let Ok(val) = env::var(var_name)
            {
                out.push_str(&val);
            }
            rest = &after_prefix[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Returns `true` if an environment variable or HTTP header key likely carries a secret credential.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "apikey",
        "api_key",
        "api-key",
        "auth",
        "authorization",
        "bearer",
        "cookie",
        "private_key",
        "access_key",
        "client_secret",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Formats an environment variable or HTTP header value for safe UI display when masked.
/// Explicit `${env:VAR}` references remain readable because they contain no literal secret material.
pub fn mask_display_value(key: &str, value: &str, reveal: bool) -> String {
    if reveal {
        return value.to_owned();
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains("${env:") && is_pure_env_reference(trimmed) {
        return trimmed.to_owned();
    }
    if !is_sensitive_key(key) && !looks_like_inline_secret(trimmed) {
        return value.to_owned();
    }
    if let Some(rest) = trimmed.strip_prefix("Bearer ") {
        if rest.trim().starts_with("${env:") && rest.trim().ends_with('}') {
            return trimmed.to_owned();
        }
        return format!("Bearer {}", mask_tail(rest));
    }
    mask_tail(trimmed)
}

fn is_pure_env_reference(s: &str) -> bool {
    (s.starts_with("${env:") && s.ends_with('}') && !s[6..s.len() - 1].contains('}'))
        || (s.starts_with("Bearer ${env:") && s.ends_with('}'))
}

fn looks_like_inline_secret(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.starts_with("bearer ")
        || lower.starts_with("sk-")
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("waldo_")
}

fn mask_tail(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 6 {
        "••••••••".to_string()
    } else {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("••••••••{tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_env_reference_visibility_and_masks_raw_tokens() {
        assert_eq!(
            mask_display_value(
                "Authorization",
                "Bearer ${env:WALDO_MCP_TOKEN}",
                false
            ),
            "Bearer ${env:WALDO_MCP_TOKEN}"
        );
        assert_eq!(
            mask_display_value("Authorization", "Bearer waldo_abcdef1234", false),
            "Bearer ••••••••1234"
        );
        assert_eq!(
            mask_display_value("PGCONNECT_TIMEOUT", "5", false),
            "5"
        );
        assert_eq!(
            mask_display_value("API_TOKEN", "sk-secret9876", true),
            "sk-secret9876"
        );
    }
}
