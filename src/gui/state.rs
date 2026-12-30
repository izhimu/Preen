//! Persisted UI preferences (`ui.toml`), bilingual `UiLocale`, tray close policy (`CloseAction`),
//! and reactive workbench view state (including cached Skill inspections & overlay models).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::RangeInclusive,
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

use crate::{
    core::{
        agent_lifecycle::AgentActionOutcome,
        agent_manager::{AgentInventorySnapshot, ManagedAgentId},
        apply::HostScanReport,
        model::{
            AgentId, AutoConfigureOptions, AutoConfigurePlan, McpProbeReport, McpTransport,
            SkillEntry, SkillInspection, SkillSourceDirConfig,
        },
        provider_quota::{ProviderQuotaState, QuotaHealthLevel, QuotaLedger, QuotaWindowKind},
        skill_catalog::SkillCatalogSnapshot,
        skill_store::inspect_skill_detailed,
        workflow::{WorkflowDefinition, WorkflowStageKind},
    },
    gui::theme::{PreenTheme, ThemeFilter},
    platform::{BackupInfo, PreenPaths, atomic_write_str},
};

pub const DEFAULT_WINDOW_WIDTH: u32 = 1120;
pub const DEFAULT_WINDOW_HEIGHT: u32 = 740;
pub const ZOOM_RANGE: RangeInclusive<u16> = 85..=125;

fn default_true() -> bool {
    true
}

fn default_zoom() -> u16 {
    100
}

fn default_width() -> u32 {
    DEFAULT_WINDOW_WIDTH
}

fn default_height() -> u32 {
    DEFAULT_WINDOW_HEIGHT
}

pub use crate::i18n::{I18n, Language, UiLocale};

/// Behavior when the user clicks the main window close button (`×` or OS close).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseAction {
    #[default]
    Ask,
    #[serde(
        alias = "hide-to-tray",
        alias = "hide_to_tray",
        alias = "minimize_to_tray",
        alias = "tray"
    )]
    MinimizeToTray,
    Quit,
}

impl CloseAction {
    pub const ALL: [Self; 3] = [Self::Ask, Self::MinimizeToTray, Self::Quit];

    pub const fn index(self) -> usize {
        match self {
            Self::Ask => 0,
            Self::MinimizeToTray => 1,
            Self::Quit => 2,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Ask => loc.tr("每次询问", "Ask"),
            Self::MinimizeToTray => loc.tr("收起到托盘", "Hide to Tray"),
            Self::Quit => loc.tr("直接退出", "Quit"),
        }
    }
}

/// Persisted desktop UI preferences (`~/.config/preen/ui.toml`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPreferences {
    #[serde(default)]
    pub theme: PreenTheme,
    #[serde(default)]
    pub locale: UiLocale,
    #[serde(default = "default_zoom")]
    pub zoom_percent: u16,
    #[serde(default = "default_true")]
    pub window_blur: bool,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default = "default_width")]
    pub window_width: u32,
    #[serde(default = "default_height")]
    pub window_height: u32,
    #[serde(default)]
    pub close_action: CloseAction,
    #[serde(default)]
    pub start_minimized_to_tray: bool,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            theme: PreenTheme::PreenDark,
            locale: UiLocale::ZhCn,
            zoom_percent: 100,
            window_blur: true,
            reduce_motion: false,
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
            close_action: CloseAction::Ask,
            start_minimized_to_tray: false,
        }
    }
}

impl UiPreferences {
    pub fn clamped(mut self) -> Self {
        self.zoom_percent = self
            .zoom_percent
            .clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
        self.window_width = self.window_width.clamp(820, 3840);
        self.window_height = self.window_height.clamp(560, 2400);
        self
    }

    pub fn zoom_factor(&self) -> f32 {
        f32::from(self.zoom_percent) / 100.0
    }

    pub fn load_or_default(paths: &PreenPaths) -> Self {
        let toml_path = paths.ui_toml_path();
        if let Ok(raw) = fs::read_to_string(&toml_path)
            && let Ok(parsed) = toml::from_str::<Self>(&raw)
        {
            let prefs = parsed.clamped();
            prefs.locale.set_global();
            return prefs;
        }
        // Backward-compatible fallback if an older/external JSON preference file exists.
        let legacy_json_path = paths.config_dir.join("gui-prefs.json");
        if let Ok(raw) = fs::read_to_string(&legacy_json_path)
            && let Ok(parsed) = serde_json::from_str::<Self>(&raw)
        {
            let prefs = parsed.clamped();
            prefs.locale.set_global();
            return prefs;
        }
        let mut prefs = Self::default().clamped();
        prefs.locale = Language::detect_env();
        prefs.locale.set_global();
        prefs
    }

    pub fn save(&self, paths: &PreenPaths) -> anyhow::Result<()> {
        paths.ensure_base_dirs()?;
        let body = toml::to_string_pretty(&self.clone().clamped())?;
        atomic_write_str(&paths.ui_toml_path(), &body)
    }
}

/// 6 high-frequency primary views in Preen's left full-height navigation rail.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum PrimaryView {
    #[default]
    Overview,
    Skills,
    Mcp,
    Agents,
    Providers,
    Workflows,
}

impl PrimaryView {
    pub const ALL: [Self; 6] = [
        Self::Overview,
        Self::Skills,
        Self::Mcp,
        Self::Agents,
        Self::Providers,
        Self::Workflows,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Overview => 0,
            Self::Skills => 1,
            Self::Mcp => 2,
            Self::Agents => 3,
            Self::Providers => 4,
            Self::Workflows => 5,
        }
    }

    pub const fn title_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Overview => loc.tr("总览", "Overview"),
            Self::Skills => "Skills",
            Self::Mcp => loc.tr("MCP 服务", "MCP Servers"),
            Self::Agents => "Agents",
            Self::Providers => loc.tr("供应商", "Providers"),
            Self::Workflows => loc.tr("工作流", "Workflows"),
        }
    }
}

/// 4 ergonomic categories inside Preen's unified `920x640px` Master-Detail Settings Workbench Modal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum SettingsCategory {
    #[default]
    Appearance,
    SkillSourcesAndMount,
    AgentPaths,
    Updates,
}

impl SettingsCategory {
    pub const ALL: [Self; 4] = [
        Self::Appearance,
        Self::SkillSourcesAndMount,
        Self::AgentPaths,
        Self::Updates,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Appearance => 0,
            Self::SkillSourcesAndMount => 1,
            Self::AgentPaths => 2,
            Self::Updates => 3,
        }
    }

    pub const fn title_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Appearance => loc.tr("外观与交互", "Appearance"),
            Self::SkillSourcesAndMount => loc.tr("技能目录与挂载", "Skills & Mount"),
            Self::AgentPaths => loc.tr("客户端与恢复", "Clients & Recovery"),
            Self::Updates => loc.tr("软件更新", "Updates"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SkillListFilter {
    #[default]
    All,
    Enabled,
    Disabled,
}

impl SkillListFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Enabled, Self::Disabled];

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Enabled => 1,
            Self::Disabled => 2,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::All => loc.tr("全部", "All"),
            Self::Enabled => loc.tr("已启用", "Enabled"),
            Self::Disabled => loc.tr("未启用", "Disabled"),
        }
    }
}

/// Source provenance filter for the unified Skills catalog (managed store, external dirs, Git).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SkillSourceFilter {
    #[default]
    All,
    Managed,
    External,
    Git,
}

impl SkillSourceFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Managed, Self::External, Self::Git];

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Managed => 1,
            Self::External => 2,
            Self::Git => 3,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::All => loc.tr("全部", "All"),
            Self::Managed => loc.tr("已纳管", "Managed"),
            Self::External => loc.tr("外部", "External"),
            Self::Git => "Git",
        }
    }

    pub fn matches_managed(self, source_kind: &str) -> bool {
        match self {
            Self::All | Self::Managed => true,
            Self::External => false,
            Self::Git => source_kind == "git",
        }
    }

    pub const fn matches_external(self) -> bool {
        matches!(self, Self::All | Self::External)
    }
}

/// Filter Skills or MCP servers by target client presence.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentFilter {
    #[default]
    All,
    DetectedOnly,
    Specific(AgentId),
}

impl AgentFilter {
    pub fn matches(self, enabled_agents: &BTreeSet<AgentId>, detected: &BTreeSet<AgentId>) -> bool {
        match self {
            Self::All => true,
            Self::DetectedOnly => enabled_agents.iter().any(|a| detected.contains(a)),
            Self::Specific(agent) => enabled_agents.contains(&agent),
        }
    }

    pub fn label_localized(self, loc: UiLocale) -> String {
        match self {
            Self::All => loc.tr("全部客户端", "All Clients").to_string(),
            Self::DetectedOnly => loc.tr("已检出客户端", "Detected Clients").to_string(),
            Self::Specific(agent) => agent.display_name().to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum McpListFilter {
    #[default]
    All,
    Stdio,
    Remote,
}

impl McpListFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Stdio, Self::Remote];

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Stdio => 1,
            Self::Remote => 2,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::All => loc.tr("全部", "All"),
            Self::Stdio => "Stdio",
            Self::Remote => "HTTP / SSE",
        }
    }

    pub const fn matches(self, transport: McpTransport) -> bool {
        match self {
            Self::All => true,
            Self::Stdio => matches!(transport, McpTransport::Stdio),
            Self::Remote => matches!(transport, McpTransport::Http | McpTransport::Sse),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SkillModalMode {
    #[default]
    ImportLocal,
    ImportGit,
    CreateNew,
}

impl SkillModalMode {
    pub const fn index(self) -> usize {
        match self {
            Self::ImportLocal => 0,
            Self::ImportGit => 1,
            Self::CreateNew => 2,
        }
    }
}

/// Dual-mode toggle for the MCP add/edit modal (`Form` structured editor vs `PasteJson` import).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum McpEditorMode {
    #[default]
    Form,
    PasteJson,
}

impl McpEditorMode {
    pub const ALL: [Self; 2] = [Self::Form, Self::PasteJson];

    pub const fn index(self) -> usize {
        match self {
            Self::Form => 0,
            Self::PasteJson => 1,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Form => loc.tr("表单编辑", "Form"),
            Self::PasteJson => loc.tr("粘贴 JSON", "Paste JSON"),
        }
    }
}

/// Structured environment variable or HTTP header draft row for the MCP editor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyValueDraftRow {
    pub key: String,
    pub value: String,
    pub secret: bool,
}

impl KeyValueDraftRow {
    pub fn empty() -> Self {
        Self {
            key: String::new(),
            value: String::new(),
            secret: false,
        }
    }

    /// Heuristic determining whether a key name likely holds a secret token/credential.
    pub fn is_secret_key(key: &str) -> bool {
        let lower = key.trim().to_ascii_lowercase();
        const SECRET_PATTERNS: [&str; 12] = [
            "token",
            "secret",
            "password",
            "passwd",
            "authorization",
            "api_key",
            "apikey",
            "api-key",
            "bearer",
            "cookie",
            "credential",
            "private",
        ];
        SECRET_PATTERNS.iter().any(|pat| lower.contains(pat))
            || lower == "key"
            || lower.ends_with("_key")
            || lower.ends_with("-key")
    }

    /// Converts an existing env/header map into sorted structured draft rows.
    pub fn from_map(map: &BTreeMap<String, String>) -> Vec<Self> {
        map.iter()
            .map(|(k, v)| Self {
                key: k.clone(),
                value: v.clone(),
                secret: Self::is_secret_key(k),
            })
            .collect()
    }

    /// Validates and converts draft rows back into a `BTreeMap<String, String>`, ignoring
    /// completely empty rows and rejecting rows that provide a value without a key name.
    pub fn to_map(rows: &[Self]) -> Result<BTreeMap<String, String>, String> {
        Self::to_map_localized(rows, UiLocale::ZhCn)
    }

    pub fn to_map_localized(
        rows: &[Self],
        loc: UiLocale,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for (idx, row) in rows.iter().enumerate() {
            let k = row.key.trim();
            let v = row.value.trim();
            if k.is_empty() && v.is_empty() {
                continue;
            }
            if k.is_empty() {
                return Err(match loc {
                    UiLocale::ZhCn => format!("第 {} 行键名不能为空", idx + 1),
                    UiLocale::EnUs => format!("Row {} key name cannot be empty", idx + 1),
                });
            }
            out.insert(k.to_owned(), v.to_owned());
        }
        Ok(out)
    }
}

/// Semantic toast severity matching `perch-ui` 2% status dot semantics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ToastTone {
    #[default]
    Info,
    Success,
    Warning,
    Error,
}

/// Cached descriptor of a mainstream, agent-specific, or custom user skill directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedSkillSourceDir {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
    pub kind_label: String,
    pub enabled: bool,
    pub recursive: bool,
    pub builtin: bool,
    pub skill_count: usize,
}

/// Cached external/discovered skill outside `preen.toml` (zero disk reads during `render()`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedExternalSkill {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub source_label: String,
    pub source_dir: PathBuf,
    pub skill_dir: PathBuf,
    pub is_symlink: bool,
    pub broken_symlink: bool,
    pub tags: Vec<String>,
    pub markdown_body: String,
    pub ancillary_files: Vec<String>,
    pub found_in_agents: Vec<AgentId>,
}

/// Pre-computed Skills catalog snapshot cached in `RuntimeState` so `render_skills_view`
/// never performs filesystem reads on GPUI animation/input frames.
#[derive(Clone, Debug, Default)]
pub struct CachedSkillCatalog {
    pub managed: BTreeMap<String, SkillInspection>,
    pub external: Vec<CachedExternalSkill>,
    pub source_dirs: Vec<CachedSkillSourceDir>,
    pub total_discovered: usize,
}

impl CachedSkillCatalog {
    /// Rebuilds the managed skill inspection cache from `config.skills` once per scan/mutation,
    /// resolving `ExternalDir` custom sources against `skill_sources`.
    pub fn rebuild_managed(
        &mut self,
        paths: &PreenPaths,
        skills: &BTreeMap<String, SkillEntry>,
        skill_sources: &[SkillSourceDirConfig],
    ) {
        self.managed = skills
            .iter()
            .map(|(id, entry)| {
                (
                    id.clone(),
                    inspect_skill_detailed(paths, id, entry, skill_sources).inspection,
                )
            })
            .collect();
        self.total_discovered = self.managed.len() + self.external.len();
    }
}

/// Classification of a planned operation in the Auto-Configure / Sync All preview modal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncActionKind {
    ImportSkill,
    ImportMcp,
    MountSkill,
    UnmountSkill,
    UpdateMcp,
    RepairDrift,
    Conflict,
}

/// User-selectable resolution strategy for a conflicting item in `SyncPreviewState`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SyncConflictResolution {
    #[default]
    KeepPreen,
    KeepHost,
    Skip,
}

impl SyncConflictResolution {
    pub const fn next(self) -> Self {
        match self {
            Self::KeepPreen => Self::KeepHost,
            Self::KeepHost => Self::Skip,
            Self::Skip => Self::KeepPreen,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::KeepPreen => loc.tr("保留 Preen", "Keep Preen"),
            Self::KeepHost => loc.tr("保留宿主配置", "Keep Host"),
            Self::Skip => loc.tr("跳过", "Skip"),
        }
    }
}

/// Single planned diff item rendered inside the Auto-Configure / Sync Preview modal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncPreviewItem {
    pub id: String,
    pub agent: Option<AgentId>,
    pub asset_id: String,
    pub kind: SyncActionKind,
    pub detail: String,
    pub resolution: SyncConflictResolution,
}

/// Interactive state for the dry-run Auto-Configure / Sync All diff preview overlay.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyncPreviewState {
    pub title_zh: String,
    pub title_en: String,
    pub items: Vec<SyncPreviewItem>,
    pub applying: bool,
    pub error: Option<String>,
}

impl SyncPreviewState {
    pub fn conflict_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.kind == SyncActionKind::Conflict)
            .count()
    }

    pub fn actionable_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| {
                i.kind != SyncActionKind::Conflict || i.resolution != SyncConflictResolution::Skip
            })
            .count()
    }

    pub fn cycle_resolution(&mut self, index: usize) {
        if let Some(item) = self.items.get_mut(index)
            && item.kind == SyncActionKind::Conflict
        {
            item.resolution = item.resolution.next();
        }
    }
}

/// Keyboard navigation state for the `Ctrl+K` / `⌘K` Quick Command Palette.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommandPaletteState {
    pub selected_index: usize,
}

impl CommandPaletteState {
    pub fn reset(&mut self) {
        self.selected_index = 0;
    }

    pub fn clamp(&mut self, item_count: usize) {
        if item_count == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= item_count {
            self.selected_index = item_count - 1;
        }
    }

    pub fn move_up(&mut self, item_count: usize) {
        if item_count == 0 {
            self.selected_index = 0;
        } else if self.selected_index == 0 {
            self.selected_index = item_count - 1;
        } else {
            self.selected_index -= 1;
        }
    }

    pub fn move_down(&mut self, item_count: usize) {
        if item_count == 0 {
            self.selected_index = 0;
        } else {
            self.selected_index = (self.selected_index + 1) % item_count;
        }
    }
}

/// Live progress tracker for batch "Probe All" MCP health checks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeAllProgress {
    pub completed: usize,
    pub total: usize,
    pub current_server: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentBatchTab {
    #[default]
    Skills,
    Mcp,
}

impl AgentBatchTab {
    pub const fn index(self) -> usize {
        match self {
            Self::Skills => 0,
            Self::Mcp => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentInventoryFilter {
    #[default]
    All,
    Installed,
    Residual,
}

impl AgentInventoryFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Installed, Self::Residual];

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Installed => 1,
            Self::Residual => 2,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::All => loc.tr("全部", "All"),
            Self::Installed => loc.tr("已安装", "Installed"),
            Self::Residual => loc.tr("残留数据", "Residual"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProviderListFilter {
    #[default]
    All,
    Available,
    Attention,
}

impl ProviderListFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Available, Self::Attention];

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Available => 1,
            Self::Attention => 2,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::All => loc.tr("全部", "All"),
            Self::Available => loc.tr("正常可用", "Healthy"),
            Self::Attention => loc.tr("低额 / 冷却", "Low / Cooldown"),
        }
    }

    pub fn matches(self, qstate: Option<&ProviderQuotaState>) -> bool {
        let now = chrono::Utc::now();
        let in_attention = qstate.is_some_and(|st| {
            st.is_on_cooldown(now)
                || matches!(
                    st.level,
                    QuotaHealthLevel::Low | QuotaHealthLevel::Exhausted
                )
                || st.remaining_pct.is_some_and(|p| p < 20)
        });
        match self {
            Self::All => true,
            Self::Available => !in_attention,
            Self::Attention => in_attention,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WorkflowSubMode {
    #[default]
    Pipelines,
    RoleRouting,
}

impl WorkflowSubMode {
    pub const ALL: [Self; 2] = [Self::Pipelines, Self::RoleRouting];

    pub const fn index(self) -> usize {
        match self {
            Self::Pipelines => 0,
            Self::RoleRouting => 1,
        }
    }

    pub const fn label_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Pipelines => loc.tr("阶段流水线", "Pipelines"),
            Self::RoleRouting => loc.tr("角色路由表", "Role Routing"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentActionBusyKind {
    Uninstalling,
    Cleaning,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ActiveModal {
    Settings,
    CommandPalette,
    SyncPreview,
    SkillSources,
    AgentBatch(AgentId),
    SkillCreateOrImport,
    SkillEditMeta {
        skill_id: String,
    },
    McpEditor {
        editing_id: Option<String>,
    },
    ProviderEditor {
        editing_id: Option<String>,
    },
    ModelEditor {
        provider_id: String,
        editing_model_id: Option<String>,
    },
    WorkflowEditor {
        editing_id: Option<String>,
    },
    WorkflowStageEditor {
        workflow_id: String,
        editing_index: Option<usize>,
    },
    RoutingRoleEditor {
        editing_role: Option<String>,
    },
    RoleCandidateEditor {
        role_id: String,
    },
    AgentArgsEditor {
        agent: ManagedAgentId,
    },
    ConfirmDeleteSkill {
        skill_id: String,
    },
    ConfirmDeleteMcp {
        server_id: String,
    },
    ConfirmDeleteProvider {
        provider_id: String,
    },
    ConfirmDeleteWorkflow {
        workflow_id: String,
    },
    ConfirmUninstallAgent {
        agent: ManagedAgentId,
    },
    ConfirmResetAgentData {
        agent: ManagedAgentId,
    },
}

pub struct RuntimeState {
    pub scan_report: HostScanReport,
    pub agent_inventory: AgentInventorySnapshot,
    pub selected_managed_agent: Option<ManagedAgentId>,
    pub agent_inventory_filter: AgentInventoryFilter,
    pub agent_show_uninstalled: bool,
    pub agents_scanning: bool,
    pub busy_agent_action: Option<(ManagedAgentId, AgentActionBusyKind)>,
    pub agent_clean_include_sessions: bool,
    pub agent_uninstall_purge_data: bool,
    pub agent_action_outcomes: BTreeMap<ManagedAgentId, AgentActionOutcome>,
    pub agent_latest_backups: BTreeMap<AgentId, BackupInfo>,
    pub host_fingerprint: u64,
    pub skill_catalog: CachedSkillCatalog,
    pub skill_catalog_snapshot: SkillCatalogSnapshot,
    pub selected_skill: Option<String>,
    pub selected_external_skill: Option<String>,
    pub selected_mcp: Option<String>,
    pub skill_filter: SkillListFilter,
    pub skill_source_filter: SkillSourceFilter,
    pub skill_agent_filter: AgentFilter,
    pub mcp_filter: McpListFilter,
    pub mcp_agent_filter: AgentFilter,
    pub reveal_mcp_secrets: bool,
    pub mcp_expand_tools: bool,
    pub probing_mcp: Option<String>,
    pub probing_all_mcps: Option<ProbeAllProgress>,
    pub probe_reports: BTreeMap<String, McpProbeReport>,
    pub pulling_git_skill: Option<String>,
    pub submitting_git_import: bool,
    pub syncing_background: bool,
    pub settings_category: SettingsCategory,
    pub theme_filter: ThemeFilter,
    pub skill_modal_mode: SkillModalMode,
    pub skill_source_recursive: bool,
    pub mcp_modal_transport: McpTransport,
    pub mcp_editor_mode: McpEditorMode,
    pub mcp_kv_rows: Vec<KeyValueDraftRow>,
    pub mcp_kv_editing_index: Option<usize>,
    pub mcp_enable_all_detected: bool,
    pub mcp_draft_probing: bool,
    pub mcp_draft_probe: Option<McpProbeReport>,
    pub show_undetected_agents: bool,
    pub expand_skill_summary: bool,
    pub expand_skill_md: bool,
    pub auto_config_options: AutoConfigureOptions,
    pub auto_config_plan: Option<AutoConfigurePlan>,
    pub sync_preview: Option<SyncPreviewState>,
    pub command_palette: CommandPaletteState,
    pub agent_batch_tab: AgentBatchTab,
    pub agent_batch_status_filter: SkillListFilter,
    pub modal_error: Option<String>,
    // Providers & Quota runtime cache (zero disk I/O during render)
    pub quota_ledger: QuotaLedger,
    pub provider_filter: ProviderListFilter,
    pub selected_provider: Option<String>,
    pub probing_provider: Option<String>,
    pub provider_draft_window: QuotaWindowKind,
    pub provider_draft_agents: BTreeSet<ManagedAgentId>,
    pub model_draft_agents: BTreeSet<ManagedAgentId>,
    // Workflows & Deterministic Role Routing runtime cache
    pub workflows_catalog: Vec<WorkflowDefinition>,
    pub workflow_sub_mode: WorkflowSubMode,
    pub selected_workflow: Option<String>,
    pub selected_role: Option<String>,
    pub selected_stage_index: usize,
    pub show_workflow_toml_source: bool,
    pub expanded_workflow_checks: BTreeSet<String>,
    pub stage_draft_kind: WorkflowStageKind,
    pub stage_draft_pinned_agent: Option<ManagedAgentId>,
    pub stage_draft_worktree: bool,
    pub candidate_draft_agent: ManagedAgentId,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ui_preferences_roundtrip_toml_and_legacy_json_compat() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // 1. Legacy ui.toml missing close_action / start_minimized_to_tray loads with safe defaults
        fs::write(
            paths.ui_toml_path(),
            r#"
theme = "vscode-dark"
locale = "en-US"
zoom_percent = 140
window_blur = false
reduce_motion = true
window_width = 1280
window_height = 800
"#,
        )
        .unwrap();
        let legacy_toml = UiPreferences::load_or_default(&paths);
        assert_eq!(legacy_toml.theme, PreenTheme::VscodeDark);
        assert_eq!(legacy_toml.locale, UiLocale::EnUs);
        assert_eq!(legacy_toml.zoom_percent, 125); // clamped
        assert!(!legacy_toml.window_blur);
        assert!(legacy_toml.reduce_motion);
        assert_eq!(legacy_toml.close_action, CloseAction::Ask);
        assert!(!legacy_toml.start_minimized_to_tray);

        // 2. Full TOML save/reload with new tray preferences
        let updated = UiPreferences {
            close_action: CloseAction::MinimizeToTray,
            start_minimized_to_tray: true,
            window_width: 600, // clamped to 820
            ..legacy_toml
        };
        updated.save(&paths).unwrap();
        let reloaded = UiPreferences::load_or_default(&paths);
        assert_eq!(reloaded.close_action, CloseAction::MinimizeToTray);
        assert!(reloaded.start_minimized_to_tray);
        assert_eq!(reloaded.window_width, 820);

        // 3. Legacy gui-prefs.json backward compatibility when ui.toml is absent
        fs::remove_file(paths.ui_toml_path()).unwrap();
        fs::write(
            paths.config_dir.join("gui-prefs.json"),
            r#"{"theme":"preen-light","locale":"en-US","close_action":"hide-to-tray","start_minimized_to_tray":true}"#,
        )
        .unwrap();
        let from_json = UiPreferences::load_or_default(&paths);
        assert_eq!(from_json.theme, PreenTheme::PreenLight);
        assert_eq!(from_json.locale, UiLocale::EnUs);
        assert_eq!(from_json.close_action, CloseAction::MinimizeToTray);
        assert!(from_json.start_minimized_to_tray);
        assert_eq!(from_json.zoom_percent, 100);
        assert!(from_json.window_blur);
    }

    #[test]
    fn close_action_and_settings_categories_are_bilingual() {
        for action in CloseAction::ALL {
            assert!(!action.label_localized(UiLocale::ZhCn).is_empty());
            assert!(!action.label_localized(UiLocale::EnUs).is_empty());
        }
        assert_eq!(SettingsCategory::ALL.len(), 4);
        for (idx, cat) in SettingsCategory::ALL.into_iter().enumerate() {
            assert_eq!(cat.index(), idx);
            assert!(!cat.title_localized(UiLocale::ZhCn).is_empty());
            assert!(!cat.title_localized(UiLocale::EnUs).is_empty());
        }
    }

    #[test]
    fn key_value_draft_rows_roundtrip_and_validate() {
        let mut src = BTreeMap::new();
        src.insert("API_TOKEN".to_string(), "${env:MY_TOKEN}".to_string());
        src.insert("NODE_ENV".to_string(), "production".to_string());
        src.insert("Authorization".to_string(), "Bearer abc".to_string());

        let mut rows = KeyValueDraftRow::from_map(&src);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().find(|r| r.key == "API_TOKEN").unwrap().secret);
        assert!(
            rows.iter()
                .find(|r| r.key == "Authorization")
                .unwrap()
                .secret
        );
        assert!(!rows.iter().find(|r| r.key == "NODE_ENV").unwrap().secret);

        // Blank rows are safely ignored
        rows.push(KeyValueDraftRow::empty());
        let rebuilt = KeyValueDraftRow::to_map(&rows).expect("valid rows");
        assert_eq!(rebuilt, src);

        // Row with value but blank key is rejected
        rows.push(KeyValueDraftRow {
            key: "   ".to_string(),
            value: "orphan-value".to_string(),
            secret: false,
        });
        assert!(KeyValueDraftRow::to_map_localized(&rows, UiLocale::EnUs).is_err());
    }

    #[test]
    fn filter_and_overlay_helpers_behave_deterministically() {
        let detected: BTreeSet<AgentId> =
            [AgentId::ClaudeCode, AgentId::Cursor].into_iter().collect();
        let enabled_claude: BTreeSet<AgentId> = [AgentId::ClaudeCode].into_iter().collect();
        let enabled_codex: BTreeSet<AgentId> = [AgentId::Codex].into_iter().collect();

        assert!(AgentFilter::All.matches(&enabled_codex, &detected));
        assert!(AgentFilter::DetectedOnly.matches(&enabled_claude, &detected));
        assert!(!AgentFilter::DetectedOnly.matches(&enabled_codex, &detected));
        assert!(AgentFilter::Specific(AgentId::ClaudeCode).matches(&enabled_claude, &detected));
        assert!(!AgentFilter::Specific(AgentId::Cursor).matches(&enabled_claude, &detected));

        assert!(SkillSourceFilter::All.matches_external());
        assert!(SkillSourceFilter::External.matches_external());
        assert!(!SkillSourceFilter::Managed.matches_external());
        assert!(SkillSourceFilter::Git.matches_managed("git"));
        assert!(!SkillSourceFilter::Git.matches_managed("local"));

        let mut palette = CommandPaletteState::default();
        palette.move_up(3);
        assert_eq!(palette.selected_index, 2);
        palette.move_down(3);
        assert_eq!(palette.selected_index, 0);
        palette.clamp(2);
        assert_eq!(palette.selected_index, 0);
        palette.selected_index = 5;
        palette.clamp(2);
        assert_eq!(palette.selected_index, 1);

        let mut preview = SyncPreviewState {
            title_zh: "自动配置预览".into(),
            title_en: "Auto-Configure Preview".into(),
            items: vec![
                SyncPreviewItem {
                    id: "1".into(),
                    agent: Some(AgentId::ClaudeCode),
                    asset_id: "context7".into(),
                    kind: SyncActionKind::ImportMcp,
                    detail: "Import MCP".into(),
                    resolution: SyncConflictResolution::KeepPreen,
                },
                SyncPreviewItem {
                    id: "2".into(),
                    agent: Some(AgentId::Cursor),
                    asset_id: "github".into(),
                    kind: SyncActionKind::Conflict,
                    detail: "Diverged definition".into(),
                    resolution: SyncConflictResolution::KeepPreen,
                },
            ],
            applying: false,
            error: None,
        };
        assert_eq!(preview.conflict_count(), 1);
        assert_eq!(preview.actionable_count(), 2);
        preview.cycle_resolution(1);
        assert_eq!(
            preview.items[1].resolution,
            SyncConflictResolution::KeepHost
        );
        preview.cycle_resolution(1);
        assert_eq!(preview.items[1].resolution, SyncConflictResolution::Skip);
        assert_eq!(preview.actionable_count(), 1);
    }

    #[test]
    fn cached_skill_catalog_resolves_external_dir_custom_sources() {
        use crate::core::model::{SkillSource, SkillSourceDirKind};

        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        let custom_root = tmp.path().join("team-skills");
        let ext_skill_dir = custom_root.join("design-review");
        fs::create_dir_all(&ext_skill_dir).unwrap();
        fs::write(
            ext_skill_dir.join("SKILL.md"),
            "---\nname: design-review\ndescription: Custom team skill\ntags: [design]\n---\n\n# Review\n",
        )
        .unwrap();

        let sources = vec![SkillSourceDirConfig {
            id: "team".to_string(),
            label: "Team Skills".to_string(),
            path: custom_root.to_string_lossy().to_string(),
            kind: SkillSourceDirKind::Directory,
            enabled: true,
            recursive: false,
            max_depth: 2,
        }];
        let mut skills = BTreeMap::new();
        skills.insert(
            "design-review".to_string(),
            SkillEntry {
                source: SkillSource::ExternalDir {
                    source_id: "team".to_string(),
                    rel_path: "design-review".to_string(),
                },
                agents: BTreeSet::new(),
                universal: false,
                tags: Vec::new(),
                description: None,
            },
        );

        let mut catalog = CachedSkillCatalog::default();
        catalog.rebuild_managed(&paths, &skills, &sources);
        let inspected = catalog
            .managed
            .get("design-review")
            .expect("inspected external dir skill");
        assert!(inspected.exists_on_disk);
        assert_eq!(inspected.resolved_dir, ext_skill_dir);
        assert_eq!(inspected.summary, "Custom team skill");
    }
}
