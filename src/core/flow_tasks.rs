//! 蜂群任务旁路领域能力：规范化任务图、并行批次建议、不可变事件、尝试投影与只读 join 汇总。
//! 仅提供建议与诊断；不审批、不执行命令、不修改业务工作区，也不输出任何等待或许可字段。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::platform::{atomic_write_str, validate_safe_slug};

pub const FLOW_TASKS_SCHEMA_VERSION: &str = "advisory-v1";
const VALID_EVENT_KINDS: [&str; 5] = [
    "task.dispatched",
    "task.reported",
    "task.failed",
    "task.cancelled",
    "join.recorded",
];
const SENSITIVE_KEYS: [&str; 9] = [
    "env",
    "environment",
    "raw_output",
    "transcript",
    "secret",
    "token",
    "password",
    "api_key",
    "secrets",
];
const DEFAULT_RETRY_BUDGET: u32 = 3;

fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn diag(code: &str, scope: impl Into<String>, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        scope: scope.into(),
        message: message.into(),
        suggestion: None,
    }
}

fn diag_with_suggestion(
    code: &str,
    scope: impl Into<String>,
    message: impl Into<String>,
    suggestion: impl Into<String>,
) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        scope: scope.into(),
        message: message.into(),
        suggestion: Some(suggestion.into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completeness {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub scope: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvisoryEnvelope<T> {
    pub schema_version: String,
    pub data: T,
    pub completeness: Completeness,
    pub diagnostics: Vec<Diagnostic>,
}

impl<T> AdvisoryEnvelope<T> {
    pub fn new(data: T, completeness: Completeness, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            schema_version: FLOW_TASKS_SCHEMA_VERSION.to_string(),
            data,
            completeness,
            diagnostics,
        }
    }
}

// ---------------------------------------------------------------------------
// 任务定义与规范化
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: String,
    pub role: String,
    #[serde(default)]
    pub batch: Option<u32>,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub write: Vec<String>,
    #[serde(default)]
    pub create: Vec<String>,
    #[serde(default)]
    pub ac: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub shared_resources: Vec<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub contract_refs: Vec<String>,
    #[serde(default)]
    pub test_focus: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TaskPlanInput {
    pub plan_rev: Option<u64>,
    pub tasks: Vec<TaskSpec>,
}

pub fn parse_task_plan_json(raw: &str) -> Result<TaskPlanInput> {
    let value: Value = serde_json::from_str(raw).context("解析任务计划 JSON 失败")?;
    if value.is_array() {
        let tasks: Vec<TaskSpec> = serde_json::from_value(value).context("解析任务数组失败")?;
        Ok(TaskPlanInput {
            plan_rev: None,
            tasks,
        })
    } else if value.is_object() {
        let plan_rev = value.get("plan_rev").and_then(Value::as_u64);
        let tasks: Vec<TaskSpec> = serde_json::from_value(
            value
                .get("tasks")
                .cloned()
                .context("计划对象缺少 tasks 字段")?,
        )
        .context("解析 tasks 字段失败")?;
        Ok(TaskPlanInput { plan_rev, tasks })
    } else {
        bail!("任务计划必须是 JSON 数组或包含 tasks 的对象");
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedTask {
    pub id: String,
    pub role: String,
    pub model: Option<String>,
    pub batch_preference: Option<u32>,
    pub deps: Vec<String>,
    pub read_paths: Vec<String>,
    pub write_paths: Vec<String>,
    pub shared_resources: Vec<String>,
    pub workspace_id: Option<String>,
    pub contract_refs: Vec<String>,
    pub ac: Vec<String>,
    pub test_focus: Option<String>,
    pub effort: Option<String>,
    pub prompt_digest: String,
    pub prompt_ref: String,
    pub task_digest: String,
    pub scope_missing: bool,
    pub uncertain_scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedPlan {
    pub plan_rev: Option<u64>,
    pub tasks: Vec<NormalizedTask>,
    pub plan_digest: String,
    pub diagnostics: Vec<Diagnostic>,
}

fn has_glob(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '*' | '?' | '[' | ']' | '{' | '}'))
}

fn is_shared_resource_uncertain(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("port:")
        || lower.contains("db:")
        || lower.contains("migration")
        || lower.contains("schema")
}

/// 归一化相对路径字符串；返回 (归一化路径, 是否逃逸)。根目录保留为 `.`。
fn normalize_rel_string(raw: &str) -> (String, bool) {
    let replaced = raw.trim().replace('\\', "/");
    if replaced.is_empty() {
        return (String::new(), false);
    }
    if replaced.starts_with('/')
        || replaced.chars().any(char::is_control)
        || replaced.as_bytes().get(1) == Some(&b':')
    {
        return (replaced, true);
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return (replaced, true);
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        (".".to_string(), false)
    } else {
        (parts.join("/"), false)
    }
}

fn path_component_prefix(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a == "." || b == "." {
        return true;
    }
    let a_parts: Vec<&str> = a.split('/').filter(|s| !s.is_empty()).collect();
    let b_parts: Vec<&str> = b.split('/').filter(|s| !s.is_empty()).collect();
    a_parts.len() < b_parts.len() && b_parts.starts_with(&a_parts)
}

fn paths_overlap(a: &str, b: &str) -> bool {
    path_component_prefix(a, b) || path_component_prefix(b, a)
}

fn any_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| paths_overlap(x, y)))
}

/// 只读检查路径在真实文件系统上的符号链接逃逸与大小写变体；返回实际条目大小写路径与诊断。
fn inspect_fs_path(
    root: &Path,
    canonical_root: &Path,
    rel: &str,
    out: &mut Vec<Diagnostic>,
) -> String {
    if rel.is_empty() || rel == "." {
        return rel.to_string();
    }
    let mut cur = root.to_path_buf();
    let mut resolved_parts: Vec<String> = Vec::new();
    let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    for (idx, part) in parts.iter().enumerate() {
        let part = *part;
        let cur_parent = cur.clone();
        let actual_entry = fs::read_dir(&cur_parent).ok().and_then(|rd| {
            let names: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            if names.iter().any(|n| n == part) {
                Some(part.to_string())
            } else {
                names.into_iter().find(|n| n.eq_ignore_ascii_case(part))
            }
        });
        if let Some(actual_name) = actual_entry {
            if actual_name != part && actual_name.eq_ignore_ascii_case(part) {
                out.push(diag(
                    "case_variant",
                    rel,
                    format!("路径组件 `{part}` 与磁盘真实条目 `{actual_name}` 仅大小写不同，比较采用真实条目名"),
                ));
            }
            resolved_parts.push(actual_name.clone());
            cur = cur_parent.join(&actual_name);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    match fs::canonicalize(&cur) {
                        Ok(target) if target.starts_with(canonical_root) => {}
                        _ => {
                            out.push(diag(
                                "symlink_escape",
                                rel,
                                format!("路径中的符号链接 `{part}` 解析后逃逸 workspace_root"),
                            ));
                            // 逃逸后立即停止：绝不 read_dir 或 symlink_metadata 逃逸目标内部
                            for rest in &parts[idx + 1..] {
                                resolved_parts.push((*rest).to_string());
                            }
                            break;
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    for rest in &parts[idx + 1..] {
                        resolved_parts.push((*rest).to_string());
                    }
                    break;
                }
            }
        } else {
            // 首个不存在组件：保留当前及后续全部原始组件，避免不同文件折叠成同一目录
            for rest in &parts[idx..] {
                resolved_parts.push((*rest).to_string());
            }
            break;
        }
    }
    resolved_parts.join("/")
}

fn compute_plan_digest(tasks: &[NormalizedTask]) -> String {
    let mut pairs: Vec<(&str, &str)> = tasks
        .iter()
        .map(|t| (t.id.as_str(), t.task_digest.as_str()))
        .collect();
    pairs.sort();
    let digest_pairs: Vec<_> = pairs.iter().map(|(id, d)| json!([id, d])).collect();
    sha256_hex(&Value::Array(digest_pairs).to_string())
}

pub fn normalize_plan(tasks: &[TaskSpec], workspace_root: Option<&Path>) -> NormalizedPlan {
    let mut diagnostics = Vec::new();
    let canonical_root = workspace_root
        .filter(|r| r.is_dir())
        .and_then(|r| fs::canonicalize(r).ok());

    let mut normalized = Vec::new();
    for spec in tasks {
        let mut uncertain = Vec::new();
        let mut read_paths = Vec::new();
        let mut write_paths = Vec::new();

        for (raw, is_write) in spec
            .read
            .iter()
            .map(|s| (s, false))
            .chain(spec.write.iter().map(|s| (s, true)))
            .chain(spec.create.iter().map(|s| (s, true)))
        {
            let (mut norm, escape) = normalize_rel_string(raw);
            if escape {
                uncertain.push(norm.clone());
                diagnostics.push(diag(
                    "path_escape",
                    &spec.id,
                    format!("路径逃逸或非法：`{raw}`"),
                ));
                continue;
            }
            if norm == "." {
                diagnostics.push(diag(
                    "path_root_scope",
                    &spec.id,
                    format!("路径 `{raw}` 归一化到根目录"),
                ));
            }
            if has_glob(&norm) {
                uncertain.push(norm.clone());
                diagnostics.push(diag(
                    "uncertain_glob",
                    &spec.id,
                    format!("路径包含 glob 通配：`{norm}`"),
                ));
            }
            if let Some(root) = &canonical_root {
                let diag_start = diagnostics.len();
                norm = inspect_fs_path(
                    root,
                    canonical_root.as_ref().unwrap(),
                    &norm,
                    &mut diagnostics,
                );
                if diagnostics[diag_start..]
                    .iter()
                    .any(|d| d.code == "symlink_escape")
                    && !uncertain.contains(&norm)
                {
                    uncertain.push(norm.clone());
                }
            }
            if is_write {
                if !write_paths.contains(&norm) {
                    write_paths.push(norm);
                }
            } else if !read_paths.contains(&norm) {
                read_paths.push(norm);
            }
        }

        for sr in &spec.shared_resources {
            if is_shared_resource_uncertain(sr) {
                uncertain.push(sr.clone());
                diagnostics.push(diag(
                    "uncertain_shared_resource",
                    &spec.id,
                    format!("共享资源范围可能不精确，需互斥保护：`{sr}`"),
                ));
            }
        }

        let mut deps = spec.deps.clone();
        deps.sort();
        deps.dedup();
        let mut read_sorted = read_paths.clone();
        read_sorted.sort();
        let mut write_sorted = write_paths.clone();
        write_sorted.sort();
        let mut shared_sorted = spec.shared_resources.clone();
        shared_sorted.sort();
        shared_sorted.dedup();
        let mut contracts_sorted = spec.contract_refs.clone();
        contracts_sorted.sort();
        contracts_sorted.dedup();
        let mut ac_sorted = spec.ac.clone();
        ac_sorted.sort();
        ac_sorted.dedup();
        let mut uncertain_sorted = uncertain.clone();
        uncertain_sorted.sort();
        uncertain_sorted.dedup();

        let prompt_digest = sha256_hex(&spec.prompt);
        let prompt_ref = format!("sha256:{prompt_digest}");
        let canonical_json = json!({
            "id": spec.id,
            "role": spec.role,
            "model": spec.model,
            "deps": deps,
            "read_paths": read_sorted,
            "write_paths": write_sorted,
            "shared_resources": shared_sorted,
            "workspace_id": spec.workspace_id,
            "contract_refs": contracts_sorted,
            "ac": ac_sorted,
            "prompt_digest": prompt_digest,
        });
        let task_digest = sha256_hex(&canonical_json.to_string());
        let scope_missing = spec.read.is_empty() && spec.write.is_empty() && spec.create.is_empty();

        normalized.push(NormalizedTask {
            id: spec.id.clone(),
            role: spec.role.clone(),
            model: spec.model.clone(),
            batch_preference: spec.batch,
            deps,
            read_paths: read_sorted,
            write_paths: write_sorted,
            shared_resources: shared_sorted,
            workspace_id: spec.workspace_id.clone(),
            contract_refs: contracts_sorted,
            ac: ac_sorted,
            test_focus: spec.test_focus.clone(),
            effort: spec.effort.clone(),
            prompt_digest,
            prompt_ref,
            task_digest,
            scope_missing,
            uncertain_scopes: uncertain_sorted,
        });
    }

    // 不同 workspace_id 的写路径合并目标重叠检查
    for i in 0..normalized.len() {
        for j in (i + 1)..normalized.len() {
            let a = &normalized[i];
            let b = &normalized[j];
            if a.workspace_id.is_some()
                && b.workspace_id.is_some()
                && a.workspace_id != b.workspace_id
                && any_overlap(&a.write_paths, &b.write_paths)
            {
                diagnostics.push(diag_with_suggestion(
                    "worktree_merge_overlap",
                    format!("{},{}", a.id, b.id),
                    "不同工作树的写路径重叠，合并目标可能冲突",
                    "建议串行执行或由宿主人工确认合并顺序",
                ));
            }
        }
    }

    let plan_digest = compute_plan_digest(&normalized);

    NormalizedPlan {
        plan_rev: None,
        tasks: normalized,
        plan_digest,
        diagnostics,
    }
}

// ---------------------------------------------------------------------------
// 图分析
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct GraphAnalysis {
    pub duplicate_ids: Vec<String>,
    pub missing_dependencies: Vec<(String, String)>,
    pub self_loops: Vec<String>,
    pub cycle_members: Vec<String>,
    pub anomalous_tasks: Vec<String>,
    pub anomalous_subgraphs: Vec<Vec<String>>,
    pub topo_levels: BTreeMap<String, usize>,
    pub downstream_fanout: BTreeMap<String, usize>,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn analyze_task_graph(tasks: &[NormalizedTask]) -> GraphAnalysis {
    let mut out = GraphAnalysis::default();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for t in tasks {
        *counts.entry(t.id.as_str()).or_default() += 1;
    }
    let dup: BTreeSet<String> = counts
        .into_iter()
        .filter(|(_, c)| *c > 1)
        .map(|(id, _)| id.to_string())
        .collect();
    out.duplicate_ids = dup.iter().cloned().collect();

    let first_by_id: BTreeMap<&str, &NormalizedTask> = {
        let mut m = BTreeMap::new();
        for t in tasks {
            m.entry(t.id.as_str()).or_insert(t);
        }
        m
    };
    let ids: BTreeSet<&str> = first_by_id.keys().copied().collect();

    let mut direct_anomalous: BTreeSet<String> = dup.clone();
    let mut missing: BTreeSet<(String, String)> = BTreeSet::new();
    let mut self_loops: BTreeSet<String> = BTreeSet::new();
    // 唯一节点依赖图（忽略重复 id 的多余实例，但重复 id 本身已标异常）
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in &ids {
        adj.insert((*id).to_string(), Vec::new());
    }
    for t in tasks {
        for dep in &t.deps {
            if !ids.contains(dep.as_str()) {
                missing.insert((t.id.clone(), dep.clone()));
                direct_anomalous.insert(t.id.clone());
            } else if dep == &t.id {
                self_loops.insert(t.id.clone());
                direct_anomalous.insert(t.id.clone());
            } else if let Some(list) = adj.get_mut(&t.id)
                && !list.contains(dep)
            {
                list.push(dep.clone());
            }
        }
    }
    for list in adj.values_mut() {
        list.sort();
    }

    // Tarjan SCC
    struct Tarjan<'a> {
        adj: &'a BTreeMap<String, Vec<String>>,
        index_counter: usize,
        indices: HashMap<String, usize>,
        lowlink: HashMap<String, usize>,
        stack: Vec<String>,
        on_stack: BTreeSet<String>,
        sccs: Vec<Vec<String>>,
    }
    impl Tarjan<'_> {
        fn strongconnect(&mut self, v: &str) {
            self.indices.insert(v.to_string(), self.index_counter);
            self.lowlink.insert(v.to_string(), self.index_counter);
            self.index_counter += 1;
            self.stack.push(v.to_string());
            self.on_stack.insert(v.to_string());

            if let Some(neighbors) = self.adj.get(v) {
                for w in neighbors {
                    if !self.indices.contains_key(w) {
                        self.strongconnect(w);
                        let lw = self.lowlink[w];
                        let lv = self.lowlink[v];
                        self.lowlink.insert(v.to_string(), lv.min(lw));
                    } else if self.on_stack.contains(w) {
                        let iw = self.indices[w];
                        let lv = self.lowlink[v];
                        self.lowlink.insert(v.to_string(), lv.min(iw));
                    }
                }
            }
            if self.lowlink[v] == self.indices[v] {
                let mut component = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack.remove(&w);
                    component.push(w.clone());
                    if w == v {
                        break;
                    }
                }
                component.sort();
                self.sccs.push(component);
            }
        }
    }
    let mut tarjan = Tarjan {
        adj: &adj,
        index_counter: 0,
        indices: HashMap::new(),
        lowlink: HashMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        sccs: Vec::new(),
    };
    for id in &ids {
        if !tarjan.indices.contains_key(*id) {
            tarjan.strongconnect(id);
        }
    }
    let sccs = tarjan.sccs;
    let mut cycles: BTreeSet<String> = BTreeSet::new();
    for scc in &sccs {
        if scc.len() > 1 {
            cycles.extend(scc.iter().cloned());
        }
    }
    direct_anomalous.extend(cycles.iter().cloned());
    direct_anomalous.extend(self_loops.iter().cloned());
    for (_, dep) in &missing {
        // 缺失依赖的依赖端无法执行；若对应不到节点只标记发起方即可
        let _ = dep;
    }

    // 下游传递异常：凡传递依赖异常节点的任务均归入异常子图
    let mut anomalous = direct_anomalous.clone();
    let mut changed = true;
    while changed {
        changed = false;
        for (id, deps) in &adj {
            if !anomalous.contains(id) && deps.iter().any(|d| anomalous.contains(d)) {
                anomalous.insert(id.clone());
                changed = true;
            }
        }
    }

    // 按异常节点之间的无向连通关系切分异常子图
    let mut visited: BTreeSet<String> = BTreeSet::new();
    for seed in &anomalous {
        if visited.contains(seed) {
            continue;
        }
        let mut comp = Vec::new();
        let mut queue = vec![seed.clone()];
        visited.insert(seed.clone());
        while let Some(cur) = queue.pop() {
            comp.push(cur.clone());
            let neighbors = adj.get(&cur).cloned().unwrap_or_default();
            let dependents: Vec<String> = adj
                .iter()
                .filter(|(_, ds)| ds.contains(&cur))
                .map(|(k, _)| k.clone())
                .collect();
            for nb in neighbors.into_iter().chain(dependents) {
                if anomalous.contains(&nb) && !visited.contains(&nb) {
                    visited.insert(nb.clone());
                    queue.push(nb);
                }
            }
        }
        comp.sort();
        out.anomalous_subgraphs.push(comp);
    }
    out.anomalous_subgraphs.sort();

    // 健康任务拓扑分层与传递后继数
    let healthy: BTreeSet<String> = ids
        .iter()
        .map(|s| (*s).to_string())
        .filter(|id| !anomalous.contains(id))
        .collect();
    let mut remaining_deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for id in &healthy {
        remaining_deps.insert(
            id.clone(),
            adj.get(id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|d| healthy.contains(d))
                .collect(),
        );
    }
    let mut topo_levels: BTreeMap<String, usize> = BTreeMap::new();
    let mut frontier: Vec<String> = remaining_deps
        .iter()
        .filter(|(_, d)| d.is_empty())
        .map(|(k, _)| k.clone())
        .collect();
    let mut level = 0usize;
    while !frontier.is_empty() {
        for id in &frontier {
            topo_levels.insert(id.clone(), level);
        }
        let current: BTreeSet<String> = frontier.iter().cloned().collect();
        for deps in remaining_deps.values_mut() {
            deps.retain(|d| !current.contains(d));
        }
        frontier = remaining_deps
            .iter()
            .filter(|(k, d)| !topo_levels.contains_key(*k) && d.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        level += 1;
    }

    let mut rev_adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for t in tasks {
        if !healthy.contains(&t.id) {
            continue;
        }
        for dep in &t.deps {
            if healthy.contains(dep) {
                rev_adj.entry(dep.clone()).or_default().push(t.id.clone());
            }
        }
    }
    let mut downstream_fanout: BTreeMap<String, usize> = BTreeMap::new();
    for id in &healthy {
        let mut seen = BTreeSet::new();
        let mut queue = rev_adj.get(id).cloned().unwrap_or_default();
        while let Some(nxt) = queue.pop() {
            if healthy.contains(&nxt) && seen.insert(nxt.clone()) {
                for dep in rev_adj.get(&nxt).into_iter().flatten() {
                    if healthy.contains(dep) {
                        queue.push(dep.clone());
                    }
                }
            }
        }
        downstream_fanout.insert(id.clone(), seen.len());
    }

    if !out.duplicate_ids.is_empty() {
        out.diagnostics.push(diag(
            "duplicate_task_id",
            "plan",
            format!("重复任务 ID：{:?}", out.duplicate_ids),
        ));
    }
    if !missing.is_empty() {
        out.missing_dependencies = missing.into_iter().collect();
        out.diagnostics.push(diag(
            "missing_dependency",
            "plan",
            format!("缺失依赖：{:?}", out.missing_dependencies),
        ));
    }
    out.self_loops = self_loops.into_iter().collect();
    if !out.self_loops.is_empty() {
        out.diagnostics.push(diag(
            "self_loop",
            "plan",
            format!("自环任务：{:?}", out.self_loops),
        ));
    }
    out.cycle_members = cycles.into_iter().collect();
    if !out.cycle_members.is_empty() {
        out.diagnostics.push(diag(
            "dependency_cycle",
            "plan",
            format!("依赖环路涉及任务：{:?}", out.cycle_members),
        ));
    }
    out.anomalous_tasks = anomalous.into_iter().collect();
    out.topo_levels = topo_levels;
    out.downstream_fanout = downstream_fanout;
    out
}

// ---------------------------------------------------------------------------
// 计划 diff 与落盘
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    pub needs_recheck: Vec<String>,
    pub unchanged: Vec<String>,
}

pub fn diff_plans(previous: &NormalizedPlan, current: &NormalizedPlan) -> PlanDiff {
    let prev_map: BTreeMap<&str, &NormalizedTask> =
        previous.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let curr_map: BTreeMap<&str, &NormalizedTask> =
        current.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    for (id, cur) in &curr_map {
        match prev_map.get(id) {
            None => added.push((*id).to_string()),
            Some(prev) if prev.task_digest != cur.task_digest || prev.deps != cur.deps => {
                changed.push((*id).to_string());
            }
            _ => {}
        }
    }
    for id in prev_map.keys() {
        if !curr_map.contains_key(id) {
            removed.push((*id).to_string());
        }
    }

    // 变动节点沿 current 依赖边的下游传递依赖
    let mut needs: BTreeSet<String> = changed.iter().cloned().collect();
    let mut frontier: Vec<String> = changed.clone();
    while let Some(cur) = frontier.pop() {
        for t in &current.tasks {
            if t.deps.contains(&cur) && needs.insert(t.id.clone()) {
                frontier.push(t.id.clone());
            }
        }
    }
    let added_set: BTreeSet<String> = added.iter().cloned().collect();
    let unchanged: Vec<String> = curr_map
        .keys()
        .filter(|id| !needs.contains(**id) && !added_set.contains(**id))
        .map(|id| (*id).to_string())
        .collect();

    PlanDiff {
        added,
        removed,
        changed,
        needs_recheck: needs.into_iter().collect(),
        unchanged,
    }
}

fn run_plans_dir(cwd: &Path, run_id: &str) -> Result<PathBuf> {
    let slug = validate_safe_slug(run_id)?;
    Ok(cwd
        .join(".preen")
        .join("flow")
        .join("runs")
        .join(slug)
        .join("plans"))
}

pub fn save_normalized_plan(
    cwd: &Path,
    run_id: &str,
    rev: u64,
    plan: &NormalizedPlan,
) -> Result<PathBuf> {
    let dir = run_plans_dir(cwd, run_id)?;
    let path = dir.join(format!("{rev}.json"));
    let mut to_save = plan.clone();
    to_save.plan_rev = Some(rev);
    let body = serde_json::to_string_pretty(&to_save).context("序列化规范化计划失败")?;
    atomic_write_str(&path, &body)?;
    Ok(path)
}

pub fn load_normalized_plan(cwd: &Path, run_id: &str, rev: Option<u64>) -> Result<NormalizedPlan> {
    let dir = run_plans_dir(cwd, run_id)?;
    let target_rev = match rev {
        Some(r) => r,
        None => {
            let rd =
                fs::read_dir(&dir).with_context(|| format!("计划目录不存在：{}", dir.display()))?;
            let mut max_rev: Option<u64> = None;
            for entry in rd.flatten() {
                if let Some(stem) = entry.path().file_stem().and_then(|s| s.to_str())
                    && let Ok(n) = stem.parse::<u64>()
                {
                    max_rev = Some(max_rev.map_or(n, |m| m.max(n)));
                }
            }
            max_rev.context("未找到任何已保存的计划版本")?
        }
    };
    let path = dir.join(format!("{target_rev}.json"));
    let raw =
        fs::read_to_string(&path).with_context(|| format!("读取计划失败：{}", path.display()))?;
    Ok(serde_json::from_str(&raw)?)
}

// ---------------------------------------------------------------------------
// 并行批次与宽度建议
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowMode {
    Lite,
    #[default]
    Std,
    Spec,
}

impl FromStr for FlowMode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lite" => Ok(FlowMode::Lite),
            "std" => Ok(FlowMode::Std),
            "spec" => Ok(FlowMode::Spec),
            other => bail!("未知 FlowMode：`{other}`"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcurrencyPolicy {
    pub mode: FlowMode,
    pub host_slots: Option<usize>,
    pub max_parallel_override: Option<usize>,
    pub model_caps: BTreeMap<String, usize>,
    pub account_caps: BTreeMap<String, usize>,
    pub model_accounts: BTreeMap<String, String>,
    pub observed_active: usize,
    pub unknown_capacity_cap: usize,
    pub std_spec_default_cap: usize,
    pub lite_default_cap: usize,
}

impl Default for ConcurrencyPolicy {
    fn default() -> Self {
        Self {
            mode: FlowMode::Std,
            host_slots: None,
            max_parallel_override: None,
            model_caps: BTreeMap::new(),
            account_caps: BTreeMap::new(),
            model_accounts: BTreeMap::new(),
            observed_active: 0,
            unknown_capacity_cap: 2,
            std_spec_default_cap: 4,
            lite_default_cap: 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchConflict {
    pub task_id: String,
    pub conflicting_with: String,
    pub kind: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedBatch {
    pub batch_index: usize,
    pub tasks: Vec<String>,
    pub width_limit: usize,
    pub conflicts: Vec<BatchConflict>,
    pub deferred_for_capacity: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_direct_suggestions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BatchSuggestion {
    pub batches: Vec<SuggestedBatch>,
    pub diagnostics: Vec<Diagnostic>,
    pub host_direct_suggestions: Vec<String>,
    pub observed_active: usize,
}

fn pair_conflict(a: &NormalizedTask, b: &NormalizedTask) -> Option<BatchConflict> {
    // 依赖关系（直接依赖）
    if a.deps.contains(&b.id) || b.deps.contains(&a.id) {
        return Some(BatchConflict {
            task_id: a.id.clone(),
            conflicting_with: b.id.clone(),
            kind: "dependency".into(),
            detail: format!("{} 与 {} 存在依赖关系", a.id, b.id),
        });
    }
    let ww = any_overlap(&a.write_paths, &b.write_paths);
    if ww {
        let cross_tree = a.workspace_id.is_some()
            && b.workspace_id.is_some()
            && a.workspace_id != b.workspace_id;
        return Some(BatchConflict {
            task_id: a.id.clone(),
            conflicting_with: b.id.clone(),
            kind: if cross_tree {
                "worktree_merge_overlap".into()
            } else {
                "write_write".into()
            },
            detail: format!("{} 与 {} 写集重叠或目录包含", a.id, b.id),
        });
    }
    if any_overlap(&a.write_paths, &b.read_paths) || any_overlap(&b.write_paths, &a.read_paths) {
        return Some(BatchConflict {
            task_id: a.id.clone(),
            conflicting_with: b.id.clone(),
            kind: "write_read".into(),
            detail: format!("{} 与 {} 存在写读冲突", a.id, b.id),
        });
    }
    if a.shared_resources
        .iter()
        .any(|s| b.shared_resources.contains(s))
    {
        return Some(BatchConflict {
            task_id: a.id.clone(),
            conflicting_with: b.id.clone(),
            kind: "shared_resource".into(),
            detail: format!("{} 与 {} 共享独占资源交集", a.id, b.id),
        });
    }
    None
}

pub fn suggest_batches(
    tasks: &[NormalizedTask],
    completed: &BTreeSet<String>,
    policy: &ConcurrencyPolicy,
) -> BatchSuggestion {
    let graph = analyze_task_graph(tasks);
    let mut diagnostics = graph.diagnostics.clone();
    let mut host_direct = Vec::new();
    let by_id: BTreeMap<&str, &NormalizedTask> = {
        let mut m = BTreeMap::new();
        for t in tasks {
            m.entry(t.id.as_str()).or_insert(t);
        }
        m
    };

    let has_known_capacity = !policy.model_caps.is_empty() || !policy.account_caps.is_empty();
    let mut width_limit = match policy.mode {
        FlowMode::Lite => policy.lite_default_cap,
        FlowMode::Std | FlowMode::Spec => {
            if has_known_capacity {
                policy.std_spec_default_cap
            } else {
                policy.unknown_capacity_cap
            }
        }
    };
    if let Some(m) = policy.max_parallel_override {
        width_limit = width_limit.min(m);
    }
    if let Some(h) = policy.host_slots {
        width_limit = width_limit.min(h);
    }
    if width_limit == 0 {
        diagnostics.push(diag_with_suggestion(
            "zero_capacity",
            "batch",
            "计算得到的建议并发宽度为 0",
            "建议主控直做或切换其他模型/账户路线",
        ));
        host_direct.push("并发宽度为 0：建议主控直做或切换其他路线".to_string());
    }

    // 排序：(topo_level ASC, downstream_fanout DESC, batch_preference ASC, id ASC)
    let mut order: Vec<&NormalizedTask> = by_id
        .values()
        .filter(|t| !completed.contains(&t.id) && !graph.anomalous_tasks.contains(&t.id))
        .copied()
        .collect();
    order.sort_by(|a, b| {
        let la = graph.topo_levels.get(&a.id).copied().unwrap_or(0);
        let lb = graph.topo_levels.get(&b.id).copied().unwrap_or(0);
        let fa = graph.downstream_fanout.get(&a.id).copied().unwrap_or(0);
        let fb = graph.downstream_fanout.get(&b.id).copied().unwrap_or(0);
        (
            la,
            std::cmp::Reverse(fa),
            a.batch_preference.unwrap_or(u32::MAX),
            &a.id,
        )
            .cmp(&(
                lb,
                std::cmp::Reverse(fb),
                b.batch_preference.unwrap_or(u32::MAX),
                &b.id,
            ))
    });

    let mut batches: Vec<SuggestedBatch> = Vec::new();
    let mut current = SuggestedBatch {
        batch_index: 0,
        tasks: Vec::new(),
        width_limit,
        conflicts: Vec::new(),
        deferred_for_capacity: Vec::new(),
        host_direct_suggestions: Vec::new(),
    };
    let new_batch = |index: usize| SuggestedBatch {
        batch_index: index,
        tasks: Vec::new(),
        width_limit,
        conflicts: Vec::new(),
        deferred_for_capacity: Vec::new(),
        host_direct_suggestions: Vec::new(),
    };
    let mut pending: Vec<&NormalizedTask> = order.to_vec();
    let mut scheduled: BTreeSet<String> = completed.clone();
    let mut deferred_ids: BTreeSet<String> = BTreeSet::new();
    let mut safety_passes = 0usize;

    while !pending.is_empty() {
        safety_passes += 1;
        if safety_passes > 10_000 {
            break;
        }

        // 先独立处理缺少范围且依赖已满足的任务：单独成批（零并发宽度时不排执行批）
        if let Some(pos) = pending.iter().position(|t| {
            width_limit > 0 && t.scope_missing && t.deps.iter().all(|d| scheduled.contains(d))
        }) {
            let isolated = pending.remove(pos);
            diagnostics.push(diag_with_suggestion(
                "missing_scope",
                &isolated.id,
                "任务 read/write/create 均为空，无法静态判定写冲突",
                "建议单独成批串行执行或由宿主补充明确作用域",
            ));
            let mut single = new_batch(batches.len());
            single.tasks.push(isolated.id.clone());
            single.width_limit = 1;
            scheduled.insert(isolated.id.clone());
            batches.push(single);
            continue;
        }

        let mut model_remaining = policy.model_caps.clone();
        let mut account_remaining = policy.account_caps.clone();
        let mut next_pending: Vec<&NormalizedTask> = Vec::new();
        let mut progressed = false;

        let iter_list = std::mem::take(&mut pending);
        for task in iter_list {
            if task.scope_missing
                || !task.deps.iter().all(|d| scheduled.contains(d))
                || current.tasks.len() >= width_limit
                || width_limit == 0
            {
                next_pending.push(task);
                continue;
            }
            // 模型/账户余量检查
            let mut zero_cap_reason: Option<String> = None;
            if let Some(model) = &task.model {
                if let Some(rem) = model_remaining.get_mut(model)
                    && *rem == 0
                {
                    zero_cap_reason = Some(format!("模型 `{model}` 建议剩余并发为 0"));
                }
                if zero_cap_reason.is_none()
                    && let Some(acct) = policy.model_accounts.get(model)
                    && let Some(rem) = account_remaining.get_mut(acct)
                    && *rem == 0
                {
                    zero_cap_reason =
                        Some(format!("模型 `{model}` 关联账户 `{acct}` 建议剩余并发为 0"));
                }
            }
            if let Some(reason) = zero_cap_reason {
                let msg = format!("{}：建议主控直做或切换其他路线", reason);
                deferred_ids.insert(task.id.clone());
                current.deferred_for_capacity.push(task.id.clone());
                current.host_direct_suggestions.push(msg.clone());
                host_direct.push(msg.clone());
                diagnostics.push(diag_with_suggestion(
                    "model_capacity_zero",
                    &task.id,
                    reason,
                    "主控直做或切换其他路线",
                ));
                progressed = true; // 已归入本批的容量延期说明，不再重复扫描本任务
                continue;
            }

            let placed: Vec<&NormalizedTask> =
                current.tasks.iter().map(|id| by_id[id.as_str()]).collect();
            let conflict = placed.iter().find_map(|other| pair_conflict(task, other));
            if let Some(mut c) = conflict {
                c.task_id = task.id.clone();
                c.conflicting_with = placed
                    .iter()
                    .find(|o| pair_conflict(task, o).is_some())
                    .map(|o| o.id.clone())
                    .unwrap_or(c.conflicting_with);
                if c.kind == "worktree_merge_overlap" {
                    diagnostics.push(diag_with_suggestion(
                        "worktree_merge_overlap",
                        format!("{},{}", task.id, c.conflicting_with),
                        "不同工作树写目标重叠，并行后合并存在冲突风险",
                        "建议串行或人工确认合并",
                    ));
                }
                current.conflicts.push(c);
                next_pending.push(task);
            } else {
                if let Some(model) = &task.model {
                    if let Some(rem) = model_remaining.get_mut(model) {
                        *rem = rem.saturating_sub(1);
                    }
                    if let Some(acct) = policy.model_accounts.get(model)
                        && let Some(rem) = account_remaining.get_mut(acct)
                    {
                        *rem = rem.saturating_sub(1);
                    }
                }
                current.tasks.push(task.id.clone());
                progressed = true;
            }
        }

        if current.tasks.is_empty() && current.deferred_for_capacity.is_empty() {
            // width_limit == 0 时仍保留一个空批标记；其余无进展情形直接结束避免空转
            if width_limit == 0 {
                current.batch_index = batches.len();
                current.width_limit = 0;
                batches.push(current);
            }
            break;
        }

        current.batch_index = batches.len();
        if current.tasks.is_empty() {
            // 仅有容量延期说明的空批不虚标宽度
            current.width_limit = 0;
        } else if !current.deferred_for_capacity.is_empty() {
            // 模型/账户容量成为瓶颈时对齐本批实际可容纳上限
            current.width_limit = current.width_limit.min(current.tasks.len());
        }
        for id in &current.tasks {
            scheduled.insert(id.clone());
        }
        batches.push(current);
        current = new_batch(batches.len());
        pending = next_pending;
        if !progressed && pending.is_empty() {
            break;
        }
    }

    // 收敛因容量延期（含 width_limit == 0）及其下游传递依赖未调度的任务，杜绝静默丢失
    let already_deferred: BTreeSet<String> = batches
        .iter()
        .flat_map(|b| b.deferred_for_capacity.iter().cloned())
        .collect();
    let remaining: Vec<&NormalizedTask> = order
        .iter()
        .copied()
        .filter(|t| !scheduled.contains(&t.id) && !already_deferred.contains(&t.id))
        .collect();
    if !remaining.is_empty() {
        let mut closure_set: BTreeSet<String> = deferred_ids.clone();
        if width_limit == 0 {
            for t in &remaining {
                closure_set.insert(t.id.clone());
            }
        }
        loop {
            let mut changed = false;
            for t in &remaining {
                if !closure_set.contains(&t.id) && t.deps.iter().any(|d| closure_set.contains(d)) {
                    closure_set.insert(t.id.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let newly_deferred: Vec<&NormalizedTask> = remaining
            .iter()
            .copied()
            .filter(|t| closure_set.contains(&t.id))
            .collect();
        if !newly_deferred.is_empty() {
            if batches.is_empty() {
                let mut carrier = new_batch(0);
                carrier.width_limit = 0;
                batches.push(carrier);
            }
            let last = batches.last_mut().unwrap();
            for t in newly_deferred {
                if !last.deferred_for_capacity.contains(&t.id) {
                    last.deferred_for_capacity.push(t.id.clone());
                }
                if t.scope_missing {
                    diagnostics.push(diag_with_suggestion(
                        "missing_scope",
                        &t.id,
                        "任务 read/write/create 均为空，且容量延期无法单独成批",
                        "建议主控直做或由宿主补充明确作用域",
                    ));
                }
                let (code, msg) = if width_limit == 0 {
                    (
                        "zero_capacity",
                        format!(
                            "并发宽度为 0，任务 `{}` 无法调度：建议主控直做或切换路线",
                            t.id
                        ),
                    )
                } else {
                    (
                        "capacity_deferred_downstream",
                        format!(
                            "任务 `{}` 的上游依赖因容量不足延期，本任务无法调度：建议主控直做或切换路线",
                            t.id
                        ),
                    )
                };
                diagnostics.push(diag_with_suggestion(
                    code,
                    &t.id,
                    msg.clone(),
                    "主控直做或切换其他模型/账户路线",
                ));
                if !last.host_direct_suggestions.contains(&msg) {
                    last.host_direct_suggestions.push(msg.clone());
                }
                if !host_direct.contains(&msg) {
                    host_direct.push(msg);
                }
            }
            if last.tasks.is_empty() {
                last.width_limit = 0;
            }
        }
    }

    BatchSuggestion {
        batches,
        diagnostics,
        host_direct_suggestions: host_direct,
        observed_active: policy.observed_active,
    }
}

// ---------------------------------------------------------------------------
// 不可变事件存储
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEvent {
    pub schema_version: String,
    pub run_id: String,
    pub source_id: String,
    pub event_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_seq: Option<u64>,
    pub kind: String,
    pub occurred_at: String,
    pub recorded_at: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RecordOutcome {
    Recorded {
        path: PathBuf,
        key: String,
    },
    Deduplicated {
        path: PathBuf,
        key: String,
    },
    Conflict {
        path: PathBuf,
        key: String,
        reason: String,
    },
}

fn find_sensitive_key(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if SENSITIVE_KEYS.contains(&k.to_ascii_lowercase().as_str()) {
                    return Some(k.clone());
                }
                if let Some(found) = find_sensitive_key(v) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_sensitive_key),
        _ => None,
    }
}

fn comparable_event_json(event: &TaskEvent) -> Value {
    let mut v = serde_json::to_value(event).unwrap_or(Value::Null);
    if let Some(obj) = v.as_object_mut() {
        obj.remove("recorded_at");
    }
    v
}

fn publish_event_atomically(tmp: &Path, target: &Path) -> io::Result<()> {
    fs::hard_link(tmp, target)
}

pub fn record_task_event(cwd: &Path, event: &TaskEvent) -> Result<RecordOutcome> {
    let run_slug = validate_safe_slug(&event.run_id)?;
    if event.source_id.trim().is_empty() || event.event_id.trim().is_empty() {
        bail!("source_id 与 event_id 不能为空");
    }
    if !VALID_EVENT_KINDS.contains(&event.kind.as_str()) {
        bail!("非法事件 kind：`{}`", event.kind);
    }
    if event.schema_version != FLOW_TASKS_SCHEMA_VERSION {
        bail!("不支持的 schema_version：`{}`", event.schema_version);
    }
    if let Some(key) = find_sensitive_key(&event.payload) {
        bail!("事件 payload 包含禁止落盘的敏感/冗余字段：`{key}`");
    }

    let dir = cwd
        .join(".preen")
        .join("flow")
        .join("runs")
        .join(run_slug)
        .join("events");
    fs::create_dir_all(&dir).with_context(|| format!("创建事件目录失败：{}", dir.display()))?;
    let key = sha256_hex(&format!("{}\0{}", event.source_id, event.event_id));
    let target = dir.join(format!("{key}.json"));
    let content = serde_json::to_string_pretty(event)?;

    let nonce = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let tmp = dir.join(format!(".tmp.{}.{}.json", std::process::id(), nonce));
    {
        let mut f = fs::File::create(&tmp)
            .with_context(|| format!("创建事件临时文件失败：{}", tmp.display()))?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }

    let classify_existing = |existing_raw: &str| -> RecordOutcome {
        let existing_val: Value = serde_json::from_str(existing_raw).unwrap_or(Value::Null);
        let mut existing_cmp = existing_val.clone();
        if let Some(obj) = existing_cmp.as_object_mut() {
            obj.remove("recorded_at");
        }
        let new_cmp = comparable_event_json(event);
        if existing_cmp == new_cmp {
            RecordOutcome::Deduplicated {
                path: target.clone(),
                key: key.clone(),
            }
        } else {
            RecordOutcome::Conflict {
                path: target.clone(),
                key: key.clone(),
                reason: "event_conflict：同一 source_id + event_id 对应不同内容，保留原件".into(),
            }
        }
    };

    match publish_event_atomically(&tmp, &target) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(RecordOutcome::Recorded { path: target, key })
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            let existing = fs::read_to_string(&target).context("读取已存在事件失败")?;
            Ok(classify_existing(&existing))
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e).context("原子不覆盖发布事件失败（文件系统不支持 hard_link 或权限不足）；已清理临时文件，未写入不完整正式事件")
        }
    }
}

pub fn load_task_events(cwd: &Path, run_id: &str) -> (Vec<TaskEvent>, Vec<Diagnostic>) {
    let mut events = Vec::new();
    let mut diagnostics = Vec::new();
    let Ok(slug) = validate_safe_slug(run_id) else {
        diagnostics.push(diag("invalid_run_id", run_id, "run_id 不合法"));
        return (events, diagnostics);
    };
    let dir = cwd
        .join(".preen")
        .join("flow")
        .join("runs")
        .join(slug)
        .join("events");
    let Ok(rd) = fs::read_dir(&dir) else {
        return (events, diagnostics);
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp.") || name.starts_with('.') {
            continue;
        }
        if !name.ends_with(".json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(entry.path()) else {
            diagnostics.push(diag(
                "event_read_error",
                &name,
                "无法读取事件文件，保留原件并跳过",
            ));
            continue;
        };
        match serde_json::from_str::<TaskEvent>(&raw) {
            Ok(ev) if ev.schema_version == FLOW_TASKS_SCHEMA_VERSION => events.push(ev),
            Ok(ev) => {
                diagnostics.push(diag(
                    "unsupported_schema_version",
                    &name,
                    format!(
                        "事件 schema_version `{}` 不支持，跳过解释",
                        ev.schema_version
                    ),
                ));
            }
            Err(err) => {
                diagnostics.push(diag(
                    "event_parse_error",
                    &name,
                    format!("事件解析失败，保留原件并跳过：{err}"),
                ));
            }
        }
    }
    events.sort_by(|a, b| {
        (
            &a.source_id,
            a.source_seq.unwrap_or(0),
            &a.occurred_at,
            &a.recorded_at,
            &a.event_id,
        )
            .cmp(&(
                &b.source_id,
                b.source_seq.unwrap_or(0),
                &b.occurred_at,
                &b.recorded_at,
                &b.event_id,
            ))
    });
    (events, diagnostics)
}

// ---------------------------------------------------------------------------
// 兼容旧回执与 join.json
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LegacyReceipt {
    pub task_id: String,
    pub attempt: u32,
    pub path: PathBuf,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyJoinFile {
    pub sources: BTreeMap<String, u32>,
    #[serde(default)]
    pub test_focus: String,
}

fn is_within_canonical(root: &Path, path: &Path) -> bool {
    match fs::canonicalize(path) {
        Ok(canon) => canon.starts_with(root),
        Err(_) => false,
    }
}

pub fn load_legacy_receipts(
    artifact_root: &Path,
) -> (BTreeMap<String, Vec<LegacyReceipt>>, Vec<Diagnostic>) {
    let mut out: BTreeMap<String, Vec<LegacyReceipt>> = BTreeMap::new();
    let mut diagnostics = Vec::new();
    let Ok(root_canon) = fs::canonicalize(artifact_root) else {
        return (out, diagnostics);
    };
    let workers_dir = artifact_root.join("workers");
    let Ok(task_dirs) = fs::read_dir(&workers_dir) else {
        return (out, diagnostics);
    };
    for task_entry in task_dirs.flatten() {
        let tid = task_entry.file_name().to_string_lossy().into_owned();
        if !task_entry
            .file_type()
            .map(|ft| ft.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let Ok(attempt_dirs) = fs::read_dir(task_entry.path()) else {
            continue;
        };
        for att_entry in attempt_dirs.flatten() {
            let att_name = att_entry.file_name().to_string_lossy().into_owned();
            let Ok(attempt_num) = att_name.parse::<u32>() else {
                continue;
            };
            if !att_entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                continue;
            }
            let result_path = att_entry.path().join("result.json");
            if !result_path.exists() {
                continue;
            }
            if !is_within_canonical(&root_canon, &result_path) {
                diagnostics.push(diag(
                    "receipt_symlink_escape",
                    result_path.display().to_string(),
                    "回执路径为符号链接或解析后越界，拒绝读取",
                ));
                continue;
            }
            let Ok(raw) = fs::read_to_string(&result_path) else {
                continue;
            };
            match serde_json::from_str::<Value>(&raw) {
                Ok(val) => {
                    let val_tid = val.get("task_id").and_then(Value::as_str);
                    if let Some(vt) = val_tid
                        && vt != tid
                    {
                        diagnostics.push(diag(
                            "receipt_task_id_mismatch",
                            result_path.display().to_string(),
                            format!("回执 task_id `{vt}` 与目录 `{tid}` 不一致"),
                        ));
                        continue;
                    }
                    if let Some(va) = val.get("attempt").and_then(Value::as_u64)
                        && va as u32 != attempt_num
                    {
                        diagnostics.push(diag(
                            "receipt_attempt_mismatch",
                            result_path.display().to_string(),
                            "回执 attempt 与目录序号不一致",
                        ));
                        continue;
                    }
                    let rec = LegacyReceipt {
                        task_id: tid.clone(),
                        attempt: attempt_num,
                        path: result_path,
                        value: val,
                    };
                    out.entry(tid.clone()).or_default().push(rec);
                }
                Err(e) => diagnostics.push(diag(
                    "receipt_parse_error",
                    result_path.display().to_string(),
                    format!("回执 JSON 解析失败：{e}"),
                )),
            }
        }
    }
    for (tid, list) in &out {
        let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
        for r in list {
            *counts.entry(r.attempt).or_default() += 1;
        }
        for (att, cnt) in counts {
            if cnt > 1 {
                diagnostics.push(diag_with_suggestion(
                    "ambiguous_attempt_dir",
                    format!("{tid}/{att}"),
                    format!(
                        "任务 `{tid}` 的 attempt {att} 对应 {cnt} 个不同 attempt 目录（如 01 与 1）"
                    ),
                    "请核实并清理重复的 attempt 目录后重试",
                ));
            }
        }
    }
    for list in out.values_mut() {
        list.sort_by(|a, b| a.attempt.cmp(&b.attempt).then_with(|| a.path.cmp(&b.path)));
    }
    (out, diagnostics)
}

pub fn load_legacy_join(artifact_root: &Path) -> Option<LegacyJoinFile> {
    let path = artifact_root.join("join.json");
    if !path.exists() || fs::symlink_metadata(&path).ok()?.file_type().is_symlink() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

// ---------------------------------------------------------------------------
// 派生任务/尝试视图
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttemptView {
    pub task_id: String,
    pub attempt: u32,
    pub status: String,
    pub verification_status: String,
    pub instances: Vec<String>,
    pub duplicate_claim: bool,
    pub model: Option<String>,
    pub workspace_id: Option<String>,
    pub plan_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_digest: Option<String>,
    pub prompt_digest: Option<String>,
    pub receipt_path: Option<String>,
    pub files: Vec<String>,
    pub ac: Vec<String>,
    pub checks_summary: Option<String>,
    pub why: Option<String>,
    pub root_cause: Option<String>,
    pub retry_of: Option<u32>,
    pub fix_note: Option<String>,
    pub last_observed_at: Option<String>,
    pub ambiguous: bool,
    pub ambiguity_reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskView {
    pub task_id: String,
    pub status: String,
    pub attempts: Vec<AttemptView>,
}

fn payload_attempt(v: &Value) -> Option<u32> {
    v.get("attempt").and_then(Value::as_u64).map(|n| n as u32)
}

fn payload_task_id(v: &Value) -> Option<&str> {
    v.get("task_id").and_then(Value::as_str)
}

fn strings_from_value(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn opt_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string)
}

pub fn derive_task_views(
    tasks: &[NormalizedTask],
    events: &[TaskEvent],
    legacy: &BTreeMap<String, Vec<LegacyReceipt>>,
    current_plan_digest: &str,
) -> (Vec<TaskView>, Vec<Diagnostic>) {
    let mut diagnostics = Vec::new();
    let mut all_task_ids: BTreeSet<String> = tasks.iter().map(|t| t.id.clone()).collect();
    for k in legacy.keys() {
        all_task_ids.insert(k.clone());
    }
    for ev in events {
        if let Some(tid) = payload_task_id(&ev.payload) {
            all_task_ids.insert(tid.to_string());
        }
    }

    let mut task_views = Vec::new();
    for tid in all_task_ids {
        let mut attempts: BTreeMap<u32, AttemptView> = BTreeMap::new();
        let mut terminal_sigs: HashMap<u32, BTreeSet<String>> = HashMap::new();
        let mut reported_at: HashMap<u32, String> = HashMap::new();
        let mut event_reported: BTreeSet<u32> = BTreeSet::new();
        let mut dispatch_at: BTreeMap<u32, String> = BTreeMap::new();

        fn new_attempt(tid: &str, att: u32) -> AttemptView {
            AttemptView {
                task_id: tid.to_string(),
                attempt: att,
                status: "observed".into(),
                verification_status: "independent_unverified".into(),
                instances: Vec::new(),
                duplicate_claim: false,
                model: None,
                workspace_id: None,
                plan_digest: None,
                task_digest: None,
                prompt_digest: None,
                receipt_path: None,
                files: Vec::new(),
                ac: Vec::new(),
                checks_summary: None,
                why: None,
                root_cause: None,
                retry_of: None,
                fix_note: None,
                last_observed_at: None,
                ambiguous: false,
                ambiguity_reasons: Vec::new(),
            }
        }
        fn upsert_attempt<'a>(
            attempts: &'a mut BTreeMap<u32, AttemptView>,
            att: u32,
            tid: &str,
        ) -> &'a mut AttemptView {
            attempts.entry(att).or_insert_with(|| new_attempt(tid, att))
        }

        for ev in events {
            if payload_task_id(&ev.payload) != Some(tid.as_str()) {
                continue;
            }
            let Some(att) = payload_attempt(&ev.payload) else {
                continue;
            };
            let view = upsert_attempt(&mut attempts, att, &tid);
            let is_newer_obs = view
                .last_observed_at
                .as_deref()
                .map(|old| ev.occurred_at.as_str() > old)
                .unwrap_or(true);
            if is_newer_obs {
                view.last_observed_at = Some(ev.occurred_at.clone());
            }
            let p = &ev.payload;
            match ev.kind.as_str() {
                "task.dispatched" => {
                    if view.status == "observed" || view.status == "dispatched" {
                        view.status = "dispatched".into();
                    }
                    let inst = opt_str(p.get("instance_id"))
                        .or_else(|| opt_str(p.get("instance")))
                        .unwrap_or_else(|| ev.source_id.clone());
                    if !view.instances.contains(&inst) {
                        view.instances.push(inst);
                    }
                    if let Some(m) = opt_str(p.get("model")) {
                        view.model = Some(m);
                    }
                    if let Some(w) = opt_str(p.get("workspace_id")) {
                        view.workspace_id = Some(w);
                    }
                    if let Some(pd) = opt_str(p.get("plan_digest")) {
                        view.plan_digest = Some(pd);
                    }
                    if let Some(td) = opt_str(p.get("task_digest")) {
                        view.task_digest = Some(td);
                    }
                    if let Some(pd) = opt_str(p.get("prompt_digest")) {
                        view.prompt_digest = Some(pd);
                    }
                    if let Some(r) = p.get("retry_of").and_then(Value::as_u64) {
                        view.retry_of = Some(r as u32);
                    }
                    if let Some(f) = opt_str(p.get("fix_note")) {
                        view.fix_note = Some(f);
                    }
                    let entry = dispatch_at.entry(att).or_default();
                    if ev.occurred_at > *entry {
                        *entry = ev.occurred_at.clone();
                    }
                }
                "task.reported" => {
                    view.status = "reported".into();
                    event_reported.insert(att);
                    let receipt_ref =
                        opt_str(p.get("receipt_path")).or_else(|| opt_str(p.get("receipt")));
                    if let Some(rr) = receipt_ref {
                        if let Some(existing) = &view.receipt_path
                            && existing != &rr
                        {
                            view.ambiguous = true;
                            if !view
                                .ambiguity_reasons
                                .contains(&"multiple_reported_receipts".to_string())
                            {
                                view.ambiguity_reasons
                                    .push("multiple_reported_receipts".into());
                            }
                        }
                        view.receipt_path = Some(rr);
                    }
                    let files = strings_from_value(p.get("files"));
                    if !files.is_empty() {
                        let norm_set = |fs: &[String]| -> BTreeSet<String> {
                            fs.iter().map(|f| normalize_rel_string(f).0).collect()
                        };
                        if !view.files.is_empty() && norm_set(&view.files) != norm_set(&files) {
                            view.ambiguous = true;
                            if !view
                                .ambiguity_reasons
                                .contains(&"conflicting_reported_files".to_string())
                            {
                                view.ambiguity_reasons
                                    .push("conflicting_reported_files".into());
                            }
                        }
                        if view.files.is_empty() {
                            view.files = files;
                        }
                    }
                    let ac = strings_from_value(p.get("ac"));
                    if !ac.is_empty() {
                        view.ac = ac;
                    }
                    if let Some(c) = opt_str(p.get("checks_summary")) {
                        view.checks_summary = Some(c);
                    }
                    if let Some(w) = opt_str(p.get("why")) {
                        view.why = Some(w);
                    }
                    if let Some(f) = opt_str(p.get("fix_note")) {
                        view.fix_note = Some(f);
                    }
                    if let Some(m) = opt_str(p.get("model")) {
                        view.model = Some(m);
                    }
                    if let Some(w) = opt_str(p.get("workspace_id")) {
                        view.workspace_id = Some(w);
                    }
                    if let Some(pd) = opt_str(p.get("plan_digest")) {
                        view.plan_digest = Some(pd);
                    }
                    if let Some(td) = opt_str(p.get("task_digest")) {
                        view.task_digest = Some(td);
                    }
                    if let Some(pd) = opt_str(p.get("prompt_digest")) {
                        view.prompt_digest = Some(pd);
                    }
                    terminal_sigs
                        .entry(att)
                        .or_default()
                        .insert("reported".to_string());
                    let ts = reported_at.entry(att).or_default();
                    if ev.occurred_at > *ts {
                        *ts = ev.occurred_at.clone();
                    }
                }
                "task.failed" | "task.cancelled" => {
                    let st = if ev.kind == "task.failed" {
                        "failed"
                    } else {
                        "cancelled"
                    };
                    let rc = opt_str(p.get("root_cause")).or_else(|| opt_str(p.get("why")));
                    let sig = format!("{st}:{rc:?}");
                    terminal_sigs.entry(att).or_default().insert(sig);
                    if view.status == "observed"
                        || view.status == "dispatched"
                        || (view.status == "reported"
                            && ev.occurred_at > reported_at.get(&att).cloned().unwrap_or_default())
                    {
                        // 若已有冲突终态，后面统一标歧义
                        if view.status != "reported" {
                            view.status = st.into();
                        }
                    }
                    if view.root_cause.is_none() {
                        view.root_cause = rc;
                    }
                    if let Some(w) = opt_str(p.get("why")) {
                        view.why = Some(w);
                    }
                }
                _ => {}
            }
        }

        // 合并 legacy 回执
        if let Some(recs) = legacy.get(&tid) {
            let mut by_att: BTreeMap<u32, Vec<&LegacyReceipt>> = BTreeMap::new();
            for rec in recs {
                by_att.entry(rec.attempt).or_default().push(rec);
            }
            for (att, group) in by_att {
                let group_len = group.len();
                let dup_dir = group_len > 1;
                if dup_dir {
                    diagnostics.push(diag_with_suggestion(
                        "ambiguous_attempt_dir",
                        format!("{tid}/{att}"),
                        format!(
                            "任务 `{tid}` 的 attempt {att} 对应 {group_len} 份来自不同目录的回执"
                        ),
                        "请核实重复 attempt 目录并通过 --selected 或 join.recorded 指定",
                    ));
                }
                for (idx, rec) in group.into_iter().enumerate() {
                    let view = upsert_attempt(&mut attempts, rec.attempt, &tid);
                    let rec_status = opt_str(rec.value.get("status"))
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if dup_dir {
                        view.ambiguous = true;
                        if !view
                            .ambiguity_reasons
                            .contains(&"duplicate_attempt_dir".to_string())
                        {
                            view.ambiguity_reasons.push("duplicate_attempt_dir".into());
                        }
                    } else if event_reported.contains(&att) {
                        // 对照事件回报与磁盘回执实质内容：一致或互补则正常合并
                        let rec_files = strings_from_value(rec.value.get("files"));
                        let norm_set = |fs: &[String]| -> BTreeSet<String> {
                            fs.iter().map(|f| normalize_rel_string(f).0).collect()
                        };
                        let ev_f = norm_set(&view.files);
                        let lg_f = norm_set(&rec_files);
                        let files_conflict = !ev_f.is_empty() && !lg_f.is_empty() && ev_f != lg_f;
                        let status_conflict =
                            matches!(view.status.as_str(), "failed" | "cancelled")
                                || (matches!(rec_status.as_str(), "failed" | "cancelled")
                                    && view.status == "reported");
                        if files_conflict || status_conflict {
                            view.ambiguous = true;
                            if !view
                                .ambiguity_reasons
                                .contains(&"legacy_and_event_receipt".to_string())
                            {
                                view.ambiguity_reasons
                                    .push("legacy_and_event_receipt".into());
                            }
                        }
                    }
                    if view.status == "observed" || view.status == "dispatched" {
                        view.status = match rec_status.as_str() {
                            "failed" | "error" => "failed".into(),
                            "cancelled" | "canceled" => "cancelled".into(),
                            "blocked" => "failed".into(),
                            _ => "reported".into(),
                        };
                    }
                    if view.receipt_path.is_none() || idx == 0 {
                        view.receipt_path = Some(rec.path.to_string_lossy().into_owned());
                    }
                    if view.files.is_empty() {
                        view.files = strings_from_value(rec.value.get("files"));
                    }
                    if view.ac.is_empty() {
                        view.ac = strings_from_value(rec.value.get("ac"));
                    }
                    if view.checks_summary.is_none() {
                        view.checks_summary = opt_str(rec.value.get("checks_summary"))
                            .or_else(|| opt_str(rec.value.get("checks")));
                    }
                    if view.why.is_none() {
                        view.why = opt_str(rec.value.get("why"));
                    }
                    if view.root_cause.is_none() {
                        view.root_cause = opt_str(rec.value.get("root_cause"));
                    }
                    if view.fix_note.is_none() {
                        view.fix_note = opt_str(rec.value.get("fix_note"));
                    }
                    if view.model.is_none() {
                        view.model = opt_str(rec.value.get("model"));
                    }
                    if view.workspace_id.is_none() {
                        view.workspace_id = opt_str(rec.value.get("workspace_id"));
                    }
                    if view.plan_digest.is_none() {
                        view.plan_digest = opt_str(rec.value.get("plan_digest"));
                    }
                    if view.task_digest.is_none() {
                        view.task_digest = opt_str(rec.value.get("task_digest"));
                    }
                    if view.prompt_digest.is_none() {
                        view.prompt_digest = opt_str(rec.value.get("prompt_digest"));
                    }
                    if view.retry_of.is_none() {
                        view.retry_of = rec
                            .value
                            .get("retry_of")
                            .and_then(Value::as_u64)
                            .map(|n| n as u32);
                    }
                    if idx == 0 {
                        let ts = reported_at.entry(rec.attempt).or_default();
                        let legacy_ts =
                            opt_str(Some(&rec.value).and_then(|v| {
                                v.get("completed_at").or_else(|| v.get("reported_at"))
                            }))
                            .unwrap_or_default();
                        if legacy_ts > *ts {
                            *ts = legacy_ts;
                        }
                    }
                }
            }
        }

        let max_dispatched_attempt = dispatch_at.keys().next_back().copied();
        let mut sorted_attempts: Vec<AttemptView> = attempts.into_values().collect();
        for view in &mut sorted_attempts {
            view.instances.sort();
            view.instances.dedup();
            if view.instances.len() > 1 {
                view.duplicate_claim = true;
                view.ambiguous = true;
                if !view
                    .ambiguity_reasons
                    .contains(&"duplicate_claim".to_string())
                {
                    view.ambiguity_reasons.push("duplicate_claim".into());
                }
                diagnostics.push(diag_with_suggestion(
                    "duplicate_dispatch_claim",
                    format!("{}/{}", tid, view.attempt),
                    format!(
                        "任务 `{tid}` attempt {} 被多个实例重复认领（instance_id: {}）",
                        view.attempt,
                        view.instances.join(", ")
                    ),
                    "请核实各实例回执并通过 --selected 或 join.recorded 指定",
                ));
            }
            if let Some(sigs) = terminal_sigs.get(&view.attempt)
                && sigs.len() > 1
            {
                view.ambiguous = true;
                view.ambiguity_reasons
                    .push("conflicting_terminal_events".into());
            }
            if let (Some(max_att), Some(disp_ts)) = (
                max_dispatched_attempt,
                dispatch_at.get(&max_dispatched_attempt.unwrap_or(0)),
            ) && view.attempt < max_att
                && let Some(rep_ts) = reported_at.get(&view.attempt)
                && !rep_ts.is_empty()
                && rep_ts > disp_ts
            {
                view.ambiguity_reasons
                    .push("late_receipt_for_superseded_attempt".into());
            }
            if let Some(pd) = &view.plan_digest
                && !pd.is_empty()
                && pd != current_plan_digest
            {
                view.ambiguity_reasons.push("plan_digest_mismatch".into());
            }
            if view.attempt >= DEFAULT_RETRY_BUDGET && view.status == "failed" {
                diagnostics.push(diag_with_suggestion(
                    "retry_budget_advisory",
                    format!("{}/{}", tid, view.attempt),
                    format!(
                        "第 {} 次尝试失败，已达到默认重试预算参考值 {}",
                        view.attempt, DEFAULT_RETRY_BUDGET
                    ),
                    "建议主控评估根因后决定是否接管、改写任务书或继续重试（Preen 不强制终止）",
                ));
            }
        }

        let task_status = sorted_attempts
            .last()
            .map(|last| last.status.clone())
            .unwrap_or_else(|| "unobserved".to_string());

        task_views.push(TaskView {
            task_id: tid,
            status: task_status,
            attempts: sorted_attempts,
        });
    }

    (task_views, diagnostics)
}

// ---------------------------------------------------------------------------
// 只读 ready 计算
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ReadyView {
    pub ready: Vec<String>,
    pub insufficient_evidence: Vec<String>,
    pub blocked_by_predecessor: Vec<String>,
    pub anomalous: Vec<String>,
    pub completed: Vec<String>,
    pub batches: Vec<SuggestedBatch>,
    pub diagnostics: Vec<Diagnostic>,
}

/// 统一 ready 与 join 的回执摘要判定：task_digest 优先，plan_digest 兜底，均无摘要则兼容。
fn is_stale_attempt(av: &AttemptView, task_digest: &str, plan_digest: &str) -> bool {
    if let Some(td) = av.task_digest.as_deref().filter(|s| !s.is_empty()) {
        td != task_digest
    } else if let Some(pd) = av.plan_digest.as_deref().filter(|s| !s.is_empty()) {
        pd != plan_digest
    } else {
        false
    }
}

pub fn compute_ready_tasks(
    tasks: &[NormalizedTask],
    views: &[TaskView],
    policy: &ConcurrencyPolicy,
    adopted_attempts: Option<&BTreeMap<String, u32>>,
) -> ReadyView {
    let graph = analyze_task_graph(tasks);
    let view_map: BTreeMap<&str, &TaskView> =
        views.iter().map(|v| (v.task_id.as_str(), v)).collect();
    let task_map: BTreeMap<&str, &NormalizedTask> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let plan_digest = compute_plan_digest(tasks);
    let mut ready = Vec::new();
    let mut insufficient = Vec::new();
    let mut blocked = Vec::new();
    let mut completed = Vec::new();
    let anomalous = graph.anomalous_tasks.clone();

    // 判断前驱是否被满足：adopted attempt 必须是 reported、非 ambiguous 且摘要未过期
    let mut valid_adopted: BTreeSet<String> = BTreeSet::new();
    let mut adopted_diags: Vec<Diagnostic> = Vec::new();
    if let Some(map) = adopted_attempts {
        for (dep, adopt) in map {
            if let Some(v) = view_map.get(dep.as_str()) {
                if let Some(av) = v.attempts.iter().find(|a| a.attempt == *adopt) {
                    let td = task_map
                        .get(dep.as_str())
                        .map(|t| t.task_digest.as_str())
                        .unwrap_or("");
                    if is_stale_attempt(av, td, &plan_digest) {
                        adopted_diags.push(diag_with_suggestion(
                            "adopted_attempt_stale",
                            dep.clone(),
                            format!("--selected 指定的 {dep} attempt {adopt} 摘要与当前任务/计划不匹配，未放行后继"),
                            "重新执行该任务或指定与当前计划摘要匹配的 attempt",
                        ));
                    } else if av.status == "reported" && !av.ambiguous {
                        valid_adopted.insert(dep.clone());
                    } else {
                        let code = if av.ambiguous {
                            "adopted_attempt_ambiguous"
                        } else {
                            "adopted_attempt_not_reported"
                        };
                        adopted_diags.push(diag_with_suggestion(
                            code,
                            dep.clone(),
                            format!("--selected 指定的 {dep} attempt {adopt} 状态为 {}（ambiguous={}），未放行后继", av.status, av.ambiguous),
                            "确认该 attempt 已回报且无歧义后再指定，或由宿主自行决策",
                        ));
                    }
                } else {
                    adopted_diags.push(diag_with_suggestion(
                        "adopted_attempt_not_reported",
                        dep.clone(),
                        format!("--selected 指定的 {dep} attempt {adopt} 不存在，未放行后继"),
                        "确认 attempt 序号或先记录回报事件",
                    ));
                }
            }
        }
    }
    let is_satisfied = |dep: &str, completed_set: &BTreeSet<String>| -> bool {
        if adopted_attempts
            .map(|m| m.contains_key(dep))
            .unwrap_or(false)
        {
            return valid_adopted.contains(dep);
        }
        completed_set.contains(dep)
    };

    for t in tasks {
        if anomalous.contains(&t.id) {
            continue;
        }
        let v = view_map.get(t.id.as_str()).copied();
        let is_completed = if adopted_attempts
            .map(|m| m.contains_key(&t.id))
            .unwrap_or(false)
        {
            valid_adopted.contains(&t.id)
        } else {
            match v.and_then(|tv| tv.attempts.last()) {
                Some(last) if last.status == "reported" && !last.ambiguous => {
                    if is_stale_attempt(last, &t.task_digest, &plan_digest) {
                        adopted_diags.push(diag_with_suggestion(
                            "stale_attempt_digest",
                            &t.id,
                            format!("任务 `{}` 最新已回报 attempt {} 摘要与当前计划/任务摘要不匹配，未视为已完成", t.id, last.attempt),
                            "重新派发该任务以获取当前计划下的回执",
                        ));
                        false
                    } else {
                        true
                    }
                }
                _ => false,
            }
        };
        if is_completed {
            completed.push(t.id.clone());
        }
    }
    let completed_set: BTreeSet<String> = completed.iter().cloned().collect();

    for t in tasks {
        if anomalous.contains(&t.id) || completed_set.contains(&t.id) {
            continue;
        }
        let unsatisfied: Vec<&String> = t
            .deps
            .iter()
            .filter(|d| !is_satisfied(d, &completed_set))
            .collect();
        if unsatisfied.is_empty() {
            let own_uncertain = view_map
                .get(t.id.as_str())
                .map(|tv| {
                    tv.attempts.iter().any(|a| a.ambiguous)
                        || tv.attempts.iter().any(|a| a.status == "dispatched")
                })
                .unwrap_or(false);
            if own_uncertain {
                // 本任务在途或歧义时，若前驱已满足仍视为可派发候选之外：标证据不足避免重复派发
                insufficient.push(t.id.clone());
            } else {
                ready.push(t.id.clone());
            }
        } else {
            // 前驱已有观测但未回报（在途/证据不全） -> insufficient_evidence；否则 blocked_by_predecessor
            let some_observed = unsatisfied.iter().any(|d| {
                view_map
                    .get(d.as_str())
                    .map(|tv| !tv.attempts.is_empty())
                    .unwrap_or(false)
            });
            if some_observed {
                insufficient.push(t.id.clone());
            } else {
                blocked.push(t.id.clone());
            }
        }
    }

    ready.sort();
    insufficient.sort();
    blocked.sort();
    completed.sort();
    let ready_set: BTreeSet<String> = ready.iter().cloned().collect();
    // 全图传入以保留完整图分析与依赖拓扑；非 ready 任务放入已完成集合避免被排入批次
    let non_ready: BTreeSet<String> = tasks
        .iter()
        .map(|t| t.id.clone())
        .filter(|id| !ready_set.contains(id))
        .collect();
    let suggestion = suggest_batches(tasks, &non_ready, policy);
    let mut ready_diags = graph.diagnostics;
    ready_diags.extend(adopted_diags);
    ready_diags.extend(suggestion.diagnostics);
    let mut seen_diags = BTreeSet::new();
    ready_diags.retain(|d| seen_diags.insert((d.code.clone(), d.scope.clone(), d.message.clone())));

    ReadyView {
        ready,
        insufficient_evidence: insufficient,
        blocked_by_predecessor: blocked,
        anomalous,
        completed,
        batches: suggestion.batches,
        diagnostics: ready_diags,
    }
}

// ---------------------------------------------------------------------------
// 汇总 join 视图
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinView {
    pub sources: BTreeMap<String, u32>,
    pub selected_attempts: BTreeMap<String, u32>,
    pub missing: Vec<String>,
    pub out_of_scope_writes: BTreeMap<String, Vec<String>>,
    pub file_conflicts: BTreeMap<String, Vec<String>>,
    pub needs_recheck: Vec<String>,
    pub ambiguous: Vec<String>,
    pub suggested_test_focus: Vec<String>,
    pub git_mutated: bool,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn compute_join_view(
    plan: &NormalizedPlan,
    views: &[TaskView],
    legacy_join: Option<&LegacyJoinFile>,
    events: &[TaskEvent],
    plan_diff: Option<&PlanDiff>,
) -> JoinView {
    let mut diagnostics = Vec::new();
    let mut sources: BTreeMap<String, u32> =
        legacy_join.map(|j| j.sources.clone()).unwrap_or_default();
    // join.recorded 事件补充或覆盖显式选用来源
    for ev in events {
        if ev.kind == "join.recorded"
            && let Some(obj) = ev.payload.get("sources").and_then(Value::as_object)
        {
            for (k, v) in obj {
                if let Some(n) = v.as_u64() {
                    sources.insert(k.clone(), n as u32);
                }
            }
        }
    }

    let view_map: BTreeMap<&str, &TaskView> =
        views.iter().map(|v| (v.task_id.as_str(), v)).collect();
    let task_map: BTreeMap<&str, &NormalizedTask> =
        plan.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut selected_attempts = BTreeMap::new();
    let mut missing = Vec::new();
    let mut out_of_scope = BTreeMap::new();
    let mut ambiguous = Vec::new();
    let mut needs_recheck = BTreeSet::new();
    let mut focus_set: Vec<String> = Vec::new();

    if let Some(j) = legacy_join {
        for f in j.test_focus.split([',', ';', '\n']) {
            let trimmed = f.trim();
            if !trimmed.is_empty() && !focus_set.contains(&trimmed.to_string()) {
                focus_set.push(trimmed.to_string());
            }
        }
    }

    for t in &plan.tasks {
        if let Some(tf) = &t.test_focus
            && !focus_set.contains(tf)
        {
            focus_set.push(tf.clone());
        }
        let explicit = sources.get(&t.id).copied();
        let view = view_map.get(t.id.as_str()).copied();
        match (explicit, view) {
            (Some(att_num), Some(tv)) => match tv.attempts.iter().find(|a| a.attempt == att_num) {
                Some(av) => {
                    selected_attempts.insert(t.id.clone(), att_num);
                    if av.ambiguous {
                        ambiguous.push(t.id.clone());
                        diagnostics.push(diag(
                            "ambiguous_attempt",
                            &t.id,
                            format!("指定的 attempt {att_num} 存在歧义证据，请宿主核实"),
                        ));
                    }
                }
                None => {
                    missing.push(t.id.clone());
                }
            },
            (Some(_), None) => missing.push(t.id.clone()),
            (None, Some(tv)) => {
                let clean_reported: Vec<&AttemptView> = tv
                    .attempts
                    .iter()
                    .filter(|a| a.status == "reported" && !a.ambiguous)
                    .collect();
                if clean_reported.len() > 1 {
                    ambiguous.push(t.id.clone());
                    diagnostics.push(diag_with_suggestion(
                        "ambiguous_receipt",
                        &t.id,
                        "存在多个已回报且互不相同的 attempt，未自动选取最后到达回执",
                        "宿主可通过 join sources 或 join.recorded 明确指定采用哪个 attempt",
                    ));
                } else if clean_reported.len() == 1 {
                    let av = clean_reported[0];
                    selected_attempts.insert(t.id.clone(), av.attempt);
                    check_attempt_join_scope(t, av, &mut out_of_scope);
                } else if tv.attempts.iter().any(|a| a.ambiguous) {
                    ambiguous.push(t.id.clone());
                    diagnostics.push(diag_with_suggestion(
                        "ambiguous_receipt",
                        &t.id,
                        "该任务存在歧义尝试（重复认领/冲突终态/序号别名/冲突回执），未自动选取",
                        "请核实具体回执并通过 --selected 或 join.recorded 指定",
                    ));
                } else {
                    missing.push(t.id.clone());
                }
            }
            (None, None) => missing.push(t.id.clone()),
        }
    }

    // 为选中的 attempt（含显式 --selected）补充越界、摘要一致性与 needs_recheck 检查
    for (tid, att_num) in &selected_attempts {
        if let (Some(tv), Some(t)) = (view_map.get(tid.as_str()), task_map.get(tid.as_str()))
            && let Some(av) = tv.attempts.iter().find(|a| a.attempt == *att_num)
        {
            check_attempt_join_scope(t, av, &mut out_of_scope);
            if plan_diff.is_none() && is_stale_attempt(av, &t.task_digest, &plan.plan_digest) {
                needs_recheck.insert(tid.clone());
                diagnostics.push(diag_with_suggestion(
                    "stale_attempt_digest",
                    tid,
                    format!("选中 attempt {att_num} 的摘要与当前任务/计划摘要不匹配，结果可能过期"),
                    "建议重新执行该任务或通过 plan_diff 核实变更影响",
                ));
            }
        }
    }

    if let Some(diff) = plan_diff {
        for id in &diff.needs_recheck {
            if selected_attempts.contains_key(id) {
                needs_recheck.insert(id.clone());
            }
        }
    }

    // 跨任务文件冲突（基于选中回执声明的 files）
    let mut file_owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (tid, att_num) in &selected_attempts {
        if let Some(tv) = view_map.get(tid.as_str())
            && let Some(av) = tv.attempts.iter().find(|a| a.attempt == *att_num)
        {
            for f in &av.files {
                let (norm, esc) = normalize_rel_string(f);
                if !esc {
                    file_owners.entry(norm).or_default().push(tid.clone());
                }
            }
        }
    }
    let mut file_conflicts = BTreeMap::new();
    for (file, owners) in file_owners {
        let uniq: BTreeSet<String> = owners.into_iter().collect();
        if uniq.len() > 1 {
            let vec: Vec<String> = uniq.into_iter().collect();
            diagnostics.push(diag(
                "join_file_conflict",
                &file,
                format!("多个任务回执声明修改同一文件：{:?}", vec),
            ));
            file_conflicts.insert(file, vec);
        }
    }

    missing.sort();
    missing.dedup();
    ambiguous.sort();
    ambiguous.dedup();

    JoinView {
        sources,
        selected_attempts,
        missing,
        out_of_scope_writes: out_of_scope,
        file_conflicts,
        needs_recheck: needs_recheck.into_iter().collect(),
        ambiguous,
        suggested_test_focus: focus_set,
        git_mutated: false,
        diagnostics,
    }
}

fn check_attempt_join_scope(
    task: &NormalizedTask,
    av: &AttemptView,
    out: &mut BTreeMap<String, Vec<String>>,
) {
    for f in &av.files {
        let (norm, escape) = normalize_rel_string(f);
        let inside = !escape
            && task
                .write_paths
                .iter()
                .any(|w| path_component_prefix(w, &norm));
        if !inside {
            let entry = out.entry(task.id.clone()).or_default();
            if !entry.contains(f) {
                entry.push(f.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(id: &str) -> TaskSpec {
        TaskSpec {
            id: id.into(),
            role: "backend".into(),
            batch: None,
            deps: vec![],
            read: vec![],
            write: vec![],
            create: vec![],
            ac: vec!["AC-01".into()],
            prompt: format!("secret-prompt-body-for-{id}"),
            shared_resources: vec![],
            workspace_id: None,
            contract_refs: vec![],
            test_focus: None,
            effort: None,
            model: None,
        }
    }

    fn norm(specs: &[TaskSpec]) -> NormalizedPlan {
        normalize_plan(specs, None)
    }

    fn event(tid: &str, att: u32, eid: &str, kind: &str, mut payload: Value) -> TaskEvent {
        let p = payload.as_object_mut().unwrap();
        p.insert("task_id".into(), json!(tid));
        p.insert("attempt".into(), json!(att));
        TaskEvent {
            schema_version: FLOW_TASKS_SCHEMA_VERSION.into(),
            run_id: "run-1".into(),
            source_id: "host".into(),
            event_id: eid.into(),
            source_seq: None,
            kind: kind.into(),
            occurred_at: format!(
                "2026-12-23T00:00:{:02}Z",
                eid.bytes().map(|b| b as u32).sum::<u32>() % 50
            ),
            recorded_at: "2026-12-23T01:00:00Z".into(),
            payload: payload.clone(),
        }
    }

    #[test]
    fn envelope_and_parse_compat_and_no_approval_fields() {
        let env = AdvisoryEnvelope::new(json!({"ok": 1}), Completeness::Complete, vec![]);
        assert_eq!(env.schema_version, "advisory-v1");
        let s = serde_json::to_string(&env).unwrap();
        assert!(!s.contains("approved") && !s.contains("can_proceed"));
        let arr = r#"[{"id":"A","role":"backend","prompt":"p"}]"#;
        let p1 = parse_task_plan_json(arr).unwrap();
        assert_eq!(p1.tasks.len(), 1);
        assert!(p1.plan_rev.is_none());
        let obj = r#"{"plan_rev":7,"tasks":[{"id":"A","role":"backend"}]}"#;
        let p2 = parse_task_plan_json(obj).unwrap();
        assert_eq!(p2.plan_rev, Some(7));
        assert!(
            serde_json::to_string(&norm(&p2.tasks).tasks[0])
                .unwrap()
                .find("prompt_ref")
                .is_some()
        );
        assert_eq!(FlowMode::from_str("lite").unwrap(), FlowMode::Lite);
        assert_eq!(FlowMode::from_str("SPEC").unwrap(), FlowMode::Spec);
    }

    #[test]
    fn path_normalization_escape_glob_and_shared() {
        let mut a = spec("A");
        a.read = vec![
            " ./src//mod.rs/ ".into(),
            "../outside".into(),
            "/etc/passwd".into(),
            "C:\\win\\x".into(),
        ];
        a.write = vec!["src\\lib\\".into()];
        a.create = vec!["src/new.rs".into(), "src/new.rs".into()];
        a.shared_resources = vec![
            "PORT:8080".into(),
            "db:main".into(),
            "Migration-01".into(),
            "cpu".into(),
        ];
        let p = norm(&[a]);
        let t = &p.tasks[0];
        assert_eq!(t.read_paths, vec!["src/mod.rs".to_string()]);
        assert_eq!(
            t.write_paths,
            vec!["src/lib".to_string(), "src/new.rs".to_string()]
        );
        assert!(t.uncertain_scopes.iter().any(|s| s.contains("..")));
        let codes: Vec<&str> = p.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"path_escape"));
        assert!(codes.contains(&"uncertain_shared_resource"));

        let mut g = spec("G");
        g.write = vec!["src/*.rs".into()];
        let pg = norm(&[g]);
        assert!(pg.diagnostics.iter().any(|d| d.code == "uncertain_glob"));
        assert!(!pg.tasks[0].uncertain_scopes.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn fs_symlink_escape_and_case_variant() {
        let root_tmp = tempfile::tempdir().unwrap();
        let outside_tmp = tempfile::tempdir().unwrap();
        let root = root_tmp.path();
        fs::create_dir_all(root.join("Src")).unwrap();
        fs::write(root.join("Src/Main.rs"), "fn main(){}").unwrap();
        std::os::unix::fs::symlink(outside_tmp.path(), root.join("escape_link")).unwrap();
        std::os::unix::fs::symlink(root.join("Src"), root.join("inner_link")).unwrap();

        let mut t = spec("T");
        t.write = vec![
            "escape_link/a.rs".into(),
            "inner_link/x.rs".into(),
            "src/main.rs".into(),
        ];
        let p = normalize_plan(&[t], Some(root));
        let codes: Vec<&str> = p.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"symlink_escape"), "diags: {:?}", codes);
        assert!(codes.contains(&"case_variant"), "diags: {:?}", codes);
        assert!(!codes.contains(&"path_escape"));
        assert!(p.tasks[0].write_paths.iter().any(|w| w.starts_with("Src/")));
        assert!(!outside_tmp.path().read_dir().unwrap().count() > 0);
    }

    #[test]
    fn cross_worktree_overlap_diagnostic() {
        let mut a = spec("A");
        a.workspace_id = Some("wt1".into());
        a.write = vec!["src/shared.rs".into()];
        let mut b = spec("B");
        b.workspace_id = Some("wt2".into());
        b.write = vec!["src".into()];
        let p = norm(&[a, b]);
        assert!(
            p.diagnostics
                .iter()
                .any(|d| d.code == "worktree_merge_overlap")
        );
        let s = suggest_batches(&p.tasks, &BTreeSet::new(), &ConcurrencyPolicy::default());
        assert!(s.batches.len() >= 2);
    }

    #[test]
    fn graph_anomalies_isolated_from_healthy_components() {
        let mut a1 = spec("dup");
        a1.write = vec!["a".into()];
        let mut a2 = a1.clone();
        a2.role = "other".into();
        let mut miss = spec("miss");
        miss.deps = vec!["nope".into()];
        let mut sl = spec("sl");
        sl.deps = vec!["sl".into()];
        let mut c1 = spec("c1");
        c1.deps = vec!["c2".into()];
        let mut c2 = spec("c2");
        c2.deps = vec!["c1".into()];
        let mut down = spec("down");
        down.deps = vec!["c1".into()];
        let h1 = spec("h1");
        let mut h2 = spec("h2");
        h2.deps = vec!["h1".into()];
        let _ = (&mut a2, &mut c1, &mut c2);

        let p = norm(&[a1, a2, miss, sl, c1, c2, down, h1, h2]);
        let g = analyze_task_graph(&p.tasks);
        assert_eq!(g.duplicate_ids, vec!["dup"]);
        assert_eq!(g.missing_dependencies, vec![("miss".into(), "nope".into())]);
        assert!(g.self_loops.contains(&"sl".to_string()));
        assert!(
            g.cycle_members.contains(&"c1".to_string())
                && g.cycle_members.contains(&"c2".to_string())
        );
        for bad in ["dup", "miss", "sl", "c1", "c2", "down"] {
            assert!(
                g.anomalous_tasks.contains(&bad.to_string()),
                "missing {bad}"
            );
        }
        assert!(!g.anomalous_tasks.contains(&"h1".to_string()));
        assert!(!g.anomalous_tasks.contains(&"h2".to_string()));
        assert_eq!(g.topo_levels.get("h1"), Some(&0));
        assert_eq!(g.topo_levels.get("h2"), Some(&1));
        let s = suggest_batches(&p.tasks, &BTreeSet::new(), &ConcurrencyPolicy::default());
        let suggested: BTreeSet<String> = s.batches.iter().flat_map(|b| b.tasks.clone()).collect();
        assert_eq!(suggested, BTreeSet::from(["h1".into(), "h2".into()]));
    }

    #[test]
    fn diff_needs_recheck_and_plan_disk_without_prompt() {
        let a = spec("A");
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        let mut c = spec("C");
        c.deps = vec!["B".into()];
        let d = spec("D");
        let prev = norm(&[a.clone(), b.clone(), c.clone(), d.clone()]);
        let mut a2 = a.clone();
        a2.prompt = "changed prompt".into();
        let mut b2 = b.clone();
        b2.deps = vec!["A".into(), "D".into()];
        let curr = norm(&[a2, b2, c.clone(), d.clone()]);
        let diff = diff_plans(&prev, &curr);
        assert!(diff.changed.contains(&"A".to_string()) && diff.changed.contains(&"B".to_string()));
        assert!(diff.needs_recheck.contains(&"C".to_string()));
        assert!(diff.unchanged.contains(&"D".to_string()));

        let tmp = tempfile::tempdir().unwrap();
        save_normalized_plan(tmp.path(), "run_ok", 1, &prev).unwrap();
        save_normalized_plan(tmp.path(), "run_ok", 3, &curr).unwrap();
        save_normalized_plan(tmp.path(), "run_ok", 2, &prev).unwrap();
        let loaded = load_normalized_plan(tmp.path(), "run_ok", None).unwrap();
        assert_eq!(loaded.plan_rev, Some(3));
        let raw =
            fs::read_to_string(tmp.path().join(".preen/flow/runs/run_ok/plans/3.json")).unwrap();
        assert!(!raw.contains("secret-prompt-body"));
        assert!(!raw.contains("changed prompt"));
        assert!(raw.contains("prompt_ref") && raw.contains("prompt_digest"));
        assert!(save_normalized_plan(tmp.path(), "../bad", 1, &curr).is_err());
    }

    #[test]
    fn batches_conflicts_and_readonly_parallel() {
        let mut a = spec("A");
        a.write = vec!["src/a/x.rs".into()];
        let mut b = spec("B");
        b.write = vec!["src/a".into()]; // 目录包含冲突
        let mut c = spec("C");
        c.read = vec!["src/a/x.rs".into()]; // 写读冲突
        let mut r1 = spec("R1");
        r1.read = vec!["src/shared.rs".into()];
        let mut r2 = spec("R2");
        r2.read = vec!["src/shared.rs".into()];
        let mut ab = spec("AB");
        ab.write = vec!["src/ab".into()];
        let mut a_dir = spec("AD");
        a_dir.write = vec!["src/a2".into()];
        let mut empty = spec("EMPTY");
        empty.write = vec![];

        let p = norm(&[a, b, c, r1, r2, ab, a_dir, empty]);
        let s = suggest_batches(&p.tasks, &BTreeSet::new(), &ConcurrencyPolicy::default());
        let singletons: Vec<&SuggestedBatch> = s
            .batches
            .iter()
            .filter(|b| b.tasks.len() == 1 && b.width_limit == 1)
            .collect();
        assert!(
            singletons
                .iter()
                .any(|b| b.tasks == vec!["EMPTY".to_string()])
        );
        assert!(s.diagnostics.iter().any(|d| d.code == "missing_scope"));
        // R1 与 R2 只读共享必须可同批
        let mut r1_only = spec("R1");
        r1_only.read = vec!["src/shared.rs".into()];
        let mut r2_only = spec("R2");
        r2_only.read = vec!["src/shared.rs".into()];
        let p_ro = norm(&[r1_only, r2_only]);
        let s_ro = suggest_batches(&p_ro.tasks, &BTreeSet::new(), &ConcurrencyPolicy::default());
        assert!(s_ro.batches.iter().any(|b| b.tasks.contains(&"R1".to_string()) && b.tasks.contains(&"R2".to_string())), "batches: {:?}", s_ro.batches);
        // A 与 B、A 与 C 不应同批
        for batch in &s.batches {
            assert!(!(batch.tasks.contains(&"A".into()) && batch.tasks.contains(&"B".into())));
            assert!(!(batch.tasks.contains(&"A".into()) && batch.tasks.contains(&"C".into())));
        }
        // src/ab 与 src/a 不冲突，可同批
        assert!(
            s.batches
                .iter()
                .any(|b| b.tasks.contains(&"AB".into()) && b.tasks.contains(&"A".into()))
                || s.batches.iter().all(|b| !(b.tasks.contains(&"AB".into())
                    && b.tasks.contains(&"A".into()))
                    && {
                        // 若因其他冲突未同批，验证二者直接 pair 无冲突即可
                        pair_conflict(
                            p.tasks.iter().find(|t| t.id == "AB").unwrap(),
                            p.tasks.iter().find(|t| t.id == "A").unwrap(),
                        )
                        .is_none()
                    })
        );
        let _ = a_dir;
    }

    #[test]
    fn width_modes_mixed_model_and_zero_capacity() {
        let mut m1 = spec("M1");
        m1.model = Some("m".into());
        m1.write = vec!["src/m1.rs".into()];
        let mut m2 = spec("M2");
        m2.model = Some("m".into());
        m2.write = vec!["src/m2.rs".into()];
        let p = norm(&[m1, m2]);

        let mut lite = ConcurrencyPolicy {
            mode: FlowMode::Lite,
            ..Default::default()
        };
        let s_lite = suggest_batches(&p.tasks, &BTreeSet::new(), &lite);
        assert_eq!(s_lite.batches[0].width_limit, 1);

        let s_std_unknown =
            suggest_batches(&p.tasks, &BTreeSet::new(), &ConcurrencyPolicy::default());
        assert_eq!(s_std_unknown.batches[0].width_limit, 2);

        lite.mode = FlowMode::Std;
        lite.model_caps.insert("m".into(), 2);
        let s_known = suggest_batches(&p.tasks, &BTreeSet::new(), &lite);
        assert_eq!(s_known.batches[0].width_limit, 4); // 有已知容量默认 4，但同批 2 个任务放入

        let mut zero_model = ConcurrencyPolicy::default();
        zero_model.model_caps.insert("m".into(), 0);
        let s_zero = suggest_batches(&p.tasks, &BTreeSet::new(), &zero_model);
        assert!(
            s_zero
                .batches
                .iter()
                .all(|b| !b.tasks.contains(&"M1".to_string()))
        );
        assert!(!s_zero.host_direct_suggestions.is_empty());
        assert!(
            s_zero
                .diagnostics
                .iter()
                .any(|d| d.code == "model_capacity_zero")
        );

        let zero_host = ConcurrencyPolicy {
            host_slots: Some(0),
            ..Default::default()
        };
        let s_zh = suggest_batches(&p.tasks, &BTreeSet::new(), &zero_host);
        assert_eq!(s_zh.batches[0].width_limit, 0);
        assert!(s_zh.diagnostics.iter().any(|d| d.code == "zero_capacity"));
    }

    #[test]
    fn events_atomic_dedup_conflict_and_sensitive_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let mut ev = event("A", 1, "e1", "task.dispatched", json!({"model": "m"}));
        ev.occurred_at = "2026-12-23T00:00:01Z".into();
        let r1 = record_task_event(tmp.path(), &ev).unwrap();
        assert!(matches!(r1, RecordOutcome::Recorded { .. }));

        let mut ev_same = ev.clone();
        ev_same.recorded_at = "2026-12-23T09:00:00Z".into();
        let r2 = record_task_event(tmp.path(), &ev_same).unwrap();
        assert!(matches!(r2, RecordOutcome::Deduplicated { .. }));

        let mut ev_conflict = ev.clone();
        ev_conflict.payload = json!({"task_id": "A", "attempt": 1, "model": "other"});
        let r3 = record_task_event(tmp.path(), &ev_conflict).unwrap();
        assert!(matches!(r3, RecordOutcome::Conflict { .. }));
        let (loaded, _) = load_task_events(tmp.path(), "run-1");
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].payload.get("model").and_then(Value::as_str),
            Some("m")
        );

        for bad_key in ["env", "token", "api_key", "raw_output"] {
            let bad = event(
                "A",
                1,
                &format!("bad-{bad_key}"),
                "task.reported",
                json!({ bad_key: "x" }),
            );
            assert!(
                record_task_event(tmp.path(), &bad).is_err(),
                "should reject {bad_key}"
            );
        }
        let bad_kind = event("A", 1, "bk", "task.deleted", json!({}));
        assert!(record_task_event(tmp.path(), &bad_kind).is_err());

        // 手工放置 .tmp. 垃圾文件、坏 JSON 与未知版本事件
        let ev_dir = tmp.path().join(".preen/flow/runs/run-1/events");
        fs::write(ev_dir.join(".tmp.123.json"), b"{partial").unwrap();
        fs::write(ev_dir.join("broken.json"), b"{not json").unwrap();
        let mut unknown = ev.clone();
        unknown.event_id = "unknown-v".into();
        unknown.schema_version = "advisory-v99".into();
        fs::write(
            ev_dir.join("unknown.json"),
            serde_json::to_string(&unknown).unwrap(),
        )
        .unwrap();

        let (events, diags) = load_task_events(tmp.path(), "run-1");
        assert_eq!(events.len(), 1);
        assert!(diags.iter().any(|d| d.code == "event_parse_error"));
        assert!(diags.iter().any(|d| d.code == "unsupported_schema_version"));
    }

    #[test]
    fn legacy_receipts_and_join_load() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let rdir = root.join("workers/T1/2");
        fs::create_dir_all(&rdir).unwrap();
        fs::write(
            rdir.join("result.json"),
            r#"{"task_id":"T1","attempt":2,"files":["src/a.rs"]}"#,
        )
        .unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(
            outside.path().join("result.json"),
            r#"{"task_id":"T2","attempt":1}"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            fs::create_dir_all(root.join("workers/T2/1")).unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("result.json"),
                root.join("workers/T2/1/result.json"),
            )
            .unwrap();
        }
        fs::write(
            root.join("join.json"),
            r#"{"sources":{"T1":2},"test_focus":"cargo test a"}"#,
        )
        .unwrap();
        let (recs, diags) = load_legacy_receipts(root);
        assert_eq!(recs.get("T1").unwrap()[0].attempt, 2);
        if cfg!(unix) {
            assert!(!recs.contains_key("T2"));
            assert!(diags.iter().any(|d| d.code == "receipt_symlink_escape"));
        }
        let j = load_legacy_join(root).unwrap();
        assert_eq!(j.sources.get("T1"), Some(&2));
        assert_eq!(j.test_focus, "cargo test a");
    }

    #[test]
    fn derive_duplicate_late_ambiguity_and_silence() {
        let tasks = norm(&[spec("A"), spec("B"), spec("C")]).tasks;
        let mut evs = vec![
            event("A", 1, "d1", "task.dispatched", json!({"instance_id":"i1"})),
            {
                let mut e = event("A", 1, "d2", "task.dispatched", json!({"instance_id":"i2"}));
                e.occurred_at = "2026-12-23T00:01:00Z".into();
                e
            },
        ];
        let mut c_old = event("C", 1, "c1", "task.dispatched", json!({}));
        c_old.occurred_at = "2026-12-23T00:01:00Z".into();
        let mut c_rep = event("C", 1, "c2", "task.reported", json!({"files":["src/c.rs"]}));
        c_rep.occurred_at = "2026-12-23T00:05:00Z".into();
        let mut c_new_d = event("C", 2, "c3", "task.dispatched", json!({}));
        c_new_d.occurred_at = "2026-12-23T00:03:00Z".into();
        evs.extend([c_old, c_rep, c_new_d]);

        let (views, _) = derive_task_views(&tasks, &evs, &BTreeMap::new(), "pd");
        let va = views.iter().find(|v| v.task_id == "A").unwrap();
        assert!(va.attempts[0].duplicate_claim);
        assert_eq!(va.attempts[0].instances.len(), 2);
        assert_eq!(va.attempts[0].verification_status, "independent_unverified");
        // 沉默只有 dispatched：状态保持 dispatched，不断言死亡
        assert_eq!(va.status, "dispatched");

        let vc = views.iter().find(|v| v.task_id == "C").unwrap();
        let att1 = vc.attempts.iter().find(|a| a.attempt == 1).unwrap();
        assert!(
            att1.ambiguity_reasons
                .contains(&"late_receipt_for_superseded_attempt".to_string())
        );
        // 旧尝试迟到只更新旧尝试：最新 attempt=2 仍 dispatched
        assert_eq!(vc.attempts.last().unwrap().status, "dispatched");

        // 两个冲突终态 -> ambiguous
        let mut conf_evs = vec![
            event(
                "B",
                1,
                "b1",
                "task.reported",
                json!({"receipt_path":"r1","files":["a"]}),
            ),
            event("B", 1, "b2", "task.failed", json!({"root_cause":"x"})),
        ];
        conf_evs[1].occurred_at = "2026-12-23T00:00:30Z".into();
        let (bv, _) = derive_task_views(&tasks, &conf_evs, &BTreeMap::new(), "pd");
        assert!(bv.iter().find(|v| v.task_id == "B").unwrap().attempts[0].ambiguous);
    }

    #[test]
    fn compute_ready_pure_and_classifies() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd_before = tmp.path().read_dir().unwrap().count();
        let mut a = spec("A");
        a.write = vec!["a".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        let mut c = spec("C");
        c.deps = vec!["B".into()];
        let mut d = spec("D");
        d.deps = vec!["E".into()];
        let mut e = spec("E");
        e.deps = vec!["E".into()]; // 自环异常
        let f = spec("F"); // 在途 dispatched -> insufficient
        let mut g = spec("G");
        g.deps = vec!["F".into()];
        let mut done_t = spec("DONE");
        done_t.write = vec!["done.rs".into()];
        let plan = norm(&[a, b, c, d, e, f, g, done_t]);
        let evs = vec![
            event("F", 1, "fd", "task.dispatched", json!({})),
            event(
                "DONE",
                1,
                "dd",
                "task.reported",
                json!({"files":["done.rs"]}),
            ),
        ];
        let (views, _) = derive_task_views(&plan.tasks, &evs, &BTreeMap::new(), &plan.plan_digest);
        let ready = compute_ready_tasks(&plan.tasks, &views, &ConcurrencyPolicy::default(), None);
        assert_eq!(cwd_before, tmp.path().read_dir().unwrap().count());
        assert!(ready.completed.contains(&"DONE".to_string()));
        assert!(
            ready.anomalous.contains(&"E".to_string())
                && ready.anomalous.contains(&"D".to_string())
        );
        assert!(
            ready.blocked_by_predecessor.contains(&"B".to_string())
                && ready.blocked_by_predecessor.contains(&"C".to_string())
        );
        assert!(ready.insufficient_evidence.contains(&"F".to_string()));
        assert!(ready.insufficient_evidence.contains(&"G".to_string()));
        assert!(ready.ready.contains(&"A".to_string()));
        assert!(!ready.batches.is_empty());
    }

    #[test]
    fn join_out_of_scope_conflict_and_ambiguous_sources() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.write = vec!["src/shared.rs".into()];
        let plan = norm(&[a, b]);
        let mut evs = vec![event(
            "A",
            1,
            "a1",
            "task.reported",
            json!({"files":["src/a.rs","src/evil.rs"],"plan_digest":"stale-pd"}),
        )];
        // A 有两个不同回执 attempt 1 与 attempt 2（均未指定 -> 歧义，不静默取最后）
        let mut a2 = event("A", 2, "a2", "task.reported", json!({"files":["src/a.rs"]}));
        a2.occurred_at = "2026-12-23T00:09:00Z".into();
        evs.push(a2);
        evs.push(event(
            "B",
            1,
            "b1",
            "task.reported",
            json!({"files":["src/shared.rs"]}),
        ));

        let (views, _) = derive_task_views(&plan.tasks, &evs, &BTreeMap::new(), &plan.plan_digest);
        let join = compute_join_view(&plan, &views, None, &evs, None);
        assert!(join.ambiguous.contains(&"A".to_string()));
        assert!(!join.selected_attempts.contains_key("A"));
        assert!(!join.git_mutated);

        // 显式指定 A attempt 1 -> 越界检测 + 过期 plan_digest 提示
        let mut lj = LegacyJoinFile {
            sources: BTreeMap::from([("A".into(), 1)]),
            test_focus: "focus1".into(),
        };
        let join2 = compute_join_view(&plan, &views, Some(&lj), &evs, None);
        assert_eq!(join2.selected_attempts.get("A"), Some(&1));
        assert!(
            join2
                .out_of_scope_writes
                .get("A")
                .unwrap()
                .contains(&"src/evil.rs".to_string())
        );
        assert!(join2.needs_recheck.contains(&"A".to_string()));
        assert!(join2.suggested_test_focus.contains(&"focus1".to_string()));

        // 两个不同任务写同一文件 -> 冲突
        let evs_conflict = vec![
            event(
                "A",
                1,
                "x1",
                "task.reported",
                json!({"files":["src/shared.rs"]}),
            ),
            event(
                "B",
                1,
                "y1",
                "task.reported",
                json!({"files":["src/shared.rs"]}),
            ),
        ];
        let (v3, _) = derive_task_views(
            &plan.tasks,
            &evs_conflict,
            &BTreeMap::new(),
            &plan.plan_digest,
        );
        lj.sources.clear();
        let join3 = compute_join_view(&plan, &v3, None, &evs_conflict, None);
        assert!(
            join3
                .file_conflicts
                .get("src/shared.rs")
                .map(|v| v.len() == 2)
                .unwrap_or(false)
        );
        let _ = b;
    }

    #[cfg(unix)]
    #[test]
    fn fs_path_normalization_keeps_missing_multilevel_suffix_and_stops_at_symlink_escape() {
        let root_tmp = tempfile::tempdir().unwrap();
        let outside_tmp = tempfile::tempdir().unwrap();
        let root = root_tmp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(outside_tmp.path().join("TopSecretName.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(outside_tmp.path(), root.join("escape_link")).unwrap();

        let mut a1 = spec("A1");
        a1.write = vec!["src/new_c/foo.rs".into()];
        let mut a2 = spec("A2");
        a2.write = vec!["src/new_c/bar.rs".into()];
        let mut esc = spec("Esc");
        esc.write = vec!["escape_link/topsecretname.txt".into()];
        let p = normalize_plan(&[a1.clone(), a2.clone(), esc], Some(root));

        let t1 = &p.tasks[0];
        let t2 = &p.tasks[1];
        assert_eq!(t1.write_paths, vec!["src/new_c/foo.rs".to_string()]);
        assert_eq!(t2.write_paths, vec!["src/new_c/bar.rs".to_string()]);
        assert_ne!(t1.task_digest, t2.task_digest);
        assert!(pair_conflict(t1, t2).is_none());
        let s = suggest_batches(
            &p.tasks[..2],
            &BTreeSet::new(),
            &ConcurrencyPolicy::default(),
        );
        assert!(s.batches.iter().any(|b| b.tasks.contains(&"A1".to_string()) && b.tasks.contains(&"A2".to_string())));

        // --previous diff：后缀保留使 foo.rs -> bar.rs 产生 digest 变化并传播 needs_recheck
        let mut dep = spec("Dep");
        dep.deps = vec!["A1".into()];
        let prev = normalize_plan(&[a1.clone(), dep.clone()], Some(root));
        let mut a1_changed = a1.clone();
        a1_changed.write = vec!["src/new_c/renamed.rs".into()];
        let curr = normalize_plan(&[a1_changed, dep], Some(root));
        let diff = diff_plans(&prev, &curr);
        assert!(
            diff.needs_recheck.contains(&"A1".to_string())
                && diff.needs_recheck.contains(&"Dep".to_string())
        );

        // 越界写检测：声明 src/new_a/allowed.rs 但回执写 src/new_a/unauthorized.rs
        let mut out_t = spec("Out");
        out_t.write = vec!["src/new_a/allowed.rs".into()];
        let plan_out = norm(&[out_t]);
        let evs = vec![event(
            "Out",
            1,
            "out-rep",
            "task.reported",
            json!({"files":["src/new_a/unauthorized.rs"]}),
        )];
        let (views, _) = derive_task_views(
            &plan_out.tasks,
            &evs,
            &BTreeMap::new(),
            &plan_out.plan_digest,
        );
        let join = compute_join_view(&plan_out, &views, None, &evs, None);
        assert!(
            join.out_of_scope_writes
                .get("Out")
                .map(|v| v.contains(&"src/new_a/unauthorized.rs".to_string()))
                .unwrap_or(false)
        );

        // symlink_escape：不触发 case_variant、不泄露根外文件名、写入 uncertain_scopes 且去重
        let et = &p.tasks[2];
        assert_eq!(
            et.write_paths,
            vec!["escape_link/topsecretname.txt".to_string()]
        );
        assert!(!et.write_paths.iter().any(|w| w.contains("TopSecretName")));
        assert_eq!(
            et.uncertain_scopes,
            vec!["escape_link/topsecretname.txt".to_string()]
        );
        assert!(p.diagnostics.iter().any(|d| d.code == "symlink_escape"));
        assert!(
            !p.diagnostics.iter().any(|d| d.code == "case_variant"),
            "diags: {:?}",
            p.diagnostics
        );
    }

    #[test]
    fn event_reported_and_matching_legacy_receipt_merge_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let rdir = root.join("workers/T/1");
        fs::create_dir_all(&rdir).unwrap();
        let rpath = rdir.join("result.json");
        fs::write(&rpath, r#"{"task_id":"T","attempt":1,"status":"completed","files":["src/a.rs"],"ac":["AC-01"]}"#).unwrap();

        let mut t = spec("T");
        t.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["T".into()];
        b.write = vec!["src/b.rs".into()];
        let plan = norm(&[t, b]);

        let evs = vec![
            event("T", 1, "e-disp", "task.dispatched", json!({})),
            event(
                "T",
                1,
                "e-rep",
                "task.reported",
                json!({
                    "receipt_path": rpath.to_string_lossy(),
                    "files": ["src/a.rs"],
                    "plan_digest": plan.plan_digest,
                }),
            ),
        ];
        let (legacy, ldiags) = load_legacy_receipts(root);
        assert_eq!(legacy.get("T").unwrap().len(), 1);
        assert!(!ldiags.iter().any(|d| d.code == "ambiguous_attempt_dir"));

        let (views, _) = derive_task_views(&plan.tasks, &evs, &legacy, &plan.plan_digest);
        let tv = views.iter().find(|v| v.task_id == "T").unwrap();
        assert_eq!(tv.attempts.len(), 1);
        assert_eq!(tv.attempts[0].status, "reported");
        assert!(
            !tv.attempts[0].ambiguous,
            "reasons: {:?}",
            tv.attempts[0].ambiguity_reasons
        );

        let ready = compute_ready_tasks(&plan.tasks, &views, &ConcurrencyPolicy::default(), None);
        assert!(
            ready.ready.contains(&"B".to_string()),
            "ready view: {:?}",
            ready
        );

        let join = compute_join_view(&plan, &views, None, &evs, None);
        assert_eq!(join.selected_attempts.get("T"), Some(&1));
        assert!(
            !join.missing.contains(&"T".to_string()) && join.ambiguous.is_empty(),
            "join: {:?}",
            join
        );

        // 事件未传 files（仅补引用/元数据）同样正常合并
        let evs_ref_only = vec![event(
            "T",
            1,
            "e-rep2",
            "task.reported",
            json!({"receipt_path": rpath.to_string_lossy()}),
        )];
        let (v_ref, _) = derive_task_views(&plan.tasks, &evs_ref_only, &legacy, &plan.plan_digest);
        let tv_ref = v_ref.iter().find(|v| v.task_id == "T").unwrap();
        assert!(!tv_ref.attempts[0].ambiguous);
        assert_eq!(tv_ref.attempts[0].files, vec!["src/a.rs".to_string()]);

        // files 冲突 -> 标 legacy_and_event_receipt 歧义
        fs::write(
            &rpath,
            r#"{"task_id":"T","attempt":1,"status":"completed","files":["src/other.rs"]}"#,
        )
        .unwrap();
        let (legacy_conf, _) = load_legacy_receipts(root);
        let (v_conf, _) = derive_task_views(&plan.tasks, &evs, &legacy_conf, &plan.plan_digest);
        let av = &v_conf.iter().find(|v| v.task_id == "T").unwrap().attempts[0];
        assert!(av.ambiguous);
        assert!(
            av.ambiguity_reasons
                .contains(&"legacy_and_event_receipt".to_string())
        );
        let j_conf = compute_join_view(&plan, &v_conf, None, &evs, None);
        assert!(j_conf.ambiguous.contains(&"T".to_string()));
    }

    #[test]
    fn duplicate_attempt_dir_and_ambiguous_join_classification() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["01", "1"] {
            let dir = root.join("workers/T").join(d);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("result.json"),
                r#"{"task_id":"T","attempt":1,"files":["src/a.rs"]}"#,
            )
            .unwrap();
        }
        let (legacy, ldiags) = load_legacy_receipts(root);
        assert_eq!(legacy.get("T").unwrap().len(), 2);
        assert!(ldiags.iter().any(|d| d.code == "ambiguous_attempt_dir"));

        let mut t = spec("T");
        t.write = vec!["src/a.rs".into()];
        let mut d = spec("D");
        d.write = vec!["src/d.rs".into()];
        let mut silent = spec("Silent");
        silent.write = vec!["src/s.rs".into()];
        let plan = norm(&[t, d, silent]);

        let evs = vec![
            event(
                "D",
                1,
                "d1",
                "task.dispatched",
                json!({"instance_id":"inst-1"}),
            ),
            event(
                "D",
                1,
                "d2",
                "task.dispatched",
                json!({"instance_id":"inst-2"}),
            ),
            event("D", 1, "d3", "task.reported", json!({"files":["src/d.rs"]})),
            event("Silent", 1, "s1", "task.dispatched", json!({})),
        ];
        let (views, vdiags) = derive_task_views(&plan.tasks, &evs, &legacy, &plan.plan_digest);
        let tv = views.iter().find(|v| v.task_id == "T").unwrap();
        assert!(
            tv.attempts[0].ambiguous
                && tv.attempts[0]
                    .ambiguity_reasons
                    .contains(&"duplicate_attempt_dir".to_string())
        );
        assert!(vdiags.iter().any(|d| d.code == "ambiguous_attempt_dir"));
        let dv = views.iter().find(|v| v.task_id == "D").unwrap();
        assert!(dv.attempts[0].duplicate_claim && dv.attempts[0].ambiguous);
        assert!(vdiags.iter().any(|d| d.code == "duplicate_dispatch_claim"
            && d.message.contains("inst-1")
            && d.message.contains("inst-2")
            && d.message.contains("D")
            && d.message.contains("1")));

        let join = compute_join_view(&plan, &views, None, &evs, None);
        assert!(
            join.ambiguous.contains(&"T".to_string()) && join.ambiguous.contains(&"D".to_string())
        );
        assert!(
            !join.missing.contains(&"T".to_string()) && !join.missing.contains(&"D".to_string())
        );
        assert!(join.missing.contains(&"Silent".to_string()));
    }

    #[test]
    fn ready_adopted_attempt_requires_reported_and_unambiguous() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        b.write = vec!["src/b.rs".into()];
        let plan = norm(&[a, b]);
        let adopted = BTreeMap::from([("A".to_string(), 1u32)]);

        // dispatched 未回报 -> 不放行
        let evs_disp = vec![event("A", 1, "ad1", "task.dispatched", json!({}))];
        let (v_disp, _) =
            derive_task_views(&plan.tasks, &evs_disp, &BTreeMap::new(), &plan.plan_digest);
        let r_disp = compute_ready_tasks(
            &plan.tasks,
            &v_disp,
            &ConcurrencyPolicy::default(),
            Some(&adopted),
        );
        assert!(!r_disp.ready.contains(&"B".to_string()));
        assert!(
            r_disp
                .diagnostics
                .iter()
                .any(|d| d.code == "adopted_attempt_not_reported"
                    || d.code == "adopted_attempt_ambiguous")
        );

        // ambiguous（冲突回执 files）-> 不放行
        let mut rep2 = event(
            "A",
            1,
            "ar2",
            "task.reported",
            json!({"files":["src/other.rs"]}),
        );
        rep2.occurred_at = "2026-12-23T00:00:40Z".into();
        let evs_amb = vec![
            event(
                "A",
                1,
                "ar1",
                "task.reported",
                json!({"files":["src/a.rs"]}),
            ),
            rep2,
        ];
        let (v_amb, _) =
            derive_task_views(&plan.tasks, &evs_amb, &BTreeMap::new(), &plan.plan_digest);
        let av_amb = &v_amb.iter().find(|v| v.task_id == "A").unwrap().attempts[0];
        assert!(av_amb.status == "reported" && av_amb.ambiguous);
        let r_amb = compute_ready_tasks(
            &plan.tasks,
            &v_amb,
            &ConcurrencyPolicy::default(),
            Some(&adopted),
        );
        assert!(!r_amb.ready.contains(&"B".to_string()));
        assert!(
            r_amb
                .diagnostics
                .iter()
                .any(|d| d.code == "adopted_attempt_ambiguous"
                    || d.code == "adopted_attempt_not_reported")
        );

        // 正常 reported 且无歧义 -> 放行
        let evs_ok = vec![event(
            "A",
            1,
            "aok",
            "task.reported",
            json!({"files":["src/a.rs"]}),
        )];
        let (v_ok, _) =
            derive_task_views(&plan.tasks, &evs_ok, &BTreeMap::new(), &plan.plan_digest);
        let r_ok = compute_ready_tasks(
            &plan.tasks,
            &v_ok,
            &ConcurrencyPolicy::default(),
            Some(&adopted),
        );
        assert!(r_ok.ready.contains(&"B".to_string()));
    }

    #[test]
    fn scope_missing_task_respects_dependency_order() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        assert!(b.read.is_empty() && b.write.is_empty() && b.create.is_empty());
        let plan = norm(&[a, b]);
        assert!(plan.tasks[1].scope_missing);

        let s = suggest_batches(&plan.tasks, &BTreeSet::new(), &ConcurrencyPolicy::default());
        let pos_a = s
            .batches
            .iter()
            .position(|b| b.tasks.contains(&"A".to_string()))
            .expect("A scheduled");
        let pos_b = s
            .batches
            .iter()
            .position(|b| b.tasks.contains(&"B".to_string()))
            .expect("B scheduled");
        assert!(pos_b > pos_a, "batches: {:?}", s.batches);
        assert_eq!(s.batches[pos_b].tasks, vec!["B".to_string()]);
        assert_eq!(s.batches[pos_b].width_limit, 1);

        // completed 提供前驱时 B 可成批；未提供前驱但前驱在 completed 之外的场景不提前
        let completed = BTreeSet::from(["A".to_string()]);
        let s2 = suggest_batches(&plan.tasks, &completed, &ConcurrencyPolicy::default());
        assert_eq!(s2.batches[0].tasks, vec!["B".to_string()]);
        assert_eq!(s2.batches[0].width_limit, 1);
    }

    #[test]
    fn width_limit_reflects_zero_model_cap_and_observed_active() {
        let mut m1 = spec("M1");
        m1.model = Some("m".into());
        m1.write = vec!["src/m1.rs".into()];
        let mut m2 = spec("M2");
        m2.model = Some("m".into());
        m2.write = vec!["src/m2.rs".into()];
        let p = norm(&[m1, m2]);

        let mut zero_cap = ConcurrencyPolicy::default();
        zero_cap.model_caps.insert("m".into(), 0);
        zero_cap.observed_active = 7;
        let s0 = suggest_batches(&p.tasks, &BTreeSet::new(), &zero_cap);
        assert!(!s0.batches.is_empty());
        assert_eq!(s0.batches[0].tasks.len(), 0);
        assert_eq!(s0.batches[0].width_limit, 0);
        assert_eq!(s0.observed_active, 7);

        let mut acct_cap = ConcurrencyPolicy::default();
        acct_cap.account_caps.insert("acct".into(), 1);
        acct_cap.model_accounts.insert("m".into(), "acct".into());
        acct_cap.observed_active = 3;
        let s1 = suggest_batches(&p.tasks, &BTreeSet::new(), &acct_cap);
        assert_eq!(s1.batches[0].tasks.len(), 1);
        assert_eq!(s1.batches[0].width_limit, 1);
        assert_eq!(s1.observed_active, 3);
        assert_eq!(BatchSuggestion::default().observed_active, 0);
    }

    #[test]
    fn multiple_reported_events_normalize_files_and_allow_metadata_supplement() {
        let tasks = norm(&[spec("T")]).tasks;
        let mut e1 = event(
            "T",
            1,
            "r1",
            "task.reported",
            json!({"files":["src/a.rs","src/b.rs"]}),
        );
        e1.occurred_at = "2026-12-23T00:00:01Z".into();
        let mut e2 = event(
            "T",
            1,
            "r2",
            "task.reported",
            json!({
                "files":["src\\b.rs","src/a.rs"],
                "why":"补充原因",
                "ac":["AC-01"],
                "checks_summary":"ok"
            }),
        );
        e2.occurred_at = "2026-12-23T00:00:02Z".into();
        let (views, _) =
            derive_task_views(&tasks, &[e1.clone(), e2.clone()], &BTreeMap::new(), "pd");
        let av = &views[0].attempts[0];
        assert_eq!(av.status, "reported");
        assert!(!av.ambiguous, "reasons: {:?}", av.ambiguity_reasons);
        assert!(
            !av.ambiguity_reasons
                .contains(&"conflicting_reported_files".to_string())
        );
        assert!(
            !av.ambiguity_reasons
                .contains(&"conflicting_terminal_events".to_string())
        );
        assert_eq!(av.why.as_deref(), Some("补充原因"));
        assert_eq!(av.ac, vec!["AC-01".to_string()]);

        // 真正不同的 files 集合仍判冲突，且不重复 push reason
        let mut e3 = event(
            "T",
            1,
            "r3",
            "task.reported",
            json!({"files":["src/other.rs"]}),
        );
        e3.occurred_at = "2026-12-23T00:00:03Z".into();
        let (views2, _) = derive_task_views(
            &tasks,
            &[e1, e2.clone(), e3.clone()],
            &BTreeMap::new(),
            "pd",
        );
        let av2 = &views2[0].attempts[0];
        assert!(av2.ambiguous);
        assert_eq!(
            av2.ambiguity_reasons
                .iter()
                .filter(|r| *r == "conflicting_reported_files")
                .count(),
            1
        );
        assert!(
            !av2.ambiguity_reasons
                .contains(&"conflicting_terminal_events".to_string())
        );
    }

    #[test]
    fn legacy_failed_and_cancelled_receipts_never_become_reported() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut d = spec("D");
        d.deps = vec!["A".into()];
        d.write = vec!["src/d.rs".into()];
        let mut b = spec("B");
        b.write = vec!["src/b.rs".into()];
        let mut c = spec("C");
        c.deps = vec!["B".into()];
        c.write = vec!["src/c.rs".into()];
        let plan = norm(&[a, d, b, c]);

        let legacy = BTreeMap::from([
            (
                "A".to_string(),
                vec![LegacyReceipt {
                    task_id: "A".into(),
                    attempt: 1,
                    path: std::path::PathBuf::from("workers/A/1/result.json"),
                    value: json!({"task_id":"A","attempt":1,"status":"failed","files":["src/a.rs"]}),
                }],
            ),
            (
                "B".to_string(),
                vec![LegacyReceipt {
                    task_id: "B".into(),
                    attempt: 1,
                    path: std::path::PathBuf::from("workers/B/1/result.json"),
                    value: json!({"task_id":"B","attempt":1,"status":"cancelled","files":["src/b.rs"]}),
                }],
            ),
        ]);
        let (views, _) = derive_task_views(&plan.tasks, &[], &legacy, &plan.plan_digest);
        assert_eq!(
            views.iter().find(|v| v.task_id == "A").unwrap().attempts[0].status,
            "failed"
        );
        assert_eq!(
            views.iter().find(|v| v.task_id == "B").unwrap().attempts[0].status,
            "cancelled"
        );

        let join = compute_join_view(&plan, &views, None, &[], None);
        assert!(!join.selected_attempts.contains_key("A"));
        assert!(!join.selected_attempts.contains_key("B"));

        let ready = compute_ready_tasks(&plan.tasks, &views, &ConcurrencyPolicy::default(), None);
        assert!(
            !ready.completed.contains(&"A".to_string())
                && !ready.completed.contains(&"B".to_string())
        );
        assert!(!ready.ready.contains(&"D".to_string()) && !ready.ready.contains(&"C".to_string()));

        // 显式 --selected 失败/取消回执同样不放行后继
        let adopted = BTreeMap::from([("A".to_string(), 1u32), ("B".to_string(), 1u32)]);
        let ready_sel = compute_ready_tasks(
            &plan.tasks,
            &views,
            &ConcurrencyPolicy::default(),
            Some(&adopted),
        );
        assert!(
            !ready_sel.ready.contains(&"D".to_string())
                && !ready_sel.ready.contains(&"C".to_string())
        );
    }

    #[test]
    fn join_with_plan_diff_does_not_pollute_unchanged_tasks() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut d = spec("D");
        d.write = vec!["src/d.rs".into()];
        let mut e = spec("E");
        e.deps = vec!["D".into()];
        e.write = vec!["src/e.rs".into()];
        let prev = norm(&[a.clone(), d.clone(), e.clone()]);

        let mut d2 = d.clone();
        d2.prompt = "updated prompt for D".into();
        let curr = norm(&[a, d2, e]);
        let diff = diff_plans(&prev, &curr);
        assert!(
            diff.needs_recheck.contains(&"D".to_string())
                && diff.needs_recheck.contains(&"E".to_string())
        );
        assert!(diff.unchanged.contains(&"A".to_string()));

        let evs = vec![
            event(
                "A",
                1,
                "ra",
                "task.reported",
                json!({"files":["src/a.rs"],"plan_digest":prev.plan_digest}),
            ),
            event(
                "D",
                1,
                "rd",
                "task.reported",
                json!({"files":["src/d.rs"],"plan_digest":prev.plan_digest}),
            ),
            event(
                "E",
                1,
                "re",
                "task.reported",
                json!({"files":["src/e.rs"],"plan_digest":prev.plan_digest}),
            ),
        ];
        let (views, _) = derive_task_views(&curr.tasks, &evs, &BTreeMap::new(), &curr.plan_digest);
        let join = compute_join_view(&curr, &views, None, &evs, Some(&diff));
        assert!(
            !join.needs_recheck.contains(&"A".to_string()),
            "needs_recheck: {:?}",
            join.needs_recheck
        );
        assert!(
            join.needs_recheck.contains(&"D".to_string())
                && join.needs_recheck.contains(&"E".to_string())
        );

        // 无 plan_diff 时保守回退仍检查旧 plan_digest；单任务 task_digest 一致则优先信任
        let join_fallback = compute_join_view(&curr, &views, None, &evs, None);
        assert!(join_fallback.needs_recheck.contains(&"A".to_string()));

        let evs_td = vec![event(
            "A",
            1,
            "rta",
            "task.reported",
            json!({
                "files":["src/a.rs"],
                "plan_digest":prev.plan_digest,
                "task_digest":curr.tasks.iter().find(|t| t.id == "A").unwrap().task_digest,
            }),
        )];
        let (views_td, _) =
            derive_task_views(&curr.tasks, &evs_td, &BTreeMap::new(), &curr.plan_digest);
        let join_td = compute_join_view(&curr, &views_td, None, &evs_td, None);
        assert!(
            join_td.needs_recheck.is_empty(),
            "needs_recheck: {:?}",
            join_td.needs_recheck
        );
    }

    #[test]
    fn zero_model_cap_propagates_deferred_downstream_and_zero_slots_blocks_scope_missing() {
        let mut a = spec("A");
        a.model = Some("m1".into());
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        b.write = vec!["src/b.rs".into()];
        let mut c = spec("C");
        c.deps = vec!["B".into()];
        c.write = vec!["src/c.rs".into()];
        let p = norm(&[a, b, c]);
        let mut policy = ConcurrencyPolicy::default();
        policy.model_caps.insert("m1".into(), 0);
        let s = suggest_batches(&p.tasks, &BTreeSet::new(), &policy);
        let deferred: BTreeSet<String> = s
            .batches
            .iter()
            .flat_map(|b| b.deferred_for_capacity.iter().cloned())
            .collect();
        for id in ["A", "B", "C"] {
            assert!(
                deferred.contains(id),
                "{id} missing from deferred: {:?}",
                s.batches
            );
            assert!(!s.batches.iter().any(|b| b.tasks.contains(&id.to_string())));
        }
        assert!(
            s.diagnostics
                .iter()
                .any(|d| d.scope == "B" && d.code == "capacity_deferred_downstream")
        );
        assert!(
            s.diagnostics
                .iter()
                .any(|d| d.scope == "C" && d.code == "capacity_deferred_downstream")
        );
        assert!(!s.host_direct_suggestions.is_empty());

        // width_limit == 0 时 scope_missing 也不输出非空执行批
        let sm = spec("S");
        let p2 = norm(&[sm]);
        assert!(p2.tasks[0].scope_missing);
        let zero_policy = ConcurrencyPolicy {
            host_slots: Some(0),
            ..Default::default()
        };
        let s2 = suggest_batches(&p2.tasks, &BTreeSet::new(), &zero_policy);
        assert!(!s2.batches.is_empty());
        assert!(
            s2.batches
                .iter()
                .all(|b| b.tasks.is_empty() && b.width_limit == 0),
            "batches: {:?}",
            s2.batches
        );
        assert!(
            s2.batches
                .iter()
                .any(|b| b.deferred_for_capacity.contains(&"S".to_string()))
        );
        assert!(
            s2.diagnostics
                .iter()
                .any(|d| d.code == "missing_scope" && d.scope == "S")
        );
        assert!(s2.diagnostics.iter().any(|d| d.code == "zero_capacity"));
    }

    #[test]
    fn downstream_fanout_counts_transitive_dependents_and_orders_before_id() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut z = spec("Z");
        z.write = vec!["src/z.rs".into()];
        let mut z1 = spec("Z1");
        z1.deps = vec!["Z".into()];
        z1.write = vec!["src/z1.rs".into()];
        let mut z2 = spec("Z2");
        z2.deps = vec!["Z1".into()];
        z2.write = vec!["src/z2.rs".into()];
        let plan = norm(&[a, z, z1, z2]);

        let g = analyze_task_graph(&plan.tasks);
        assert_eq!(g.downstream_fanout.get("A"), Some(&0));
        assert_eq!(g.downstream_fanout.get("Z"), Some(&2));

        let policy = ConcurrencyPolicy {
            host_slots: Some(1),
            ..Default::default()
        };
        let s = suggest_batches(&plan.tasks, &BTreeSet::new(), &policy);
        let ordered: Vec<&str> = s
            .batches
            .iter()
            .flat_map(|b| b.tasks.iter().map(String::as_str))
            .collect();
        let pos_z = ordered
            .iter()
            .position(|id| *id == "Z")
            .expect("Z scheduled");
        let pos_a = ordered
            .iter()
            .position(|id| *id == "A")
            .expect("A scheduled");
        assert!(pos_z < pos_a, "ordered: {:?}", ordered);
    }

    #[test]
    fn retry_in_progress_does_not_complete_task_from_old_attempt() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        b.write = vec!["src/b.rs".into()];
        let plan = norm(&[a, b]);

        let mut disp2 = event(
            "A",
            2,
            "a-d2",
            "task.dispatched",
            json!({"instance_id":"i2"}),
        );
        disp2.occurred_at = "2026-12-23T00:03:00Z".into();
        let mut rep1 = event(
            "A",
            1,
            "a-r1",
            "task.reported",
            json!({"files":["src/a.rs"]}),
        );
        rep1.occurred_at = "2026-12-23T00:05:00Z".into();
        let (views, _) = derive_task_views(
            &plan.tasks,
            &[disp2, rep1],
            &BTreeMap::new(),
            &plan.plan_digest,
        );

        let tv = views.iter().find(|v| v.task_id == "A").unwrap();
        assert_eq!(tv.status, "dispatched");
        let ready = compute_ready_tasks(&plan.tasks, &views, &ConcurrencyPolicy::default(), None);
        assert!(!ready.completed.contains(&"A".to_string()));
        assert!(!ready.ready.contains(&"B".to_string()));
    }

    #[test]
    fn invalid_explicit_adopted_attempt_never_falls_back_to_other_clean_receipt() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        b.write = vec!["src/b.rs".into()];
        let plan = norm(&[a, b]);

        let mut rep1 = event(
            "A",
            1,
            "a-r1",
            "task.reported",
            json!({"files":["src/a.rs"]}),
        );
        rep1.occurred_at = "2026-12-23T00:01:00Z".into();
        let mut fail2 = event("A", 2, "a-f2", "task.failed", json!({"root_cause":"boom"}));
        fail2.occurred_at = "2026-12-23T00:02:00Z".into();
        let (views, _) = derive_task_views(
            &plan.tasks,
            &[rep1, fail2],
            &BTreeMap::new(),
            &plan.plan_digest,
        );

        let adopted = BTreeMap::from([("A".to_string(), 2u32)]);
        let ready = compute_ready_tasks(
            &plan.tasks,
            &views,
            &ConcurrencyPolicy::default(),
            Some(&adopted),
        );
        assert!(!ready.completed.contains(&"A".to_string()));
        assert!(!ready.ready.contains(&"B".to_string()));
        assert!(
            ready
                .diagnostics
                .iter()
                .any(|d| d.code == "adopted_attempt_not_reported")
        );
    }

    #[cfg(unix)]
    #[allow(non_snake_case)]
    #[test]
    fn case_sensitive_fs_preserves_coexisting_src_and_Src() {
        let root_tmp = tempfile::tempdir().unwrap();
        let root = root_tmp.path();
        fs::create_dir_all(root.join("Src")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("Src/a.rs"), "pub fn upper() {}\n").unwrap();
        fs::write(root.join("src/a.rs"), "pub fn lower() {}\n").unwrap();
        // Case-insensitive filesystems collapse src/ and Src/; skip there.
        if fs::read_to_string(root.join("Src/a.rs")).unwrap() != "pub fn upper() {}\n" {
            return;
        }

        let mut u = spec("U");
        u.write = vec!["Src/a.rs".into()];
        let mut l = spec("L");
        l.write = vec!["src/a.rs".into()];
        let p = normalize_plan(&[u, l], Some(root));

        assert_eq!(p.tasks[0].write_paths, vec!["Src/a.rs".to_string()]);
        assert_eq!(p.tasks[1].write_paths, vec!["src/a.rs".to_string()]);
        assert_ne!(p.tasks[0].task_digest, p.tasks[1].task_digest);
        assert!(pair_conflict(&p.tasks[0], &p.tasks[1]).is_none());
        let s = suggest_batches(&p.tasks, &BTreeSet::new(), &ConcurrencyPolicy::default());
        assert!(
            s.batches
                .iter()
                .any(|b| b.tasks.contains(&"U".to_string()) && b.tasks.contains(&"L".to_string())),
            "batches: {:?}",
            s.batches
        );
    }

    #[test]
    fn atomic_event_publish_failure_does_not_create_partial_target() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let staging = tmp_dir.path().join(".tmp.test.json");
        fs::write(&staging, b"{\"partial\":true}").unwrap();
        let missing_target = tmp_dir.path().join("nonexistent").join("event.json");
        let err = publish_event_atomically(&staging, &missing_target).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert!(!missing_target.exists());
        fs::remove_file(&staging).unwrap();

        let mut ev = event(
            "A",
            1,
            "atomic-fail",
            "task.reported",
            json!({"files":["src/a.rs"]}),
        );
        ev.occurred_at = "2026-12-23T00:01:00Z".into();
        let key = sha256_hex(&format!("{}\0{}", ev.source_id, ev.event_id));
        let events_dir = tmp_dir.path().join(".preen/flow/runs/run-1/events");
        let blocked_target = events_dir.join(format!("{key}.json"));
        fs::create_dir_all(&blocked_target).unwrap();

        assert!(record_task_event(tmp_dir.path(), &ev).is_err());
        let entries: Vec<_> = fs::read_dir(&events_dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].path().is_dir());
    }

    #[test]
    fn ready_preserves_full_graph_anomaly_diagnostics() {
        let mut s = spec("S");
        s.deps = vec!["S".into()];
        let plan = norm(&[s]);
        let ready = compute_ready_tasks(&plan.tasks, &[], &ConcurrencyPolicy::default(), None);
        assert_eq!(ready.anomalous, vec!["S".to_string()]);
        assert_eq!(
            ready
                .diagnostics
                .iter()
                .filter(|d| d.code == "self_loop")
                .count(),
            1
        );
    }

    #[test]
    fn ready_completed_predecessor_schedules_successor_batches_without_missing_dep() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        b.write = vec!["src/b.rs".into()];
        // 与 B 无关的在途任务不应被排入批次
        let mut c = spec("C");
        c.write = vec!["src/c.rs".into()];
        let plan = norm(&[a, b, c]);
        let evs = vec![
            event("A", 1, "ra", "task.reported", json!({"files":["src/a.rs"]})),
            event("C", 1, "dc", "task.dispatched", json!({})),
        ];
        let (views, _) = derive_task_views(&plan.tasks, &evs, &BTreeMap::new(), &plan.plan_digest);
        let ready = compute_ready_tasks(&plan.tasks, &views, &ConcurrencyPolicy::default(), None);
        assert!(ready.completed.contains(&"A".to_string()));
        assert!(ready.ready.contains(&"B".to_string()));
        assert!(ready.insufficient_evidence.contains(&"C".to_string()));
        let batched: Vec<&str> = ready
            .batches
            .iter()
            .flat_map(|b| b.tasks.iter().map(String::as_str))
            .collect();
        assert!(batched.contains(&"B"), "batches: {:?}", ready.batches);
        assert!(
            !batched.contains(&"A") && !batched.contains(&"C"),
            "batches: {:?}",
            ready.batches
        );
        assert!(
            !ready
                .diagnostics
                .iter()
                .any(|d| d.code == "missing_dependency"),
            "diags: {:?}",
            ready.diagnostics
        );
    }

    #[test]
    fn ready_and_join_reject_stale_receipts_unify_digest_fallback_and_check_selected() {
        let mut a = spec("A");
        a.write = vec!["src/a.rs".into()];
        let mut b = spec("B");
        b.deps = vec!["A".into()];
        b.write = vec!["src/b.rs".into()];
        let plan = norm(&[a, b]);
        let a_td = plan.tasks[0].task_digest.clone();

        // 1. 旧回执仅带过期 plan_digest：ready 不放行 A、不派生 B，报告诊断；显式 selected 同样拦截
        let legacy: BTreeMap<String, Vec<LegacyReceipt>> = BTreeMap::from([(
            "A".to_string(),
            vec![LegacyReceipt {
                task_id: "A".into(),
                attempt: 1,
                path: std::path::PathBuf::from("result.json"),
                value: json!({"status":"done","files":["src/a.rs"],"plan_digest":"old-plan"}),
            }],
        )]);
        let (views_old, _) = derive_task_views(&plan.tasks, &[], &legacy, &plan.plan_digest);
        let r_old =
            compute_ready_tasks(&plan.tasks, &views_old, &ConcurrencyPolicy::default(), None);
        assert!(!r_old.completed.contains(&"A".to_string()));
        assert!(!r_old.ready.contains(&"B".to_string()));
        assert!(
            r_old
                .diagnostics
                .iter()
                .any(|d| d.code == "stale_attempt_digest" && d.scope == "A")
        );

        let adopted = BTreeMap::from([("A".to_string(), 1u32)]);
        let r_sel = compute_ready_tasks(
            &plan.tasks,
            &views_old,
            &ConcurrencyPolicy::default(),
            Some(&adopted),
        );
        assert!(
            !r_sel.completed.contains(&"A".to_string()) && !r_sel.ready.contains(&"B".to_string())
        );
        assert!(
            r_sel
                .diagnostics
                .iter()
                .any(|d| d.code == "adopted_attempt_stale" && d.scope == "A")
        );

        let join_old = compute_join_view(&plan, &views_old, None, &[], None);
        assert!(join_old.needs_recheck.contains(&"A".to_string()));
        assert!(
            join_old
                .diagnostics
                .iter()
                .any(|d| d.code == "stale_attempt_digest")
        );

        // 2. task_digest 优先：匹配当前 task_digest 即便 plan_digest 过期也有效
        let ev_td_ok = vec![event(
            "A",
            1,
            "r1",
            "task.reported",
            json!({
                "files":["src/a.rs"], "task_digest": a_td, "plan_digest": "old-plan"
            }),
        )];
        let (v_td_ok, _) =
            derive_task_views(&plan.tasks, &ev_td_ok, &BTreeMap::new(), &plan.plan_digest);
        let r_td_ok =
            compute_ready_tasks(&plan.tasks, &v_td_ok, &ConcurrencyPolicy::default(), None);
        assert!(
            r_td_ok.completed.contains(&"A".to_string())
                && r_td_ok.ready.contains(&"B".to_string())
        );
        let j_td_ok = compute_join_view(&plan, &v_td_ok, None, &[], None);
        assert!(j_td_ok.needs_recheck.is_empty());

        // 3. task_digest 不匹配时即便 plan_digest 匹配也判过期
        let ev_td_bad = vec![event(
            "A",
            1,
            "r2",
            "task.reported",
            json!({
                "files":["src/a.rs"], "task_digest": "stale-td", "plan_digest": plan.plan_digest
            }),
        )];
        let (v_td_bad, _) =
            derive_task_views(&plan.tasks, &ev_td_bad, &BTreeMap::new(), &plan.plan_digest);
        let r_td_bad =
            compute_ready_tasks(&plan.tasks, &v_td_bad, &ConcurrencyPolicy::default(), None);
        assert!(
            !r_td_bad.completed.contains(&"A".to_string())
                && !r_td_bad.ready.contains(&"B".to_string())
        );
        let j_td_bad = compute_join_view(&plan, &v_td_bad, None, &[], None);
        assert!(j_td_bad.needs_recheck.contains(&"A".to_string()));

        // 4. 无任何摘要的旧回执兼容放行
        let ev_none = vec![event(
            "A",
            1,
            "r3",
            "task.reported",
            json!({"files":["src/a.rs"]}),
        )];
        let (v_none, _) =
            derive_task_views(&plan.tasks, &ev_none, &BTreeMap::new(), &plan.plan_digest);
        let r_none = compute_ready_tasks(&plan.tasks, &v_none, &ConcurrencyPolicy::default(), None);
        assert!(
            r_none.completed.contains(&"A".to_string()) && r_none.ready.contains(&"B".to_string())
        );
        assert!(!r_none.batches.is_empty());
    }
}
