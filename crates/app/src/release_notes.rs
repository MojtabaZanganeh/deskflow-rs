//! Read-only release notes for egui's unshaped, left-to-right text renderer.
//! Keep the API text in logical Unicode order. Shape only this display widget.
use std::ops::Range;
use std::sync::Arc;

use egui::{FontId, Id, Sense, Ui, Vec2};
use unicode_bidi::{BidiInfo, ParagraphInfo};
use unicode_segmentation::UnicodeSegmentation;

use crate::theme::Palette;

const FONT_SIZE: f32 = 13.0;

#[derive(Clone)]
struct NoteRow {
    text: String,
    rtl: bool,
}

#[derive(Clone)]
struct CachedNotes {
    key: Id,
    rows: Arc<Vec<NoteRow>>,
}

fn display_paragraph(line: &str) -> String {
    let line = line.trim();
    if let Some(heading) = line.trim_start_matches('#').strip_prefix(' ') {
        return heading.to_string();
    }
    if let Some(item) = line.strip_prefix("- ") {
        return format!("• {}", item);
    }
    line.to_string()
}

fn shape(text: &str) -> String {
    let mut reshaper = arabic_reshaper::ArabicReshaper::new();
    reshaper.configuration.insert("delete_harakat", false);
    reshaper.reshape(text)
}

fn visual_line(bidi: &BidiInfo<'_>, para: &ParagraphInfo, range: Range<usize>) -> String {
    let (levels, runs) = bidi.visual_runs(para, range);
    let mut visual = String::new();
    for run in runs {
        let text = &bidi.text[run.clone()];
        if levels[run.start].is_rtl() {
            // UAX #9 L3 keeps combining marks with their base. L4 mirrors
            // punctuation in RTL runs without reversing English/version runs.
            for cluster in text.graphemes(true).rev() {
                visual.extend(cluster.chars().map(|c| {
                    unicode_bidi_mirroring::get_mirrored(c).unwrap_or(c)
                }));
            }
        } else {
            visual.push_str(text);
        }
    }
    visual
}

fn layout_rows(ui: &Ui, notes: &str, width: f32) -> Vec<NoteRow> {
    let mut rows = Vec::new();
    for line in notes.lines() {
        let text = shape(&display_paragraph(line));
        let bidi = BidiInfo::new(&text, None);
        if text.is_empty() {
            rows.push(NoteRow { text, rtl: false });
            continue;
        }
        // Wrap in logical order before applying bidi to each visual line.
        // Reordering an entire paragraph first reverses wrapped line order.
        let logical = ui.painter().layout(
            text.clone(), FontId::proportional(FONT_SIZE), Palette::TEXT_SECONDARY, width,
        );
        let mut start = 0;
        for row in &logical.rows {
            let end = start + row.text().len();
            if let Some(para) = bidi.paragraphs.iter().find(|p| p.range.contains(&start)) {
                rows.push(NoteRow {
                    text: visual_line(&bidi, para, start..end),
                    rtl: para.level.is_rtl(),
                });
            }
            start = end + usize::from(row.ends_with_newline);
        }
    }
    rows
}

pub fn show(ui: &mut Ui, notes: &str) {
    let width = ui.available_width().max(1.0);
    let key = Id::new((notes, width.to_bits(), ui.ctx().pixels_per_point().to_bits()));
    let id = ui.id().with("release-notes-layout");
    let cached = ui.data_mut(|data| data.get_temp::<CachedNotes>(id));
    let rows = if let Some(cached) = cached.filter(|c| c.key == key) {
        cached.rows
    } else {
        let rows = Arc::new(layout_rows(ui, notes, width));
        ui.data_mut(|data| data.insert_temp(id, CachedNotes { key, rows: rows.clone() }));
        rows
    };
    // Cache the wrapped strings, not galleys, whose font atlas can change.
    // egui caches the final glyph layout. Shaping never runs on every frame.
    for row in rows.iter() {
        if row.text.is_empty() {
            ui.add_space(5.0);
            continue;
        }
        let galley = ui.painter().layout_no_wrap(
            row.text.clone(), FontId::proportional(FONT_SIZE), Palette::TEXT_SECONDARY,
        );
        let (rect, _) = ui.allocate_exact_size(
            Vec2::new(width, galley.size().y + 3.0), Sense::hover(),
        );
        let x = if row.rtl { rect.right() - galley.size().x } else { rect.left() };
        ui.painter().galley(egui::pos2(x, rect.top()), galley, Palette::TEXT_SECONDARY);
    }
}

#[cfg(windows)]
pub fn run_visual_check() -> eframe::Result<()> {
    assert_eq!(std::env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    struct Preview;
    impl eframe::App for Preview {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("Software Updates");
                ui.label("Persian release notes / v0.3.29");
                ui.add_space(12.0);
                crate::theme::card(ui, |ui| show(ui, PREVIEW_NOTES));
            });
        }
    }
    eframe::run_native(
        "Deskflow RS Persian update notes check",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([510.0, 520.0]),
            ..Default::default()
        },
        Box::new(|cc| {
            crate::theme::apply_theme(&cc.egui_ctx);
            Ok(Box::new(Preview))
        }),
    )
}

#[cfg(any(windows, test))]
const PREVIEW_NOTES: &str = "## رفع مشکل نمایش متن فارسی در به‌روزرسانی\n\n- متن فارسی، نیم‌فاصله و نسخهٔ ۰٫۳٫۲۹ سالم نمایش داده می‌شوند. این جمله برای بررسی چندخطی‌شدن متن در پنجرهٔ کوچک ادامه دارد.\n- کپی از Excel (نسخهٔ جدید) و HTML در کنار فارسی خوانا هستند.\n- Unicode (v0.3.29) / فارسی / café / 🖱\nEnglish release notes remain left-to-right.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_english_versions_and_combining_marks() {
        let shaped = shape("نسخهٔ جدید (v0.3.29) و Excel");
        let bidi = BidiInfo::new(&shaped, None);
        let visual = visual_line(&bidi, &bidi.paragraphs[0], 0..shaped.len());
        assert!(visual.contains("(v0.3.29)"), "{}", visual);
        assert!(visual.contains("Excel"));
        assert!(visual.contains('\u{0654}'));
        assert!(!visual.contains('?'));
        let shaped = shape("(سلام)");
        let bidi = BidiInfo::new(&shaped, None);
        let visual = visual_line(&bidi, &bidi.paragraphs[0], 0..shaped.len());
        assert!(visual.starts_with('(') && visual.ends_with(')'));
    }

    #[test]
    fn renders_persian_and_wraps_without_reversing_paragraphs() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx);
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let rows = layout_rows(ui, PREVIEW_NOTES, 230.0);
                assert!(rows.len() > PREVIEW_NOTES.lines().count());
                assert!(rows.first().unwrap().rtl);
                assert!(!rows.last().unwrap().rtl);
                assert!(rows.iter().any(|row| row.text.contains("Excel")));
                let english_wrapped = layout_rows(ui, "English release notes remain left-to-right.", 120.0);
                let combined = english_wrapped.iter().map(|r| r.text.as_str()).collect::<String>();
                assert_eq!(combined, "English release notes remain left-to-right.");
                let english = layout_rows(ui, "English (v0.3.29) / Excel", 800.0);
                assert_eq!(english[0].text, "English (v0.3.29) / Excel");
                assert!(!english[0].rtl);
                #[cfg(windows)]
                ui.fonts(|fonts| {
                    let font = FontId::proportional(FONT_SIZE);
                    for c in shape("سلام فارسی پ چ ژ گ ی ک نیم‌فاصله").chars() {
                        if c.is_whitespace() || c == '\u{200c}' { continue; }
                        assert!(fonts.has_glyph(&font, c), "missing Persian glyph {c:?}");
                    }
                });
                show(ui, PREVIEW_NOTES);
                let first = ui.data_mut(|d| d.get_temp::<CachedNotes>(ui.id().with("release-notes-layout"))).unwrap();
                show(ui, PREVIEW_NOTES);
                let second = ui.data_mut(|d| d.get_temp::<CachedNotes>(ui.id().with("release-notes-layout"))).unwrap();
                assert!(Arc::ptr_eq(&first.rows, &second.rows));
            });
        });
    }
}
