//! Compile-time-exhaustive internationalization (`i18n`) system for Preen (`zh-CN` & `en-US`).
//!
//! Mirrors `Waldo/src/i18n.rs` across the Perch Suite while remaining 100% free of `gpui` or
//! `perch-ui` dependencies so `--no-default-features` (pure CLI) builds cleanly. All static UI
//! copy lives in [`I18n`] (`const ZH_CN` and `const EN_US`), guaranteeing zero missing keys at
//! compile time and zero allocation / lookup overhead at 120fps render time.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

use crate::core::model::{ConflictStrategy, DetectionStatus, MountPolicy};

/// Process-wide active UI / CLI language (`0 = ZhCn`, `1 = EnUs`).
static ACTIVE_LANG: AtomicU8 = AtomicU8::new(0);

/// Supported display languages (`简体中文` / `English`), persisted in `<config_dir>/ui.toml`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(
        rename = "zh-CN",
        alias = "zh",
        alias = "zh_cn",
        alias = "zh_CN",
        alias = "zh-Hans"
    )]
    ZhCn,
    #[serde(rename = "en-US", alias = "en", alias = "en_us", alias = "en_US")]
    EnUs,
}

/// Backward-compatible type alias for existing GUI preferences & view code.
pub type UiLocale = Language;

impl Language {
    pub const ALL: [Self; 2] = [Self::ZhCn, Self::EnUs];

    /// Canonical BCP-47 language tag (`"zh-CN"` or `"en-US"`).
    #[inline]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }

    /// Native human-readable name shown in Settings (`"简体中文"` / `"English"`).
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ZhCn => "简体中文",
            Self::EnUs => "English",
        }
    }

    /// Alias for [`Language::label`] matching Perch Suite `Waldo::Language::display_name`.
    #[inline]
    pub const fn display_name(self) -> &'static str {
        self.label()
    }

    /// Compact top-bar pill badge indicating the active language (`"中"` / `"EN"`).
    #[inline]
    pub const fn topbar_badge(self) -> &'static str {
        match self {
            Self::ZhCn => "中",
            Self::EnUs => "EN",
        }
    }

    /// Zero-based index into [`Language::ALL`] for segmented pill tracks.
    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::ZhCn => 0,
            Self::EnUs => 1,
        }
    }

    /// Constructs a [`Language`] from its zero-based index.
    #[inline]
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::EnUs,
            _ => Self::ZhCn,
        }
    }

    /// Cycles between Simplified Chinese and English.
    #[inline]
    pub const fn toggle(self) -> Self {
        match self {
            Self::ZhCn => Self::EnUs,
            Self::EnUs => Self::ZhCn,
        }
    }

    /// Inline compile-time bilingual selector (`const`-compatible).
    #[inline]
    pub const fn tr(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            Self::ZhCn => zh,
            Self::EnUs => en,
        }
    }

    /// Returns the compile-time-exhaustive static string catalog for this language.
    #[inline]
    pub const fn catalog(self) -> &'static I18n {
        match self {
            Self::ZhCn => &ZH_CN,
            Self::EnUs => &EN_US,
        }
    }

    /// Updates the process-wide active language for non-GUI callers (`core`, `update`, `cli`).
    #[inline]
    pub fn set_global(self) {
        ACTIVE_LANG.store(self.index() as u8, Ordering::Relaxed);
    }

    /// Reads the process-wide active language.
    #[inline]
    pub fn current() -> Self {
        Self::from_index(ACTIVE_LANG.load(Ordering::Relaxed) as usize)
    }

    /// Parses a BCP-47 tag, POSIX locale (`zh_CN.UTF-8`), or `Accept-Language` header.
    pub fn from_tag(tag: &str) -> Option<Self> {
        for raw_entry in tag.split(',') {
            let entry = raw_entry.split(';').next().unwrap_or("").trim();
            if entry.is_empty() {
                continue;
            }
            let base = entry
                .split('.')
                .next()
                .unwrap_or("")
                .split('@')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
                .replace('_', "-");

            if base == "zh" || base.starts_with("zh-") || base == "chinese" {
                return Some(Self::ZhCn);
            }
            if base == "en"
                || base.starts_with("en-")
                || base == "english"
                || base == "c"
                || base == "posix"
            {
                return Some(Self::EnUs);
            }
        }
        None
    }

    /// Detects preferred language from `PREEN_LANG` / `LC_ALL` / `LC_MESSAGES` / `LANG`,
    /// falling back to `Language::ZhCn` when unset or unrecognized.
    pub fn detect_env() -> Self {
        for key in ["PREEN_LANG", "LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(key)
                && let Some(lang) = Self::from_tag(&val)
            {
                return lang;
            }
        }
        Self::ZhCn
    }

    // =========================================================================
    // Typed Domain Formatters
    // =========================================================================

    #[inline]
    pub const fn mount_policy_label(self, policy: MountPolicy) -> &'static str {
        let c = self.catalog();
        match policy {
            MountPolicy::SymlinkPreferred => c.mount_symlink_preferred,
            MountPolicy::CopyOnly => c.mount_atomic_copy,
        }
    }

    #[inline]
    pub const fn detection_status_label(self, status: DetectionStatus) -> &'static str {
        let c = self.catalog();
        match status {
            DetectionStatus::Configured => c.status_configured,
            DetectionStatus::Installed => c.status_installed,
            DetectionStatus::NotFound => c.status_not_found,
        }
    }

    #[inline]
    pub const fn conflict_strategy_label(self, strategy: ConflictStrategy) -> &'static str {
        let c = self.catalog();
        match strategy {
            ConflictStrategy::Skip => c.conflict_skip,
            ConflictStrategy::RenameWithSuffix => c.conflict_rename,
            ConflictStrategy::PreferPreen => c.conflict_prefer_preen,
            ConflictStrategy::PreferAgent => c.conflict_prefer_host,
        }
    }

    pub fn fmt_topbar_lang_tooltip(self, mod_prefix: &str) -> String {
        match self {
            Self::ZhCn => format!("切换界面语言：English ({mod_prefix}L)"),
            Self::EnUs => format!("Switch Language ({mod_prefix}L)"),
        }
    }
}

/// Compile-time-exhaustive string catalog for Preen (`ZH_CN` & `EN_US`).
#[derive(Clone, Copy, Debug)]
pub struct I18n {
    // Window Chrome & Topbar
    pub app_name: &'static str,
    pub win_minimize: &'static str,
    pub win_maximize: &'static str,
    pub win_restore: &'static str,
    pub win_close: &'static str,
    pub topbar_add_skill: &'static str,
    pub topbar_add_mcp: &'static str,
    pub settings: &'static str,
    pub close: &'static str,
    pub cancel: &'static str,
    pub confirm: &'static str,
    pub save: &'static str,
    pub refresh: &'static str,

    // Primary Navigation
    pub nav_overview: &'static str,
    pub nav_skills: &'static str,
    pub nav_mcp: &'static str,
    pub nav_providers: &'static str,
    pub nav_workflows: &'static str,

    // Overview Hero
    pub overview_hero_title: &'static str,
    pub overview_kpi_skills: &'static str,
    pub overview_kpi_mcps: &'static str,
    pub overview_kpi_clients: &'static str,
    pub overview_kpi_attention: &'static str,
    pub overview_all_synced: &'static str,
    pub overview_btn_auto_config: &'static str,
    pub overview_btn_quick_sync: &'static str,
    pub overview_btn_syncing: &'static str,
    pub overview_btn_rescan: &'static str,

    // Skills & MCP Placeholders / Defaults
    pub skills_search_placeholder: &'static str,
    pub mcp_search_placeholder: &'static str,
    pub mcp_missing_command: &'static str,
    pub mcp_missing_url: &'static str,

    // Command Palette
    pub palette_placeholder: &'static str,
    pub palette_empty: &'static str,
    pub palette_cat_navigate: &'static str,
    pub palette_cat_action: &'static str,
    pub palette_cat_external_skill: &'static str,
    pub palette_footer_nav: &'static str,
    pub palette_footer_run: &'static str,
    pub palette_footer_dismiss: &'static str,
    pub palette_footer_brand: &'static str,

    // Settings Categories
    pub settings_cat_appearance: &'static str,
    pub settings_cat_skill_sources: &'static str,
    pub settings_cat_agent_paths: &'static str,
    pub settings_cat_updates: &'static str,

    // System Tray
    pub tray_show: &'static str,
    pub tray_hide: &'static str,
    pub tray_quick_sync: &'static str,
    pub tray_rescan: &'static str,
    pub tray_settings: &'static str,
    pub tray_quit: &'static str,

    // Domain Enums
    pub mount_symlink_preferred: &'static str,
    pub mount_atomic_copy: &'static str,
    pub status_configured: &'static str,
    pub status_installed: &'static str,
    pub status_not_found: &'static str,
    pub conflict_skip: &'static str,
    pub conflict_rename: &'static str,
    pub conflict_prefer_preen: &'static str,
    pub conflict_prefer_host: &'static str,

    // Updater
    pub update_up_to_date: &'static str,
    pub update_no_release: &'static str,
    pub update_checking: &'static str,
    pub update_downloading: &'static str,
    pub update_cancelling: &'static str,
    pub update_cancelled: &'static str,
}

pub const ZH_CN: I18n = I18n {
    app_name: "Preen",
    win_minimize: "最小化",
    win_maximize: "最大化",
    win_restore: "向下还原",
    win_close: "关闭",
    topbar_add_skill: "导入 / 新建技能",
    topbar_add_mcp: "新增 MCP",
    settings: "设置",
    close: "关闭",
    cancel: "取消",
    confirm: "确认",
    save: "保存",
    refresh: "刷新",

    nav_overview: "总览",
    nav_skills: "Skills",
    nav_mcp: "MCP 服务",
    nav_providers: "供应商",
    nav_workflows: "工作流",

    overview_hero_title: "本地 Skills 与 MCP 服务集中管理",
    overview_kpi_skills: "已纳管 Skills",
    overview_kpi_mcps: "已纳管 MCP",
    overview_kpi_clients: "已就绪客户端",
    overview_kpi_attention: "待处理 / 未纳管",
    overview_all_synced: "所有已纳管 Skills 与 MCP 均处于原位直连同步态",
    overview_btn_auto_config: "自动配置预览",
    overview_btn_quick_sync: "一键同步",
    overview_btn_syncing: "同步中…",
    overview_btn_rescan: "重新扫描",

    skills_search_placeholder: "搜索技能名称、简介或标签 (/)",
    mcp_search_placeholder: "搜索 MCP 服务或端点 (/)",
    mcp_missing_command: "未配置命令",
    mcp_missing_url: "未配置端点 URL",

    palette_placeholder: "输入命令、视图、Skill 或 MCP 名称…",
    palette_empty: "未找到匹配的命令或资产",
    palette_cat_navigate: "导航",
    palette_cat_action: "快捷操作",
    palette_cat_external_skill: "外部 Skill",
    palette_footer_nav: "选择",
    palette_footer_run: "执行",
    palette_footer_dismiss: "关闭",
    palette_footer_brand: "Preen 快捷命令",

    settings_cat_appearance: "外观与交互",
    settings_cat_skill_sources: "技能源与挂载",
    settings_cat_agent_paths: "客户端与恢复",
    settings_cat_updates: "软件更新",

    tray_show: "显示主窗口",
    tray_hide: "隐藏到托盘",
    tray_quick_sync: "一键自动配置与同步",
    tray_rescan: "重新扫描客户端与技能",
    tray_settings: "软件设置…",
    tray_quit: "退出 Preen",

    mount_symlink_preferred: "符号链接优先（Windows 无权限回退复制）",
    mount_atomic_copy: "原子目录复制",
    status_configured: "已配置",
    status_installed: "已安装",
    status_not_found: "未检出",
    conflict_skip: "跳过冲突",
    conflict_rename: "自动重命名",
    conflict_prefer_preen: "保留 Preen",
    conflict_prefer_host: "采用宿主",

    update_up_to_date: "当前已是最新版本。",
    update_no_release: "暂无正式发行版。",
    update_checking: "正在检查更新…",
    update_downloading: "正在下载更新…",
    update_cancelling: "正在取消下载…",
    update_cancelled: "下载已取消，可随时重新安装。",
};

pub const EN_US: I18n = I18n {
    app_name: "Preen",
    win_minimize: "Minimize",
    win_maximize: "Maximize",
    win_restore: "Restore",
    win_close: "Close",
    topbar_add_skill: "Add Skill",
    topbar_add_mcp: "Add MCP",
    settings: "Settings",
    close: "Close",
    cancel: "Cancel",
    confirm: "Confirm",
    save: "Save",
    refresh: "Refresh",

    nav_overview: "Overview",
    nav_skills: "Skills",
    nav_mcp: "MCP Servers",
    nav_providers: "Providers",
    nav_workflows: "Workflows",

    overview_hero_title: "Unified Local Skills & MCP Hub",
    overview_kpi_skills: "Managed Skills",
    overview_kpi_mcps: "Managed MCPs",
    overview_kpi_clients: "Clients Ready",
    overview_kpi_attention: "Needs Attention",
    overview_all_synced: "All managed Skills and MCP servers are synced in-place and ready",
    overview_btn_auto_config: "Auto-Configure",
    overview_btn_quick_sync: "Quick Sync",
    overview_btn_syncing: "Syncing…",
    overview_btn_rescan: "Rescan",

    skills_search_placeholder: "Search skills, summaries, or tags (/)",
    mcp_search_placeholder: "Search MCP servers or endpoints (/)",
    mcp_missing_command: "No command configured",
    mcp_missing_url: "No endpoint URL configured",

    palette_placeholder: "Type a command, view, Skill, or MCP server…",
    palette_empty: "No matching commands or assets",
    palette_cat_navigate: "Navigate",
    palette_cat_action: "Action",
    palette_cat_external_skill: "External Skill",
    palette_footer_nav: "Navigate",
    palette_footer_run: "Run",
    palette_footer_dismiss: "Dismiss",
    palette_footer_brand: "Preen Quick Command",

    settings_cat_appearance: "Appearance",
    settings_cat_skill_sources: "Skill Sources",
    settings_cat_agent_paths: "Clients & Backups",
    settings_cat_updates: "Updates",

    tray_show: "Show Preen",
    tray_hide: "Hide to Tray",
    tray_quick_sync: "Quick Auto-Sync",
    tray_rescan: "Rescan Agents & Skills",
    tray_settings: "Settings…",
    tray_quit: "Quit Preen",

    mount_symlink_preferred: "Symlink preferred (copy fallback on Windows without privilege)",
    mount_atomic_copy: "Atomic directory copy",
    status_configured: "Configured",
    status_installed: "Installed",
    status_not_found: "Not Found",
    conflict_skip: "Skip",
    conflict_rename: "Rename",
    conflict_prefer_preen: "Keep Preen",
    conflict_prefer_host: "Keep Host",

    update_up_to_date: "You are already on the latest version.",
    update_no_release: "No official release has been published yet.",
    update_checking: "Checking for updates…",
    update_downloading: "Downloading update…",
    update_cancelling: "Cancelling download…",
    update_cancelled: "Download cancelled — you can retry installation anytime.",
};

/// Translates updater backend status/error messages into clean localized strings
/// when `Language::EnUs` is active, keeping Chinese messages intact under `Language::ZhCn`.
pub fn localize_updater_message(raw: &str, lang: Language) -> String {
    if lang == Language::ZhCn {
        return raw.to_string();
    }
    let trimmed = raw.trim();
    match trimmed {
        "当前已是最新版本。" => {
            return EN_US.update_up_to_date.to_string();
        }
        "暂无正式发行版。" => {
            return EN_US.update_no_release.to_string();
        }
        "当前为源码或非包管理构建，请通过 GitHub Releases 下载升级。" => {
            return "Source or unmanaged build — download updates from GitHub Releases."
                .to_string();
        }
        "当前为本地源码构建，发布包安装后支持应用内自动替换更新" => {
            return "Local source build — in-app self-update is enabled on official release packages."
                .to_string();
        }
        "请在 GitHub Releases 下载与当前安装方式对应的 MSI、Setup.exe 或便携 ZIP。" =>
        {
            return "Download the matching MSI, Setup.exe, or portable ZIP from GitHub Releases."
                .to_string();
        }
        "请下载对应架构的 DMG，退出 Preen 后替换应用。" => {
            return "Download the matching DMG from GitHub Releases, quit Preen, and replace the app."
                .to_string();
        }
        "下载已取消，可随时重新安装。" => {
            return EN_US.update_cancelled.to_string();
        }
        "正在取消下载…" => return EN_US.update_cancelling.to_string(),
        "当前架构需手动安装" => {
            return "Manual installation is required for this CPU architecture.".to_string();
        }
        "请从原始 AppImage 文件启动" => {
            return "Launch from the original AppImage file to enable in-app updates.".to_string();
        }
        "当前文件不在软件包的安装路径" => {
            return "Executable is outside the managed package install path.".to_string();
        }
        "需要安装 polkit 的 pkexec" => {
            return "Polkit pkexec is required for system package updates.".to_string();
        }
        "缺少安装所需的系统软件包管理器" => {
            return "Required system package manager not found.".to_string();
        }
        "当前安装路径不是普通文件" => {
            return "Current installation path is not a regular file.".to_string();
        }
        "当前安装已被替换，请重新打开 Preen" => {
            return "Installation was replaced on disk — please restart Preen.".to_string();
        }
        "当前运行的 Windows 程序已被移动或替换，请重新打开 Preen" => {
            return "Running Windows executable was moved or replaced — please restart Preen."
                .to_string();
        }
        "当前未在 macOS .app 应用包内运行，请将 Preen.app 拖入「应用程序」目录后再升级" =>
        {
            return "Preen is not running inside a macOS .app bundle — move Preen.app to Applications before upgrading."
                .to_string();
        }
        "当前直接从只读磁盘映像（/Volumes）运行，请先将 Preen.app 拖入「应用程序」目录" =>
        {
            return "Preen is running directly from a mounted disk image (/Volumes) — drag Preen.app into Applications first."
                .to_string();
        }
        "此安装正在更新，请稍后重试" => {
            return "Another update is already in progress for this installation — please try again shortly."
                .to_string();
        }
        "发行包 SHA-256 校验失败" => {
            return "Release archive SHA-256 checksum verification failed.".to_string();
        }
        "ZIP 发行包 CRC-32 完整性校验失败" => {
            return "Release ZIP entry CRC-32 integrity check failed.".to_string();
        }
        "ZIP 发行包缺少 Preen 可执行文件" => {
            return "Release ZIP archive is missing the Preen executable.".to_string();
        }
        "发行包缺少 Preen 可执行文件" => {
            return "Release archive is missing the Preen executable.".to_string();
        }
        "下载的文件不是有效的 Windows MSI 安装包" => {
            return "Downloaded file is not a valid Windows MSI installer package.".to_string();
        }
        "暂存的 Windows MSI SHA-256 校验失败" => {
            return "Staged Windows MSI installer failed SHA-256 checksum verification."
                .to_string();
        }
        "Preen 无法运行或版本与发行标签不一致" => {
            return "Updated Preen executable failed verification or reported a mismatched version."
                .to_string();
        }
        "挂载的 DMG 映像中未找到 Preen.app" => {
            return "Mounted macOS DMG image does not contain Preen.app.".to_string();
        }
        "无法写入 Preen 安装目录" => {
            return "No write permission in Preen installation directory.".to_string();
        }
        "系统安装授权已取消、被拒绝或不可用" => {
            return "System package authorization was cancelled, denied, or unavailable."
                .to_string();
        }
        "请先检查更新并确认存在可用版本" => {
            return "Check for updates first to confirm an available release.".to_string();
        }
        "尚未就绪或已安排重启" => {
            return "Update is not ready to restart or restart is already scheduled.".to_string();
        }
        "更新操作正在执行或等待重启" => {
            return "An update is already in progress or waiting for restart.".to_string();
        }
        "请通过 GitHub Releases 下载新版本安装包完成升级" => {
            return "Download the latest installer from GitHub Releases to upgrade.".to_string();
        }
        "当前为源码构建，请前往 GitHub Releases 下载正式发行包升级" => {
            return "Source build — download an official release package from GitHub Releases."
                .to_string();
        }
        "GitHub 暂时限制了更新查询，请稍后重试" => {
            return "GitHub temporarily rate-limited update checks — please try again later."
                .to_string();
        }
        "GitHub 发行信息过大" => {
            return "GitHub release metadata exceeded size limit.".to_string();
        }
        "GitHub 发行信息无法解析" => {
            return "Failed to parse GitHub release metadata.".to_string();
        }
        "GitHub 发行请求重定向无效" => {
            return "Blocked unexpected redirect while querying GitHub Releases.".to_string();
        }
        _ => {}
    }

    if let Some(rest) = trimmed.strip_prefix("已发布 v")
        && let Some((ver, _)) = rest.split_once('，')
    {
        return format!(
            "Release v{ver} is published — download the matching package from GitHub Releases."
        );
    }
    if let Some(rest) = trimmed.strip_prefix("GitHub 更新查询返回 HTTP ") {
        return format!("GitHub update check returned HTTP {rest}.");
    }
    if let Some(rest) = trimmed.strip_prefix("GitHub 下载返回 HTTP ") {
        return format!("GitHub download returned HTTP {rest}.");
    }
    for (zh_prefix, en_prefix) in [
        (
            "无法连接 GitHub Releases",
            "Unable to reach GitHub Releases",
        ),
        (
            "读取 GitHub 发行信息失败",
            "Failed to read GitHub release metadata",
        ),
        (
            "无法下载 GitHub 发行包",
            "Failed to download GitHub release package",
        ),
        (
            "无法挂载下载的 macOS DMG 磁盘映像",
            "Failed to mount downloaded macOS DMG disk image",
        ),
        (
            "下载的 Preen.app 未通过 Info.plist 校验",
            "Downloaded Preen.app failed Info.plist validation",
        ),
        (
            "下载的 Preen.app 未通过 macOS 代码签名校验",
            "Downloaded Preen.app failed macOS code-signature verification",
        ),
        (
            "macOS 应用升级已取消或失败",
            "macOS application upgrade was cancelled or failed",
        ),
        (
            "无法请求 macOS 管理员授权（osascript）",
            "Failed to request macOS Administrator authorization (osascript)",
        ),
        (
            "无法启动 Windows MSI 退出后升级助手",
            "Failed to launch Windows MSI post-exit upgrade helper",
        ),
        (
            "无法启动新版 Preen 桌面进程",
            "Failed to launch updated Preen desktop process",
        ),
        (
            "无法启动新版桌面",
            "Failed to launch updated Preen desktop process",
        ),
    ] {
        if let Some(rest) = trimmed.strip_prefix(zh_prefix) {
            let detail = rest.trim_start_matches([':', '：', ' ']);
            return if detail.is_empty()
                || detail
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
            {
                format!("{en_prefix}.")
            } else {
                format!("{en_prefix}: {detail}")
            };
        }
    }

    if trimmed
        .chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
    {
        "Update check status unavailable — check GitHub Releases.".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains_cjk(s: &str) -> bool {
        s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
    }

    #[test]
    fn language_tags_and_serde_roundtrip_cleanly() {
        assert_eq!(Language::from_tag("en-US,en;q=0.9"), Some(Language::EnUs));
        assert_eq!(Language::from_tag("en_GB.UTF-8"), Some(Language::EnUs));
        assert_eq!(Language::from_tag("C.UTF-8"), Some(Language::EnUs));
        assert_eq!(Language::from_tag("zh-CN"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh_CN.UTF-8"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("zh-Hans"), Some(Language::ZhCn));
        assert_eq!(Language::from_tag("fr-FR"), None);

        let json_en = serde_json::to_string(&Language::EnUs).unwrap();
        assert_eq!(json_en, "\"en-US\"");
        for alias in ["\"en\"", "\"en-US\"", "\"en_us\"", "\"en_US\""] {
            let parsed: Language = serde_json::from_str(alias).unwrap();
            assert_eq!(parsed, Language::EnUs);
        }
        for alias in [
            "\"zh\"",
            "\"zh-CN\"",
            "\"zh_cn\"",
            "\"zh_CN\"",
            "\"zh-Hans\"",
        ] {
            let parsed: Language = serde_json::from_str(alias).unwrap();
            assert_eq!(parsed, Language::ZhCn);
        }
        assert_eq!(Language::EnUs.toggle(), Language::ZhCn);
        assert_eq!(Language::ZhCn.topbar_badge(), "中");
        assert_eq!(Language::EnUs.topbar_badge(), "EN");
    }

    #[test]
    fn english_catalog_contains_zero_untranslated_cjk() {
        let t = Language::EnUs.catalog();
        let fields = [
            t.app_name,
            t.win_minimize,
            t.win_maximize,
            t.win_restore,
            t.win_close,
            t.topbar_add_skill,
            t.topbar_add_mcp,
            t.settings,
            t.close,
            t.cancel,
            t.confirm,
            t.save,
            t.refresh,
            t.nav_overview,
            t.nav_skills,
            t.nav_mcp,
            t.nav_providers,
            t.nav_workflows,
            t.overview_hero_title,
            t.overview_kpi_skills,
            t.overview_kpi_mcps,
            t.overview_kpi_clients,
            t.overview_kpi_attention,
            t.overview_all_synced,
            t.overview_btn_auto_config,
            t.overview_btn_quick_sync,
            t.overview_btn_syncing,
            t.overview_btn_rescan,
            t.skills_search_placeholder,
            t.mcp_search_placeholder,
            t.mcp_missing_command,
            t.mcp_missing_url,
            t.palette_placeholder,
            t.palette_empty,
            t.palette_cat_navigate,
            t.palette_cat_action,
            t.palette_cat_external_skill,
            t.palette_footer_nav,
            t.palette_footer_run,
            t.palette_footer_dismiss,
            t.palette_footer_brand,
            t.settings_cat_appearance,
            t.settings_cat_skill_sources,
            t.settings_cat_agent_paths,
            t.settings_cat_updates,
            t.tray_show,
            t.tray_hide,
            t.tray_quick_sync,
            t.tray_rescan,
            t.tray_settings,
            t.tray_quit,
            t.mount_symlink_preferred,
            t.mount_atomic_copy,
            t.status_configured,
            t.status_installed,
            t.status_not_found,
            t.conflict_skip,
            t.conflict_rename,
            t.conflict_prefer_preen,
            t.conflict_prefer_host,
            t.update_up_to_date,
            t.update_no_release,
            t.update_checking,
            t.update_downloading,
            t.update_cancelling,
            t.update_cancelled,
        ];

        for s in fields {
            assert!(!s.is_empty());
            assert!(
                !contains_cjk(s),
                "EN_US field contains untranslated CJK: {s}"
            );
        }

        assert!(!contains_cjk(
            Language::EnUs.mount_policy_label(MountPolicy::SymlinkPreferred)
        ));
        assert!(!contains_cjk(
            Language::EnUs.detection_status_label(DetectionStatus::Configured)
        ));
        assert!(!contains_cjk(
            Language::EnUs.conflict_strategy_label(ConflictStrategy::PreferAgent)
        ));
        assert!(!contains_cjk(
            &Language::EnUs.fmt_topbar_lang_tooltip("Ctrl+")
        ));
    }

    #[test]
    fn updater_messages_localize_cleanly_for_en_us() {
        let samples = [
            "当前已是最新版本。",
            "暂无正式发行版。",
            "已发布 v0.2.0，请从 GitHub Releases 下载适用发行包。",
            "当前为本地源码构建，发布包安装后支持应用内自动替换更新",
            "GitHub 暂时限制了更新查询，请稍后重试",
            "无法连接 GitHub Releases: dns error",
            "GitHub 更新查询返回 HTTP 503 Service Unavailable",
            "当前未在 macOS .app 应用包内运行，请将 Preen.app 拖入「应用程序」目录后再升级",
            "当前直接从只读磁盘映像（/Volumes）运行，请先将 Preen.app 拖入「应用程序」目录",
            "无法挂载下载的 macOS DMG 磁盘映像: hdiutil attach failed",
            "下载的 Preen.app 未通过 macOS 代码签名校验",
            "macOS 应用升级已取消或失败：User canceled. (-128)",
            "ZIP 发行包 CRC-32 完整性校验失败",
            "下载的文件不是有效的 Windows MSI 安装包",
            "无法启动 Windows MSI 退出后升级助手",
        ];
        for sample in samples {
            assert_eq!(localize_updater_message(sample, Language::ZhCn), sample);
            let en = localize_updater_message(sample, Language::EnUs);
            assert!(
                !contains_cjk(&en),
                "unexpected CJK leaked in EN updater message for `{sample}`: `{en}`"
            );
        }
    }
}
