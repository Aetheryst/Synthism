use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Color32, FontFamily, FontId, Rounding, Stroke, TextStyle, Visuals,
};
use serde::{Deserialize, Serialize};

/// Everything the UI's look is derived from. Stored as a small JSON file so
/// edits survive restarts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    /// Bumped when the shipped presets change enough that an old saved theme
    /// would fight the new layout (for example the Spotify-style redesign).
    #[serde(default = "old_version")]
    pub version: u32,
    pub name: String,
    pub bg: [u8; 4],
    pub panel: [u8; 4],
    pub surface: [u8; 4],
    pub surface_alt: [u8; 4],
    pub text: [u8; 4],
    pub muted: [u8; 4],
    pub accent: [u8; 4],
    pub accent_text: [u8; 4],
    pub border: [u8; 4],
    pub font_scale: f32,
    pub high_contrast: bool,
    pub bg_image: Option<PathBuf>,
}

const SCHEMA_VERSION: u32 = 2;

fn old_version() -> u32 {
    1
}

impl Default for Theme {
    fn default() -> Self {
        Self::spotify()
    }
}

impl Theme {
    pub fn presets() -> Vec<Theme> {
        vec![
            Self::spotify(),
            Self::obsidian(),
            Self::carbon(),
            Self::ember(),
            Self::violet(),
            Self::ice(),
            Self::liquid_glass(),
            Self::liquid_glass_dark(),
            Self::daylight(),
            Self::paper(),
            Self::snow(),
        ]
    }

    fn spotify() -> Self {
        Self {
            version: SCHEMA_VERSION,
            name: "Spotify".to_string(),
            bg: rgba([18, 18, 18]),
            panel: rgba([0, 0, 0]),
            surface: rgba([24, 24, 24]),
            surface_alt: rgba([42, 42, 42]),
            text: rgba([255, 255, 255]),
            muted: rgba([179, 179, 179]),
            accent: rgba([30, 215, 96]),
            accent_text: rgba([0, 0, 0]),
            border: rgba([42, 42, 42]),
            font_scale: 1.0,
            high_contrast: false,
            bg_image: None,
        }
    }

    fn obsidian() -> Self {
        preset("Obsidian", [6, 7, 9], [18, 21, 27], [30, 223, 122])
    }

    fn carbon() -> Self {
        preset("Carbon", [3, 3, 4], [17, 17, 19], [255, 214, 10])
    }

    fn ember() -> Self {
        preset("Ember", [10, 7, 6], [25, 19, 16], [255, 107, 53])
    }

    fn violet() -> Self {
        preset("Violet", [8, 6, 14], [21, 17, 31], [177, 140, 255])
    }

    fn ice() -> Self {
        preset("Ice", [4, 8, 13], [15, 21, 29], [76, 201, 240])
    }

    fn liquid_glass() -> Self {
        // iOS 26 Light Liquid Glass: milky frosted chrome over vibrant sky/ocean fluid backdrop
        Self {
            version: SCHEMA_VERSION,
            name: "Liquid Glass".to_string(),
            bg: [228, 239, 250, 255],
            panel: [228, 239, 250, 210],
            surface: [255, 255, 255, 218],
            surface_alt: [242, 248, 255, 225],
            text: [15, 23, 42, 255],
            muted: [71, 85, 105, 255],
            accent: [0, 122, 255, 255],
            accent_text: [255, 255, 255, 255],
            border: [255, 255, 255, 190],
            font_scale: 1.0,
            high_contrast: false,
            bg_image: None,
        }
    }

    fn liquid_glass_dark() -> Self {
        // iOS 26 Dark Liquid Glass: dark frosted chrome with specular rims over luminous aurora
        Self {
            version: SCHEMA_VERSION,
            name: "Liquid Glass Dark".to_string(),
            bg: [12, 16, 30, 255],
            panel: [18, 24, 42, 205],
            surface: [32, 40, 66, 200],
            surface_alt: [52, 63, 98, 210],
            text: [246, 249, 255, 255],
            muted: [174, 189, 216, 255],
            accent: [96, 196, 255, 255],
            accent_text: [8, 16, 28, 255],
            border: [255, 255, 255, 72],
            font_scale: 1.0,
            high_contrast: false,
            bg_image: None,
        }
    }

    fn daylight() -> Self {
        light_preset(
            "Daylight",
            [247, 248, 251],
            [236, 239, 245],
            [255, 255, 255],
            [114, 72, 245],
        )
    }

    fn paper() -> Self {
        light_preset(
            "Paper",
            [250, 247, 242],
            [241, 236, 228],
            [255, 253, 250],
            [224, 90, 54],
        )
    }

    fn snow() -> Self {
        light_preset(
            "Snow",
            [242, 246, 252],
            [231, 238, 248],
            [255, 255, 255],
            [14, 132, 212],
        )
    }

    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let theme: Self = serde_json::from_str(&text).ok()?;
        if theme.version < SCHEMA_VERSION {
            // The old theme was tuned for the previous layout; start fresh so
            // the redesigned surfaces are visible. Presets are one click away.
            return None;
        }
        Some(theme)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    pub fn scale(&self, size: f32) -> f32 {
        size * self.font_scale.clamp(0.8, 1.4)
    }

    pub fn bg(&self) -> Color32 {
        color(self.bg)
    }

    pub fn panel(&self) -> Color32 {
        color(self.panel)
    }

    pub fn surface(&self) -> Color32 {
        color(self.surface)
    }

    pub fn surface_alt(&self) -> Color32 {
        color(self.surface_alt)
    }

    pub fn accent(&self) -> Color32 {
        color(self.accent)
    }

    pub fn accent_text_color(&self) -> Color32 {
        color(self.accent_text)
    }

    pub fn is_light(&self) -> bool {
        let [r, g, b, _] = self.bg;
        ((r as u32) * 299 + (g as u32) * 587 + (b as u32) * 114) / 1000 >= 128
    }

    pub fn is_liquid_glass(&self) -> bool {
        self.name == "Liquid Glass" || self.name == "Liquid Glass Dark"
    }

    pub fn text_color(&self) -> Color32 {
        if self.high_contrast {
            if self.is_light() {
                Color32::from_rgb(10, 12, 16)
            } else {
                Color32::from_rgb(255, 255, 255)
            }
        } else {
            color(self.text)
        }
    }

    pub fn muted_color(&self) -> Color32 {
        if self.high_contrast {
            if self.is_light() {
                Color32::from_rgb(65, 72, 86)
            } else {
                Color32::from_rgb(198, 207, 220)
            }
        } else {
            color(self.muted)
        }
    }

    pub fn border_color(&self) -> Color32 {
        if self.high_contrast {
            if self.is_light() {
                Color32::from_rgb(165, 174, 190)
            } else {
                Color32::from_rgb(66, 77, 94)
            }
        } else {
            color(self.border)
        }
    }

    pub fn apply(&self, ctx: &egui::Context) {
        let scale = self.font_scale.clamp(0.8, 1.4);
        let mut style = (*ctx.style()).clone();
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(26.0 * scale, crate::fonts::heading_family()),
        );
        style.text_styles.insert(
            TextStyle::Body,
            FontId::new(14.0 * scale, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(13.5 * scale, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(11.5 * scale, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.5 * scale, FontFamily::Monospace),
        );
        style.spacing.item_spacing = egui::vec2(9.0, 7.0);
        style.spacing.button_padding = egui::vec2(13.0, 7.0);
        style.spacing.slider_width = 130.0;
        style.visuals = self.visuals();
        // eframe re-applies the system theme on top of the active style, which
        // would turn widgets (windows, checkboxes, text edits) light again.
        // Pin both light and dark styles to the custom theme.
        ctx.set_theme(if self.is_light() {
            egui::Theme::Light
        } else {
            egui::Theme::Dark
        });
        ctx.all_styles_mut(|current| *current = style.clone());
    }

    fn visuals(&self) -> Visuals {
        let accent = self.accent();
        let mut visuals = if self.is_light() {
            Visuals::light()
        } else {
            Visuals::dark()
        };

        visuals.override_text_color = Some(self.text_color());
        visuals.panel_fill = self.panel();
        visuals.window_fill = self.surface();
        visuals.window_stroke = Stroke::new(1.0_f32, self.border_color());
        visuals.window_rounding = Rounding::same(14.0);
        visuals.extreme_bg_color = self.bg();
        visuals.faint_bg_color = self.surface();
        visuals.hyperlink_color = accent;
        visuals.selection.bg_fill = accent.linear_multiply(0.35);
        visuals.selection.stroke = Stroke::new(1.0_f32, accent);
        visuals.slider_trailing_fill = true;

        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = self.surface();
        widgets.noninteractive.weak_bg_fill = self.surface();
        widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.border_color());
        widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, self.text_color());
        widgets.noninteractive.rounding = Rounding::same(8.0);

        widgets.inactive.bg_fill = self.surface_alt();
        widgets.inactive.weak_bg_fill = self.surface_alt();
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.inactive.fg_stroke = Stroke::new(1.0_f32, self.text_color());
        widgets.inactive.rounding = Rounding::same(8.0);

        widgets.hovered.bg_fill = self.surface_alt();
        widgets.hovered.weak_bg_fill = self.surface_alt();
        widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.border_color());
        widgets.hovered.fg_stroke = Stroke::new(1.0_f32, accent);
        widgets.hovered.rounding = Rounding::same(8.0);

        widgets.active.bg_fill = self.surface_alt();
        widgets.active.weak_bg_fill = self.surface_alt();
        widgets.active.bg_stroke = Stroke::new(1.0_f32, accent);
        widgets.active.fg_stroke = Stroke::new(1.0_f32, self.text_color());
        widgets.active.rounding = Rounding::same(8.0);

        visuals
    }
}

fn light_preset(
    name: &str,
    bg: [u8; 3],
    panel: [u8; 3],
    surface: [u8; 3],
    accent: [u8; 3],
) -> Theme {
    Theme {
        version: SCHEMA_VERSION,
        name: name.to_string(),
        bg: rgba(bg),
        panel: rgba(panel),
        surface: rgba(surface),
        surface_alt: rgba(darken(surface, 12)),
        text: [18, 22, 28, 255],
        muted: [98, 106, 122, 255],
        accent: rgba(accent),
        accent_text: [255, 255, 255, 255],
        border: rgba(darken(surface, 26)),
        font_scale: 1.0,
        high_contrast: false,
        bg_image: None,
    }
}

fn darken(rgb: [u8; 3], amount: u8) -> [u8; 3] {
    [
        rgb[0].saturating_sub(amount),
        rgb[1].saturating_sub(amount),
        rgb[2].saturating_sub(amount),
    ]
}

fn preset(name: &str, bg: [u8; 3], surface: [u8; 3], accent: [u8; 3]) -> Theme {
    Theme {
        version: SCHEMA_VERSION,
        name: name.to_string(),
        bg: rgba(bg),
        panel: rgba(lighten(bg, 5)),
        surface: rgba(surface),
        surface_alt: rgba(lighten(surface, 9)),
        text: [242, 245, 250, 255],
        muted: [138, 148, 164, 255],
        accent: rgba(accent),
        accent_text: [5, 10, 7, 255],
        border: rgba(lighten(surface, 17)),
        font_scale: 1.0,
        high_contrast: false,
        bg_image: None,
    }
}

fn rgba(rgb: [u8; 3]) -> [u8; 4] {
    [rgb[0], rgb[1], rgb[2], 255]
}

fn lighten(rgb: [u8; 3], amount: u8) -> [u8; 3] {
    [
        rgb[0].saturating_add(amount),
        rgb[1].saturating_add(amount),
        rgb[2].saturating_add(amount),
    ]
}

fn color(value: [u8; 4]) -> Color32 {
    Color32::from_rgba_unmultiplied(value[0], value[1], value[2], value[3])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_round_trip_through_json() {
        for preset in Theme::presets() {
            let json = serde_json::to_string(&preset).unwrap();
            let restored: Theme = serde_json::from_str(&json).unwrap();
            assert_eq!(preset, restored);
        }
    }
}
