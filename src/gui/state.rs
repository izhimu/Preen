//! Persisted UI preferences (`ui.toml`), bilingual `UiLocale`, and reactive workbench view state.

use std::{collections::BTreeMap, fs, ops::RangeInclusive};

use serde::{Deserialize, Serialize};

use crate::{
    core::{
        apply::HostScanReport,
        model::{AgentId, McpProbeReport, McpTransport},
    },
    gui::theme::{PreenTheme, ThemeFilter},
    platform::{PreenPaths, atomic_write_str},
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

/// Supported UI display languages (`简体中文` / `English`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum UiLocale {
    #[default]
    #[serde(rename = "zh-CN", alias = "zh", alias = "zh_cn")]
    ZhCn,
    #[serde(rename = "en-US", alias = "en", alias = "en_us")]
    EnUs,
}

impl UiLocale {
    pub const ALL: [Self; 2] = [Self::ZhCn, Self::EnUs];

    pub const fn index(self) -> usize {
        match self {
            Self::ZhCn => 0,
            Self::EnUs => 1,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ZhCn => "简体中文",
            Self::EnUs => "English",
        }
    }

    #[inline]
    pub const fn tr(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            Self::ZhCn => zh,
            Self::EnUs => en,
        }
    }
}

/// Persisted desktop UI preferences (`~/.config/preen/ui.toml`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
        }
    }
}

impl UiPreferences {
    pub fn clamped(mut self) -> Self {
        self.zoom_percent = self.zoom_percent.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
        self.window_width = self.window_width.clamp(820, 3840);
        self.window_height = self.window_height.clamp(560, 2400);
        self
    }

    pub fn zoom_factor(&self) -> f32 {
        f32::from(self.zoom_percent) / 100.0
    }

    pub fn load_or_default(paths: &PreenPaths) -> Self {
        let path = paths.ui_toml_path();
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| toml::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
            .clamped()
    }

    pub fn save(&self, paths: &PreenPaths) -> anyhow::Result<()> {
        paths.ensure_base_dirs()?;
        let body = toml::to_string_pretty(&self.clone().clamped())?;
        atomic_write_str(&paths.ui_toml_path(), &body)
    }
}

/// Strictly 3 high-frequency primary views in Preen's left full-height navigation rail.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum PrimaryView {
    #[default]
    Overview,
    Skills,
    Mcp,
}

impl PrimaryView {
    pub const ALL: [Self; 3] = [Self::Overview, Self::Skills, Self::Mcp];

    pub const fn index(self) -> usize {
        match self {
            Self::Overview => 0,
            Self::Skills => 1,
            Self::Mcp => 2,
        }
    }

    pub const fn title_localized(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Overview => loc.tr("总览", "Overview"),
            Self::Skills => "Skills",
            Self::Mcp => loc.tr("MCP 服务", "MCP Servers"),
        }
    }
}

/// Categories inside Preen's unified `920x640px` Master-Detail Settings Workbench Modal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum SettingsCategory {
    #[default]
    Appearance,
    MountAndBackup,
    AgentPaths,
    Updates,
}

impl SettingsCategory {
    pub const ALL: [Self; 4] = [
        Self::Appearance,
        Self::MountAndBackup,
        Self::AgentPaths,
        Self::Updates,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Appearance => 0,
            Self::MountAndBackup => 1,
            Self::AgentPaths => 2,
            Self::Updates => 3,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ActiveModal {
    Settings,
    AgentBatch(AgentId),
    SkillCreateOrImport,
    SkillEditMeta { skill_id: String },
    McpEditor { editing_id: Option<String> },
    ConfirmDeleteSkill { skill_id: String },
    ConfirmDeleteMcp { server_id: String },
}

pub struct RuntimeState {
    pub scan_report: HostScanReport,
    pub host_fingerprint: u64,
    pub selected_skill: Option<String>,
    pub selected_mcp: Option<String>,
    pub skill_filter: SkillListFilter,
    pub mcp_filter: McpListFilter,
    pub reveal_mcp_secrets: bool,
    pub probing_mcp: Option<String>,
    pub probe_reports: BTreeMap<String, McpProbeReport>,
    pub pulling_git_skill: Option<String>,
    pub submitting_git_import: bool,
    pub settings_category: SettingsCategory,
    pub theme_filter: ThemeFilter,
    pub skill_modal_mode: SkillModalMode,
    pub mcp_modal_transport: McpTransport,
    pub modal_error: Option<String>,
}
