//! Embedded Preen brand assets bridged onto `perch-ui`'s unified `PerchAssets` SVG catalog.

use perch_ui::PerchAssets;

pub const APP_ICON_PATH: &str = "icon.png";
pub const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");

/// Builds a `PerchAssets` source containing all shared `perch-ui` vector icons plus Preen's embedded `icon.png`.
pub fn preen_assets() -> PerchAssets {
    PerchAssets::new().with_extra_asset(APP_ICON_PATH, APP_ICON_PNG)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AssetSource;

    #[test]
    fn preen_assets_serve_embedded_app_icon() {
        let assets = preen_assets();
        let bytes = assets.load(APP_ICON_PATH).unwrap().unwrap();
        assert_eq!(bytes.as_ref(), APP_ICON_PNG);
    }
}
