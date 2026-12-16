//! Unified local Skill repository (`SKILL.md` YAML frontmatter validation, directory import,
//! scaffold creation, and inspection).

use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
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
    let final_ref = explicit_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(derived_ref);

    Ok(GitSkillSpec {
        repo: derived_repo,
        subpath: final_subpath,
        git_ref: final_ref,
    })
}

fn clone_git_repo_shallow(repo: &str, git_ref: Option<&str>) -> Result<(tempfile::TempDir, String)> {
    let stage = tempfile::Builder::new()
        .prefix("preen-git-skill-")
        .tempdir()
        .context("创建 Git 临时工作目录失败")?;
    let checkout_dir = stage.path().join("repo");

    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .arg("clone")
        .arg("--depth")
        .arg("1");
    if let Some(branch_or_tag) = git_ref.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--branch").arg(branch_or_tag);
    }
    let output = cmd
        .arg("--")
        .arg(repo)
        .arg(&checkout_dir)
        .stdin(Stdio::null())
        .output()
        .context("无法调用本机 `git` 命令，请确认已安装 Git")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "拉取 Git 仓库 `{repo}` 失败：{}",
            stderr.trim().lines().last().unwrap_or("git clone 退出异常")
        );
    }

    let rev_out = Command::new("git")
        .arg("-C")
        .arg(&checkout_dir)
        .arg("rev-parse")
        .arg("--short=12")
        .arg("HEAD")
        .stdin(Stdio::null())
        .output()
        .context("读取 Git HEAD 提交哈希失败")?;
    let commit = if rev_out.status.success() {
        String::from_utf8_lossy(&rev_out.stdout).trim().to_string()
    } else {
        String::new()
    };

    Ok((stage, commit))
}

fn locate_skill_dir_in_checkout(
    checkout_dir: &Path,
    subpath: Option<&str>,
    explicit_id: Option<&str>,
) -> Result<(PathBuf, Option<String>)> {
    if let Some(sub) = subpath {
        let candidate = checkout_dir.join(sub);
        if candidate.join("SKILL.md").is_file() {
            return Ok((candidate, Some(sub.to_string())));
        }
        bail!(
            "Git 仓库子目录 `{sub}` 中未找到 SKILL.md"
        );
    }

    if checkout_dir.join("SKILL.md").is_file() {
        return Ok((checkout_dir.to_path_buf(), None));
    }

    if let Some(id) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
        for rel in [format!("skills/{id}"), id.to_string()] {
            let candidate = checkout_dir.join(&rel);
            if candidate.join("SKILL.md").is_file() {
                return Ok((candidate, Some(rel)));
            }
        }
    }

    // Auto-discover if the repository contains a single unambiguous skill directory
    let mut found = Vec::new();
    for base_rel in ["", "skills"] {
        let search_dir = if base_rel.is_empty() {
            checkout_dir.to_path_buf()
        } else {
            checkout_dir.join(base_rel)
        };
        if let Ok(entries) = fs::read_dir(&search_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && p.join("SKILL.md").is_file()
                    && let Ok(rel) = p.strip_prefix(checkout_dir)
                {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    if !found.iter().any(|(_, r)| r == &rel_str) {
                        found.push((p, rel_str));
                    }
                }
            }
        }
    }

    if found.len() == 1 {
        let (dir, rel) = found.remove(0);
        return Ok((dir, Some(rel)));
    }
    if !found.is_empty() {
        let names: Vec<String> = found.into_iter().map(|(_, r)| r).take(8).collect();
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
    paths.ensure_base_dirs()?;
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
    let dest_dir = paths.skills_store_dir().join(&derived_id);
    let tmp_dest = paths
        .skills_store_dir()
        .join(format!(".git-import-{derived_id}-{}.tmp", std::process::id()));
    if tmp_dest.exists() {
        let _ = fs::remove_dir_all(&tmp_dest);
    }
    copy_dir_recursive(&skill_dir, &tmp_dest)?;
    if dest_dir.exists() {
        fs::remove_dir_all(&dest_dir)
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
        tags,
        description: parsed.description,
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
        bail!("技能 `{skill_id}` 为本地目录源，不支持从 Git 拉取更新");
    };
    let repo_clone = repo.clone();
    let subpath_clone = subpath.clone();
    let ref_clone = git_ref.clone();
    let prev_commit = commit.clone();

    let (stage, new_commit) = clone_git_repo_shallow(&repo_clone, ref_clone.as_deref())?;
    let dest_dir = paths.skills_store_dir().join(skill_id);
    if !new_commit.is_empty()
        && prev_commit.as_deref() == Some(new_commit.as_str())
        && dest_dir.join("SKILL.md").is_file()
    {
        return Ok(None);
    }

    let checkout_dir = stage.path().join("repo");
    let (skill_dir, resolved_subpath) =
        locate_skill_dir_in_checkout(&checkout_dir, subpath_clone.as_deref(), Some(skill_id))?;
    let parsed = validate_skill_dir(&skill_dir)?;

    paths.ensure_base_dirs()?;
    let tmp_dest = paths
        .skills_store_dir()
        .join(format!(".git-update-{skill_id}-{}.tmp", std::process::id()));
    if tmp_dest.exists() {
        let _ = fs::remove_dir_all(&tmp_dest);
    }
    copy_dir_recursive(&skill_dir, &tmp_dest)?;
    if dest_dir.exists() {
        fs::remove_dir_all(&dest_dir)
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
    if let Some(desc) = parsed.description {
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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\n', " "));
    let mut dedup = Vec::new();
    for tag in new_tags {
        let clean = tag.trim().to_string();
        if !clean.is_empty() && !dedup.contains(&clean) {
            dedup.push(clean);
        }
    }
    entry.tags = dedup;
}

/// Inspects a registered Skill on disk for UI/CLI presentation.
pub fn inspect_skill(paths: &PreenPaths, id: &str, entry: &SkillEntry) -> SkillInspection {
    let (resolved_dir, source_kind, git_repo, git_subpath, git_ref, git_commit) =
        match &entry.source {
            SkillSource::Local { path } => (
                paths.resolve_skill_source_dir(path),
                "local",
                None,
                None,
                None,
                None,
            ),
            SkillSource::Git {
                repo,
                subpath,
                git_ref,
                commit,
            } => {
                let base = paths.skills_store_dir().join(id);
                let dir = if base.join("SKILL.md").is_file() {
                    base
                } else if let Some(sub) = subpath.as_deref().filter(|s| !s.trim().is_empty()) {
                    base.join(sub)
                } else {
                    base
                };
                (
                    dir,
                    "git",
                    Some(repo.clone()),
                    subpath.clone(),
                    git_ref.clone(),
                    commit.clone(),
                )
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
    let summary = entry
        .description
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or(parsed.description)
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
        source_kind,
        git_repo,
        git_subpath,
        git_ref,
        git_commit,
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

        let short = parse_git_skill_spec("izhimu/Preen/skills/preen", None, Some("v0.2.0")).unwrap();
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
        let (id, mut entry) =
            import_git_skill(&paths, &repo_url, None, Some("main"), None, vec!["git".into()])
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
    }
}
