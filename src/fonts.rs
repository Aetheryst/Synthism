use std::sync::OnceLock;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

static HEADING: OnceLock<FontFamily> = OnceLock::new();

/// The family headings should use: the system semibold face when one was
/// found, otherwise whatever egui ships with.
pub fn heading_family() -> FontFamily {
    HEADING
        .get()
        .cloned()
        .unwrap_or(FontFamily::Proportional)
}

/// Prefers the platform's UI font so text matches native rendering. Falls back
/// to egui's bundled fonts when nothing is found (non-Windows, stripped images).
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let regular = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf").ok();
    let semibold = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf").ok();
    let japanese = [
        r"C:\Windows\Fonts\NotoSansJP-VF.ttf",
        r"C:\Windows\Fonts\NotoSansJP-Regular.ttf",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\YuGothR.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ]
    .iter()
    .find_map(|path| std::fs::read(path).ok());

    if let Some(bytes) = regular {
        fonts
            .font_data
            .insert("system".to_owned(), FontData::from_owned(bytes));
        if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
            family.insert(0, "system".to_owned());
        }

        if let Some(bytes) = semibold {
            fonts
                .font_data
                .insert("system-strong".to_owned(), FontData::from_owned(bytes));
            fonts.families.insert(
                FontFamily::Name("Strong".into()),
                vec!["system-strong".to_owned(), "system".to_owned()],
            );
            let _ = HEADING.set(FontFamily::Name("Strong".into()));
        }
    }

    if let Some(bytes) = japanese {
        fonts
            .font_data
            .insert("japanese".to_owned(), FontData::from_owned(bytes));
        if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
            family.push("japanese".to_owned());
        }
        if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
            family.push("japanese".to_owned());
        }
        if let Some(family) = fonts.families.get_mut(&FontFamily::Name("Strong".into())) {
            family.push("japanese".to_owned());
        }
    }

    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::install;
    use eframe::egui::{Context, FontId, RawInput};

    #[test]
    fn installed_japanese_font_covers_japanese_text() {
        let paths = [
            r"C:\Windows\Fonts\NotoSansJP-VF.ttf",
            r"C:\Windows\Fonts\NotoSansJP-Regular.ttf",
            r"C:\Windows\Fonts\meiryo.ttc",
            r"C:\Windows\Fonts\YuGothR.ttc",
            r"C:\Windows\Fonts\msgothic.ttc",
        ];
        if !paths.iter().any(|path| std::path::Path::new(path).exists()) {
            return;
        }

        let ctx = Context::default();
        install(&ctx);
        let _ = ctx.run(RawInput::default(), |_| {});
        let font_id = FontId::proportional(14.0);
        assert!(ctx.fonts(|fonts| fonts.has_glyphs(&font_id, "日本語の曲")));
    }
}
