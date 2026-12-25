//! Warna, huruf, dan ukuran. Alasan tiap pilihan ada di DESIGN.md.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Margin,
    Stroke, TextStyle, Theme, ThemePreference,
};

/// Tinggi minimum kontrol, cukup besar untuk disentuh di PC genggam.
pub const TOUCH: f32 = 44.0;
pub const FIELD_MARGIN: Margin = Margin::symmetric(12, 8);

pub struct Palette {
    pub bg: Color32,
    pub field: Color32,
    pub text: Color32,
    pub muted: Color32,
    /// Tepi kontrol dan garis koneksi yang belum tersambung.
    pub border: Color32,
    pub separator: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_press: Color32,
    pub on_accent: Color32,
    pub selection: Color32,
    pub error: Color32,
}

pub const DARK: Palette = Palette {
    bg: Color32::from_rgb(0x1E, 0x1C, 0x1A),
    field: Color32::from_rgb(0x2B, 0x28, 0x25),
    text: Color32::from_rgb(0xED, 0xE9, 0xE3),
    muted: Color32::from_rgb(0xB5, 0xAE, 0xA4),
    border: Color32::from_rgb(0x8C, 0x83, 0x78),
    separator: Color32::from_rgb(0x3A, 0x36, 0x32),
    accent: Color32::from_rgb(0xE0, 0x8E, 0x4F),
    accent_hover: Color32::from_rgb(0xED, 0xA2, 0x69),
    accent_press: Color32::from_rgb(0xC9, 0x78, 0x3A),
    on_accent: Color32::from_rgb(0x1E, 0x12, 0x07),
    selection: Color32::from_rgb(0x6B, 0x3F, 0x1E),
    error: Color32::from_rgb(0xFF, 0x9A, 0x8A),
};

pub const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(0xF7, 0xF5, 0xF2),
    field: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    text: Color32::from_rgb(0x21, 0x1D, 0x19),
    muted: Color32::from_rgb(0x5E, 0x57, 0x4F),
    border: Color32::from_rgb(0x85, 0x7C, 0x72),
    separator: Color32::from_rgb(0xDD, 0xD8, 0xD1),
    accent: Color32::from_rgb(0x9C, 0x4A, 0x12),
    accent_hover: Color32::from_rgb(0x82, 0x39, 0x0A),
    accent_press: Color32::from_rgb(0x6B, 0x2E, 0x06),
    on_accent: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    selection: Color32::from_rgb(0xF0, 0xD2, 0xBC),
    error: Color32::from_rgb(0xB3, 0x26, 0x1E),
};

pub fn palette(ui: &egui::Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(ThemePreference::System);
    for (theme, p) in [(Theme::Dark, &DARK), (Theme::Light, &LIGHT)] {
        ctx.style_mut_of(theme, |s| style(s, p));
    }
}

/// Segoe UI dari Windows, dengan huruf bawaan egui sebagai cadangan.
fn fonts() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let fallback = defs.families[&FontFamily::Proportional].clone();
    let dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()) + r"\Fonts\";
    for (family, file) in [(FontFamily::Proportional, "segoeui.ttf"), (semibold(), "seguisb.ttf")] {
        let mut names = fallback.clone();
        if let Ok(data) = std::fs::read(dir.clone() + file) {
            defs.font_data.insert(file.into(), Arc::new(FontData::from_owned(data)));
            names.insert(0, file.into());
        }
        defs.families.insert(family, names);
    }
    defs
}

fn style(s: &mut egui::Style, p: &Palette) {
    s.text_styles = [
        (TextStyle::Heading, FontId::new(22.0, semibold())),
        (TextStyle::Body, FontId::proportional(15.0)),
        (TextStyle::Button, FontId::proportional(15.0)),
        (TextStyle::Small, FontId::proportional(13.0)),
        (TextStyle::Monospace, FontId::monospace(14.0)),
    ]
    .into();
    s.spacing.item_spacing = egui::vec2(8.0, 6.0);
    s.spacing.button_padding = egui::vec2(16.0, 8.0);
    s.spacing.interact_size.y = TOUCH;

    let v = &mut s.visuals;
    v.panel_fill = p.bg;
    v.window_fill = p.bg;
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v.extreme_bg_color = p.field;
    v.error_fg_color = p.error;
    v.indent_has_left_vline = false;
    v.interact_cursor = Some(CursorIcon::PointingHand);
    v.selection.bg_fill = p.selection;
    // egui memakai garis ini sebagai penanda fokus kolom teks.
    v.selection.stroke = Stroke::new(2.0_f32, p.text);

    let w = &mut v.widgets;
    w.noninteractive.fg_stroke.color = p.text;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.separator);
    for state in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.bg_fill = p.field;
        state.weak_bg_fill = p.field;
        state.fg_stroke.color = p.text;
        state.corner_radius = CornerRadius::same(4);
        state.expansion = 0.0;
    }
    w.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    w.hovered.bg_stroke = Stroke::new(1.0_f32, p.text);
    w.hovered.weak_bg_fill = p.separator;
    w.open.bg_stroke = Stroke::new(1.0_f32, p.text);
    // egui memakai `active` untuk kontrol yang ditekan dan yang sedang fokus.
    w.active.bg_stroke = Stroke::new(2.0_f32, p.text);
}

/// Ubah gaya tombol di `ui` ini menjadi tombol utama.
pub fn accent_buttons(ui: &mut egui::Ui) {
    let p = palette(ui);
    let w = &mut ui.visuals_mut().widgets;
    for (state, fill) in [
        (&mut w.inactive, p.accent),
        (&mut w.hovered, p.accent_hover),
        (&mut w.active, p.accent_press),
    ] {
        state.weak_bg_fill = fill;
        state.fg_stroke.color = p.on_accent;
    }
    w.inactive.bg_stroke = Stroke::NONE;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rasio kontras WCAG 2.x.
    fn contrast(a: Color32, b: Color32) -> f64 {
        let lum = |c: Color32| {
            let lin = |v: u8| {
                let v = v as f64 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        };
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn both_themes_meet_wcag_aa() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
        for (name, p) in [("gelap", &DARK), ("terang", &LIGHT)] {
            let text = [
                ("teks", p.text, p.bg),
                ("teks di kontrol", p.text, p.field),
                ("teks saat hover", p.text, p.separator),
                ("teks terpilih", p.text, p.selection),
                ("teks redup", p.muted, p.bg),
                ("teks redup di kontrol", p.muted, p.field),
                ("kesalahan", p.error, p.bg),
                ("tombol utama", p.on_accent, p.accent),
                ("tombol utama hover", p.on_accent, p.accent_hover),
                ("tombol utama ditekan", p.on_accent, p.accent_press),
            ];
            for (what, fg, bg) in text {
                let r = contrast(fg, bg);
                println!("{name} {what}: {r:.2}");
                assert!(r >= 4.5, "{name} {what}: {r:.2}");
            }
            let shapes = [
                ("tepi kontrol", p.border, p.bg),
                ("tepi progres", p.border, p.field),
                ("garis koneksi", p.accent, p.bg),
                ("isi progres", p.accent, p.field),
                ("penanda fokus", p.text, p.bg),
            ];
            for (what, fg, bg) in shapes {
                let r = contrast(fg, bg);
                println!("{name} {what}: {r:.2}");
                assert!(r >= 3.0, "{name} {what}: {r:.2}");
            }
        }
    }
}
