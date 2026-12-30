//! Unified local Skill repository: lenient 3-tier `SKILL.md` YAML frontmatter parsing,
//! multi-file package inspection (`scripts/`, `references/`, `assets/`), deterministic SHA-256
//! content hashing, local/Git import, and scaffold creation.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    core::model::{SkillEntry, SkillInspection, SkillSource, SkillSourceDirConfig},
    platform::{
        PreenPaths, atomic_write_str, copy_dir_recursive, copy_dir_recursive_bounded, expand_tilde,
        is_link_or_junction, remove_entry_no_follow, symlink_points_to, validate_safe_slug,
    },
};

/// Standard Agent Skills (`agentskills.io`) optional frontmatter fields and common client
/// extensions parsed leniently from `SKILL.md`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillFrontmatterMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_model_invocation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_invocable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
}

/// Categorized ancillary files inside a multi-file Skill directory.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillPackageFiles {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_files: Vec<String>,
    pub total_files: usize,
    pub total_bytes: u64,
}

impl SkillPackageFiles {
    /// Returns a flat sorted list of all ancillary files (excluding `SKILL.md`) for
    /// backward-compatible display.
    pub fn all_ancillary_files(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.total_files);
        out.extend(self.scripts.iter().cloned());
        out.extend(self.references.iter().cloned());
        out.extend(self.assets.iter().cloned());
        out.extend(self.other_files.iter().cloned());
        out.sort();
        out
    }
}

/// Result of parsing `SKILL.md` with 3-tier lenient frontmatter handling.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ParsedSkillDoc {
    pub name: Option<String>,
    pub description: Option<String>,
    /// Single-line whitespace-collapsed summary suitable for compact list rows.
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub body: String,
    pub meta: SkillFrontmatterMeta,
    pub parse_warnings: Vec<String>,
    pub has_frontmatter: bool,
}

/// Full runtime-inspected Skill view combining the core `SkillInspection` fields with
/// structured Agent Skills metadata, categorized package files, warnings, and content hash.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DetailedSkillInspection {
    #[serde(flatten)]
    pub inspection: SkillInspection,
    pub universal: bool,
    pub meta: SkillFrontmatterMeta,
    pub package_files: SkillPackageFiles,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parse_warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_md_filename: Option<String>,
}

/// Discovered skill directory inside a local folder or Git checkout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredRepoSkill {
    pub id: String,
    pub rel_path: String,
    pub dir: PathBuf,
    pub parsed: ParsedSkillDoc,
}

const IGNORED_WALK_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".system",
    ".omp-managed",
    ".teamai-preapproved",
];

const IGNORED_FILES: &[&str] = &[".DS_Store", "Thumbs.db"];

/// Finds `SKILL.md` inside `dir`, preferring exact canonical `SKILL.md` and falling back
/// case-insensitively (e.g. `skill.md`) on case-sensitive filesystems.
/// Returns `(file_path, is_non_canonical_case)`.
pub fn find_skill_markdown_file(dir: &Path) -> Option<(PathBuf, bool)> {
    let canonical = dir.join("SKILL.md");
    if canonical.is_file() {
        return Some((canonical, false));
    }
    let lower = dir.join("skill.md");
    if lower.is_file() {
        return Some((lower, true));
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.eq_ignore_ascii_case("SKILL.md") {
            let path = entry.path();
            if path.is_file() {
                return Some((path, name_str != "SKILL.md"));
            }
        }
    }
    None
}

/// Parses `SKILL.md` using a 3-tier lenient pipeline:
/// 1. Line-anchored (`col 0`) `---` ... (`---` | `...`) extraction (UTF-8 BOM & CRLF safe).
/// 2. Lenient `serde_yaml::Value::Mapping` reader supporting all Agent Skills spec fields
///    (`name`, `description`, `license`, `compatibility`, `metadata`, `allowed-tools`, `tags`,
///    plus client extensions) without failing all-or-nothing on non-standard types.
/// 3. Tolerant line-based YAML recovery on syntax errors (never leaking `---` into `body` or
///    `description`) and clean fallback when frontmatter is absent.
pub fn parse_skill_markdown(raw: &str) -> ParsedSkillDoc {
    let normalized = raw
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut doc = ParsedSkillDoc::default();

    match split_frontmatter(&normalized) {
        FrontmatterSplit::Found { yaml, body } => {
            doc.has_frontmatter = true;
            doc.body = body;
            parse_yaml_block_lenient(&yaml, &mut doc);
        }
        FrontmatterSplit::Unterminated { body } => {
            doc.has_frontmatter = false;
            doc.parse_warnings
                .push("检测到未闭合的 YAML frontmatter 分隔符（已降级按正文解析）".to_string());
            doc.body = body;
        }
        FrontmatterSplit::Absent { body } => {
            doc.has_frontmatter = false;
            doc.parse_warnings
                .push("缺少 YAML frontmatter（已自动从正文推导简介）".to_string());
            doc.body = body;
        }
    }

    if doc.description.is_none() {
        doc.description = extract_fallback_description(&doc.body);
    }
    doc.summary = doc
        .description
        .as_deref()
        .map(collapse_single_line)
        .filter(|s| !s.is_empty());

    doc
}

enum FrontmatterSplit {
    Found { yaml: String, body: String },
    Unterminated { body: String },
    Absent { body: String },
}

fn split_frontmatter(normalized: &str) -> FrontmatterSplit {
    let lines: Vec<&str> = normalized.split('\n').collect();
    let Some(&first) = lines.first() else {
        return FrontmatterSplit::Absent {
            body: String::new(),
        };
    };

    if !is_col0_opening_fence(first) {
        return FrontmatterSplit::Absent {
            body: normalized.trim().to_string(),
        };
    }

    for (idx, &line) in lines.iter().enumerate().skip(1) {
        if is_col0_closing_fence(line) {
            let yaml = lines[1..idx].join("\n");
            let body = lines[idx + 1..].join("\n").trim().to_string();
            return FrontmatterSplit::Found { yaml, body };
        }
    }

    // Unterminated opening `---`: strip the lone opener so `---` never becomes fallback description
    let body = lines[1..].join("\n").trim().to_string();
    FrontmatterSplit::Unterminated { body }
}

fn is_col0_opening_fence(line: &str) -> bool {
    !line.starts_with([' ', '\t']) && line.trim_end() == "---"
}

fn is_col0_closing_fence(line: &str) -> bool {
    !line.starts_with([' ', '\t']) && matches!(line.trim_end(), "---" | "...")
}

fn parse_yaml_block_lenient(yaml_block: &str, doc: &mut ParsedSkillDoc) {
    if yaml_block.trim().is_empty() {
        return;
    }

    match serde_yaml::from_str::<serde_yaml::Value>(yaml_block) {
        Ok(serde_yaml::Value::Mapping(map)) => {
            populate_from_yaml_mapping(&map, doc);
        }
        Ok(serde_yaml::Value::Null) => {}
        Ok(_) => {
            doc.parse_warnings
                .push("YAML frontmatter 根节点不是键值映射（已尝试容错提取）".to_string());
            recover_malformed_frontmatter(yaml_block, doc);
        }
        Err(err) => {
            let first_line = err.to_string();
            let concise = first_line.lines().next().unwrap_or("语法异常");
            doc.parse_warnings
                .push(format!("YAML frontmatter 已降级容错解析：{concise}"));
            recover_malformed_frontmatter(yaml_block, doc);
        }
    }
}

fn populate_from_yaml_mapping(map: &serde_yaml::Mapping, doc: &mut ParsedSkillDoc) {
    for (raw_key, val) in map {
        let Some(key_str) = yaml_scalar_to_string(raw_key) else {
            continue;
        };
        let key = key_str.trim();
        let lower = key.to_ascii_lowercase();
        match lower.as_str() {
            "name" => {
                doc.name = yaml_value_to_trimmed_string(val);
            }
            "description" => {
                doc.description = yaml_value_to_trimmed_string(val);
            }
            "tags" | "keywords" => {
                for tag in parse_string_list_yaml(val) {
                    push_unique(&mut doc.tags, tag);
                }
            }
            "license" => {
                doc.meta.license = yaml_value_to_trimmed_string(val);
            }
            "compatibility" => {
                doc.meta.compatibility = yaml_value_to_trimmed_string(val);
            }
            "allowed-tools" | "allowed_tools" => {
                for tool in parse_allowed_tools_yaml(val) {
                    push_unique(&mut doc.meta.allowed_tools, tool);
                }
            }
            "metadata" => {
                if let serde_yaml::Value::Mapping(meta_map) = val {
                    for (mk, mv) in meta_map {
                        if let Some(k) = yaml_scalar_to_string(mk)
                            && let Some(v) = yaml_value_to_compact_string(mv)
                        {
                            let k_trim = k.trim().to_string();
                            if !k_trim.is_empty() {
                                if k_trim.eq_ignore_ascii_case("author")
                                    && doc.meta.author.is_none()
                                {
                                    doc.meta.author = Some(v.clone());
                                }
                                if k_trim.eq_ignore_ascii_case("version")
                                    && doc.meta.version.is_none()
                                {
                                    doc.meta.version = Some(v.clone());
                                }
                                doc.meta.metadata.insert(k_trim, v);
                            }
                        }
                    }
                } else if let Some(v) = yaml_value_to_compact_string(val) {
                    doc.meta.metadata.insert("value".to_string(), v);
                }
            }
            "author" => {
                doc.meta.author = yaml_value_to_trimmed_string(val);
            }
            "version" => {
                doc.meta.version = yaml_value_to_trimmed_string(val);
            }
            "disable-model-invocation" | "disable_model_invocation" => {
                doc.meta.disable_model_invocation = yaml_value_to_bool(val);
            }
            "user-invocable" | "user_invocable" => {
                doc.meta.user_invocable = yaml_value_to_bool(val);
            }
            "argument-hint" | "argument_hint" => {
                doc.meta.argument_hint = yaml_value_to_trimmed_string(val);
            }
            "model" => {
                doc.meta.model = yaml_value_to_trimmed_string(val);
            }
            "context" => {
                doc.meta.context = yaml_value_to_trimmed_string(val);
            }
            "agent" => {
                doc.meta.agent = yaml_value_to_trimmed_string(val);
            }
            _ => {
                if let Some(v) = yaml_value_to_compact_string(val) {
                    doc.meta.extra.insert(key.to_string(), v);
                }
            }
        }
    }
}

fn recover_malformed_frontmatter(yaml_block: &str, doc: &mut ParsedSkillDoc) {
    let lines: Vec<&str> = yaml_block.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        // Only treat col-0 entries as top-level keys
        if line.starts_with([' ', '\t']) {
            i += 1;
            continue;
        }
        let Some((raw_key, raw_rest)) = line.split_once(':') else {
            i += 1;
            continue;
        };
        let key = raw_key.trim();
        if key.is_empty() {
            i += 1;
            continue;
        }
        let rest = raw_rest.trim();

        // Collect following indented continuation lines
        let mut cont_lines: Vec<&str> = Vec::new();
        let mut j = i + 1;
        while j < lines.len() {
            let next = lines[j];
            if next.trim().is_empty() {
                cont_lines.push("");
                j += 1;
            } else if next.starts_with([' ', '\t']) {
                cont_lines.push(next);
                j += 1;
            } else {
                break;
            }
        }
        while cont_lines.last().is_some_and(|l| l.is_empty()) {
            cont_lines.pop();
        }
        i = j;

        let lower = key.to_ascii_lowercase();
        if lower == "metadata" {
            for cl in cont_lines {
                let ct = cl.trim();
                if let Some((mk, mv)) = ct.split_once(':') {
                    let mk = mk.trim().to_string();
                    let mv = unquote_yaml_scalar(mv.trim());
                    if !mk.is_empty() && !mv.is_empty() {
                        if mk.eq_ignore_ascii_case("author") && doc.meta.author.is_none() {
                            doc.meta.author = Some(mv.clone());
                        }
                        if mk.eq_ignore_ascii_case("version") && doc.meta.version.is_none() {
                            doc.meta.version = Some(mv.clone());
                        }
                        doc.meta.metadata.insert(mk, mv);
                    }
                }
            }
            continue;
        }

        // Handle YAML list continuations (`- item`) for tags / allowed-tools
        if matches!(
            lower.as_str(),
            "tags" | "keywords" | "allowed-tools" | "allowed_tools"
        ) && rest.is_empty()
            && !cont_lines.is_empty()
        {
            for cl in cont_lines {
                let item = cl
                    .trim()
                    .strip_prefix('-')
                    .map(|s| unquote_yaml_scalar(s.trim()))
                    .unwrap_or_default();
                if !item.is_empty() {
                    if matches!(lower.as_str(), "tags" | "keywords") {
                        push_unique(&mut doc.tags, item);
                    } else {
                        push_unique(&mut doc.meta.allowed_tools, item);
                    }
                }
            }
            continue;
        }

        let value = assemble_recovered_scalar(rest, &cont_lines);
        if value.is_empty() {
            continue;
        }

        match lower.as_str() {
            "name" => doc.name = Some(value),
            "description" => doc.description = Some(value),
            "tags" | "keywords" => {
                let cleaned = value.trim_matches(|c| matches!(c, '[' | ']'));
                for part in cleaned.split(',') {
                    let t = unquote_yaml_scalar(part.trim());
                    if !t.is_empty() {
                        push_unique(&mut doc.tags, t);
                    }
                }
            }
            "license" => doc.meta.license = Some(value),
            "compatibility" => doc.meta.compatibility = Some(value),
            "allowed-tools" | "allowed_tools" => {
                let cleaned = value.trim_matches(|c| matches!(c, '[' | ']'));
                for tool in parse_allowed_tools_str(cleaned) {
                    push_unique(&mut doc.meta.allowed_tools, tool);
                }
            }
            "author" => doc.meta.author = Some(value),
            "version" => doc.meta.version = Some(value),
            "disable-model-invocation" | "disable_model_invocation" => {
                doc.meta.disable_model_invocation = parse_bool_str(&value);
            }
            "user-invocable" | "user_invocable" => {
                doc.meta.user_invocable = parse_bool_str(&value);
            }
            "argument-hint" | "argument_hint" => doc.meta.argument_hint = Some(value),
            "model" => doc.meta.model = Some(value),
            "context" => doc.meta.context = Some(value),
            "agent" => doc.meta.agent = Some(value),
            _ => {
                doc.meta.extra.insert(key.to_string(), value);
            }
        }
    }
}

fn assemble_recovered_scalar(rest: &str, cont_lines: &[&str]) -> String {
    let is_folded = matches!(rest, ">" | ">-" | ">+");
    let is_literal = matches!(rest, "|" | "|-" | "|+");
    if is_folded || is_literal {
        let dedented: Vec<&str> = cont_lines.iter().map(|l| l.trim()).collect();
        return if is_folded {
            let mut paragraphs = Vec::new();
            let mut cur = Vec::new();
            for line in dedented {
                if line.is_empty() {
                    if !cur.is_empty() {
                        paragraphs.push(cur.join(" "));
                        cur.clear();
                    }
                } else {
                    cur.push(line);
                }
            }
            if !cur.is_empty() {
                paragraphs.push(cur.join(" "));
            }
            paragraphs.join("\n\n").trim().to_string()
        } else {
            dedented.join("\n").trim().to_string()
        };
    }

    if cont_lines.is_empty() {
        return unquote_yaml_scalar(rest);
    }

    let mut parts = Vec::new();
    let head = unquote_yaml_scalar(rest);
    if !head.is_empty() {
        parts.push(head);
    }
    for line in cont_lines {
        let t = line.trim();
        if !t.is_empty() {
            parts.push(t.to_string());
        }
    }
    parts.join(" ")
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        let inner = &trimmed[1..trimmed.len() - 1];
        if trimmed.starts_with('"') {
            return inner
                .replace("\\\"", "\"")
                .replace("\\\\", "\\")
                .replace("\\n", "\n")
                .trim()
                .to_string();
        }
        return inner.replace("''", "'").trim().to_string();
    }
    trimmed.to_string()
}

fn yaml_scalar_to_string(val: &serde_yaml::Value) -> Option<String> {
    match val {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn yaml_value_to_trimmed_string(val: &serde_yaml::Value) -> Option<String> {
    yaml_scalar_to_string(val)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn yaml_value_to_compact_string(val: &serde_yaml::Value) -> Option<String> {
    if let Some(s) = yaml_value_to_trimmed_string(val) {
        return Some(s);
    }
    if val.is_null() {
        return None;
    }
    serde_json::to_string(val)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn yaml_value_to_bool(val: &serde_yaml::Value) -> Option<bool> {
    match val {
        serde_yaml::Value::Bool(b) => Some(*b),
        serde_yaml::Value::String(s) => parse_bool_str(s),
        _ => None,
    }
}

fn parse_bool_str(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn parse_string_list_yaml(val: &serde_yaml::Value) -> Vec<String> {
    match val {
        serde_yaml::Value::Sequence(seq) => seq
            .iter()
            .filter_map(yaml_value_to_trimmed_string)
            .collect(),
        serde_yaml::Value::String(s) => s
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_allowed_tools_yaml(val: &serde_yaml::Value) -> Vec<String> {
    match val {
        serde_yaml::Value::Sequence(seq) => seq
            .iter()
            .filter_map(yaml_value_to_trimmed_string)
            .collect(),
        serde_yaml::Value::String(s) => parse_allowed_tools_str(s),
        _ => Vec::new(),
    }
}

/// Splits an `allowed-tools` string into individual tool specifiers while keeping
/// parenthesized argument patterns intact (e.g. `Bash(teamai skill:*), Read` or
/// `Bash(git status:*) Read Write`).
pub fn parse_allowed_tools_str(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut depth = 0usize;
    let mut has_top_level_comma = false;
    for ch in trimmed.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                has_top_level_comma = true;
                break;
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    let mut buf = String::new();
    depth = 0;

    for ch in trimmed.chars() {
        match ch {
            '(' => {
                depth += 1;
                buf.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                buf.push(ch);
            }
            ',' if has_top_level_comma && depth == 0 => {
                let item = unquote_yaml_scalar(&buf);
                if !item.is_empty() {
                    out.push(item);
                }
                buf.clear();
            }
            c if !has_top_level_comma && c.is_whitespace() && depth == 0 => {
                let item = unquote_yaml_scalar(&buf);
                if !item.is_empty() {
                    out.push(item);
                }
                buf.clear();
            }
            _ => buf.push(ch),
        }
    }
    let tail = unquote_yaml_scalar(&buf);
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn extract_fallback_description(body: &str) -> Option<String> {
    let mut in_code_fence = false;
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence || line.is_empty() || line.starts_with('#') {
            continue;
        }
        if is_markdown_rule(line) {
            continue;
        }
        return Some(line.chars().take(160).collect());
    }
    None
}

fn is_markdown_rule(line: &str) -> bool {
    let stripped: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    stripped.len() >= 3
        && (stripped.chars().all(|c| c == '-')
            || stripped.chars().all(|c| c == '*')
            || stripped.chars().all(|c| c == '_'))
}

pub fn collapse_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.contains(&item) {
        list.push(item);
    }
}

/// Validates that `dir` contains a non-empty `SKILL.md` (or case-insensitive `skill.md` fallback)
/// and returns its parsed metadata.
pub fn validate_skill_dir(dir: &Path) -> Result<ParsedSkillDoc> {
    let Some((skill_md, non_canonical_case)) = find_skill_markdown_file(dir) else {
        bail!("目录中未找到 SKILL.md：{}", dir.display());
    };
    let raw = fs::read_to_string(&skill_md)
        .with_context(|| format!("读取 SKILL.md 失败：{}", skill_md.display()))?;
    if raw.trim().is_empty() {
        bail!("SKILL.md 内容为空：{}", skill_md.display());
    }
    let mut parsed = parse_skill_markdown(&raw);
    if non_canonical_case {
        let fname = skill_md
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skill.md");
        parsed.parse_warnings.push(format!(
            "检测到非标准文件名 `{fname}`，建议使用大写 `SKILL.md`"
        ));
    }
    Ok(parsed)
}

/// Computes a deterministic SHA-256 digest over all files inside a Skill directory (sorted by
/// normalized relative path), guarding against symlink cycles and ignoring VCS/OS junk.
pub fn compute_skill_content_hash(dir: &Path) -> Result<String> {
    if !dir.is_dir() {
        bail!("技能目录不存在：{}", dir.display());
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut visited = HashSet::new();
    if let Ok(canon) = fs::canonicalize(dir) {
        visited.insert(canon);
    }
    collect_hash_files(dir, dir, &mut visited, &mut files, 0)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut chunk = [0u8; 8192];
    for (rel, path) in files {
        let mut file = fs::File::open(&path)
            .with_context(|| format!("计算技能哈希时打开文件失败：{}", path.display()))?;
        let file_len = file
            .metadata()
            .with_context(|| format!("读取文件大小失败：{}", path.display()))?
            .len();
        hasher.update(b"F\0");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(file_len.to_le_bytes());
        hasher.update(b"\0");
        loop {
            let n = file
                .read(&mut chunk)
                .with_context(|| format!("计算技能哈希时读取文件失败：{}", path.display()))?;
            if n == 0 {
                break;
            }
            hasher.update(&chunk[..n]);
        }
        hasher.update(b"\n");
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

fn collect_hash_files(
    root: &Path,
    current: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
    depth: usize,
) -> Result<()> {
    if depth > 8 || out.len() >= 1000 {
        return Ok(());
    }
    let Ok(entries) = fs::read_dir(current) else {
        return Ok(());
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if out.len() >= 1000 {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if IGNORED_FILES.contains(&name) || IGNORED_WALK_DIRS.contains(&name) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            // Skip broken symlinks when hashing rather than aborting scan
            continue;
        };
        if meta.is_dir() {
            if let Ok(canon) = fs::canonicalize(&path)
                && !visited.insert(canon)
            {
                continue;
            }
            collect_hash_files(root, &path, visited, out, depth + 1)?;
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            out.push((rel_str, path));
        }
    }
    Ok(())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Imports an existing local directory containing `SKILL.md` into Preen's unified `skills/<id>` store.
pub fn import_local_skill_dir(
    paths: &PreenPaths,
    source_dir: &Path,
    explicit_id: Option<&str>,
    extra_tags: Vec<String>,
) -> Result<(String, SkillEntry)> {
    let parsed = validate_skill_dir(source_dir)?;

    let derived_id = explicit_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            parsed
                .name
                .as_deref()
                .map(slugify_skill_id)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            source_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(slugify_skill_id)
                .filter(|s| !s.is_empty())
        })
        .context("无法从目录名称或 SKILL.md 推导合法的技能 ID，请显式指定 ID")?;

    validate_safe_slug(&derived_id)?;
    fs::create_dir_all(paths.skills_store_dir()).with_context(|| {
        format!(
            "创建技能仓库目录失败：{}",
            paths.skills_store_dir().display()
        )
    })?;
    let dest_dir = paths.skills_store_dir().join(&derived_id);

    let dest_is_link = fs::symlink_metadata(&dest_dir).is_ok_and(|m| is_link_or_junction(&m));
    let same_canonical = !dest_is_link
        && fs::canonicalize(source_dir)
            .ok()
            .zip(fs::canonicalize(&dest_dir).ok())
            .is_some_and(|(a, b)| a == b);

    if !same_canonical {
        let tmp_dest = paths
            .skills_store_dir()
            .join(format!(".import-{derived_id}-{}.tmp", std::process::id()));
        if fs::symlink_metadata(&tmp_dest).is_ok() {
            let _ = remove_entry_no_follow(&tmp_dest);
        }
        copy_dir_recursive(source_dir, &tmp_dest)?;
        if fs::symlink_metadata(&dest_dir).is_ok() {
            remove_entry_no_follow(&dest_dir)
                .with_context(|| format!("替换旧技能目录失败：{}", dest_dir.display()))?;
        }
        fs::rename(&tmp_dest, &dest_dir)
            .with_context(|| format!("入库技能目录失败：{}", dest_dir.display()))?;
    }

    let mut tags = parsed.tags;
    for tag in extra_tags {
        let clean = tag.trim().to_string();
        if !clean.is_empty() && !tags.contains(&clean) {
            tags.push(clean);
        }
    }

    let entry = SkillEntry {
        source: SkillSource::Local {
            path: format!("skills/{derived_id}"),
        },
        agents: BTreeSet::new(),
        universal: false,
        tags,
        description: parsed.summary.or(parsed.description),
    };
    Ok((derived_id, entry))
}

#[derive(Serialize)]
struct NewSkillFrontmatter<'a> {
    name: &'a str,
    description: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: &'a Vec<String>,
}

/// Creates a brand-new Skill in `skills/<id>/SKILL.md` with YAML-serialized frontmatter.
pub fn create_new_skill(
    paths: &PreenPaths,
    id: &str,
    description: &str,
    instructions_body: &str,
    tags: Vec<String>,
) -> Result<(String, SkillEntry)> {
    fs::create_dir_all(paths.skills_store_dir()).with_context(|| {
        format!(
            "创建技能仓库目录失败：{}",
            paths.skills_store_dir().display()
        )
    })?;
    let clean_id = validate_safe_slug(id)?.to_string();
    let dest_dir = paths.skills_store_dir().join(&clean_id);
    if dest_dir.exists() {
        bail!("技能 `{clean_id}` 已存在");
    }
    fs::create_dir_all(&dest_dir)
        .with_context(|| format!("创建技能目录失败：{}", dest_dir.display()))?;

    let clean_desc = if description.trim().is_empty() {
        format!("{clean_id} 本地技能说明")
    } else {
        collapse_single_line(description)
    };
    let clean_body = if instructions_body.trim().is_empty() {
        format!("# {clean_id}\n\n在此编写技能执行步骤与约束。")
    } else {
        instructions_body.trim().to_string()
    };
    let mut clean_tags = Vec::new();
    for t in tags {
        let clean = t.trim().to_string();
        if !clean.is_empty() && !clean_tags.contains(&clean) {
            clean_tags.push(clean);
        }
    }

    let fm = NewSkillFrontmatter {
        name: &clean_id,
        description: &clean_desc,
        tags: &clean_tags,
    };
    let yaml_rendered = serde_yaml::to_string(&fm).context("序列化 SKILL.md frontmatter 失败")?;
    let yaml_body = yaml_rendered
        .strip_prefix("---\n")
        .unwrap_or(&yaml_rendered)
        .trim_end_matches('\n');
    let md = format!("---\n{yaml_body}\n---\n\n{clean_body}\n");
    atomic_write_str(&dest_dir.join("SKILL.md"), &md)?;

    let entry = SkillEntry {
        source: SkillSource::Local {
            path: format!("skills/{clean_id}"),
        },
        agents: BTreeSet::new(),
        universal: false,
        tags: clean_tags,
        description: Some(clean_desc),
    };
    Ok((clean_id, entry))
}

/// Canonical identifier for the official built-in Preen CLI management Skill (`~/.agents/skills/preen`).
pub const BUILTIN_PREEN_SKILL_ID: &str = "preen";

/// Embedded authoritative `SKILL.md` and progressive-disclosure references for the official Preen Skill.
pub const BUILTIN_PREEN_SKILL_MD: &str = include_str!("../../skills/preen/SKILL.md");
pub const BUILTIN_PREEN_REF_WORKFLOWS_MD: &str =
    include_str!("../../skills/preen/references/workflows-dag.md");
pub const BUILTIN_PREEN_REF_ROUTING_MD: &str =
    include_str!("../../skills/preen/references/routing-and-quota.md");
pub const BUILTIN_PREEN_REF_AGENTS_MD: &str =
    include_str!("../../skills/preen/references/agent-lifecycle.md");

/// Writes or updates the official built-in `preen` Skill inside `~/.agents/skills/preen/`
/// (including progressive-disclosure `references/*.md`) and returns its parsed `SkillEntry`
/// ready for registration in `PreenConfig`.
pub fn materialize_builtin_preen_skill(paths: &PreenPaths) -> Result<(PathBuf, SkillEntry)> {
    fs::create_dir_all(paths.skills_store_dir()).with_context(|| {
        format!(
            "创建技能仓库目录失败：{}",
            paths.skills_store_dir().display()
        )
    })?;
    let dest_dir = paths.skills_store_dir().join(BUILTIN_PREEN_SKILL_ID);
    if fs::symlink_metadata(&dest_dir).is_ok_and(|m| is_link_or_junction(&m)) {
        remove_entry_no_follow(&dest_dir)
            .with_context(|| format!("清理旧软链失败：{}", dest_dir.display()))?;
    }
    let refs_dir = dest_dir.join("references");
    fs::create_dir_all(&refs_dir)
        .with_context(|| format!("创建内置技能参考目录失败：{}", refs_dir.display()))?;
    let md_path = dest_dir.join("SKILL.md");
    atomic_write_str(&md_path, BUILTIN_PREEN_SKILL_MD)?;
    atomic_write_str(
        &refs_dir.join("workflows-dag.md"),
        BUILTIN_PREEN_REF_WORKFLOWS_MD,
    )?;
    atomic_write_str(
        &refs_dir.join("routing-and-quota.md"),
        BUILTIN_PREEN_REF_ROUTING_MD,
    )?;
    atomic_write_str(
        &refs_dir.join("agent-lifecycle.md"),
        BUILTIN_PREEN_REF_AGENTS_MD,
    )?;

    let parsed = parse_skill_markdown(BUILTIN_PREEN_SKILL_MD);
    let entry = SkillEntry {
        source: SkillSource::Local {
            path: format!("skills/{BUILTIN_PREEN_SKILL_ID}"),
        },
        agents: BTreeSet::new(),
        universal: true,
        tags: parsed.tags,
        description: parsed.summary.or(parsed.description),
    };
    Ok((md_path, entry))
}

/// Parsed Git repository coordinates for pulling a remote Skill.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitSkillSpec {
    pub repo: String,
    pub subpath: Option<String>,
    pub git_ref: Option<String>,
}

fn sanitize_relative_subpath(raw: &str) -> Result<Option<String>> {
    let trimmed = raw
        .trim()
        .trim_matches('/')
        .strip_suffix("/SKILL.md")
        .or_else(|| raw.trim().trim_matches('/').strip_suffix("SKILL.md"))
        .or_else(|| raw.trim().trim_matches('/').strip_suffix("/skill.md"))
        .or_else(|| raw.trim().trim_matches('/').strip_suffix("skill.md"))
        .unwrap_or_else(|| raw.trim().trim_matches('/'))
        .trim_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = Path::new(trimmed);
    if path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("Git 子目录路径包含非法越界片段：{raw}");
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_git_repo_url(repo: &str) -> Result<()> {
    let trimmed = repo.trim();
    if trimmed.is_empty() {
        bail!("请输入有效的 Git 仓库地址或 GitHub URL");
    }
    if trimmed.starts_with('-') {
        bail!("Git 仓库地址不能以 `-` 开头：{trimmed}");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("Git 仓库地址包含非法控制字符");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ext::") || lower.contains("::ext::") {
        bail!("出于安全限制，拒绝使用 `ext::` Git 外部命令协议：{trimmed}");
    }
    let allowed_scheme = lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("ssh://")
        || lower.starts_with("git://")
        || lower.starts_with("file://")
        || trimmed.starts_with("git@")
        || Path::new(trimmed).exists();
    if !allowed_scheme {
        bail!(
            "不支持或不存在的 Git 仓库地址 `{trimmed}`（仅支持 https://, http://, ssh://, git@, file:// 或已存在的本地仓库路径）"
        );
    }
    Ok(())
}

fn validate_git_ref(raw_ref: &str) -> Result<String> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() {
        bail!("Git 分支或标签名不能为空");
    }
    if trimmed.starts_with('-') {
        bail!("Git 分支或标签名不能以 `-` 开头：{trimmed}");
    }
    if trimmed.contains("..")
        || trimmed.ends_with(".lock")
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        bail!("非法的 Git 分支或标签名：{trimmed}");
    }
    Ok(trimmed.to_owned())
}

/// Parses a Git clone URL, GitHub web URL (`https://github.com/owner/repo/tree/main/skills/foo`),
/// or `owner/repo` shorthand into structured `(repo, subpath, git_ref)` coordinates.
pub fn parse_git_skill_spec(
    raw_url: &str,
    explicit_subpath: Option<&str>,
    explicit_ref: Option<&str>,
) -> Result<GitSkillSpec> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        bail!("请输入有效的 Git 仓库地址或 GitHub URL");
    }
    if trimmed.starts_with('-') {
        bail!("Git 仓库地址不能以 `-` 开头：{trimmed}");
    }

    let mut derived_repo = trimmed.to_string();
    let mut derived_subpath: Option<String> = None;
    let mut derived_ref: Option<String> = None;

    if let Some(gh_rest) = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
    {
        let clean = gh_rest.trim_end_matches('/');
        let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() < 2 {
            bail!("GitHub URL 缺少 `owner/repo` 段：{trimmed}");
        }
        let owner = parts[0];
        let repo_name = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
        derived_repo = format!("https://github.com/{owner}/{repo_name}.git");

        if parts.len() >= 4 && matches!(parts[2], "tree" | "blob") {
            derived_ref = Some(parts[3].to_string());
            if parts.len() > 4 {
                derived_subpath = sanitize_relative_subpath(&parts[4..].join("/"))?;
            }
        } else if parts.len() > 2 {
            derived_subpath = sanitize_relative_subpath(&parts[2..].join("/"))?;
        }
    } else if !trimmed.contains("://")
        && !trimmed.starts_with("git@")
        && !Path::new(trimmed).exists()
        && trimmed.matches('/').count() >= 1
    {
        // Support `owner/repo` or `owner/repo/subpath` shorthand for GitHub
        let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2
            && parts[0]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            let owner = parts[0];
            let repo_name = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
            derived_repo = format!("https://github.com/{owner}/{repo_name}.git");
            if parts.len() > 2 {
                derived_subpath = sanitize_relative_subpath(&parts[2..].join("/"))?;
            }
        }
    }

    let final_subpath = match explicit_subpath.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sub) => sanitize_relative_subpath(sub)?,
        None => derived_subpath,
    };
    let final_ref = match explicit_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(derived_ref)
    {
        Some(r) => Some(validate_git_ref(&r)?),
        None => None,
    };
    validate_git_repo_url(&derived_repo)?;

    Ok(GitSkillSpec {
        repo: derived_repo,
        subpath: final_subpath,
        git_ref: final_ref,
    })
}

const GIT_CLONE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

fn clone_git_repo_shallow(
    repo: &str,
    git_ref: Option<&str>,
) -> Result<(tempfile::TempDir, String)> {
    validate_git_repo_url(repo)?;
    let validated_ref = match git_ref.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => Some(validate_git_ref(r)?),
        None => None,
    };

    let stage = tempfile::Builder::new()
        .prefix("preen-git-skill-")
        .tempdir()
        .context("创建 Git 临时工作目录失败")?;
    let checkout_dir = stage.path().join("repo");

    let mut cmd = Command::new("git");
    crate::platform::configure_hidden_process(&mut cmd);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("clone")
        .arg("--depth")
        .arg("1");
    if let Some(ref branch_or_tag) = validated_ref {
        cmd.arg("--branch").arg(branch_or_tag);
    }
    cmd.arg("--").arg(repo).arg(&checkout_dir);
    let output = crate::platform::run_command_with_timeout(
        cmd,
        GIT_CLONE_TIMEOUT,
        &format!("git clone `{repo}`"),
    )
    .context("无法调用本机 `git` 命令或拉取超时，请确认已安装 Git 且网络可达")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "拉取 Git 仓库 `{repo}` 失败：{}",
            stderr.trim().lines().last().unwrap_or("git clone 退出异常")
        );
    }

    let mut rev_cmd = Command::new("git");
    crate::platform::configure_hidden_process(&mut rev_cmd);
    rev_cmd
        .arg("-C")
        .arg(&checkout_dir)
        .arg("rev-parse")
        .arg("--short=12")
        .arg("HEAD");
    let rev_out = crate::platform::run_command_with_timeout(
        rev_cmd,
        std::time::Duration::from_secs(10),
        "git rev-parse HEAD",
    )
    .context("读取 Git HEAD 提交哈希失败")?;
    let commit = if rev_out.status.success() {
        String::from_utf8_lossy(&rev_out.stdout).trim().to_string()
    } else {
        String::new()
    };

    Ok((stage, commit))
}

/// Lists all Skill directories inside `root` up to `max_depth` (clamped `1..=5`), recognizing
/// standard monorepo layouts (`skills/`, `.agents/skills/`, `.claude/skills/`, categorized packs)
/// while guarding against symlink cycles and stopping descent once a directory contains `SKILL.md`.
pub fn list_skills_in_dir(root: &Path, max_depth: usize) -> Vec<DiscoveredRepoSkill> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    if let Ok(canon) = fs::canonicalize(root) {
        visited.insert(canon);
    }
    let bound = max_depth.clamp(1, 5);
    list_skills_recursive(root, root, bound, 0, &mut visited, &mut out);
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

fn list_skills_recursive(
    root: &Path,
    current: &Path,
    max_depth: usize,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<DiscoveredRepoSkill>,
) {
    if out.len() >= 200 {
        return;
    }

    if let Ok(parsed) = validate_skill_dir(current) {
        let rel_path = current
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let id = parsed
            .name
            .as_deref()
            .map(slugify_skill_id)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                current
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(slugify_skill_id)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "skill".to_string());
        out.push(DiscoveredRepoSkill {
            id,
            rel_path,
            dir: current.to_path_buf(),
            parsed,
        });
        return;
    }

    if depth >= max_depth {
        return;
    }

    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();

    for path in children {
        if out.len() >= 200 {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if IGNORED_WALK_DIRS.contains(&name) {
            continue;
        }
        // Allow well-known agent skill dot-containers inside monorepo roots
        let is_allowed_dot_container = depth == 0
            && matches!(
                name,
                ".agents"
                    | ".agent"
                    | ".claude"
                    | ".codex"
                    | ".gemini"
                    | ".cursor"
                    | ".windsurf"
                    | ".opencode"
                    | ".cline"
                    | ".roo"
                    | ".github"
                    | ".trae"
                    | ".kiro"
                    | ".kimi-code"
                    | ".goose"
            );
        if name.starts_with('.') && !is_allowed_dot_container {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        if let Ok(canon) = fs::canonicalize(&path)
            && !visited.insert(canon)
        {
            continue;
        }
        list_skills_recursive(root, &path, max_depth, depth + 1, visited, out);
    }
}

fn ensure_within_checkout_root(checkout_dir: &Path, candidate: &Path) -> Result<()> {
    let canon_root = fs::canonicalize(checkout_dir)
        .with_context(|| format!("解析 Git 检出根目录失败：{}", checkout_dir.display()))?;
    let canon_cand = fs::canonicalize(candidate)
        .with_context(|| format!("解析技能目录失败：{}", candidate.display()))?;
    if !canon_cand.starts_with(&canon_root) {
        bail!(
            "安全拦截：技能目录越出 Git 仓库检出边界（{} -> {}）",
            candidate.display(),
            canon_cand.display()
        );
    }
    if let Some((md, _)) = find_skill_markdown_file(candidate) {
        let canon_md = fs::canonicalize(&md)
            .with_context(|| format!("解析 SKILL.md 路径失败：{}", md.display()))?;
        if !canon_md.starts_with(&canon_root) {
            bail!(
                "安全拦截：SKILL.md 符号链接越出 Git 仓库检出边界（{} -> {}）",
                md.display(),
                canon_md.display()
            );
        }
    }
    Ok(())
}

fn locate_skill_dir_in_checkout(
    checkout_dir: &Path,
    subpath: Option<&str>,
    explicit_id: Option<&str>,
) -> Result<(PathBuf, Option<String>)> {
    if let Some(sub) = subpath {
        if Path::new(sub).components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            bail!("安全拦截：非法的 Git 子目录路径 `{sub}`");
        }
        let candidate = checkout_dir.join(sub);
        if find_skill_markdown_file(&candidate).is_some() {
            ensure_within_checkout_root(checkout_dir, &candidate)?;
            return Ok((candidate, Some(sub.to_string())));
        }
        bail!("Git 仓库子目录 `{sub}` 中未找到 SKILL.md");
    }

    if find_skill_markdown_file(checkout_dir).is_some() {
        ensure_within_checkout_root(checkout_dir, checkout_dir)?;
        return Ok((checkout_dir.to_path_buf(), None));
    }

    if let Some(id) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
        for rel in [
            format!("skills/{id}"),
            format!(".agents/skills/{id}"),
            format!(".claude/skills/{id}"),
            id.to_string(),
        ] {
            let candidate = checkout_dir.join(&rel);
            if find_skill_markdown_file(&candidate).is_some() {
                ensure_within_checkout_root(checkout_dir, &candidate)?;
                return Ok((candidate, Some(rel)));
            }
        }
    }

    let found = list_skills_in_dir(checkout_dir, 4);
    if let Some(id) = explicit_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(matched) = found.iter().find(|s| s.id == id)
    {
        ensure_within_checkout_root(checkout_dir, &matched.dir)?;
        let rel = (!matched.rel_path.is_empty()).then(|| matched.rel_path.clone());
        return Ok((matched.dir.clone(), rel));
    }

    if found.len() == 1 {
        let item = &found[0];
        ensure_within_checkout_root(checkout_dir, &item.dir)?;
        let rel = (!item.rel_path.is_empty()).then(|| item.rel_path.clone());
        return Ok((item.dir.clone(), rel));
    }
    if !found.is_empty() {
        let names: Vec<String> = found.into_iter().map(|s| s.rel_path).take(8).collect();
        bail!(
            "该 Git 仓库包含多个技能子目录（如 {}），请指定子目录路径（subpath）",
            names.join(", ")
        );
    }

    bail!("该 Git 仓库中未找到任何 SKILL.md 文件");
}

/// Clones a remote (or local file) Git skill repository, validates `SKILL.md`, stores the skill
/// files under `skills/<id>`, and returns a `SkillSource::Git` entry tracking upstream commit.
pub fn import_git_skill(
    paths: &PreenPaths,
    raw_url: &str,
    explicit_subpath: Option<&str>,
    explicit_ref: Option<&str>,
    explicit_id: Option<&str>,
    extra_tags: Vec<String>,
) -> Result<(String, SkillEntry)> {
    let spec = parse_git_skill_spec(raw_url, explicit_subpath, explicit_ref)?;
    let (stage, commit) = clone_git_repo_shallow(&spec.repo, spec.git_ref.as_deref())?;
    let checkout_dir = stage.path().join("repo");
    let (skill_dir, resolved_subpath) =
        locate_skill_dir_in_checkout(&checkout_dir, spec.subpath.as_deref(), explicit_id)?;
    let parsed = validate_skill_dir(&skill_dir)?;

    let repo_stem = spec
        .repo
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .map(|s| s.strip_suffix(".git").unwrap_or(s))
        .unwrap_or("skill");

    let derived_id = explicit_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            parsed
                .name
                .as_deref()
                .map(slugify_skill_id)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            resolved_subpath
                .as_deref()
                .and_then(|s| s.rsplit('/').next())
                .map(slugify_skill_id)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            let s = slugify_skill_id(repo_stem);
            (!s.is_empty()).then_some(s)
        })
        .context("无法从 Git 仓库或 SKILL.md 推导合法的技能 ID，请显式指定 ID")?;

    validate_safe_slug(&derived_id)?;
    fs::create_dir_all(paths.skills_store_dir()).with_context(|| {
        format!(
            "创建技能仓库目录失败：{}",
            paths.skills_store_dir().display()
        )
    })?;
    let dest_dir = paths.skills_store_dir().join(&derived_id);
    let tmp_dest = paths.skills_store_dir().join(format!(
        ".git-import-{derived_id}-{}.tmp",
        std::process::id()
    ));
    if fs::symlink_metadata(&tmp_dest).is_ok() {
        let _ = remove_entry_no_follow(&tmp_dest);
    }
    copy_dir_recursive_bounded(&skill_dir, &tmp_dest, &checkout_dir)?;
    if fs::symlink_metadata(&dest_dir).is_ok() {
        remove_entry_no_follow(&dest_dir)
            .with_context(|| format!("替换旧技能目录失败：{}", dest_dir.display()))?;
    }
    fs::rename(&tmp_dest, &dest_dir)
        .with_context(|| format!("入库 Git 技能目录失败：{}", dest_dir.display()))?;

    let mut tags = parsed.tags;
    for tag in extra_tags {
        let clean = tag.trim().to_string();
        if !clean.is_empty() && !tags.contains(&clean) {
            tags.push(clean);
        }
    }

    let entry = SkillEntry {
        source: SkillSource::Git {
            repo: spec.repo,
            subpath: resolved_subpath,
            git_ref: spec.git_ref,
            commit: (!commit.is_empty()).then_some(commit),
        },
        agents: BTreeSet::new(),
        universal: false,
        tags,
        description: parsed.summary.or(parsed.description),
    };
    Ok((derived_id, entry))
}

/// Pulls the latest upstream files for an existing Git-backed Skill.
/// Returns `Ok(Some(new_commit))` when upstream advanced (or when local files were missing and
/// restored), or `Ok(None)` when already at the latest commit.
pub fn refresh_git_skill_files(
    paths: &PreenPaths,
    skill_id: &str,
    entry: &mut SkillEntry,
) -> Result<Option<String>> {
    validate_safe_slug(skill_id)?;
    let SkillSource::Git {
        repo,
        subpath,
        git_ref,
        commit,
    } = &entry.source
    else {
        bail!("技能 `{skill_id}` 为本地或外部目录源，不支持从 Git 拉取更新");
    };
    let repo_clone = repo.clone();
    let subpath_clone = subpath.clone();
    let ref_clone = git_ref.clone();
    let prev_commit = commit.clone();

    let (stage, new_commit) = clone_git_repo_shallow(&repo_clone, ref_clone.as_deref())?;
    let dest_dir = paths.skills_store_dir().join(skill_id);
    if !new_commit.is_empty()
        && prev_commit.as_deref() == Some(new_commit.as_str())
        && find_skill_markdown_file(&dest_dir).is_some()
    {
        return Ok(None);
    }

    let checkout_dir = stage.path().join("repo");
    let (skill_dir, resolved_subpath) =
        locate_skill_dir_in_checkout(&checkout_dir, subpath_clone.as_deref(), Some(skill_id))?;
    let parsed = validate_skill_dir(&skill_dir)?;

    fs::create_dir_all(paths.skills_store_dir()).with_context(|| {
        format!(
            "创建技能仓库目录失败：{}",
            paths.skills_store_dir().display()
        )
    })?;
    let tmp_dest = paths
        .skills_store_dir()
        .join(format!(".git-update-{skill_id}-{}.tmp", std::process::id()));
    if fs::symlink_metadata(&tmp_dest).is_ok() {
        let _ = remove_entry_no_follow(&tmp_dest);
    }
    copy_dir_recursive_bounded(&skill_dir, &tmp_dest, &checkout_dir)?;
    if fs::symlink_metadata(&dest_dir).is_ok() {
        remove_entry_no_follow(&dest_dir)
            .with_context(|| format!("更新旧技能目录失败：{}", dest_dir.display()))?;
    }
    fs::rename(&tmp_dest, &dest_dir)
        .with_context(|| format!("写入最新 Git 技能目录失败：{}", dest_dir.display()))?;

    entry.source = SkillSource::Git {
        repo: repo_clone,
        subpath: resolved_subpath,
        git_ref: ref_clone,
        commit: (!new_commit.is_empty()).then_some(new_commit.clone()),
    };
    if let Some(desc) = parsed.summary.or(parsed.description) {
        entry.description = Some(desc);
    }
    Ok(Some(new_commit))
}

/// Updates user-editable description and tags for a managed Skill.
pub fn update_skill_metadata(
    entry: &mut SkillEntry,
    new_description: Option<&str>,
    new_tags: Vec<String>,
) {
    entry.description = new_description
        .map(collapse_single_line)
        .filter(|s| !s.is_empty());
    let mut dedup = Vec::new();
    for tag in new_tags {
        let clean = tag.trim().to_string();
        if !clean.is_empty() && !dedup.contains(&clean) {
            dedup.push(clean);
        }
    }
    entry.tags = dedup;
}

/// Resolves the backing filesystem directory of a `SkillEntry` across `Local`, `Git`, and
/// `ExternalDir` sources.
pub fn resolve_skill_entry_dir(
    paths: &PreenPaths,
    id: &str,
    entry: &SkillEntry,
    custom_sources: &[SkillSourceDirConfig],
) -> PathBuf {
    match &entry.source {
        SkillSource::Local { path } => paths.resolve_skill_source_dir(path),
        SkillSource::Git { subpath, .. } => {
            let primary = paths.skills_store_dir().join(id);
            let parked = paths.parked_skills_store_dir().join(id);
            let legacy = paths.legacy_skills_store_dir().join(id);
            let base = if fs::symlink_metadata(&primary).is_ok() {
                primary
            } else if fs::symlink_metadata(&parked).is_ok() {
                parked
            } else if fs::symlink_metadata(&legacy).is_ok() {
                legacy
            } else {
                primary
            };
            if find_skill_markdown_file(&base).is_some() {
                base
            } else if let Some(sub) = subpath.as_deref().filter(|s| !s.trim().is_empty()) {
                base.join(sub)
            } else {
                base
            }
        }
        SkillSource::ExternalDir {
            source_id,
            rel_path,
        } => {
            if let Some(cfg) = custom_sources.iter().find(|s| s.id == *source_id) {
                let base = expand_tilde(&cfg.path, &paths.home_dir);
                let trimmed = rel_path.trim().trim_matches('/');
                if trimmed.is_empty() || trimmed == "." {
                    base
                } else {
                    base.join(trimmed)
                }
            } else if source_id == "universal" {
                let base = paths.universal_skills_dir();
                let trimmed = rel_path.trim().trim_matches('/');
                if trimmed.is_empty() || trimmed == "." {
                    base
                } else {
                    base.join(trimmed)
                }
            } else {
                expand_tilde(rel_path, &paths.home_dir)
            }
        }
    }
}

/// Inspects a registered Skill on disk with full Agent Skills metadata, categorized package
/// files, parse warnings, and content hash.
pub fn inspect_skill_detailed(
    paths: &PreenPaths,
    id: &str,
    entry: &SkillEntry,
    custom_sources: &[SkillSourceDirConfig],
) -> DetailedSkillInspection {
    let resolved_dir = resolve_skill_entry_dir(paths, id, entry, custom_sources);
    let (source_kind, git_repo, git_subpath, git_ref, git_commit) = match &entry.source {
        SkillSource::Local { .. } => ("local", None, None, None, None),
        SkillSource::Git {
            repo,
            subpath,
            git_ref,
            commit,
        } => (
            "git",
            Some(repo.clone()),
            subpath.clone(),
            git_ref.clone(),
            commit.clone(),
        ),
        SkillSource::ExternalDir { .. } => ("external", None, None, None, None),
    };

    let md_lookup = find_skill_markdown_file(&resolved_dir);
    let exists_on_disk = md_lookup.is_some();
    let mut skill_md_filename = None;
    let mut parsed = ParsedSkillDoc::default();

    if let Some((skill_md, non_canonical)) = md_lookup {
        skill_md_filename = skill_md
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned);
        if let Ok(raw) = fs::read_to_string(&skill_md) {
            parsed = parse_skill_markdown(&raw);
            if non_canonical {
                let fname = skill_md_filename.as_deref().unwrap_or("skill.md");
                parsed.parse_warnings.push(format!(
                    "检测到非标准文件名 `{fname}`，建议使用大写 `SKILL.md`"
                ));
            }
        }
    }

    let package_files = collect_package_files(&resolved_dir);
    let ancillary_files = package_files.all_ancillary_files();
    let content_hash = if exists_on_disk {
        compute_skill_content_hash(&resolved_dir).ok()
    } else {
        None
    };

    let summary = entry
        .description
        .clone()
        .map(|s| collapse_single_line(&s))
        .filter(|s| !s.is_empty())
        .or_else(|| parsed.summary.clone())
        .or_else(|| {
            parsed
                .description
                .as_deref()
                .map(collapse_single_line)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| {
            if exists_on_disk {
                "本地 SKILL.md 指令包".to_string()
            } else {
                "技能源目录缺失，请重新导入".to_string()
            }
        });

    let mut tags = entry.tags.clone();
    for t in parsed.tags {
        if !tags.contains(&t) {
            tags.push(t);
        }
    }

    let inspection = SkillInspection {
        id: id.to_owned(),
        name: parsed.name.unwrap_or_else(|| id.to_owned()),
        summary,
        tags,
        agents: entry.agents.clone(),
        resolved_dir,
        exists_on_disk,
        markdown_body: parsed.body,
        ancillary_files,
        source_kind,
        git_repo,
        git_subpath,
        git_ref,
        git_commit,
    };

    DetailedSkillInspection {
        inspection,
        universal: entry.universal,
        meta: parsed.meta,
        package_files,
        parse_warnings: parsed.parse_warnings,
        content_hash,
        skill_md_filename,
    }
}

/// Backward-compatible inspection helper returning `SkillInspection`.
pub fn inspect_skill(paths: &PreenPaths, id: &str, entry: &SkillEntry) -> SkillInspection {
    inspect_skill_detailed(paths, id, entry, &[]).inspection
}

/// Removes a Preen-stored Skill directory under `~/.agents/skills/<id>` (and legacy
/// `data_dir/skills/<id>` if present), unlinking without traversing symlinks.
pub fn remove_stored_skill(paths: &PreenPaths, id: &str) -> Result<()> {
    validate_safe_slug(id)?;
    for dir in [
        paths.skills_store_dir().join(id),
        paths.parked_skills_store_dir().join(id),
        paths.legacy_skills_store_dir().join(id),
    ] {
        if fs::symlink_metadata(&dir).is_ok() {
            remove_entry_no_follow(&dir)
                .with_context(|| format!("删除技能仓库目录失败：{}", dir.display()))?;
        }
    }
    Ok(())
}

/// Migrates any store-backed Skills still residing in Preen's legacy `data_dir/skills/<id>`
/// (`~/.local/share/preen/skills` on Unix/macOS, `%LOCALAPPDATA%\preen\skills` on Windows) into
/// the standard cross-platform `~/.agents/skills/<id>` directory, safely promoting symlinks that
/// previously pointed back into the legacy store.
pub fn migrate_legacy_store_skills(
    paths: &PreenPaths,
    managed_skills: &BTreeMap<String, SkillEntry>,
) -> Result<Vec<String>> {
    let store_root = paths.skills_store_dir();
    let legacy_root = paths.legacy_skills_store_dir();
    if store_root == legacy_root || !legacy_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut migrated = Vec::new();
    for (id, entry) in managed_skills {
        if validate_safe_slug(id).is_err() {
            continue;
        }
        let is_relative_store_entry = match &entry.source {
            SkillSource::Git { .. } => true,
            SkillSource::Local { path } => {
                let t = path.trim();
                !t.starts_with('~') && !Path::new(t).is_absolute()
            }
            SkillSource::ExternalDir { .. } => false,
        };
        if !is_relative_store_entry {
            continue;
        }

        let legacy_dir = legacy_root.join(id);
        let Ok(legacy_meta) = fs::symlink_metadata(&legacy_dir) else {
            continue;
        };
        if !legacy_meta.is_dir() || is_link_or_junction(&legacy_meta) {
            continue;
        }

        let dest_dir = store_root.join(id);
        let can_promote = match fs::symlink_metadata(&dest_dir) {
            Err(_) => true,
            Ok(meta) if is_link_or_junction(&meta) => symlink_points_to(&dest_dir, &legacy_dir),
            Ok(_) => false,
        };
        if !can_promote {
            let same_hash = crate::core::skill_catalog::compute_skill_content_hash(&dest_dir)
                .ok()
                .zip(crate::core::skill_catalog::compute_skill_content_hash(&legacy_dir).ok())
                .is_some_and(|(a, b)| a == b);
            if same_hash {
                let _ = remove_entry_no_follow(&legacy_dir);
                migrated.push(id.clone());
            }
            continue;
        }

        fs::create_dir_all(&store_root)
            .with_context(|| format!("创建标准技能目录失败：{}", store_root.display()))?;
        let tmp_dest = store_root.join(format!(".migrate-{id}-{}.tmp", std::process::id()));
        if fs::symlink_metadata(&tmp_dest).is_ok() {
            let _ = remove_entry_no_follow(&tmp_dest);
        }
        copy_dir_recursive(&legacy_dir, &tmp_dest)?;
        if fs::symlink_metadata(&dest_dir).is_ok() {
            remove_entry_no_follow(&dest_dir)?;
        }
        fs::rename(&tmp_dest, &dest_dir).with_context(|| {
            format!(
                "迁移技能目录至 ~/.agents/skills 失败：{}",
                dest_dir.display()
            )
        })?;
        let _ = remove_entry_no_follow(&legacy_dir);
        migrated.push(id.clone());
    }

    if let Ok(mut rd) = fs::read_dir(&legacy_root)
        && rd.next().is_none()
    {
        let _ = fs::remove_dir(&legacy_root);
    }

    Ok(migrated)
}

pub fn slugify_skill_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.') {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// Collects and categorizes ancillary files inside a Skill directory (`scripts/`, `references/`,
/// `assets/`, `other_files`) with cycle protection and bounded traversal.
pub fn collect_package_files(root: &Path) -> SkillPackageFiles {
    let mut pkg = SkillPackageFiles::default();
    if !root.is_dir() {
        return pkg;
    }
    let mut visited = HashSet::new();
    if let Ok(canon) = fs::canonicalize(root) {
        visited.insert(canon);
    }
    collect_files_inner(root, root, &mut visited, &mut pkg, 0);
    pkg.scripts.sort();
    pkg.references.sort();
    pkg.assets.sort();
    pkg.other_files.sort();
    pkg
}

fn collect_files_inner(
    root: &Path,
    current: &Path,
    visited: &mut HashSet<PathBuf>,
    pkg: &mut SkillPackageFiles,
    depth: usize,
) {
    if depth > 4 || pkg.total_files >= 200 {
        return;
    }
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if pkg.total_files >= 200 {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.')
            || IGNORED_FILES.contains(&name)
            || IGNORED_WALK_DIRS.contains(&name)
        {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(canon) = fs::canonicalize(&path)
                && !visited.insert(canon)
            {
                continue;
            }
            collect_files_inner(root, &path, visited, pkg, depth + 1);
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if depth == 0 && rel_str.eq_ignore_ascii_case("SKILL.md") {
                continue;
            }
            pkg.total_files += 1;
            pkg.total_bytes = pkg.total_bytes.saturating_add(meta.len());
            if rel_str.starts_with("scripts/") {
                pkg.scripts.push(rel_str);
            } else if rel_str.starts_with("references/") {
                pkg.references.push(rel_str);
            } else if rel_str.starts_with("assets/") {
                pkg.assets.push(rel_str);
            } else {
                pkg.other_files.push(rel_str);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_yaml_frontmatter_and_imports_skill_cleanly() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        let external = tmp.path().join("my-rust-skill");
        fs::create_dir_all(external.join("scripts")).unwrap();
        fs::create_dir_all(external.join("references")).unwrap();
        fs::create_dir_all(external.join("assets")).unwrap();
        fs::write(
            external.join("SKILL.md"),
            "---\nname: rust-gpui-craft\ndescription: GPUI desktop architecture rules\ntags: [rust, gpui]\nlicense: MIT\ncompatibility: Requires Rust 1.89+\nallowed-tools: Bash(cargo:*), Read\nmetadata:\n  author: preen-team\n  version: 2.1\n---\n\n# Instructions\nUse monotonic luminance.\n",
        )
        .unwrap();
        fs::write(external.join("scripts/check.sh"), "#!/bin/sh\n").unwrap();
        fs::write(external.join("references/spec.md"), "# Spec\n").unwrap();
        fs::write(external.join("assets/template.toml"), "k = 1\n").unwrap();

        let (id, entry) =
            import_local_skill_dir(&paths, &external, None, vec!["desktop".into()]).unwrap();
        assert_eq!(id, "rust-gpui-craft");
        assert_eq!(entry.tags, vec!["rust", "gpui", "desktop"]);

        let info = inspect_skill(&paths, &id, &entry);
        assert!(info.exists_on_disk);
        assert_eq!(info.summary, "GPUI desktop architecture rules");
        assert!(
            info.ancillary_files
                .contains(&"scripts/check.sh".to_string())
        );
        assert!(info.markdown_body.contains("Use monotonic luminance."));

        let detailed = inspect_skill_detailed(&paths, &id, &entry, &[]);
        assert_eq!(detailed.meta.license.as_deref(), Some("MIT"));
        assert_eq!(
            detailed.meta.compatibility.as_deref(),
            Some("Requires Rust 1.89+")
        );
        assert_eq!(detailed.meta.allowed_tools, vec!["Bash(cargo:*)", "Read"]);
        assert_eq!(detailed.meta.author.as_deref(), Some("preen-team"));
        assert_eq!(detailed.meta.version.as_deref(), Some("2.1"));
        assert_eq!(detailed.package_files.scripts, vec!["scripts/check.sh"]);
        assert_eq!(
            detailed.package_files.references,
            vec!["references/spec.md"]
        );
        assert_eq!(detailed.package_files.assets, vec!["assets/template.toml"]);
        assert!(
            detailed
                .content_hash
                .as_deref()
                .is_some_and(|h| h.len() == 64)
        );
    }

    #[test]
    fn parses_multiline_block_scalars_with_embedded_dashes_and_client_extensions() {
        let raw = "\u{feff}---  \r\nname: modern-web\r\ndescription: |\r\n  First line.\r\n  ---\r\n  Second line after indented dashes.\r\ndisable-model-invocation: true\r\nuser-invocable: false\r\nargument-hint: \"[target]\"\r\nallowed-tools: Bash(teamai skill:*) Read Write\r\ntags: frontend, css\r\n---\r\n\r\n# Body\r\nReal content.\r\n";
        let doc = parse_skill_markdown(raw);
        assert!(doc.has_frontmatter);
        assert!(doc.parse_warnings.is_empty(), "{:?}", doc.parse_warnings);
        assert_eq!(doc.name.as_deref(), Some("modern-web"));
        assert!(
            doc.description
                .as_deref()
                .unwrap()
                .contains("Second line after indented dashes.")
        );
        assert_eq!(
            doc.summary.as_deref(),
            Some("First line. --- Second line after indented dashes.")
        );
        assert_eq!(doc.tags, vec!["frontend", "css"]);
        assert_eq!(doc.meta.disable_model_invocation, Some(true));
        assert_eq!(doc.meta.user_invocable, Some(false));
        assert_eq!(doc.meta.argument_hint.as_deref(), Some("[target]"));
        assert_eq!(
            doc.meta.allowed_tools,
            vec!["Bash(teamai skill:*)", "Read", "Write"]
        );
        assert_eq!(doc.body, "# Body\nReal content.");
    }

    #[test]
    fn recovers_malformed_yaml_without_leaking_delimiters_into_body() {
        let raw = "---\nname: broken-colon\ndescription: Use when: user needs: quick fix\nlicense: Apache-2.0\nallowed-tools: Bash(git:*), Read\nmetadata:\n  version: 0.9.1\n---\n\n# Instructions\nDo the work.\n";
        let doc = parse_skill_markdown(raw);
        assert!(doc.has_frontmatter);
        assert!(!doc.parse_warnings.is_empty());
        assert_eq!(doc.name.as_deref(), Some("broken-colon"));
        assert_eq!(
            doc.description.as_deref(),
            Some("Use when: user needs: quick fix")
        );
        assert_eq!(doc.meta.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(doc.meta.allowed_tools, vec!["Bash(git:*)", "Read"]);
        assert_eq!(doc.meta.version.as_deref(), Some("0.9.1"));
        assert_eq!(doc.body, "# Instructions\nDo the work.");
        assert!(!doc.body.contains("---"));
    }

    #[test]
    fn handles_missing_frontmatter_and_horizontal_rules_cleanly() {
        let raw =
            "# Heading Only\n\n---\n\n```sh\necho ignore\n```\n\nActual summary paragraph here.\n";
        let doc = parse_skill_markdown(raw);
        assert!(!doc.has_frontmatter);
        assert_eq!(doc.name, None);
        assert_eq!(
            doc.summary.as_deref(),
            Some("Actual summary paragraph here.")
        );
        assert!(!doc.parse_warnings.is_empty());
    }

    #[test]
    fn create_new_skill_escapes_special_yaml_characters_cleanly() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        let desc = "Handle \"quotes\", colons: safely, and \\backslashes\\";
        let (id, _entry) = create_new_skill(
            &paths,
            "yaml-safe",
            desc,
            "# Steps\n1. Check output.",
            vec!["rust".into()],
        )
        .unwrap();
        let validated = validate_skill_dir(&paths.skills_store_dir().join(&id)).unwrap();
        assert_eq!(validated.name.as_deref(), Some("yaml-safe"));
        assert_eq!(validated.description.as_deref(), Some(desc));
        assert!(validated.parse_warnings.is_empty());
    }

    #[test]
    fn lists_nested_skills_in_monorepo_layout() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("pack");
        fs::create_dir_all(root.join(".agents/skills/alpha")).unwrap();
        fs::create_dir_all(root.join("skills/frontend/beta")).unwrap();
        fs::create_dir_all(root.join("skills/frontend/beta/references/sub")).unwrap();
        fs::write(
            root.join(".agents/skills/alpha/SKILL.md"),
            "---\nname: alpha\ndescription: Alpha skill\n---\nBody\n",
        )
        .unwrap();
        fs::write(
            root.join("skills/frontend/beta/SKILL.md"),
            "---\nname: beta\ndescription: Beta skill\n---\nBody\n",
        )
        .unwrap();
        // Should NOT recurse inside beta/references
        fs::write(
            root.join("skills/frontend/beta/references/sub/SKILL.md"),
            "---\nname: nested-ref\n---\nShould be ignored\n",
        )
        .unwrap();

        let found = list_skills_in_dir(&root, 4);
        let ids: Vec<&str> = found.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "beta"]);
    }

    #[test]
    fn parses_github_tree_urls_and_shorthands() {
        let spec = parse_git_skill_spec(
            "https://github.com/anthropics/skills/tree/main/skills/webapp-testing",
            None,
            None,
        )
        .unwrap();
        assert_eq!(spec.repo, "https://github.com/anthropics/skills.git");
        assert_eq!(spec.git_ref.as_deref(), Some("main"));
        assert_eq!(spec.subpath.as_deref(), Some("skills/webapp-testing"));

        let short =
            parse_git_skill_spec("izhimu/Preen/skills/preen", None, Some("v0.2.0")).unwrap();
        assert_eq!(short.repo, "https://github.com/izhimu/Preen.git");
        assert_eq!(short.git_ref.as_deref(), Some("v0.2.0"));
        assert_eq!(short.subpath.as_deref(), Some("skills/preen"));
    }

    #[test]
    fn imports_and_updates_git_skill_from_local_git_repository() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        let upstream = tmp.path().join("upstream-repo");
        fs::create_dir_all(upstream.join("skills/demo-git")).unwrap();
        fs::write(
            upstream.join("skills/demo-git/SKILL.md"),
            "---\nname: demo-git\ndescription: v1 description\n---\n# V1\n",
        )
        .unwrap();

        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&upstream)
                .args(args)
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Tester"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial skill v1"]);

        let repo_url = format!("file://{}", upstream.display());
        let (id, mut entry) = import_git_skill(
            &paths,
            &repo_url,
            None,
            Some("main"),
            None,
            vec!["git".into()],
        )
        .expect("import_git_skill");
        assert_eq!(id, "demo-git");
        assert!(entry.source.is_git());
        assert_eq!(entry.description.as_deref(), Some("v1 description"));

        // No-op update when upstream commit hasn't changed
        assert_eq!(
            refresh_git_skill_files(&paths, &id, &mut entry).unwrap(),
            None
        );

        // Advance upstream commit -> refresh_git_skill_files pulls v2!
        fs::write(
            upstream.join("skills/demo-git/SKILL.md"),
            "---\nname: demo-git\ndescription: v2 updated description\n---\n# V2\n",
        )
        .unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "update skill v2"]);

        let new_sha = refresh_git_skill_files(&paths, &id, &mut entry)
            .unwrap()
            .expect("expected new commit sha");
        assert!(!new_sha.is_empty());
        let info = inspect_skill(&paths, &id, &entry);
        assert_eq!(info.summary, "v2 updated description");
        assert!(info.markdown_body.contains("# V2"));
        assert_eq!(
            info.resolved_dir,
            paths.home_dir.join(".agents/skills/demo-git")
        );
    }

    #[test]
    fn migrates_legacy_store_skills_and_replaces_symlinks_safely_into_dot_agents_skills() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // 1. Seed a legacy store skill (`~/.local/share/preen/skills/legacy-one`) AND a symlink at
        //    `~/.agents/skills/legacy-one` pointing back to that legacy store dir
        let legacy_dir = paths.legacy_skills_store_dir().join("legacy-one");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(
            legacy_dir.join("SKILL.md"),
            "---\nname: legacy-one\ndescription: Legacy skill\n---\n# Legacy\n",
        )
        .unwrap();

        #[cfg(unix)]
        {
            let univ_link = paths.skills_store_dir().join("legacy-one");
            std::os::unix::fs::symlink(&legacy_dir, &univ_link).unwrap();
        }

        let mut managed = BTreeMap::new();
        managed.insert(
            "legacy-one".to_string(),
            SkillEntry {
                source: SkillSource::Local {
                    path: "skills/legacy-one".to_string(),
                },
                agents: BTreeSet::new(),
                universal: true,
                tags: Vec::new(),
                description: None,
            },
        );

        let migrated = migrate_legacy_store_skills(&paths, &managed).unwrap();
        assert_eq!(migrated, vec!["legacy-one"]);

        let new_dir = paths.skills_store_dir().join("legacy-one");
        let new_meta = fs::symlink_metadata(&new_dir).unwrap();
        assert!(new_meta.is_dir() && !is_link_or_junction(&new_meta));
        assert!(new_dir.join("SKILL.md").is_file());
        assert!(!legacy_dir.exists());

        // 2. Verify `import_local_skill_dir` onto an existing symlink in `~/.agents/skills/<id>`
        //    replaces the symlink with a standalone directory WITHOUT touching the external target!
        #[cfg(unix)]
        {
            let ext_hub = paths.home_dir.join(".skillshub/ext-copy");
            fs::create_dir_all(&ext_hub).unwrap();
            fs::write(
                ext_hub.join("SKILL.md"),
                "---\nname: ext-copy\ndescription: External hub\n---\n# Hub Body\n",
            )
            .unwrap();
            let store_link = paths.skills_store_dir().join("ext-copy");
            std::os::unix::fs::symlink(&ext_hub, &store_link).unwrap();

            let (imported_id, _) =
                import_local_skill_dir(&paths, &ext_hub, Some("ext-copy"), Vec::new()).unwrap();
            assert_eq!(imported_id, "ext-copy");
            let store_meta = fs::symlink_metadata(&store_link).unwrap();
            assert!(store_meta.is_dir() && !is_link_or_junction(&store_meta));
            assert!(ext_hub.join("SKILL.md").is_file());
        }
    }

    #[test]
    fn parse_git_skill_spec_rejects_ext_protocol_leading_dash_and_unsafe_refs() {
        assert!(parse_git_skill_spec("ext::sh -c touch% /tmp/pwn", None, None).is_err());
        assert!(parse_git_skill_spec("--upload-pack=evil", None, None).is_err());
        assert!(
            parse_git_skill_spec(
                "https://github.com/izhimu/Preen.git",
                None,
                Some("--upload-pack=evil"),
            )
            .is_err()
        );
        assert!(
            parse_git_skill_spec(
                "https://github.com/izhimu/Preen.git",
                Some("../escape"),
                None,
            )
            .is_err()
        );
        let ok = parse_git_skill_spec(
            "https://github.com/anthropics/skills/tree/main/skills/webapp-testing",
            None,
            None,
        )
        .unwrap();
        assert_eq!(ok.repo, "https://github.com/anthropics/skills.git");
        assert_eq!(ok.git_ref.as_deref(), Some("main"));
        assert_eq!(ok.subpath.as_deref(), Some("skills/webapp-testing"));
    }
}
