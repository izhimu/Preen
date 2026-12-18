//! Preen upper-layer brand theme system (`PreenTheme: perch_ui::ThemeDescriptor`).
//!
//! Defines Preen's exclusive Amethyst Dark (`#B396FF`) and Porcelain Amethyst Light (`#5B3CC4`)
//! brand palettes from `docs/ui-spec.md` alongside 8 neutral IDE presets (strictly zero Waldo or
//! Quaker brand colors), all verified by `perch_ui::validate_palette`.

use perch_ui::{Color, HexPaletteSpec, ThemeDescriptor, ThemeMode, ThemePalette};
use serde::{Deserialize, Serialize};

use crate::gui::state::UiLocale;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum PreenTheme {
    #[default]
    #[serde(rename = "preen-dark")]
    PreenDark,
    #[serde(rename = "preen-light")]
    PreenLight,
    #[serde(rename = "idea-darcula")]
    IdeaDarcula,
    #[serde(rename = "idea-light")]
    IdeaLight,
    #[serde(rename = "vscode-dark")]
    VscodeDark,
    #[serde(rename = "vscode-light")]
    VscodeLight,
    #[serde(rename = "github-dark")]
    GithubDark,
    #[serde(rename = "github-light")]
    GithubLight,
    #[serde(rename = "one-dark")]
    OneDark,
    #[serde(rename = "nord")]
    Nord,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ThemeFilter {
    #[default]
    All,
    Dark,
    Light,
}

impl ThemeFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Dark, Self::Light];

    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Dark => 1,
            Self::Light => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        self.label_localized(UiLocale::ZhCn)
    }

    pub const fn label_localized(self, locale: UiLocale) -> &'static str {
        match self {
            Self::All => locale.tr("全部", "All"),
            Self::Dark => locale.tr("深色", "Dark"),
            Self::Light => locale.tr("浅色", "Light"),
        }
    }

    pub const fn matches(self, theme: PreenTheme) -> bool {
        match self {
            Self::All => true,
            Self::Dark => theme.is_dark(),
            Self::Light => !theme.is_dark(),
        }
    }
}

impl PreenTheme {
    pub const ALL: [Self; 10] = [
        Self::PreenDark,
        Self::PreenLight,
        Self::IdeaDarcula,
        Self::IdeaLight,
        Self::VscodeDark,
        Self::VscodeLight,
        Self::GithubDark,
        Self::GithubLight,
        Self::OneDark,
        Self::Nord,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreenDark => "preen-dark",
            Self::PreenLight => "preen-light",
            Self::IdeaDarcula => "idea-darcula",
            Self::IdeaLight => "idea-light",
            Self::VscodeDark => "vscode-dark",
            Self::VscodeLight => "vscode-light",
            Self::GithubDark => "github-dark",
            Self::GithubLight => "github-light",
            Self::OneDark => "one-dark",
            Self::Nord => "nord",
        }
    }

    pub fn from_id(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "default-dark" => Some(Self::PreenDark),
            "default-light" => Some(Self::PreenLight),
            _ => Self::ALL.into_iter().find(|t| t.as_str() == normalized),
        }
    }

    pub const fn is_dark(self) -> bool {
        matches!(
            self,
            Self::PreenDark
                | Self::IdeaDarcula
                | Self::VscodeDark
                | Self::GithubDark
                | Self::OneDark
                | Self::Nord
        )
    }

    pub const fn name_localized(self, locale: UiLocale) -> &'static str {
        match self {
            Self::PreenDark => locale.tr("默认深色", "Amethyst Dark"),
            Self::PreenLight => locale.tr("默认浅色", "Amethyst Light"),
            Self::IdeaDarcula => "IDEA Darcula",
            Self::IdeaLight => "IDEA Light",
            Self::VscodeDark => "VS Code Dark+",
            Self::VscodeLight => "VS Code Light+",
            Self::GithubDark => "GitHub Dark",
            Self::GithubLight => "GitHub Light",
            Self::OneDark => "One Dark Pro",
            Self::Nord => "Nord",
        }
    }

    pub const fn subtitle_localized(self, locale: UiLocale) -> &'static str {
        match self {
            Self::PreenDark => locale.tr("Amethyst · 紫晶深色", "Amethyst · Deep Violet Dark"),
            Self::PreenLight => locale.tr("Amethyst · 凝脂紫晶浅色", "Amethyst · Porcelain Light"),
            Self::IdeaDarcula => locale.tr("JetBrains New UI · 深色", "JetBrains New UI · Dark"),
            Self::IdeaLight => locale.tr("JetBrains New UI · 浅色", "JetBrains New UI · Light"),
            Self::VscodeDark => locale.tr("VS Code · 深色", "VS Code · Dark"),
            Self::VscodeLight => locale.tr("VS Code · 浅色", "VS Code · Light"),
            Self::GithubDark => locale.tr("GitHub · 深色", "GitHub · Dark"),
            Self::GithubLight => locale.tr("GitHub · 浅色", "GitHub · Light"),
            Self::OneDark => locale.tr("Atom / VS Code · 深色", "Atom / VS Code · Dark"),
            Self::Nord => locale.tr("Arctic · 深色", "Arctic · Dark"),
        }
    }
}

/// Restrained Aquamarine micro-accent (`#56D4DC` dark / `#0F7682` light) reserved exclusively
/// for MCP transport protocol dots/labels (`docs/ui-spec.md` §3.2).
#[inline]
pub fn mcp_protocol_color(p: &ThemePalette) -> Color {
    p.theme_color(Color::hex(0x0f7682), Color::hex(0x56d4dc))
}

const PREEN_AMETHYST_DARK: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Dark,
    console_bg: 0x0e1017,
    panel: 0x12151e,
    background: 0x161a24,
    surface: 0x1c212e,
    elevated: 0x232939,
    input_bg: 0x11141d,
    input_focus_bg: 0x171c27,
    hero_bg: Some(0x1b1d2e),
    hero_border: Some(0x313352),
    border_subtle: 0x222836,
    border: 0x2b3244,
    border_strong: 0x3a435a,
    selection: 0x262347,
    hover: 0x232939,
    text: 0xeeeef6,
    muted: 0x9499ad,
    subtle_text: 0x6e7489,
    on_accent: 0x160d2e,
    on_danger: 0x240909,
    accent: 0xb396ff,
    accent_hover: 0xc4adff,
    accent_active: 0x9c7af2,
    secondary: 0x1f2433,
    secondary_foreground: 0xd3d6e6,
    success: 0x4cc998,
    success_bright: 0x57d6a6,
    warning: 0xe8a64b,
    danger: 0xef6b6b,
    danger_hover: 0xdc5252,
    danger_active: 0xbf3f3f,
});

const PREEN_AMETHYST_LIGHT: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Light,
    console_bg: 0xf2f2f7,
    panel: 0xecedf4,
    background: 0xf6f6fa,
    surface: 0xfdfdff,
    elevated: 0xffffff,
    input_bg: 0xffffff,
    input_focus_bg: 0xffffff,
    hero_bg: Some(0xeeeafd),
    hero_border: Some(0xd7cff6),
    border_subtle: 0xe1e2ec,
    border: 0xcfd1df,
    border_strong: 0xbac0d2,
    selection: 0xe4defb,
    hover: 0xe7e8f2,
    text: 0x1d1e2b,
    muted: 0x5e6278,
    subtle_text: 0x777c92,
    on_accent: 0xfaf8ff,
    on_danger: 0xffffff,
    accent: 0x5b3cc4,
    accent_hover: 0x6b4bd6,
    accent_active: 0x4a2ea8,
    secondary: 0xe8e9f3,
    secondary_foreground: 0x4a2ea8,
    success: 0x2f7d55,
    success_bright: 0x2f7d55,
    warning: 0xb07228,
    danger: 0xc94a4a,
    danger_hover: 0xb33b3b,
    danger_active: 0x962d2d,
});

const IDEA_DARCULA_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Dark,
    console_bg: 0x16181c,
    panel: 0x1b1d21,
    background: 0x1e1f22,
    surface: 0x26282d,
    elevated: 0x30333a,
    input_bg: 0x191b1f,
    input_focus_bg: 0x212328,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0x2b2e34,
    border: 0x383b42,
    border_strong: 0x464a54,
    selection: 0x233554,
    hover: 0x30333a,
    text: 0xdfe1e5,
    muted: 0x9da1ab,
    subtle_text: 0x727782,
    on_accent: 0x091326,
    on_danger: 0x240a0d,
    accent: 0x548af7,
    accent_hover: 0x6b9bfa,
    accent_active: 0x3f78eb,
    secondary: 0x282b31,
    secondary_foreground: 0xcfd2d9,
    success: 0x4ca965,
    success_bright: 0x66c27d,
    warning: 0xe5a94c,
    danger: 0xf06870,
    danger_hover: 0xf57f86,
    danger_active: 0xd94e57,
});

const IDEA_LIGHT_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Light,
    console_bg: 0xf2f4f8,
    panel: 0xebedf2,
    background: 0xf7f8fa,
    surface: 0xffffff,
    elevated: 0xffffff,
    input_bg: 0xffffff,
    input_focus_bg: 0xffffff,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0xe1e4ec,
    border: 0xcbd0dc,
    border_strong: 0xb7becd,
    selection: 0xd8e4ff,
    hover: 0xe6e9f0,
    text: 0x1e1f22,
    muted: 0x5a5f6e,
    subtle_text: 0x7a808f,
    on_accent: 0xffffff,
    on_danger: 0xffffff,
    accent: 0x3574f0,
    accent_hover: 0x2662dc,
    accent_active: 0x1d52bf,
    secondary: 0xe6e9f0,
    secondary_foreground: 0x2756b8,
    success: 0x268544,
    success_bright: 0x268544,
    warning: 0xb86e11,
    danger: 0xd63646,
    danger_hover: 0xbd2837,
    danger_active: 0xa11e2b,
});

const VSCODE_DARK_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Dark,
    console_bg: 0x141416,
    panel: 0x18181a,
    background: 0x1e1e20,
    surface: 0x252528,
    elevated: 0x2e2f33,
    input_bg: 0x171719,
    input_focus_bg: 0x1f1f22,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0x2a2a2e,
    border: 0x3a3a3f,
    border_strong: 0x4a4a50,
    selection: 0x163a5f,
    hover: 0x2e2f33,
    text: 0xdcdce0,
    muted: 0x9d9da6,
    subtle_text: 0x72747d,
    on_accent: 0x07192e,
    on_danger: 0x240909,
    accent: 0x3794ff,
    accent_hover: 0x52a3ff,
    accent_active: 0x2280eb,
    secondary: 0x27272b,
    secondary_foreground: 0xceced4,
    success: 0x4fa85a,
    success_bright: 0x63c06f,
    warning: 0xd9a838,
    danger: 0xf15b5b,
    danger_hover: 0xf57373,
    danger_active: 0xd94343,
});

const VSCODE_LIGHT_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Light,
    console_bg: 0xf3f3f6,
    panel: 0xededf0,
    background: 0xf7f7f9,
    surface: 0xffffff,
    elevated: 0xffffff,
    input_bg: 0xffffff,
    input_focus_bg: 0xffffff,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0xe2e2e6,
    border: 0xceced4,
    border_strong: 0xbabac2,
    selection: 0xd6ebff,
    hover: 0xe8e8ed,
    text: 0x242429,
    muted: 0x5f5f69,
    subtle_text: 0x82828c,
    on_accent: 0xffffff,
    on_danger: 0xffffff,
    accent: 0x005fb8,
    accent_hover: 0x004c94,
    accent_active: 0x003c75,
    secondary: 0xe8e8ed,
    secondary_foreground: 0x004c94,
    success: 0x2e7d32,
    success_bright: 0x2e7d32,
    warning: 0xb57d05,
    danger: 0xc93232,
    danger_hover: 0xb02525,
    danger_active: 0x941c1c,
});

const GITHUB_DARK_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Dark,
    console_bg: 0x090d12,
    panel: 0x0d1117,
    background: 0x11161d,
    surface: 0x161c24,
    elevated: 0x1e2530,
    input_bg: 0x0d1117,
    input_focus_bg: 0x141a22,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0x212832,
    border: 0x303843,
    border_strong: 0x414b59,
    selection: 0x1b3659,
    hover: 0x1e2530,
    text: 0xe6edf3,
    muted: 0x8b949e,
    subtle_text: 0x6e7681,
    on_accent: 0x08192e,
    on_danger: 0x260807,
    accent: 0x58a6ff,
    accent_hover: 0x79b8ff,
    accent_active: 0x3d91f2,
    secondary: 0x19202a,
    secondary_foreground: 0xc9d1d9,
    success: 0x2ea043,
    success_bright: 0x3fb950,
    warning: 0xd29922,
    danger: 0xf85149,
    danger_hover: 0xff6a63,
    danger_active: 0xda3633,
});

const GITHUB_LIGHT_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Light,
    console_bg: 0xf3f5f8,
    panel: 0xeef1f4,
    background: 0xf6f8fa,
    surface: 0xffffff,
    elevated: 0xffffff,
    input_bg: 0xffffff,
    input_focus_bg: 0xffffff,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0xe1e6eb,
    border: 0xd0d7de,
    border_strong: 0xbac3cc,
    selection: 0xddf4ff,
    hover: 0xe8edf2,
    text: 0x1f2328,
    muted: 0x59636e,
    subtle_text: 0x79828e,
    on_accent: 0xffffff,
    on_danger: 0xffffff,
    accent: 0x0969da,
    accent_hover: 0x0550ae,
    accent_active: 0x033d8b,
    secondary: 0xe8edf2,
    secondary_foreground: 0x0550ae,
    success: 0x1a7f37,
    success_bright: 0x1a7f37,
    warning: 0x9a6700,
    danger: 0xcf222e,
    danger_hover: 0xa40e26,
    danger_active: 0x82071e,
});

const ONE_DARK_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Dark,
    console_bg: 0x181b20,
    panel: 0x1d2026,
    background: 0x21252b,
    surface: 0x282c34,
    elevated: 0x313640,
    input_bg: 0x1b1e24,
    input_focus_bg: 0x23272f,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0x2d323c,
    border: 0x3b414d,
    border_strong: 0x4b5261,
    selection: 0x273a59,
    hover: 0x313640,
    text: 0xd7dae0,
    muted: 0x9198a6,
    subtle_text: 0x6b727f,
    on_accent: 0x091c2b,
    on_danger: 0x240c0e,
    accent: 0x61afef,
    accent_hover: 0x78bcf2,
    accent_active: 0x4a9ee3,
    secondary: 0x2a2f38,
    secondary_foreground: 0xc8ccd4,
    success: 0x689d6a,
    success_bright: 0x8ec07c,
    warning: 0xe0a96d,
    danger: 0xe06c75,
    danger_hover: 0xe8838b,
    danger_active: 0xc9555e,
});

const NORD_PALETTE: ThemePalette = ThemePalette::from_hex_spec(HexPaletteSpec {
    mode: ThemeMode::Dark,
    console_bg: 0x1f242d,
    panel: 0x242933,
    background: 0x292f3a,
    surface: 0x303744,
    elevated: 0x3b4353,
    input_bg: 0x222730,
    input_focus_bg: 0x2b313d,
    hero_bg: None,
    hero_border: None,
    border_subtle: 0x363e4d,
    border: 0x454f62,
    border_strong: 0x546078,
    selection: 0x354a66,
    hover: 0x3b4353,
    text: 0xeceff4,
    muted: 0xa5b1c2,
    subtle_text: 0x7e8ba3,
    on_accent: 0x0e2026,
    on_danger: 0x240c0f,
    accent: 0x88c0d0,
    accent_hover: 0x9accd9,
    accent_active: 0x71b0c2,
    secondary: 0x323947,
    secondary_foreground: 0xd8dee9,
    success: 0x78a16b,
    success_bright: 0xa3be8c,
    warning: 0xebcb8b,
    danger: 0xd06f79,
    danger_hover: 0xdc858e,
    danger_active: 0xba5963,
});

impl ThemeDescriptor for PreenTheme {
    fn id(self) -> &'static str {
        self.as_str()
    }

    fn name(self) -> &'static str {
        self.name_localized(UiLocale::ZhCn)
    }

    fn subtitle(self) -> &'static str {
        self.subtitle_localized(UiLocale::ZhCn)
    }

    fn palette(self) -> ThemePalette {
        match self {
            Self::PreenDark => PREEN_AMETHYST_DARK,
            Self::PreenLight => PREEN_AMETHYST_LIGHT,
            Self::IdeaDarcula => IDEA_DARCULA_PALETTE,
            Self::IdeaLight => IDEA_LIGHT_PALETTE,
            Self::VscodeDark => VSCODE_DARK_PALETTE,
            Self::VscodeLight => VSCODE_LIGHT_PALETTE,
            Self::GithubDark => GITHUB_DARK_PALETTE,
            Self::GithubLight => GITHUB_LIGHT_PALETTE,
            Self::OneDark => ONE_DARK_PALETTE,
            Self::Nord => NORD_PALETTE,
        }
    }

    fn toggled_mode_pair(self) -> Self {
        match self {
            Self::PreenDark => Self::PreenLight,
            Self::PreenLight => Self::PreenDark,
            Self::IdeaDarcula => Self::IdeaLight,
            Self::IdeaLight => Self::IdeaDarcula,
            Self::VscodeDark => Self::VscodeLight,
            Self::VscodeLight => Self::VscodeDark,
            Self::GithubDark => Self::GithubLight,
            Self::GithubLight => Self::GithubDark,
            Self::OneDark | Self::Nord => Self::PreenLight,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preen_amethyst_and_ide_palettes_pass_monotonic_and_wcag_gates() {
        for theme in PreenTheme::ALL {
            let p = theme.palette();
            perch_ui::validate_palette(&p)
                .unwrap_or_else(|err| panic!("{} failed palette gate: {err}", theme.id()));
            let frosted = p.frosted_backdrop();
            assert!(frosted.panel.a < 1.0 && frosted.background.a < 1.0);
            assert_eq!(frosted.text.a, 1.0);
            assert_eq!(PreenTheme::from_id(theme.as_str()), Some(theme));
        }
        assert_eq!(
            PreenTheme::PreenDark.toggled_mode_pair(),
            PreenTheme::PreenLight
        );
        assert_eq!(
            PreenTheme::PreenLight.toggled_mode_pair(),
            PreenTheme::PreenDark
        );
    }

    #[test]
    fn theme_and_filter_labels_are_bilingual_and_non_empty() {
        for filter in ThemeFilter::ALL {
            let zh = filter.label_localized(UiLocale::ZhCn);
            let en = filter.label_localized(UiLocale::EnUs);
            assert!(!zh.trim().is_empty());
            assert!(!en.trim().is_empty());
            assert_ne!(
                zh, en,
                "ThemeFilter::{filter:?} must differ between ZH and EN"
            );
        }
        for theme in PreenTheme::ALL {
            for loc in UiLocale::ALL {
                assert!(!theme.name_localized(loc).trim().is_empty());
                assert!(!theme.subtitle_localized(loc).trim().is_empty());
            }
            assert_ne!(
                theme.subtitle_localized(UiLocale::ZhCn),
                theme.subtitle_localized(UiLocale::EnUs),
                "Theme {theme:?} subtitle must localize between ZH and EN"
            );
        }
        assert_ne!(
            PreenTheme::PreenDark.name_localized(UiLocale::ZhCn),
            PreenTheme::PreenDark.name_localized(UiLocale::EnUs)
        );
        assert_ne!(
            PreenTheme::PreenLight.name_localized(UiLocale::ZhCn),
            PreenTheme::PreenLight.name_localized(UiLocale::EnUs)
        );
    }
}
