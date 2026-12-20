//! All egui viewports share these fonts, including cards, player captions
//! and comments. Epaint does not ask Windows for missing glyphs.
use egui::{FontData, FontDefinitions, FontFamily};
use std::{fs, path::PathBuf};

pub(super) fn definitions() -> FontDefinitions {
    let dir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts");
    let mut defs = FontDefinitions::default();
    let sources: &[(&str, &[&str])] = &[
        ("yahei", &["msyh.ttc", "msyh.ttf", "NotoSansSC-VF.ttf"]),
        ("emoji", &["seguiemj.ttf"]),
        ("symbols", &["seguisym.ttf"]),
        ("math", &["cambria.ttc"]),
        ("khmer", &["LeelawUI.ttf", "khmerui.ttf"]),
        (
            "indic",
            &["Nirmala.ttc", "Nirmala.ttf", "SansSerifCollection.ttf"],
        ),
    ];
    for &(name, files) in sources {
        let Some(data) = files.iter().find_map(|file| fs::read(dir.join(file)).ok()) else {
            continue;
        };
        defs.font_data
            .insert(name.into(), FontData::from_owned(data).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let fonts = defs.families.entry(family).or_default();
            if name == "yahei" {
                fonts.insert(0, name.into());
            } else {
                fonts.push(name.into());
            }
        }
    }
    defs
}

#[cfg(test)]
mod tests {
    use egui::{Color32, Context, FontId, RawInput, ViewportId, ViewportInfo};

    #[test]
    fn mixed_script_caption_and_comment_have_real_glyphs() {
        let text = "公园的雨后清晨៸៸᳐⦁⩊⦁៸៸᳐ ੭ﾞ #小水滴 #清晨散步 #cos";
        let ctx = Context::default();
        ctx.set_fonts(super::definitions());
        let verify = |ctx: &Context| {
            ctx.fonts(|fonts| {
                for id in [
                    FontId::proportional(14.5),
                    FontId::proportional(16.),
                    FontId::monospace(15.),
                ] {
                    let galley = fonts.layout_no_wrap(text.to_owned(), id.clone(), Color32::WHITE);
                    assert_eq!(galley.text(), text);
                    for glyph in galley.rows.iter().flat_map(|row| &row.glyphs) {
                        let c = glyph.chr;
                        if c.is_whitespace() {
                            continue;
                        }
                        assert!(
                            fonts.has_glyph(&id, c),
                            "replacement for U+{:04X} in {id:?}",
                            c as u32
                        );
                        assert!(
                            !glyph.uv_rect.is_nothing(),
                            "empty outline for U+{:04X}",
                            c as u32
                        );
                        if c == '\u{1CD0}' {
                            assert_eq!(
                                glyph.advance_width, 0.,
                                "combining mark must overlay its base"
                            );
                        }
                    }
                }
            });
        };
        let _ = ctx.run(RawInput::default(), verify);
        let mut child = RawInput {
            viewport_id: ViewportId::from_hash_of("douyin-player"),
            ..Default::default()
        };
        child.viewports.insert(
            child.viewport_id,
            ViewportInfo {
                parent: Some(ViewportId::ROOT),
                native_pixels_per_point: Some(1.5),
                ..Default::default()
            },
        );
        let _ = ctx.run(child, verify);
    }
}
