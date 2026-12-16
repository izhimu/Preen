//! Unified local Skill repository (`SKILL.md` YAML frontmatter validation, directory import,
//! scaffold creation, and inspection).

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{
    core::model::{SkillEntry, SkillInspection, SkillSource},
    platform::{PreenPaths, atomic_write_str, copy_dir_recursive, validate_safe_slug},
};

#[derive(Debug, Default, Deserialize)]
struct FrontmatterSpec {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ParsedSkillDoc {
    pub name: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub body: String,
}

/// Parses optional `--- ... ---` YAML frontmatter and Markdown body from `SKILL.md`.
pub fn parse_skill_markdown(raw: &str) -> ParsedSkillDoc {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed_start = normalized.trim_start_matches('\u{feff}');
    if let Some(after_open) = trimmed_start.strip_prefix("---\n")
        && let Some(end_idx) = after_open.find("\n---")
    {
        let yaml_block = &after_open[..end_idx];
        let rest = &after_open[end_idx + 4..];
        let body = rest
            .strip_prefix('\n')
            .unwrap_or(rest)
            .trim()
            .to_string();
        if let Ok(spec) = serde_yaml::from_str::<FrontmatterSpec>(yaml_block) {
            return ParsedSkillDoc {
                name: spec.name.filter(|s| !s.trim().is_empty()),
                description: spec.description.filter(|s| !s.trim().is_empty()),
                tags: spec.tags,
                body,
            };
        }
    }

    // Fallback: extract first heading or non-empty line as description
    let mut fallback_desc = None;
    for line in trimmed_start.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        fallback_desc = Some(line.chars().take(120).collect());
        break;
    }

    ParsedSkillDoc {
        name: None,
        description: fallback_desc,
        tags: Vec::new(),
        body: trimmed_start.trim().to_string(),
    }
}

/// Validates that `dir` contains a non-empty `SKILL.md` and returns its parsed metadata.
pub fn validate_skill_dir(dir: &Path) -> Result<ParsedSkillDoc> {
    let skill_md = dir.join("SKILL.md");
    if !skill_md.is_file() {
        bail!("目录中未找到 SKILL.md：{}", dir.display());
    }
    let raw = fs::read_to_string(&skill_md)
        .with_context(|| format!("读取 SKILL.md 失败：{}", skill_md.display()))?;
    if raw.trim().is_empty() {
        bail!("SKILL.md 内容为空：{}", skill_md.display());
    }
    Ok(parse_skill_markdown(&raw))
}

/// Imports an existing local directory containing `SKILL.md` into Preen's unified `skills/<id>` store.
pub fn import_local_skill_dir(
    paths: &PreenPaths,
    source_dir: &Path,
    explicit_id: Option<&str>,
    extra_tags: Vec<String>,
) -> Result<(String, SkillEntry)> {
    paths.ensure_base_dirs()?;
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
    let dest_dir = paths.skills_store_dir().join(&derived_id);

    let same_canonical = fs::canonicalize(source_dir)
        .ok()
        .zip(fs::canonicalize(&dest_dir).ok())
        .is_some_and(|(a, b)| a == b);

    if !same_canonical {
        let tmp_dest = paths
            .skills_store_dir()
            .join(format!(".import-{derived_id}-{}.tmp", std::process::id()));
        if tmp_dest.exists() {
            let _ = fs::remove_dir_all(&tmp_dest);
        }
        copy_dir_recursive(source_dir, &tmp_dest)?;
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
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
        tags,
        description: parsed.description,
    };
    Ok((derived_id, entry))
}

/// Creates a brand-new Skill in `skills/<id>/SKILL.md` with normalized YAML frontmatter.
pub fn create_new_skill(
    paths: &PreenPaths,
    id: &str,
    description: &str,
    instructions_body: &str,
    tags: Vec<String>,
) -> Result<(String, SkillEntry)> {
    paths.ensure_base_dirs()?;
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
        description.trim().replace('\n', " ")
    };
    let clean_body = if instructions_body.trim().is_empty() {
        format!("# {clean_id}\n\n在此编写技能执行步骤与约束。")
    } else {
        instructions_body.trim().to_string()
    };

    let md = format!(
        "---\nname: {clean_id}\ndescription: \"{}\"\n---\n\n{clean_body}\n",
        clean_desc.replace('"', "\\\"")
    );
    atomic_write_str(&dest_dir.join("SKILL.md"), &md)?;

    let entry = SkillEntry {
        source: SkillSource::Local {
            path: format!("skills/{clean_id}"),
        },
        agents: BTreeSet::new(),
        tags: tags
            .into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        description: Some(clean_desc),
    };
    Ok((clean_id, entry))
}

/// Inspects a registered Skill on disk for UI/CLI presentation.
pub fn inspect_skill(paths: &PreenPaths, id: &str, entry: &SkillEntry) -> SkillInspection {
    let resolved_dir = match &entry.source {
        SkillSource::Local { path } => paths.resolve_skill_source_dir(path),
        SkillSource::Git { subpath, .. } => {
            let base = paths.skills_store_dir().join(id);
            match subpath {
                Some(sub) if !sub.trim().is_empty() => base.join(sub),
                _ => base,
            }
        }
    };

    let skill_md = resolved_dir.join("SKILL.md");
    let exists_on_disk = skill_md.is_file();
    let parsed = if exists_on_disk {
        fs::read_to_string(&skill_md)
            .map(|raw| parse_skill_markdown(&raw))
            .unwrap_or_default()
    } else {
        ParsedSkillDoc::default()
    };

    let ancillary_files = collect_ancillary_files(&resolved_dir);
    let summary = parsed
        .description
        .or_else(|| entry.description.clone())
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

    SkillInspection {
        id: id.to_owned(),
        name: parsed.name.unwrap_or_else(|| id.to_owned()),
        summary,
        tags,
        agents: entry.agents.clone(),
        resolved_dir,
        exists_on_disk,
        markdown_body: parsed.body,
        ancillary_files,
    }
}

/// Removes a Preen-stored Skill directory under `~/.local/share/preen/skills/<id>`.
pub fn remove_stored_skill(paths: &PreenPaths, id: &str) -> Result<()> {
    validate_safe_slug(id)?;
    let stored = paths.skills_store_dir().join(id);
    if stored.exists() {
        fs::remove_dir_all(&stored)
            .with_context(|| format!("删除技能仓库目录失败：{}", stored.display()))?;
    }
    Ok(())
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

fn collect_ancillary_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    collect_files_inner(root, root, &mut out, 0);
    out.sort();
    out
}

fn collect_files_inner(root: &Path, current: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 3 || out.len() >= 40 {
        return;
    }
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= 40 {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_files_inner(root, &path, out, depth + 1);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = rel.display().to_string();
            if rel_str != "SKILL.md" {
                out.push(rel_str);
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
        fs::write(
            external.join("SKILL.md"),
            "---\nname: rust-gpui-craft\ndescription: GPUI desktop architecture rules\ntags: [rust, gpui]\n---\n\n# Instructions\nUse monotonic luminance.\n",
        )
        .unwrap();
        fs::write(external.join("scripts/check.sh"), "#!/bin/sh\n").unwrap();

        let (id, entry) =
            import_local_skill_dir(&paths, &external, None, vec!["desktop".into()]).unwrap();
        assert_eq!(id, "rust-gpui-craft");
        assert_eq!(entry.tags, vec!["rust", "gpui", "desktop"]);

        let info = inspect_skill(&paths, &id, &entry);
        assert!(info.exists_on_disk);
        assert_eq!(info.summary, "GPUI desktop architecture rules");
        assert_eq!(info.ancillary_files, vec!["scripts/check.sh"]);
        assert!(info.markdown_body.contains("Use monotonic luminance."));
    }
}
