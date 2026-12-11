//! Text layers: a string laid out in a font, rasterized into a coverage texture that WE's `font`
//! shader tints.

use std::io;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};

use crate::pkg::invalid;
use crate::tex::{self, Image, Pixels};

/// WE's point sizes are pixels at 300 dpi.
const PIXELS_PER_POINT: f32 = 300. / 72.;
/// Texture pixels per layer unit, for crisp edges when the layer is scaled up a little.
const SUPERSAMPLE: f32 = 2.;
const MAX_SIDE: f32 = 4096.;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Align {
    /// Left, or top.
    Start,
    Centre,
    /// Right, or bottom.
    End,
}

impl Align {
    pub fn parse(s: &str) -> Self {
        match s {
            "left" | "top" => Self::Start,
            "right" | "bottom" => Self::End,
            _ => Self::Centre,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub pointsize: f32,
    /// Empty border around the text, in layer units, so effects have room to draw.
    pub padding: f32,
    /// The box the text sits in, in layer units; it grows to fit the text.
    pub size: [f32; 2],
    /// Horizontal, then vertical.
    pub align: [Align; 2],
    /// Wraps lines at spaces past this width, in layer units.
    pub max_width: Option<f32>,
    pub max_rows: Option<usize>,
}

pub struct Raster {
    /// Coverage in red, as WE's R8 font textures are.
    pub image: Image,
    /// The quad's size in layer units.
    pub size: [f32; 2],
    /// Where the quad's centre sits from the object's origin, y up: the origin is the corner (or
    /// edge) the text is aligned to, inside the padding.
    pub centre: [f32; 2],
}

pub fn font(bytes: Vec<u8>) -> io::Result<FontVec> {
    FontVec::try_from_vec(bytes).map_err(|_| invalid("font is broken"))
}

pub fn raster(font: &FontVec, text: &str, style: &Style) -> Raster {
    let side = style.size[0].max(style.size[1]);
    let ps = match side > 0. {
        true => SUPERSAMPLE.min(MAX_SIDE / side),
        false => SUPERSAMPLE,
    };
    // `PxScale` is the font's height (ascent to descent), not its em.
    let em = (style.pointsize * PIXELS_PER_POINT * ps).max(1.);
    let scale = PxScale::from(em * font.height_unscaled() / font.units_per_em().unwrap_or(1000.));
    let f = font.as_scaled(scale);
    let width = |line: &str| {
        let mut ids = line.chars().map(|c| f.glyph_id(c)).peekable();
        let mut w = 0.;
        while let Some(id) = ids.next() {
            w += f.h_advance(id) + ids.peek().map_or(0., |&next| f.kern(id, next));
        }
        w
    };

    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.split('\n').map(|p| p.trim_end_matches('\r')) {
        match style.max_width {
            Some(max) => wrap(paragraph, max * ps, &width, &mut lines),
            None => lines.push(paragraph.to_owned()),
        }
    }
    if let Some(rows) = style.max_rows {
        lines.truncate(rows.max(1));
    }

    let advance = f.ascent() - f.descent() + f.line_gap();
    let block = lines.len() as f32 * advance;
    let natural = lines.iter().map(|l| width(l)).fold(0., f32::max);
    let pad = style.padding.max(0.) * ps;
    let w = (style.size[0] * ps)
        .max(natural + 2. * pad)
        .ceil()
        .clamp(1., MAX_SIDE);
    let h = (style.size[1] * ps)
        .max(block + 2. * pad)
        .ceil()
        .clamp(1., MAX_SIDE);
    let top = match style.align[1] {
        Align::Start => pad,
        Align::End => h - pad - block,
        // The middle between the first line's ascender and the last baseline.
        Align::Centre => (h - f.ascent() - (lines.len().max(1) - 1) as f32 * advance) / 2.,
    };

    let (tw, th) = (w as usize, h as usize);
    let mut coverage = vec![0u8; tw * th];
    for (i, line) in lines.iter().enumerate() {
        let lw = width(line);
        let mut x = match style.align[0] {
            Align::Start => pad,
            Align::End => w - pad - lw,
            Align::Centre => pad + (w - 2. * pad - lw) / 2.,
        };
        let baseline = top + i as f32 * advance + f.ascent();
        let mut ids = line.chars().map(|c| f.glyph_id(c)).peekable();
        while let Some(id) = ids.next() {
            let glyph = id.with_scale_and_position(scale, point(x, baseline));
            if let Some(outline) = font.outline_glyph(glyph) {
                let b = outline.px_bounds();
                outline.draw(|gx, gy, c| {
                    let (px, py) = (b.min.x as i64 + gx as i64, b.min.y as i64 + gy as i64);
                    if (0..tw as i64).contains(&px) && (0..th as i64).contains(&py) {
                        let dst = &mut coverage[py as usize * tw + px as usize];
                        *dst = (*dst).max((c.clamp(0., 1.) * 255.).round() as u8);
                    }
                });
            }
            x += f.h_advance(id) + ids.peek().map_or(0., |&next| f.kern(id, next));
        }
    }

    let [qw, qh] = [w / ps, h / ps];
    let inset = |q: f32| q / 2. - style.padding.max(0.).min(q / 2.);
    let centre = |align, q| match align {
        Align::Start => inset(q),
        Align::Centre => 0.,
        Align::End => -inset(q),
    };
    Raster {
        image: Image {
            width: tw as u32,
            height: th as u32,
            pixels: Pixels::Rgba(coverage.iter().flat_map(|&c| [c, 0, 0, 255]).collect()),
            clamp: true,
            sheet: None,
            format: tex::R8,
        },
        size: [qw, qh],
        // Top-aligned text hangs below its origin: y runs up.
        centre: [centre(style.align[0], qw), -centre(style.align[1], qh)],
    }
}

/// Breaks a paragraph at spaces so lines stay within `max` where a word allows.
fn wrap(paragraph: &str, max: f32, width: &dyn Fn(&str) -> f32, lines: &mut Vec<String>) {
    let mut line = String::new();
    for word in paragraph.split(' ') {
        let candidate = match line.is_empty() {
            true => word.to_owned(),
            false => format!("{line} {word}"),
        };
        if line.is_empty() || width(&candidate) <= max + 0.5 {
            line = candidate;
        } else {
            lines.push(std::mem::replace(&mut line, word.to_owned()));
        }
    }
    lines.push(line);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noto() -> Option<FontVec> {
        let dir = crate::steam::assets_dir()?;
        font(std::fs::read(dir.join("fonts/NotoSans-Regular.ttf")).ok()?).ok()
    }

    fn style() -> Style {
        Style {
            pointsize: 32.,
            padding: 32.,
            size: [100., 50.],
            align: [Align::Centre; 2],
            max_width: None,
            max_rows: None,
        }
    }

    #[test]
    fn grows_to_fit_and_anchors() {
        let Some(f) = noto() else { return };
        let r = raster(&f, "12:34", &style());
        // 32 points is 133 px a em: five glyphs need more than the 100-unit box.
        assert!(r.size[0] > 100. && r.size[1] >= 50., "{:?}", r.size);
        assert_eq!(r.centre, [0., 0.]);
        assert_eq!(r.image.width as f32, r.size[0] * 2.);
        let Pixels::Rgba(px) = &r.image.pixels else {
            panic!()
        };
        assert!(
            px.chunks(4).any(|p| p[0] == 255),
            "some glyph pixel is fully covered"
        );

        let left_top = Style {
            align: [Align::Start; 2],
            ..style()
        };
        let r = raster(&f, "12:34", &left_top);
        assert_eq!(r.centre, [r.size[0] / 2. - 32., -(r.size[1] / 2. - 32.)]);
    }

    #[test]
    fn wraps_and_limits_rows() {
        let Some(f) = noto() else { return };
        let one = raster(&f, "a b c", &style()).size[1];
        let wrapped = Style {
            max_width: Some(10.),
            ..style()
        };
        let three = raster(&f, "a b c", &wrapped).size[1];
        let limited = Style {
            max_rows: Some(2),
            ..wrapped.clone()
        };
        let two = raster(&f, "a b c", &limited).size[1];
        assert!(one < two && two < three, "{one} {two} {three}");
        assert_eq!(raster(&f, "a\nb\nc", &style()).size[1], three);
    }
}
