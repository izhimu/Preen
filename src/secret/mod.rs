//! Canonical `${env:VAR}` placeholder normalization, per-agent syntax translation,
//! runtime expansion for MCP probing, and UI secret masking helpers.

use std::env;

/// Native environment-variable placeholder syntax supported by each host Agent's config format.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EnvVarSyntax {
    /// `${env:VAR}` — Preen canonical format, Cursor, Windsurf, VS Code, Antigravity.
    #[default]
    DollarEnvBrace,
    /// `${VAR}` — Claude Code, Gemini CLI, Kiro, Pi (`~/.pi/agent/mcp.json`).
    DollarBrace,
    /// `{env:VAR}` — OpenCode.
    CurlyEnvBrace,
    /// Codex TOML native fields (`bearer_token_env_var`, `env_http_headers`, `env_vars`).
    CodexNative,
    /// Oh My Pi (`~/.omp/agent/mcp.json`): pure env values resolve by bare env var name (`VAR`),
    /// while composite strings (such as `Authorization: Bearer ...`) resolve via `!printf ...`.
    OmpNative,
    /// No native placeholder interpolation (Kimi Code CLI): preserve strings verbatim on read/write.
    Literal,
}

/// Returns `true` if `name` is a valid POSIX-style environment variable identifier.
pub fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_upper_env_name(name: &str) -> bool {
    is_valid_env_name(name)
        && name.chars().any(|c| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// If `value` is a pure `${env:VAR}` placeholder, returns `Some("VAR")`.
pub fn extract_pure_env_var(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    let inner = trimmed.strip_prefix("${env:")?.strip_suffix('}')?.trim();
    is_valid_env_name(inner).then_some(inner)
}

/// If `value` is `"Bearer ${env:VAR}"` (case-insensitive `"bearer"` prefix), returns `Some("VAR")`.
pub fn extract_bearer_env_var(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    let prefix = trimmed.get(..7)?;
    if !prefix.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    extract_pure_env_var(trimmed[7..].trim())
}

/// Normalizes an Agent's native env/header map entry `(key, value)` into Preen's canonical
/// `${env:VAR}` form, preventing Oh My Pi (`OmpNative`) from misinterpreting ordinary uppercase
/// literals (like `"LOG_LEVEL": "INFO"` or `"REGION": "US_EAST_1"`) as environment references.
pub fn normalize_env_map_entry_from(key: &str, input: &str, source: EnvVarSyntax) -> String {
    if matches!(source, EnvVarSyntax::OmpNative) {
        let trimmed = input.trim();
        if let Some(cmd) = trimmed.strip_prefix('!').map(str::trim) {
            if let Some(var) = parse_omp_bearer_shell_var(cmd) {
                return format!("Bearer ${{env:{var}}}");
            }
            if let Some(var) = parse_omp_plain_shell_var(cmd) {
                return format!("${{env:{var}}}");
            }
        }
        if is_upper_env_name(trimmed)
            && (trimmed == key.trim()
                || (trimmed.contains('_')
                    && (is_sensitive_key(key)
                        || is_sensitive_key(trimmed)
                        || trimmed.ends_with("_URL")
                        || trimmed.ends_with("_URI")
                        || trimmed.ends_with("_HOST")
                        || trimmed.ends_with("_ID"))))
        {
            return format!("${{env:{trimmed}}}");
        }
        return normalize_env_placeholders_from(input, EnvVarSyntax::DollarBrace);
    }
    normalize_env_placeholders_from(input, source)
}

/// Normalizes an Agent's native env placeholder syntax into Preen's canonical `${env:VAR}` form.
/// Preserves VS Code `${input:...}` / `${workspaceFolder}` variables and `${VAR:-default}` fallbacks.
pub fn normalize_env_placeholders_from(input: &str, source: EnvVarSyntax) -> String {
    if matches!(source, EnvVarSyntax::Literal) {
        return input.to_owned();
    }
    if matches!(source, EnvVarSyntax::OmpNative) {
        let trimmed = input.trim();
        if let Some(cmd) = trimmed.strip_prefix('!').map(str::trim) {
            if let Some(var) = parse_omp_bearer_shell_var(cmd) {
                return format!("Bearer ${{env:{var}}}");
            }
            if let Some(var) = parse_omp_plain_shell_var(cmd) {
                return format!("${{env:{var}}}");
            }
        }
        if is_upper_env_name(trimmed)
            && trimmed.contains('_')
            && (is_sensitive_key(trimmed)
                || trimmed.ends_with("_URL")
                || trimmed.ends_with("_URI")
                || trimmed.ends_with("_HOST")
                || trimmed.ends_with("_ID"))
        {
            return format!("${{env:{trimmed}}}");
        }
    }

    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // 1. Canonical `${env:VAR}` -> keep canonical (trimmed)
        if input[i..].starts_with("${env:")
            && let Some(end_rel) = input[i + 6..].find('}')
        {
            let var = input[i + 6..i + 6 + end_rel].trim();
            if is_valid_env_name(var) {
                out.push_str("${env:");
                out.push_str(var);
                out.push('}');
                i += 6 + end_rel + 1;
                continue;
            }
        }

        // 2. OpenCode `{env:VAR}` -> `${env:VAR}`
        if input[i..].starts_with("{env:")
            && (i == 0 || bytes[i - 1] != b'$')
            && let Some(end_rel) = input[i + 5..].find('}')
        {
            let var = input[i + 5..i + 5 + end_rel].trim();
            if is_valid_env_name(var) {
                out.push_str("${env:");
                out.push_str(var);
                out.push('}');
                i += 5 + end_rel + 1;
                continue;
            }
        }

        // 3. Claude / Gemini / Kiro / Pi / OMP `${VAR}` -> `${env:VAR}`
        if matches!(source, EnvVarSyntax::DollarBrace | EnvVarSyntax::OmpNative)
            && input[i..].starts_with("${")
            && !input[i..].starts_with("${env:")
            && !input[i..].starts_with("${input:")
            && let Some(end_rel) = input[i + 2..].find('}')
        {
            let inner = &input[i + 2..i + 2 + end_rel];
            if is_valid_env_name(inner) {
                out.push_str("${env:");
                out.push_str(inner);
                out.push('}');
                i += 2 + end_rel + 1;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Auto-normalizes `${env:VAR}`, `{env:VAR}`, and uppercase `${VAR}` placeholders to `${env:VAR}`.
pub fn normalize_env_placeholders(input: &str) -> String {
    let pass1 = normalize_env_placeholders_from(input, EnvVarSyntax::CurlyEnvBrace);
    let mut out = String::with_capacity(pass1.len());
    let mut i = 0;
    while i < pass1.len() {
        if pass1[i..].starts_with("${")
            && !pass1[i..].starts_with("${env:")
            && !pass1[i..].starts_with("${input:")
            && let Some(end_rel) = pass1[i + 2..].find('}')
        {
            let inner = &pass1[i + 2..i + 2 + end_rel];
            if is_upper_env_name(inner) {
                out.push_str("${env:");
                out.push_str(inner);
                out.push('}');
                i += 2 + end_rel + 1;
                continue;
            }
        }
        let ch = pass1[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Translates Preen's canonical `${env:VAR}` placeholders into the target Agent's native syntax.
pub fn translate_env_placeholders(input: &str, target: EnvVarSyntax) -> String {
    if matches!(
        target,
        EnvVarSyntax::DollarEnvBrace | EnvVarSyntax::CodexNative | EnvVarSyntax::Literal
    ) {
        return input.to_owned();
    }
    if matches!(target, EnvVarSyntax::OmpNative) {
        if let Some(var) = extract_pure_env_var(input) {
            return var.to_owned();
        }
        if let Some(var) = extract_bearer_env_var(input) {
            return format!("!printf 'Bearer %s' \"${var}\"");
        }
        return input.to_owned();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${env:") {
        out.push_str(&rest[..start]);
        let after_prefix = &rest[start + 6..];
        if let Some(end) = after_prefix.find('}') {
            let var_name = after_prefix[..end].trim();
            if is_valid_env_name(var_name) {
                match target {
                    EnvVarSyntax::DollarBrace => {
                        out.push_str("${");
                        out.push_str(var_name);
                        out.push('}');
                    }
                    EnvVarSyntax::CurlyEnvBrace => {
                        out.push_str("{env:");
                        out.push_str(var_name);
                        out.push('}');
                    }
                    EnvVarSyntax::DollarEnvBrace
                    | EnvVarSyntax::CodexNative
                    | EnvVarSyntax::OmpNative
                    | EnvVarSyntax::Literal => {
                        out.push_str("${env:");
                        out.push_str(var_name);
                        out.push('}');
                    }
                }
            } else {
                out.push_str(&rest[start..start + 6 + end + 1]);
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

/// Expands `${env:VAR}`, `{env:VAR}`, `${VAR}`, and `${VAR:-default}` placeholders using the
/// current process environment when probing MCP servers. Unset variables expand to empty string
/// (or their fallback default) without panicking or leaking neighboring text.
pub fn expand_env_placeholders(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // 1. `${env:VAR}`
        if input[i..].starts_with("${env:")
            && let Some(end_rel) = input[i + 6..].find('}')
        {
            let var_name = input[i + 6..i + 6 + end_rel].trim();
            if is_valid_env_name(var_name) {
                if let Ok(val) = env::var(var_name) {
                    out.push_str(&val);
                }
                i += 6 + end_rel + 1;
                continue;
            }
        }

        // 2. `{env:VAR}` (OpenCode)
        if input[i..].starts_with("{env:")
            && (i == 0 || bytes[i - 1] != b'$')
            && let Some(end_rel) = input[i + 5..].find('}')
        {
            let var_name = input[i + 5..i + 5 + end_rel].trim();
            if is_valid_env_name(var_name) {
                if let Ok(val) = env::var(var_name) {
                    out.push_str(&val);
                }
                i += 5 + end_rel + 1;
                continue;
            }
        }

        // 3. `${VAR}` or `${VAR:-default}` (Claude Code / Gemini CLI / Kiro)
        if input[i..].starts_with("${")
            && !input[i..].starts_with("${env:")
            && !input[i..].starts_with("${input:")
            && let Some(end_rel) = input[i + 2..].find('}')
        {
            let inner = &input[i + 2..i + 2 + end_rel];
            if let Some((var_name, fallback)) = inner.split_once(":-") {
                let var_name = var_name.trim();
                if is_valid_env_name(var_name) {
                    match env::var(var_name) {
                        Ok(val) if !val.is_empty() => out.push_str(&val),
                        _ => out.push_str(fallback),
                    }
                    i += 2 + end_rel + 1;
                    continue;
                }
            } else if is_valid_env_name(inner) {
                if let Ok(val) = env::var(inner) {
                    out.push_str(&val);
                }
                i += 2 + end_rel + 1;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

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
/// Explicit env placeholder references (`${env:VAR}`, `${VAR}`, `{env:VAR}`, `${input:...}`) remain
/// readable because they contain no literal secret material.
pub fn mask_display_value(key: &str, value: &str, reveal: bool) -> String {
    if reveal {
        return value.to_owned();
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_pure_env_reference(trimmed) {
        return trimmed.to_owned();
    }
    if !is_sensitive_key(key) && !looks_like_inline_secret(trimmed) {
        return value.to_owned();
    }
    if let Some(rest) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
    {
        if is_pure_placeholder(rest.trim()) {
            return trimmed.to_owned();
        }
        return format!("Bearer {}", mask_tail(rest));
    }
    mask_tail(trimmed)
}

fn is_pure_placeholder(s: &str) -> bool {
    if let Some(inner) = s.strip_prefix("${env:").and_then(|r| r.strip_suffix('}')) {
        return is_valid_env_name(inner.trim());
    }
    if let Some(inner) = s.strip_prefix("{env:").and_then(|r| r.strip_suffix('}')) {
        return is_valid_env_name(inner.trim());
    }
    if let Some(inner) = s.strip_prefix("${input:").and_then(|r| r.strip_suffix('}')) {
        return !inner.trim().is_empty() && !inner.contains('}');
    }
    if let Some(inner) = s.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
        return is_upper_env_name(inner.trim());
    }
    false
}

fn is_pure_env_reference(s: &str) -> bool {
    if is_pure_placeholder(s) {
        return true;
    }
    if let Some(rest) = s
        .strip_prefix("Bearer ")
        .or_else(|| s.strip_prefix("bearer "))
    {
        return is_pure_placeholder(rest.trim());
    }
    false
}

fn parse_omp_plain_shell_var(cmd: &str) -> Option<&str> {
    if let Some(rest) = cmd
        .strip_prefix("printf '%s' ")
        .or_else(|| cmd.strip_prefix("printf \"%s\" "))
        .or_else(|| cmd.strip_prefix("echo "))
    {
        let var = rest
            .trim()
            .trim_matches('"')
            .strip_prefix('$')
            .map(|v| v.trim_start_matches('{').trim_end_matches('}'))?;
        if is_valid_env_name(var) {
            return Some(var);
        }
    }
    None
}

fn parse_omp_bearer_shell_var(cmd: &str) -> Option<&str> {
    if let Some(rest) = cmd.strip_prefix("printf 'Bearer %s' ") {
        let var = rest
            .trim()
            .trim_matches('"')
            .strip_prefix('$')
            .map(|v| v.trim_start_matches('{').trim_end_matches('}'))?;
        if is_valid_env_name(var) {
            return Some(var);
        }
    }
    if let Some(rest) = cmd
        .strip_prefix("echo \"Bearer $")
        .or_else(|| cmd.strip_prefix("echo Bearer $"))
    {
        let var = rest
            .trim()
            .trim_end_matches('"')
            .trim_start_matches('{')
            .trim_end_matches('}');
        if is_valid_env_name(var) {
            return Some(var);
        }
    }
    None
}

fn looks_like_inline_secret(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.starts_with("bearer ")
        || lower.starts_with("sk-")
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("ghu_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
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
            mask_display_value("Authorization", "Bearer ${env:MCP_API_TOKEN}", false),
            "Bearer ${env:MCP_API_TOKEN}"
        );
        assert_eq!(
            mask_display_value("Authorization", "Bearer {env:MCP_API_TOKEN}", false),
            "Bearer {env:MCP_API_TOKEN}"
        );
        assert_eq!(
            mask_display_value("Authorization", "Bearer ${MCP_API_TOKEN}", false),
            "Bearer ${MCP_API_TOKEN}"
        );
        assert_eq!(
            mask_display_value("Authorization", "Bearer ${input:api-token}", false),
            "Bearer ${input:api-token}"
        );
        assert_eq!(
            mask_display_value("Authorization", "Bearer tok_abcdef1234", false),
            "Bearer ••••••••1234"
        );
        assert_eq!(mask_display_value("PGCONNECT_TIMEOUT", "5", false), "5");
        assert_eq!(
            mask_display_value("API_TOKEN", "sk-secret9876", true),
            "sk-secret9876"
        );
    }

    #[test]
    fn normalizes_and_translates_across_agent_syntaxes() {
        assert_eq!(
            normalize_env_placeholders_from("Bearer ${GITHUB_PAT}", EnvVarSyntax::DollarBrace),
            "Bearer ${env:GITHUB_PAT}"
        );
        assert_eq!(
            normalize_env_placeholders_from(
                "Bearer {env:OPENCODE_KEY}",
                EnvVarSyntax::CurlyEnvBrace
            ),
            "Bearer ${env:OPENCODE_KEY}"
        );
        // Preserves VS Code `${input:...}` and `${workspaceFolder}`
        assert_eq!(
            normalize_env_placeholders("Bearer ${input:my-secret}"),
            "Bearer ${input:my-secret}"
        );
        assert_eq!(
            normalize_env_placeholders("${workspaceFolder}/scripts"),
            "${workspaceFolder}/scripts"
        );

        assert_eq!(
            translate_env_placeholders("Bearer ${env:MY_TOKEN}", EnvVarSyntax::DollarBrace),
            "Bearer ${MY_TOKEN}"
        );
        assert_eq!(
            translate_env_placeholders("Bearer ${env:MY_TOKEN}", EnvVarSyntax::CurlyEnvBrace),
            "Bearer {env:MY_TOKEN}"
        );
        assert_eq!(
            translate_env_placeholders("Bearer ${env:MY_TOKEN}", EnvVarSyntax::DollarEnvBrace),
            "Bearer ${env:MY_TOKEN}"
        );
        assert_eq!(
            translate_env_placeholders("${env:OMP_API_KEY}", EnvVarSyntax::OmpNative),
            "OMP_API_KEY"
        );
        assert_eq!(
            translate_env_placeholders("Bearer ${env:OMP_TOKEN}", EnvVarSyntax::OmpNative),
            "!printf 'Bearer %s' \"$OMP_TOKEN\""
        );
        assert_eq!(
            normalize_env_placeholders_from("OMP_API_KEY", EnvVarSyntax::OmpNative),
            "${env:OMP_API_KEY}"
        );
        assert_eq!(
            normalize_env_placeholders_from(
                "!printf 'Bearer %s' \"$OMP_TOKEN\"",
                EnvVarSyntax::OmpNative
            ),
            "Bearer ${env:OMP_TOKEN}"
        );
        assert_eq!(
            normalize_env_placeholders_from("${RAW} {env:RAW2} ${env:RAW3}", EnvVarSyntax::Literal),
            "${RAW} {env:RAW2} ${env:RAW3}"
        );
        assert_eq!(
            translate_env_placeholders("${env:RAW} ${RAW2}", EnvVarSyntax::Literal),
            "${env:RAW} ${RAW2}"
        );
    }

    #[test]
    fn extracts_codex_env_headers() {
        assert_eq!(
            extract_bearer_env_var("Bearer ${env:CODEX_API_TOKEN}"),
            Some("CODEX_API_TOKEN")
        );
        assert_eq!(extract_bearer_env_var("Bearer raw_literal_token"), None);
        assert_eq!(extract_pure_env_var("${env:X_API_KEY}"), Some("X_API_KEY"));
        assert_eq!(extract_pure_env_var("prefix-${env:X_API_KEY}"), None);
    }

    #[test]
    fn expands_all_three_env_syntaxes_with_fallback() {
        assert_eq!(
            expand_env_placeholders("${PREEN_DEFINITELY_UNSET_VAR:-fallback-val}"),
            "fallback-val"
        );
        assert_eq!(
            expand_env_placeholders(
                "x-${env:PREEN_DEFINITELY_UNSET_VAR}-{env:PREEN_DEFINITELY_UNSET_VAR}-y"
            ),
            "x---y"
        );
    }
}
