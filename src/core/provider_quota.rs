//! Lightweight AI Provider, Model Roster, Quota Ledger (`quota.json` with `File::lock` advisory
//! concurrency guard and cross-cycle read-time auto-unlock), and Deterministic Role Router.
//!
//! Distills the essential 20% of Beacon (provider window pools, model role priorities, independent
//! per-model vs provider cooldowns, burn-urgency bonus, and local probe commands) into a pure
//! serverless local engine with zero background daemons and zero database dependencies.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::PathBuf,
    process::Command,
    str::FromStr,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    core::agent_manager::{
        AgentInventorySnapshot, AgentPresence, ManagedAgentId, build_augmented_path_env,
    },
    i18n::Language,
    platform::{
        PreenPaths, acquire_exclusive_file_lock, configure_hidden_process,
        run_command_with_timeout, validate_safe_slug,
    },
};

fn default_true() -> bool {
    true
}

fn default_window_hours() -> u32 {
    5
}

fn default_model_priority() -> u16 {
    80
}

/// Quota reset window semantics for an AI subscription or API provider.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QuotaWindowKind {
    /// Rolling usage window (e.g. 5h or 24h subscription cap).
    #[default]
    Rolling,
    /// Monthly / fixed billing cycle quota.
    Monthly,
    /// Pay-as-you-go API token pool (never auto-exhausts unless explicitly marked).
    Payg,
}

impl QuotaWindowKind {
    pub const ALL: [Self; 3] = [Self::Rolling, Self::Monthly, Self::Payg];

    pub const fn index(self) -> usize {
        match self {
            Self::Rolling => 0,
            Self::Monthly => 1,
            Self::Payg => 2,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rolling => "rolling",
            Self::Monthly => "monthly",
            Self::Payg => "payg",
        }
    }

    pub const fn label_localized(self, lang: Language) -> &'static str {
        match self {
            Self::Rolling => lang.tr("滚动窗口", "Rolling Window"),
            Self::Monthly => lang.tr("月度周期", "Monthly Cycle"),
            Self::Payg => lang.tr("按量 API", "Pay-As-You-Go"),
        }
    }
}

impl FromStr for QuotaWindowKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rolling" | "window" => Ok(Self::Rolling),
            "monthly" | "month" | "cycle" => Ok(Self::Monthly),
            "payg" | "api" | "pay-as-you-go" => Ok(Self::Payg),
            other => bail!("不支持的额度窗口类型 `{other}`（可选：rolling, monthly, payg）"),
        }
    }
}

/// Coarse health tier for a provider subscription or API pool.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QuotaHealthLevel {
    #[default]
    Unknown,
    Healthy,
    Low,
    Exhausted,
}

impl QuotaHealthLevel {
    pub const ALL: [Self; 4] = [Self::Healthy, Self::Low, Self::Exhausted, Self::Unknown];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Healthy => "healthy",
            Self::Low => "low",
            Self::Exhausted => "exhausted",
        }
    }

    pub const fn label_localized(self, lang: Language) -> &'static str {
        match self {
            Self::Unknown => lang.tr("未知", "Unknown"),
            Self::Healthy => lang.tr("充足", "Healthy"),
            Self::Low => lang.tr("低额预警", "Low Quota"),
            Self::Exhausted => lang.tr("已耗尽", "Exhausted"),
        }
    }
}

impl fmt::Display for QuotaHealthLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for QuotaHealthLevel {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "healthy" | "ok" | "normal" | "good" => Ok(Self::Healthy),
            "low" | "warn" | "warning" => Ok(Self::Low),
            "exhausted" | "empty" | "out" | "depleted" => Ok(Self::Exhausted),
            "unknown" | "stale" | "reset" => Ok(Self::Unknown),
            other => bail!("不支持的额度状态 `{other}`（可选：healthy, low, exhausted, unknown）"),
        }
    }
}

/// Declarative AI subscription / API provider definition persisted in `[providers.<id>]` in `preen.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    #[serde(default)]
    pub window_kind: QuotaWindowKind,
    #[serde(default = "default_window_hours")]
    pub window_hours: u32,
    /// Installed local AI CLI/IDE agents capable of routing through this provider subscription.
    #[serde(default)]
    pub bound_agents: BTreeSet<ManagedAgentId>,
    /// Optional user-supplied local shell/Bun probe command printing JSON `{"remaining_pct": 75, "level": "healthy"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_command: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            window_kind: QuotaWindowKind::Rolling,
            window_hours: 5,
            bound_agents: BTreeSet::new(),
            probe_command: None,
            enabled: true,
            notes: None,
        }
    }
}

/// Declarative AI model entry persisted in `[models.<id>]` in `preen.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Engineering roles this model excels at (e.g. `"fast"`, `"design"`, `"code"`, `"review"`).
    #[serde(default)]
    pub roles: Vec<String>,
    /// Base priority (`1..=100`) within its roles (replaces external benchmark scraping).
    #[serde(default = "default_model_priority")]
    pub priority: u16,
    /// Optional preferred agent overrides when invoking this specific model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferred_agents: Vec<ManagedAgentId>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl ModelConfig {
    pub fn label<'a>(&'a self, id: &'a str) -> &'a str {
        self.display_name.as_deref().unwrap_or(id)
    }
}

/// Validates a model identifier (`[models.<id>]`), permitting vendor namespaces (`/`), colons (`:`),
/// dots (`.`), underscores (`_`), and hyphens (`-`) while rejecting whitespace or control chars.
pub fn validate_model_id(model_id: &str) -> Result<()> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() || trimmed != model_id {
        bail!("模型标识不能为空或包含首尾空白字符");
    }
    if trimmed.len() > 128 {
        bail!("模型标识长度不能超过 128 个字符：`{trimmed}`");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@'))
    {
        bail!("模型标识 `{trimmed}` 仅允许包含英文字母、数字及 `-` `_` `.` `/` `:` `@`");
    }
    Ok(())
}

/// Explicit candidate rule inside a semantic role routing tier (`[routing.roles.<role>]`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoleCandidateRule {
    pub agent: ManagedAgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// Semantic routing role definition (e.g. `fast`, `design`, `code`, `review`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoutingRoleConfig {
    pub description: String,
    /// Match intent keywords (e.g. `["qa", "explain", "triage"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_intents: Vec<String>,
    /// Ordered explicit `(agent, model)` preferences checked first before dynamic model scoring.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<RoleCandidateRule>,
}

/// Top-level `[routing]` policy section inside `preen.toml`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoutingPolicyConfig {
    #[serde(default)]
    pub roles: BTreeMap<String, RoutingRoleConfig>,
    /// Global per-Agent launch arguments applied across all roles and pinned stages (`[routing.agent_args]`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_args: BTreeMap<ManagedAgentId, Vec<String>>,
}

impl RoutingPolicyConfig {
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty() && self.agent_args.is_empty()
    }

    /// Sets global launch arguments for `agent`; `[]` removes the entry and NUL bytes are rejected.
    pub fn set_agent_args(&mut self, agent: ManagedAgentId, args: Vec<String>) -> Result<()> {
        if args.iter().any(|arg| arg.contains('\0')) {
            bail!("Agent `{}` 的启动参数不能包含 NUL 字符", agent.as_str());
        }
        if args.is_empty() {
            self.agent_args.remove(&agent);
        } else {
            self.agent_args.insert(agent, args);
        }
        Ok(())
    }
}

/// Live mutable runtime quota & cooldown state for a single provider in `quota.json`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderQuotaState {
    #[serde(default)]
    pub level: QuotaHealthLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    /// True when cross-cycle read-time auto-unlock recovered a passed `reset_at` window.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

impl ProviderQuotaState {
    pub fn is_on_cooldown(&self, now: DateTime<Utc>) -> bool {
        self.cooldown_until.is_some_and(|until| until > now)
    }

    pub fn remaining_cooldown_secs(&self, now: DateTime<Utc>) -> Option<i64> {
        let until = self.cooldown_until?;
        (until > now).then(|| (until - now).num_seconds().max(1))
    }
}

/// Independent per-model cooldown state in `quota.json` (e.g. 429 on one flagship model without
/// blocking sibling fast/fallback models on the same provider subscription).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelCooldownState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

impl ModelCooldownState {
    pub fn is_on_cooldown(&self, now: DateTime<Utc>) -> bool {
        self.cooldown_until.is_some_and(|until| until > now)
    }
}

/// Dynamic live quota ledger persisted at `<data_dir>/quota.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QuotaLedger {
    #[serde(default = "default_ledger_version")]
    pub version: u32,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderQuotaState>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelCooldownState>,
}

fn default_ledger_version() -> u32 {
    1
}

impl Default for QuotaLedger {
    fn default() -> Self {
        Self {
            version: 1,
            providers: BTreeMap::new(),
            models: BTreeMap::new(),
        }
    }
}

impl QuotaLedger {
    /// Loads `quota.json` and immediately applies cross-cycle read-time auto-unlock at `Utc::now()`
    /// so expired cooldowns and elapsed rolling reset windows recover with zero background daemons.
    pub fn load_or_default(paths: &PreenPaths) -> Result<Self> {
        Self::load_at(paths, Utc::now())
    }

    pub fn load_at(paths: &PreenPaths, now: DateTime<Utc>) -> Result<Self> {
        let path = paths.quota_json_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("读取额度账本失败：{}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let mut ledger: Self = serde_json::from_str(&raw)
            .with_context(|| format!("解析 quota.json 失败：{}", path.display()))?;
        ledger.unlock_expired_at(now);
        Ok(ledger)
    }

    /// Saves `quota.json` atomically with `0o600` owner-only permissions on Unix.
    pub fn save(&self, paths: &PreenPaths) -> Result<()> {
        let mut json = serde_json::to_string_pretty(self).context("序列化 quota.json 失败")?;
        json.push('\n');
        crate::platform::atomic_write_secret_str(&paths.quota_json_path(), &json)
    }

    /// Acquires an exclusive cross-process advisory file lock (`.preen-quota.lock`), loads the
    /// freshest `quota.json`, applies `mutate_fn`, and atomically writes it back.
    pub fn update_locked<T>(
        paths: &PreenPaths,
        mutate_fn: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let _guard = acquire_exclusive_file_lock(&paths.quota_lock_path())?;

        let mut ledger = Self::load_or_default(paths)?;
        let out = mutate_fn(&mut ledger)?;
        ledger.unlock_expired_at(Utc::now());
        ledger.save(paths)?;
        Ok(out)
    }

    /// Cross-cycle read-time auto-unlock:
    /// - Expired provider or model `cooldown_until <= now` clears automatically.
    /// - Providers in `Exhausted` or `Low` state whose `reset_at <= now` automatically recover
    ///   to `Unknown + stale = true` instead of deadlocking forever without a daemon.
    pub fn unlock_expired_at(&mut self, now: DateTime<Utc>) -> bool {
        let mut changed = false;
        for state in self.providers.values_mut() {
            if state.cooldown_until.is_some_and(|u| u <= now) {
                state.cooldown_until = None;
                state.reason = None;
                changed = true;
            }
            if state.reset_at.is_some_and(|r| r <= now) {
                if matches!(
                    state.level,
                    QuotaHealthLevel::Exhausted | QuotaHealthLevel::Low
                ) {
                    state.level = QuotaHealthLevel::Unknown;
                    state.stale = true;
                }
                state.remaining_pct = None;
                state.reset_at = None;
                changed = true;
            }
        }
        self.models.retain(|_, m| {
            if m.cooldown_until.is_some_and(|u| u <= now) {
                changed = true;
                false
            } else {
                m.cooldown_until.is_some()
            }
        });
        changed
    }

    /// Reports live quota level / remaining percentage / reset window for `provider_id`.
    pub fn report_provider_quota(
        &mut self,
        provider_id: &str,
        level: Option<QuotaHealthLevel>,
        remaining_pct: Option<u8>,
        reset_at: Option<DateTime<Utc>>,
        reason: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<ProviderQuotaState> {
        validate_safe_slug(provider_id)?;
        let clamped_pct = remaining_pct.map(|p| p.min(100));
        let inferred_level = match (level, clamped_pct) {
            (Some(explicit), _) => explicit,
            (None, Some(0)) => QuotaHealthLevel::Exhausted,
            (None, Some(1..=19)) => QuotaHealthLevel::Low,
            (None, Some(20..)) | (None, None) => QuotaHealthLevel::Healthy,
        };

        let entry = self.providers.entry(provider_id.to_string()).or_default();
        entry.level = inferred_level;
        if let Some(pct) = clamped_pct {
            entry.remaining_pct = Some(pct);
        } else if inferred_level == QuotaHealthLevel::Exhausted {
            entry.remaining_pct = Some(0);
        }
        if reset_at.is_some() {
            entry.reset_at = reset_at;
        }
        if let Some(r) = reason {
            entry.reason = (!r.trim().is_empty()).then(|| r.trim().to_string());
        }
        if inferred_level == QuotaHealthLevel::Healthy {
            entry.cooldown_until = None;
        }
        entry.stale = false;
        entry.updated_at = Some(now);
        Ok(entry.clone())
    }

    pub fn set_provider_cooldown(
        &mut self,
        provider_id: &str,
        duration: ChronoDuration,
        reason: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>> {
        validate_safe_slug(provider_id)?;
        let until = now + duration;
        let entry = self.providers.entry(provider_id.to_string()).or_default();
        entry.cooldown_until = Some(until);
        entry.reason = reason.filter(|s| !s.trim().is_empty());
        entry.updated_at = Some(now);
        Ok(until)
    }

    pub fn set_model_cooldown(
        &mut self,
        model_id: &str,
        duration: ChronoDuration,
        reason: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>> {
        let trimmed = model_id.trim();
        if trimmed.is_empty() {
            bail!("模型 ID 不能为空");
        }
        let until = now + duration;
        self.models.insert(
            trimmed.to_string(),
            ModelCooldownState {
                cooldown_until: Some(until),
                reason: reason.filter(|s| !s.trim().is_empty()),
                updated_at: Some(now),
            },
        );
        Ok(until)
    }

    /// Clears cooldown (and resets `Exhausted` to `Healthy`) on a matching provider and/or model ID.
    pub fn clear_cooldown(&mut self, target_id: &str, now: DateTime<Utc>) -> bool {
        let mut cleared = false;
        if let Some(p) = self.providers.get_mut(target_id)
            && (p.cooldown_until.is_some() || p.level == QuotaHealthLevel::Exhausted)
        {
            p.cooldown_until = None;
            p.reason = None;
            if p.level == QuotaHealthLevel::Exhausted {
                p.level = QuotaHealthLevel::Healthy;
                p.remaining_pct = None;
            }
            p.updated_at = Some(now);
            cleared = true;
        }
        if self.models.remove(target_id).is_some() {
            cleared = true;
        }
        cleared
    }
}

/// Parses human-friendly compact duration strings such as `"30m"`, `"2h"`, `"90s"`, `"1d"`, or `"1h30m"`.
pub fn parse_compact_duration(raw: &str) -> Result<ChronoDuration> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        bail!("时长不能为空（示例：30m, 2h, 90s）");
    }
    if let Ok(mins) = s.parse::<i64>() {
        if mins <= 0 {
            bail!("冷却时长必须大于 0");
        }
        return Ok(ChronoDuration::minutes(mins));
    }

    let mut total_secs: i64 = 0;
    let mut num_buf = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
        } else {
            if num_buf.is_empty() {
                bail!("无法解析时长 `{raw}`（示例：30m, 2h, 1h30m）");
            }
            let val: i64 = num_buf.parse()?;
            num_buf.clear();
            let mult = match ch {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                'd' => 86_400,
                _ => bail!("不支持的时长单位 `{ch}`（支持 s, m, h, d）"),
            };
            total_secs = total_secs.saturating_add(val.saturating_mul(mult));
        }
    }
    if !num_buf.is_empty() {
        bail!("时长 `{raw}` 缺少单位（如 m 或 h）");
    }
    if total_secs <= 0 {
        bail!("时长必须大于 0");
    }
    Ok(ChronoDuration::seconds(total_secs))
}

/// Formats a compact human-readable countdown (`42m`, `1h 15m`, `3d 2h`).
pub fn format_countdown(target: DateTime<Utc>, now: DateTime<Utc>) -> Option<String> {
    if target <= now {
        return None;
    }
    let secs = (target - now).num_seconds();
    if secs < 60 {
        Some(format!("{secs}s"))
    } else if secs < 3600 {
        Some(format!("{}m", (secs + 30) / 60))
    } else if secs < 86_400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            Some(format!("{h}h"))
        } else {
            Some(format!("{h}h {m}m"))
        }
    } else {
        let d = secs / 86_400;
        let h = (secs % 86_400) / 3600;
        Some(format!("{d}d {h}h"))
    }
}

/// Payload accepted by `preen quota import --stdin` or returned by custom `probe_command` scripts.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProbeJsonPayload {
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub remaining_pct: Option<u8>,
    #[serde(default)]
    pub resets_in: Option<String>,
    #[serde(default)]
    pub reset_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Executes a provider's user-configured local `probe_command` with an 8-second timeout guard and
/// updates `QuotaLedger` if it returns valid JSON.
pub fn run_provider_probe_command(
    paths: &PreenPaths,
    provider_id: &str,
    probe_cmd: &str,
    timeout: Duration,
) -> Result<ProviderQuotaState> {
    let trimmed = probe_cmd.trim();
    if trimmed.is_empty() {
        bail!("供应商 `{provider_id}` 未配置本地额度探针命令（probe_command）");
    }

    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(trimmed);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(trimmed);
        c
    };
    configure_hidden_process(&mut cmd);
    if !paths.is_sandboxed() {
        cmd.env("PATH", build_augmented_path_env(paths, None));
    }
    let output =
        run_command_with_timeout(cmd, timeout, &format!("供应商 `{provider_id}` 探针命令"))?;
    if !output.status.success() {
        let err_txt = String::from_utf8_lossy(&output.stderr);
        bail!("探针命令退出码非零 ({})：{}", output.status, err_txt.trim());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: ProbeJsonPayload = serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "探针输出不是有效的 JSON（期望 {{\"remaining_pct\": 80, \"level\": \"healthy\"}}）：{}",
            stdout.trim()
        )
    })?;
    let now = Utc::now();
    let lvl = match parsed.level.as_deref() {
        Some(s) => Some(s.parse::<QuotaHealthLevel>()?),
        None => None,
    };
    let reset_at = match (parsed.reset_at, parsed.resets_in.as_deref()) {
        (Some(dt), _) => Some(dt),
        (None, Some(dur_s)) => Some(now + parse_compact_duration(dur_s)?),
        (None, None) => None,
    };
    QuotaLedger::update_locked(paths, |ledger| {
        ledger.report_provider_quota(
            provider_id,
            lvl,
            parsed.remaining_pct,
            reset_at,
            parsed.reason,
            now,
        )
    })
}

/// Concrete deterministic winner produced by `resolve_role_route`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResolvedRoute {
    pub role: String,
    pub agent: ManagedAgentId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub effective_score: i32,
    pub fallback_used: bool,
    /// Selected only because every healthier candidate was unavailable; hosts should not retry-spin.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cooled: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_candidates: Vec<String>,
    /// Agent-global launch arguments for the final selected `agent` (pass as separate argv items).
    #[serde(default)]
    pub launch_args: Vec<String>,
}

/// Evaluates explicit `RoutingRoleConfig` candidates + dynamic `[models]` / `[providers]` against
/// live installed agents (`AgentInventorySnapshot`) and `QuotaLedger` (`quota.json`) to pick the
/// single best deterministic `(agent, model)` pair for `role`.
pub fn resolve_role_route(
    role: &str,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
    now: DateTime<Utc>,
) -> Result<ResolvedRoute> {
    let norm_role = role.trim().to_ascii_lowercase();
    let is_agent_installed = |agent: ManagedAgentId| -> (bool, Option<PathBuf>) {
        // When `inventory.items` is empty (e.g. pure unit test without host scan), treat CLI agents
        // as available unless populated; when populated, strictly enforce `Presence::Installed`.
        if inventory.items.is_empty() {
            return (true, None);
        }
        match inventory.get(agent) {
            Some(item) if item.presence == AgentPresence::Installed => {
                (true, item.primary_binary().map(|b| b.path.clone()))
            }
            _ => (false, None),
        }
    };

    let check_provider_and_model_health = |prov_id: Option<&str>,
                                           model_id: Option<&str>|
     -> std::result::Result<(i32, String), String> {
        if let Some(mid) = model_id {
            if let Some(mc) = models.get(mid)
                && !mc.enabled
            {
                return Err(format!("模型 `{mid}` 已禁用"));
            }
            if let Some(ms) = quota.models.get(mid)
                && ms.is_on_cooldown(now)
            {
                let rem = ms
                    .cooldown_until
                    .and_then(|u| format_countdown(u, now))
                    .unwrap_or_else(|| "active".into());
                return Err(format!("模型 `{mid}` 处于冷却中（剩余 {rem}）"));
            }
        }

        let resolved_prov = prov_id.or_else(|| {
            model_id
                .and_then(|m| models.get(m))
                .map(|mc| mc.provider.as_str())
        });

        let mut score_delta: i32 = 0;
        let mut note = String::from("状态正常");
        if let Some(pid) = resolved_prov {
            if let Some(pcfg) = providers.get(pid)
                && !pcfg.enabled
            {
                return Err(format!("供应商 `{pid}` 已禁用"));
            }
            if let Some(pstate) = quota.providers.get(pid) {
                if pstate.is_on_cooldown(now) {
                    let rem = pstate
                        .cooldown_until
                        .and_then(|u| format_countdown(u, now))
                        .unwrap_or_else(|| "active".into());
                    return Err(format!("供应商 `{pid}` 处于冷却中（剩余 {rem}）"));
                }
                if pstate.level == QuotaHealthLevel::Exhausted {
                    return Err(format!("供应商 `{pid}` 当前周期额度已耗尽"));
                }
                if pstate.level == QuotaHealthLevel::Low
                    || pstate.remaining_pct.is_some_and(|pct| pct < 20)
                {
                    score_delta -= 25;
                    note = format!("供应商 `{pid}` 低额避让 (-25)");
                } else if let (Some(reset_at), Some(pct)) = (pstate.reset_at, pstate.remaining_pct)
                {
                    // Burn-urgency bonus (+12): rolling window resets within 60m with >=60% quota
                    // left, enough to overtake an adjacent rank (+12 > 8 rank step)!
                    let mins_left = (reset_at - now).num_minutes();
                    if (1..=60).contains(&mins_left) && pct >= 60 {
                        score_delta += 12;
                        note = format!("窗口即将重置（余 {pct}% / {mins_left}m），优先消耗 (+12)");
                    }
                }
            }
        }

        Ok((score_delta, note))
    };

    let mut skipped = Vec::new();
    let mut best: Option<ResolvedRoute> = None;

    // 1. Evaluate explicit ordered role candidates first (giving rank bonus 120, 112, 104...)
    if let Some(role_cfg) = routing.roles.get(&norm_role) {
        for (idx, cand) in role_cfg.candidates.iter().enumerate() {
            let (installed, bin_path) = is_agent_installed(cand.agent);
            if !installed {
                skipped.push(format!("{}: 本机未安装", cand.agent.display_name()));
                continue;
            }
            let inferred_prov = cand
                .provider
                .as_deref()
                .or_else(|| {
                    cand.model
                        .as_deref()
                        .and_then(|m| models.get(m))
                        .map(|mc| mc.provider.as_str())
                })
                .map(ToOwned::to_owned)
                .or_else(|| {
                    // If neither `--provider` nor `--model` was pinned on this candidate, infer
                    // from providers bound to `cand.agent` so provider-level 429 cooldown applies!
                    let bound: Vec<&String> = providers
                        .iter()
                        .filter(|(_, p)| p.enabled && p.bound_agents.contains(&cand.agent))
                        .map(|(id, _)| id)
                        .collect();
                    if bound.len() == 1
                        || (!bound.is_empty()
                            && bound.iter().all(|pid| {
                                check_provider_and_model_health(Some(pid.as_str()), None).is_err()
                            }))
                    {
                        Some(bound[0].clone())
                    } else {
                        None
                    }
                });

            match check_provider_and_model_health(inferred_prov.as_deref(), cand.model.as_deref()) {
                Ok((delta, health_note)) => {
                    let base_rank_score = 120 - (idx as i32 * 8);
                    let score = base_rank_score + delta;
                    let candidate_route = ResolvedRoute {
                        role: norm_role.clone(),
                        agent: cand.agent,
                        binary_path: bin_path,
                        provider: inferred_prov,
                        model: cand.model.clone(),
                        effective_score: score,
                        fallback_used: idx > 0 || !skipped.is_empty(),
                        cooled: false,
                        reason: format!("命中角色候选 #{}（{}）", idx + 1, health_note),
                        skipped_candidates: skipped.clone(),
                        launch_args: routing
                            .agent_args
                            .get(&cand.agent)
                            .cloned()
                            .unwrap_or_default(),
                    };
                    if best
                        .as_ref()
                        .is_none_or(|cur| candidate_route.effective_score > cur.effective_score)
                    {
                        best = Some(candidate_route);
                    }
                }
                Err(reason) => {
                    let label = match &cand.model {
                        Some(m) => format!("{} ({m})", cand.agent.display_name()),
                        None => cand.agent.display_name().to_string(),
                    };
                    skipped.push(format!("{label}: {reason}"));
                }
            }
        }
    }

    // Evaluate dynamic `[models]` pool in the same unified election so a healthy high-priority
    // model (e.g. score 100) can supersede a severely depleted Phase-1 candidate (e.g. 120 - 25 = 95).
    for (model_id, mcfg) in models {
        if !mcfg.enabled
            || !mcfg
                .roles
                .iter()
                .any(|r| r.eq_ignore_ascii_case(&norm_role))
        {
            continue;
        }
        let Some(pcfg) = providers.get(&mcfg.provider) else {
            continue;
        };
        if !pcfg.enabled {
            skipped.push(format!("{model_id}: 供应商 `{}` 已禁用", mcfg.provider));
            continue;
        }

        // Build candidate agents for this model: preferred_agents first, then provider bound_agents
        let mut agent_order: Vec<ManagedAgentId> = mcfg.preferred_agents.clone();
        for &ba in &pcfg.bound_agents {
            if !agent_order.contains(&ba) {
                agent_order.push(ba);
            }
        }

        let Some((chosen_agent, bin_path)) = agent_order.into_iter().find_map(|a| {
            let (inst, bin) = is_agent_installed(a);
            inst.then_some((a, bin))
        }) else {
            skipped.push(format!(
                "{model_id}: 供应商 `{}` 绑定的客户端均未安装",
                mcfg.provider
            ));
            continue;
        };

        match check_provider_and_model_health(Some(&mcfg.provider), Some(model_id)) {
            Ok((delta, health_note)) => {
                let score = i32::from(mcfg.priority) + delta;
                let route = ResolvedRoute {
                    role: norm_role.clone(),
                    agent: chosen_agent,
                    binary_path: bin_path,
                    provider: Some(mcfg.provider.clone()),
                    model: Some(model_id.clone()),
                    effective_score: score,
                    fallback_used: !skipped.is_empty(),
                    cooled: false,
                    reason: format!(
                        "模型池动态匹配（基准权重 {}，{}）",
                        mcfg.priority, health_note
                    ),
                    skipped_candidates: Vec::new(),
                    launch_args: routing
                        .agent_args
                        .get(&chosen_agent)
                        .cloned()
                        .unwrap_or_default(),
                };
                if best
                    .as_ref()
                    .is_none_or(|cur| route.effective_score > cur.effective_score)
                {
                    best = Some(route);
                }
            }
            Err(reason) => {
                skipped.push(format!("{model_id}: {reason}"));
            }
        }
    }

    if let Some(mut winner) = best {
        winner.skipped_candidates = skipped;
        return Ok(winner);
    }

    // 3. Last-resort installed CLI fallback: prefer CLIs not actively bound to a cooled/exhausted
    //    provider first, only falling back to any installed CLI when no uncooled CLI exists.
    let fallback_order = [
        ManagedAgentId::ClaudeCode,
        ManagedAgentId::Codex,
        ManagedAgentId::Omp,
        ManagedAgentId::Antigravity,
        ManagedAgentId::OpenCode,
        ManagedAgentId::GeminiCli,
        ManagedAgentId::KimiCli,
        ManagedAgentId::Pi,
    ];
    let is_cli_actively_cooled = |cli: ManagedAgentId| -> bool {
        let bound: Vec<&String> = providers
            .iter()
            .filter(|(_, p)| p.enabled && p.bound_agents.contains(&cli))
            .map(|(id, _)| id)
            .collect();
        !bound.is_empty()
            && bound
                .iter()
                .all(|pid| check_provider_and_model_health(Some(pid.as_str()), None).is_err())
    };

    for allow_cooled in [false, true] {
        for fallback_cli in fallback_order {
            if !allow_cooled && is_cli_actively_cooled(fallback_cli) {
                continue;
            }
            let (inst, bin) = is_agent_installed(fallback_cli);
            if inst {
                return Ok(ResolvedRoute {
                    role: norm_role,
                    agent: fallback_cli,
                    binary_path: bin,
                    provider: None,
                    model: None,
                    effective_score: if allow_cooled { 1 } else { 10 },
                    fallback_used: true,
                    cooled: allow_cooled && is_cli_actively_cooled(fallback_cli),
                    reason: "本机已安装 CLI 兜底匹配（尚未配置可用角色候选或全部处于冷却）".into(),
                    skipped_candidates: skipped,
                    launch_args: routing
                        .agent_args
                        .get(&fallback_cli)
                        .cloned()
                        .unwrap_or_default(),
                });
            }
        }
    }

    bail!(
        "无法为角色 `{role}` 解析可用 Agent（已跳过候选：{}）",
        if skipped.is_empty() {
            "无已安装 CLI 客户端".to_string()
        } else {
            skipped.join("；")
        }
    )
}

/// Portable TOML bundle containing AI provider pools, bound models, and optional semantic
/// role routing policies for explicit GUI / CLI import and export.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProvidersBundleToml {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelConfig>,
    #[serde(default, skip_serializing_if = "RoutingPolicyConfig::is_empty")]
    pub routing: RoutingPolicyConfig,
}

impl ProvidersBundleToml {
    /// Serializes `providers`, `models`, and `routing` into a clean standalone TOML string.
    pub fn serialize_pretty(
        providers: &BTreeMap<String, ProviderConfig>,
        models: &BTreeMap<String, ModelConfig>,
        routing: &RoutingPolicyConfig,
    ) -> Result<String> {
        let bundle = Self {
            providers: providers.clone(),
            models: models.clone(),
            routing: routing.clone(),
        };
        toml::to_string_pretty(&bundle).context("序列化供应商与模型配置 TOML 失败")
    }

    /// Parses and validates a TOML bundle of providers, models, and optional routing roles.
    pub fn parse_and_validate(raw: &str) -> Result<Self> {
        let bundle: Self = toml::from_str(raw).context("解析供应商与模型配置 TOML 失败")?;
        let legacy_routing = toml::from_str::<toml::Value>(raw)
            .ok()
            .and_then(|value| value.get("routing").cloned())
            .and_then(|routing| routing.as_table().cloned())
            .is_some_and(|routing| {
                routing.contains_key("backend") || routing.contains_key("bridge_command_template")
            });
        if bundle.providers.is_empty()
            && bundle.models.is_empty()
            && bundle.routing.is_empty()
            && !legacy_routing
        {
            bail!("导入的 TOML 文件中未包含任何 [providers]、[models] 或 [routing] 配置项");
        }
        for pid in bundle.providers.keys() {
            validate_safe_slug(pid)?;
        }
        for (mid, mcfg) in &bundle.models {
            validate_model_id(mid)?;
            validate_safe_slug(&mcfg.provider)?;
        }
        for rid in bundle.routing.roles.keys() {
            validate_safe_slug(rid)?;
        }
        Ok(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::agent_manager::{AgentBinaryHit, AgentInstallChannel, AgentInventoryItem};
    use tempfile::TempDir;

    fn mock_inventory(installed: &[ManagedAgentId]) -> AgentInventorySnapshot {
        let items = ManagedAgentId::ALL
            .iter()
            .map(|&id| {
                let is_inst = installed.contains(&id);
                AgentInventoryItem {
                    id,
                    presence: if is_inst {
                        AgentPresence::Installed
                    } else {
                        AgentPresence::NotInstalled
                    },
                    binaries: if is_inst {
                        vec![AgentBinaryHit {
                            command_name: id.cli_binary_names()[0].to_string(),
                            path: PathBuf::from(format!("/usr/local/bin/{}", id.as_str())),
                            resolved_path: PathBuf::from(format!("/usr/local/bin/{}", id.as_str())),
                            channel: AgentInstallChannel::NativeStandalone,
                            version: Some("1.0.0".into()),
                            is_primary: true,
                            is_symlink: false,
                        }]
                    } else {
                        Vec::new()
                    },
                    root_data_dirs: Vec::new(),
                    data_paths: Vec::new(),
                    total_data_bytes: 0,
                    reclaimable_slim_bytes: 0,
                    reclaimable_with_sessions_bytes: 0,
                    can_uninstall_binary: false,
                }
            })
            .collect();
        AgentInventorySnapshot {
            scanned_at: Utc::now().to_rfc3339(),
            probed_versions: false,
            items,
            installed_count: installed.len(),
            residual_count: 0,
            total_data_bytes: 0,
            total_reclaimable_slim_bytes: 0,
        }
    }

    #[test]
    fn quota_ledger_auto_unlocks_expired_cooldowns_and_reset_windows() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let t0 = Utc::now();

        QuotaLedger::update_locked(&paths, |ledger| {
            ledger.report_provider_quota(
                "openai-pro",
                Some(QuotaHealthLevel::Exhausted),
                Some(0),
                Some(t0 + ChronoDuration::minutes(30)),
                Some("5h cap reached".into()),
                t0,
            )?;
            ledger.set_model_cooldown(
                "gpt-6.3-astra",
                ChronoDuration::minutes(15),
                Some("429".into()),
                t0,
            )?;
            Ok(())
        })
        .unwrap();

        // At t0 + 10m: both still active
        let mid = QuotaLedger::load_at(&paths, t0 + ChronoDuration::minutes(10)).unwrap();
        assert_eq!(
            mid.providers["openai-pro"].level,
            QuotaHealthLevel::Exhausted
        );
        assert!(mid.models.contains_key("gpt-6.3-astra"));

        // At t0 + 20m: model cooldown unlocked, provider still exhausted
        let after_model = QuotaLedger::load_at(&paths, t0 + ChronoDuration::minutes(20)).unwrap();
        assert!(!after_model.models.contains_key("gpt-6.3-astra"));
        assert_eq!(
            after_model.providers["openai-pro"].level,
            QuotaHealthLevel::Exhausted
        );

        // At t0 + 35m: provider rolling window reset_at passed -> auto-unlocks to Unknown + stale
        let unlocked = QuotaLedger::load_at(&paths, t0 + ChronoDuration::minutes(35)).unwrap();
        assert_eq!(
            unlocked.providers["openai-pro"].level,
            QuotaHealthLevel::Unknown
        );
        assert!(unlocked.providers["openai-pro"].stale);
        assert_eq!(unlocked.providers["openai-pro"].remaining_pct, None);
    }

    fn sample_routing_fixture() -> (
        BTreeMap<String, ProviderConfig>,
        BTreeMap<String, ModelConfig>,
        RoutingPolicyConfig,
    ) {
        let providers = BTreeMap::from([
            (
                "deepseek-api".into(),
                ProviderConfig {
                    name: "DeepSeek API".into(),
                    window_kind: QuotaWindowKind::Payg,
                    window_hours: 24,
                    bound_agents: [ManagedAgentId::Omp, ManagedAgentId::OpenCode]
                        .into_iter()
                        .collect(),
                    probe_command: None,
                    enabled: true,
                    notes: None,
                },
            ),
            (
                "google-ai-pro".into(),
                ProviderConfig {
                    name: "Google AI Pro".into(),
                    window_kind: QuotaWindowKind::Rolling,
                    window_hours: 24,
                    bound_agents: [ManagedAgentId::Antigravity, ManagedAgentId::GeminiCli]
                        .into_iter()
                        .collect(),
                    probe_command: None,
                    enabled: true,
                    notes: None,
                },
            ),
            (
                "openai-pro".into(),
                ProviderConfig {
                    name: "ChatGPT Pro".into(),
                    window_kind: QuotaWindowKind::Rolling,
                    window_hours: 5,
                    bound_agents: [ManagedAgentId::Codex, ManagedAgentId::Omp]
                        .into_iter()
                        .collect(),
                    probe_command: None,
                    enabled: true,
                    notes: None,
                },
            ),
            (
                "kimi-pro".into(),
                ProviderConfig {
                    name: "Kimi Pro".into(),
                    window_kind: QuotaWindowKind::Rolling,
                    window_hours: 5,
                    bound_agents: [ManagedAgentId::Omp, ManagedAgentId::OpenCode]
                        .into_iter()
                        .collect(),
                    probe_command: None,
                    enabled: true,
                    notes: None,
                },
            ),
        ]);
        let models = BTreeMap::from([
            (
                "deepseek/deepseek-chat-flash".into(),
                ModelConfig {
                    provider: "deepseek-api".into(),
                    display_name: None,
                    roles: vec!["fast".into()],
                    priority: 100,
                    preferred_agents: vec![ManagedAgentId::Omp],
                    enabled: true,
                },
            ),
            (
                "gemini-3-pro".into(),
                ModelConfig {
                    provider: "google-ai-pro".into(),
                    display_name: None,
                    roles: vec!["design".into()],
                    priority: 100,
                    preferred_agents: vec![ManagedAgentId::Antigravity],
                    enabled: true,
                },
            ),
            (
                "gpt-6.3-astra".into(),
                ModelConfig {
                    provider: "openai-pro".into(),
                    display_name: None,
                    roles: vec!["code".into()],
                    priority: 100,
                    preferred_agents: vec![ManagedAgentId::Codex],
                    enabled: true,
                },
            ),
            (
                "kimi-k3.1".into(),
                ModelConfig {
                    provider: "kimi-pro".into(),
                    display_name: None,
                    roles: vec!["code".into(), "design".into()],
                    priority: 90,
                    preferred_agents: vec![ManagedAgentId::Omp],
                    enabled: true,
                },
            ),
        ]);
        let roles = BTreeMap::from([
            (
                "fast".into(),
                RoutingRoleConfig {
                    description: "Fast QA".into(),
                    match_intents: vec!["qa".into()],
                    candidates: vec![RoleCandidateRule {
                        agent: ManagedAgentId::Omp,
                        model: Some("deepseek/deepseek-chat-flash".into()),
                        provider: Some("deepseek-api".into()),
                    }],
                },
            ),
            (
                "design".into(),
                RoutingRoleConfig {
                    description: "Architecture".into(),
                    match_intents: vec!["design".into()],
                    candidates: vec![
                        RoleCandidateRule {
                            agent: ManagedAgentId::Antigravity,
                            model: Some("gemini-3-pro".into()),
                            provider: Some("google-ai-pro".into()),
                        },
                        RoleCandidateRule {
                            agent: ManagedAgentId::Omp,
                            model: Some("kimi-k3.1".into()),
                            provider: Some("kimi-pro".into()),
                        },
                    ],
                },
            ),
            (
                "code".into(),
                RoutingRoleConfig {
                    description: "Code".into(),
                    match_intents: vec!["implement".into()],
                    candidates: vec![
                        RoleCandidateRule {
                            agent: ManagedAgentId::Codex,
                            model: Some("gpt-6.3-astra".into()),
                            provider: Some("openai-pro".into()),
                        },
                        RoleCandidateRule {
                            agent: ManagedAgentId::Omp,
                            model: Some("kimi-k3.1".into()),
                            provider: Some("kimi-pro".into()),
                        },
                    ],
                },
            ),
        ]);
        (
            providers,
            models,
            RoutingPolicyConfig {
                roles,
                agent_args: BTreeMap::new(),
            },
        )
    }

    #[test]
    fn role_router_switches_seamlessly_on_cooldown_or_uninstalled_agent() {
        let (providers, models, routing) = sample_routing_fixture();
        let inv = mock_inventory(&[
            ManagedAgentId::Omp,
            ManagedAgentId::Antigravity,
            ManagedAgentId::Codex,
        ]);
        let now = Utc::now();
        let mut quota = QuotaLedger::default();

        // 1. Default winners match user's exact 3-tier scenario:
        //    fast -> omp (deepseek-flash), design -> antigravity, code -> codex
        let r_fast =
            resolve_role_route("fast", &providers, &models, &routing, &quota, &inv, now).unwrap();
        assert_eq!(r_fast.agent, ManagedAgentId::Omp);
        assert_eq!(
            r_fast.model.as_deref(),
            Some("deepseek/deepseek-chat-flash")
        );
        assert!(!r_fast.fallback_used);

        let r_design =
            resolve_role_route("design", &providers, &models, &routing, &quota, &inv, now).unwrap();
        assert_eq!(r_design.agent, ManagedAgentId::Antigravity);

        let r_code =
            resolve_role_route("code", &providers, &models, &routing, &quota, &inv, now).unwrap();
        assert_eq!(r_code.agent, ManagedAgentId::Codex);
        assert_eq!(r_code.model.as_deref(), Some("gpt-6.3-astra"));

        // 2. Put gpt-6.3-astra on 45m cooldown -> `code` deterministically falls back to OMP + kimi-k3.1!
        quota
            .set_model_cooldown(
                "gpt-6.3-astra",
                parse_compact_duration("45m").unwrap(),
                Some("429".into()),
                now,
            )
            .unwrap();
        let r_code_fb =
            resolve_role_route("code", &providers, &models, &routing, &quota, &inv, now).unwrap();
        assert_eq!(r_code_fb.agent, ManagedAgentId::Omp);
        assert_eq!(r_code_fb.model.as_deref(), Some("kimi-k3.1"));
        assert!(r_code_fb.fallback_used);

        // 3. Machine without Antigravity installed -> `design` skips AGY and picks OMP + kimi-k3.1
        let inv_no_agy = mock_inventory(&[ManagedAgentId::Omp, ManagedAgentId::Codex]);
        let r_design_fb = resolve_role_route(
            "design",
            &providers,
            &models,
            &routing,
            &quota,
            &inv_no_agy,
            now,
        )
        .unwrap();
        assert_eq!(r_design_fb.agent, ManagedAgentId::Omp);
        assert_eq!(r_design_fb.model.as_deref(), Some("kimi-k3.1"));
    }

    #[test]
    fn cooled_last_resort_route_is_explicitly_marked() {
        let (providers, models, mut routing) = sample_routing_fixture();
        routing.roles.clear();
        let inv = mock_inventory(&[ManagedAgentId::Omp]);
        let now = Utc::now();
        let mut quota = QuotaLedger::default();
        for provider in providers.keys() {
            quota
                .set_provider_cooldown(
                    provider,
                    ChronoDuration::minutes(30),
                    Some("429".into()),
                    now,
                )
                .unwrap();
        }
        let route = resolve_role_route(
            "unconfigured",
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
            now,
        )
        .unwrap();
        assert_eq!(route.agent, ManagedAgentId::Omp);
        assert!(route.cooled);
    }

    #[test]
    fn compact_duration_parser_handles_multi_unit_strings() {
        assert_eq!(
            parse_compact_duration("45m").unwrap().num_seconds(),
            45 * 60
        );
        assert_eq!(parse_compact_duration("1h30m").unwrap().num_seconds(), 5400);
        assert_eq!(parse_compact_duration("90s").unwrap().num_seconds(), 90);
        assert!(parse_compact_duration("0m").is_err());
        assert!(parse_compact_duration("abc").is_err());
    }

    #[test]
    fn providers_bundle_accepts_legacy_execution_fields() {
        let parsed = ProvidersBundleToml::parse_and_validate(
            r#"
[routing]
backend = "custom-bridge"
bridge_command_template = "host --prompt {prompt_file}"

[routing.roles.code]
description = "Code"
"#,
        )
        .unwrap();
        assert!(parsed.routing.roles.contains_key("code"));
        let backend_only = ProvidersBundleToml::parse_and_validate(
            "[routing]\nbackend = \"direct-cli\"\nbridge_command_template = \"host {prompt_file}\"\n",
        )
        .unwrap();
        assert!(backend_only.routing.roles.is_empty());
    }

    #[test]
    fn providers_bundle_toml_roundtrips_and_rejects_empty_or_invalid_ids() {
        let (providers, models, routing) = sample_routing_fixture();
        let serialized =
            ProvidersBundleToml::serialize_pretty(&providers, &models, &routing).unwrap();
        let parsed = ProvidersBundleToml::parse_and_validate(&serialized).unwrap();
        assert_eq!(parsed.providers, providers);
        assert_eq!(parsed.models, models);
        assert_eq!(parsed.routing, routing);

        assert!(ProvidersBundleToml::parse_and_validate("").is_err());
        assert!(
            ProvidersBundleToml::parse_and_validate("[providers.\"../bad\"]\nname = \"Bad\"\n")
                .is_err()
        );
    }

    #[test]
    fn agent_args_config_set_clear_nul_and_toml_roundtrip() {
        let mut routing = RoutingPolicyConfig::default();
        assert!(routing.is_empty());

        routing
            .set_agent_args(
                ManagedAgentId::KimiCli,
                vec!["--auto".to_string(), "a b".to_string()],
            )
            .unwrap();
        assert!(!routing.is_empty());
        assert_eq!(
            routing.agent_args.get(&ManagedAgentId::KimiCli),
            Some(&vec!["--auto".to_string(), "a b".to_string()])
        );

        let before_nul = routing.clone();
        assert!(
            routing
                .set_agent_args(
                    ManagedAgentId::KimiCli,
                    vec!["--auto".to_string(), "bad\0arg".to_string()],
                )
                .is_err()
        );
        assert_eq!(routing, before_nul);

        let toml_raw =
            ProvidersBundleToml::serialize_pretty(&BTreeMap::new(), &BTreeMap::new(), &routing)
                .unwrap();
        assert!(toml_raw.contains("[routing.agent_args]"), "{toml_raw}");
        let value: toml::Value = toml::from_str(&toml_raw).unwrap();
        assert_eq!(
            value["routing"]["agent_args"]["kimi-cli"],
            toml::Value::Array(vec![
                toml::Value::String("--auto".into()),
                toml::Value::String("a b".into()),
            ])
        );
        let parsed = ProvidersBundleToml::parse_and_validate(&toml_raw).unwrap();
        assert_eq!(parsed.routing, routing);

        let legacy = ProvidersBundleToml::parse_and_validate(
            "[routing.roles.fast]\ndescription = \"Fast\"\n",
        )
        .unwrap();
        assert!(legacy.routing.agent_args.is_empty());

        routing
            .set_agent_args(ManagedAgentId::KimiCli, Vec::new())
            .unwrap();
        assert!(!routing.agent_args.contains_key(&ManagedAgentId::KimiCli));
        assert!(routing.is_empty());
    }

    #[test]
    fn route_launch_args_follow_final_agent_across_candidates_fallback_and_last_resort() {
        let (providers, models, mut routing) = sample_routing_fixture();
        routing
            .set_agent_args(ManagedAgentId::Codex, vec!["--codex-flag".into()])
            .unwrap();
        routing
            .set_agent_args(ManagedAgentId::Omp, vec!["--auto".into(), "a b".into()])
            .unwrap();
        routing
            .set_agent_args(ManagedAgentId::ClaudeCode, vec!["--claude-flag".into()])
            .unwrap();

        let inv = mock_inventory(&[ManagedAgentId::Codex, ManagedAgentId::Omp]);
        let now = Utc::now();
        let mut quota = QuotaLedger::default();

        let primary =
            resolve_role_route("code", &providers, &models, &routing, &quota, &inv, now).unwrap();
        assert_eq!(primary.agent, ManagedAgentId::Codex);
        assert_eq!(primary.launch_args, vec!["--codex-flag".to_string()]);

        quota
            .set_model_cooldown(
                "gpt-6.3-astra",
                parse_compact_duration("30m").unwrap(),
                Some("429".into()),
                now,
            )
            .unwrap();
        let fallback =
            resolve_role_route("code", &providers, &models, &routing, &quota, &inv, now).unwrap();
        assert_eq!(fallback.agent, ManagedAgentId::Omp);
        assert!(fallback.fallback_used);
        assert_eq!(
            fallback.launch_args,
            vec!["--auto".to_string(), "a b".to_string()]
        );

        routing
            .set_agent_args(ManagedAgentId::Omp, Vec::new())
            .unwrap();
        let fallback_cleared =
            resolve_role_route("code", &providers, &models, &routing, &quota, &inv, now).unwrap();
        assert_eq!(fallback_cleared.agent, ManagedAgentId::Omp);
        assert!(fallback_cleared.launch_args.is_empty());

        let inv_claude = mock_inventory(&[ManagedAgentId::ClaudeCode]);
        let last_resort = resolve_role_route(
            "unconfigured",
            &providers,
            &models,
            &routing,
            &quota,
            &inv_claude,
            now,
        )
        .unwrap();
        assert_eq!(last_resort.agent, ManagedAgentId::ClaudeCode);
        assert!(last_resort.fallback_used);
        assert_eq!(last_resort.launch_args, vec!["--claude-flag".to_string()]);

        let legacy_json = serde_json::to_value(&last_resort).unwrap();
        assert_eq!(legacy_json["launch_args"][0], "--claude-flag");
        let mut without_field = legacy_json;
        without_field.as_object_mut().unwrap().remove("launch_args");
        let legacy_route: ResolvedRoute = serde_json::from_value(without_field).unwrap();
        assert!(legacy_route.launch_args.is_empty());
    }
}
