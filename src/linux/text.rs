//! Text drawing with the desktop's sans-serif font (tiny-skia only does shapes).

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use ab_glyph::{Font, FontArc, FontVec, PxScale, ScaleFont, point};
use tiny_skia::Pixmap;

use crate::ui::R;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A face and its size in pixels per em.
#[derive(Clone, Copy, Debug)]
pub struct Face {
    pub bold: bool,
    pub px: f32,
}

struct Fonts {
    regular: FontArc,
    bold: FontArc,
}

fn fonts() -> Option<&'static Fonts> {
    static FONTS: OnceLock<Option<Fonts>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let Some(regular) = find("sans-serif", "NotoSans-Regular.ttf") else {
                crate::win::log("no usable font found; the dashboard will have no text");
                return None;
            };
            let bold = find("sans-serif:bold", "NotoSans-Bold.ttf").unwrap_or_else(|| regular.clone());
            Some(Fonts { regular, bold })
        })
        .as_ref()
}

/// The font fontconfig picks for `pattern`, else Noto Sans from the usual places.
fn find(pattern: &str, noto: &str) -> Option<FontArc> {
    let matched = Command::new("fc-match").args(["-f", "%{file}\n%{index}", pattern]).output().ok().and_then(|o| {
        let s = String::from_utf8(o.stdout).ok()?;
        let (file, index) = s.split_once('\n')?;
        Some((PathBuf::from(file), index.trim().parse().unwrap_or(0)))
    });
    let fallbacks = ["/usr/share/fonts/noto", "/usr/share/fonts/truetype/noto"].map(|d| (PathBuf::from(d).join(noto), 0));
    matched.into_iter().chain(fallbacks).find_map(|(path, index)| {
        let data = std::fs::read(path).ok()?;
        FontVec::try_from_vec_and_index(data, index).ok().map(FontArc::new)
    })
}

fn font(face: Face) -> Option<&'static FontArc> {
    fonts().map(|f| if face.bold { &f.bold } else { &f.regular })
}

/// ab_glyph scales by line height; convert from pixels per em.
fn scale(f: &FontArc, px: f32) -> PxScale {
    PxScale::from(px * f.height_unscaled() / f.units_per_em().unwrap_or(1000.0))
}

pub fn measure(face: Face, s: &str) -> f32 {
    let Some(f) = font(face) else { return 0.0 };
    let f = f.as_scaled(scale(f, face.px));
    s.chars().map(|c| f.h_advance(f.glyph_id(c))).sum()
}

/// `s`, cut with an ellipsis if it's wider than `width`.
fn fit(face: Face, s: &str, width: f32) -> String {
    let Some(f) = font(face) else { return String::new() };
    let f = f.as_scaled(scale(f, face.px));
    let dots = f.h_advance(f.glyph_id('…'));
    let (mut w, mut keep) = (0.0, 0);
    for (i, c) in s.char_indices() {
        w += f.h_advance(f.glyph_id(c));
        if w > width + 0.5 {
            return format!("{}…", s[..keep].trim_end());
        }
        if w + dots <= width {
            keep = i + c.len_utf8();
        }
    }
    s.to_string()
}

/// One line of text, vertically centred in `r`. Nothing is drawn outside `clip` (default `r`).
pub fn draw(px: &mut Pixmap, face: Face, color: [u8; 4], s: &str, r: R, align: Align, clip: Option<R>) {
    let Some(f) = font(face) else { return };
    if r.w <= 0 || r.h <= 0 || s.is_empty() {
        return;
    }
    let s = fit(face, s, r.w as f32);
    let sc = f.as_scaled(scale(f, face.px));
    let x = match align {
        Align::Left => r.x as f32,
        Align::Center => r.x as f32 + (r.w as f32 - measure(face, &s)) / 2.0,
        Align::Right => (r.x + r.w) as f32 - measure(face, &s),
    };
    let base = (r.y as f32 + (r.h as f32 - (sc.ascent() - sc.descent())) / 2.0 + sc.ascent()).round();
    let clip = clip.unwrap_or(r);
    let (w, h) = (px.width() as i32, px.height() as i32);
    let data = px.data_mut();
    glyphs(f, sc.scale(), &s, x, base, |x, y, a| {
        if !clip.contains(x, y) || x < 0 || y < 0 || x >= w || y >= h {
            return;
        }
        let i = ((y * w + x) * 4) as usize;
        let a = (a.clamp(0.0, 1.0) * color[3] as f32) as u32;
        for (d, c) in data[i..i + 4].iter_mut().zip([color[0], color[1], color[2], 255]) {
            *d = ((c as u32 * a + *d as u32 * (255 - a)) / 255) as u8; // source over, premultiplied
        }
    });
}

fn glyphs(f: &FontArc, scale: PxScale, s: &str, x: f32, base: f32, mut put: impl FnMut(i32, i32, f32)) {
    let sc = f.as_scaled(scale);
    let mut x = x;
    for c in s.chars() {
        let id = f.glyph_id(c);
        if let Some(o) = f.outline_glyph(id.with_scale_and_position(scale, point(x, base))) {
            let b = o.px_bounds();
            o.draw(|gx, gy, a| put(b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, a));
        }
        x += sc.h_advance(id);
    }
}

/// Coverage mask (size x size) of `text` in bold, roughly centred (see icon.rs).
pub fn glyph_mask(text: &str, size: usize, font_px: f32) -> Vec<u8> {
    let mut mask = vec![0u8; size * size];
    let face = Face { bold: true, px: font_px };
    if let Some(f) = font(face) {
        let x = (size as f32 - measure(face, text)) / 2.0;
        glyphs(f, scale(f, font_px), text, x, size as f32 * 0.8, |x, y, a| {
            if (0..size as i32).contains(&x) && (0..size as i32).contains(&y) {
                let m = &mut mask[y as usize * size + x as usize];
                *m = (*m).max((a.clamp(0.0, 1.0) * 255.0) as u8);
            }
        });
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_gets_an_ellipsis_and_stays_in_its_box() {
        let face = Face { bold: false, px: 13.0 };
        if font(face).is_none() {
            return; // no fonts on this machine
        }
        let s = "the quick brown fox jumps over the lazy dog";
        assert_eq!(fit(face, s, 10_000.0), s);
        let cut = fit(face, s, 100.0);
        assert!(cut.ends_with('…') && measure(face, &cut) <= 100.0, "{cut}");
        let mut px = Pixmap::new(200, 40).unwrap();
        let r = R { x: 20, y: 5, w: 100, h: 20 };
        draw(&mut px, face, [255; 4], s, r, Align::Left, None);
        let inked: Vec<_> = (0..200 * 40).filter(|&i| px.pixels()[i].alpha() > 0).map(|i| (i as i32 % 200, i as i32 / 200)).collect();
        assert!(!inked.is_empty() && inked.iter().all(|&(x, y)| r.contains(x, y)));
    }
}
