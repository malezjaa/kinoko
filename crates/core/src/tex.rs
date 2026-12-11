//! Wallpaper Engine `.tex` textures, decoded to RGBA8 or kept as DXT blocks.

use std::borrow::Cow;
use std::io;

use crate::pkg::{Reader, invalid};

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
    /// Sample with clamped rather than repeating coordinates.
    pub clamp: bool,
    /// Frames laid out in the image, when it is a whole sprite sheet ([`decode_sheet`]).
    pub sheet: Option<Sheet>,
    /// WE's pixel format number. Shaders branch on it (`TEX0FORMAT`): R8 (9) and RG88 (8) keep
    /// their channels in red and green, as a GPU samples them.
    pub format: u32,
}

/// An image's pixels, rows top to bottom.
#[derive(Debug, Clone, PartialEq)]
pub enum Pixels {
    Rgba(Vec<u8>),
    /// DXT1, 3 or 5 blocks (as [`Image::format`] says), which GPUs sample as they are: one
    /// buffer per mip level from the top, each `max(1, size >> level)` in rows of 4x4 blocks.
    Blocks(Vec<Vec<u8>>),
}

impl Image {
    /// The top level as RGBA8, decoding blocks.
    pub fn rgba(&self) -> Cow<'_, [u8]> {
        match &self.pixels {
            Pixels::Rgba(rgba) => Cow::Borrowed(rgba),
            Pixels::Blocks(levels) => {
                Cow::Owned(decode_dxt(self.format, self.width, self.height, &levels[0]))
            }
        }
    }
}

/// A video texture: an MP4 file, played into the texture.
#[derive(Debug, Clone, PartialEq)]
pub struct Video {
    pub width: u32,
    pub height: u32,
    pub mp4: Vec<u8>,
}

/// A sprite sheet's frames: `count` cells of `size` pixels, left to right, then top to bottom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sheet {
    pub count: u32,
    pub size: [f32; 2],
}

const RGBA8888: u32 = 0;
pub const DXT5: u32 = 4;
pub const DXT3: u32 = 6;
pub const DXT1: u32 = 7;
const RG88: u32 = 8;
pub(crate) const R8: u32 = 9;
/// The texture is a sprite sheet with a frame table after the images.
const FLAG_GIF: u32 = 4;
const FLAG_CLAMP: u32 = 2;
/// The image data is an MP4 video.
const FLAG_VIDEO: u32 = 32;
/// Bounds untrusted sizes before allocating.
const MAX_SIDE: u32 = 8192;

struct Mip<'a> {
    width: u32,
    height: u32,
    lz4_size: Option<usize>,
    bytes: &'a [u8],
}

/// The video in a video texture; `None` for other textures.
pub fn decode_video(data: &[u8]) -> io::Result<Option<Video>> {
    let t = parse(data)?;
    if !t.video {
        return Ok(None);
    }
    let mip = t
        .images
        .first()
        .and_then(|mips| mips.first())
        .ok_or_else(|| invalid("video texture is empty"))?;
    Ok(Some(Video {
        width: t.size[0],
        height: t.size[1],
        mp4: mip.bytes.to_vec(),
    }))
}

/// Decodes the first image (or, for sprite sheets, the first frame) at full resolution.
pub fn decode(data: &[u8]) -> io::Result<Image> {
    let (full, frames) = read(data)?;
    Ok(match frames {
        Some(f) => Image {
            clamp: full.clamp,
            ..crop(&full, f.first)
        },
        None => full,
    })
}

/// Decodes a sprite sheet whole, with its frame layout; other textures as [`decode`] does.
pub fn decode_sheet(data: &[u8]) -> io::Result<Image> {
    let (full, frames) = read(data)?;
    Ok(Image {
        sheet: frames.map(|f| Sheet {
            count: f.count,
            size: [f.first[2], f.first[3]],
        }),
        ..full
    })
}

/// A sprite sheet's frame table, as far as decoding needs it.
struct Frames {
    count: u32,
    /// The image holding the first frame.
    image: usize,
    /// The first frame's rectangle: x, y, width, height.
    first: [f32; 4],
}

/// A texture file's header and the mips of each of its images, still encoded.
struct Texture<'a> {
    format: u32,
    flags: u32,
    /// The image's size, without the padding to a power of two.
    size: [u32; 2],
    /// Each image's top mip is an MP4 file.
    video: bool,
    /// Each image's mips, the full-resolution one first.
    images: Vec<Vec<Mip<'a>>>,
    frames: Option<Frames>,
    /// The images hold PNG, JPEG, ... files rather than raw pixels.
    encoded: bool,
}

fn parse(data: &[u8]) -> io::Result<Texture<'_>> {
    let mut r = Reader::new(data);
    if r.tag()? != "TEXV0005" || r.tag()? != "TEXI0001" {
        return Err(invalid("not a texture"));
    }
    let format = r.u32()?;
    let flags = r.u32()?;
    let _texture_size = (r.u32()?, r.u32()?);
    let (image_width, image_height) = (r.u32()?, r.u32()?);
    let _unknown = r.u32()?;
    let version = match r.tag()? {
        "TEXB0001" => 1,
        "TEXB0002" => 2,
        "TEXB0003" => 3,
        "TEXB0004" => 4,
        _ => return Err(invalid("unknown texture container")),
    };
    let image_count = r.u32()?;
    // -1 means raw pixels; anything else is an embedded PNG, JPEG, ...
    let encoded = version >= 3 && r.u32()? != u32::MAX;
    let mp4 = version == 4 && r.u32()? == 1;
    let video = mp4 || flags & FLAG_VIDEO != 0;

    let mut images = Vec::new();
    for _ in 0..image_count {
        let mips = r.u32()?;
        let mut levels = Vec::new();
        for _ in 0..mips {
            let (width, height) = (r.u32()?, r.u32()?);
            let lz4_size = match version {
                1 => None,
                _ => {
                    let (compressed, size) = (r.u32()?, r.u32()?);
                    (compressed == 1).then_some(size as usize)
                }
            };
            let len = r.u32()? as usize;
            let bytes = r.bytes(len)?;
            levels.push(Mip {
                width,
                height,
                lz4_size,
                bytes,
            });
        }
        images.push(levels);
    }

    let frames = match flags & FLAG_GIF != 0 && !video {
        true => Some(frames(&mut r)?),
        false => None,
    };
    Ok(Texture {
        format,
        flags,
        size: [image_width, image_height],
        video,
        images,
        frames,
        encoded,
    })
}

/// The image holding the first frame (all of it), and the frame table if it is a sprite sheet.
fn read(data: &[u8]) -> io::Result<(Image, Option<Frames>)> {
    let Texture {
        format,
        flags,
        size: [image_width, image_height],
        video,
        images,
        frames,
        encoded,
    } = parse(data)?;
    if video {
        return Err(invalid("texture is a video"));
    }
    let mips = images
        .get(frames.as_ref().map_or(0, |f| f.image))
        .filter(|mips| !mips.is_empty())
        .ok_or_else(|| invalid("texture has no such image"))?;
    let mip = &mips[0];
    let full = if encoded {
        let bytes = unpack(mip)?;
        let img = image::load_from_memory(&bytes)
            .map_err(io::Error::other)?
            .to_rgba8();
        let mut rgba = img.as_raw().clone();
        // Grey (and alpha) images in a one- or two-channel texture: lay them out as raw ones.
        if matches!(format, R8 | RG88) {
            for px in rgba.as_chunks_mut::<4>().0 {
                let second = if format == RG88 { px[3] } else { 0 };
                *px = [px[0], second, 0, 255];
            }
        }
        Image {
            width: img.width(),
            height: img.height(),
            pixels: Pixels::Rgba(rgba),
            clamp: false,
            sheet: None,
            format,
        }
    } else if matches!(format, DXT1 | DXT3 | DXT5) {
        blocks(format, mips)?
    } else {
        to_rgba(format, mip.width, mip.height, &unpack(mip)?)?
    };
    // Textures are padded to a power of two; sheets keep it, as their frames index the padded image.
    let full = match frames {
        Some(_) => full,
        None => crop(&full, [0., 0., image_width as f32, image_height as f32]),
    };
    let clamp = flags & FLAG_CLAMP != 0;
    Ok((Image { clamp, ..full }, frames))
}

/// A mip's bytes, out of LZ4 if they are in it.
fn unpack<'a>(mip: &Mip<'a>) -> io::Result<Cow<'a, [u8]>> {
    if mip.width > MAX_SIDE || mip.height > MAX_SIDE {
        return Err(invalid("texture too large"));
    }
    Ok(match mip.lz4_size {
        Some(size) if size > (MAX_SIDE * MAX_SIDE * 4) as usize => {
            return Err(invalid("texture too large"));
        }
        Some(size) => {
            Cow::Owned(lz4_flex::block::decompress(mip.bytes, size).map_err(io::Error::other)?)
        }
        None => Cow::Borrowed(mip.bytes),
    })
}

/// Bytes per 4x4 block of a DXT format.
fn block_size(format: u32) -> usize {
    if format == DXT1 { 8 } else { 16 }
}

/// DXT mips as they are, from the top down while each has the size the one above implies.
fn blocks(format: u32, mips: &[Mip]) -> io::Result<Image> {
    let (width, height) = (mips[0].width, mips[0].height);
    let mut levels = Vec::new();
    for (k, mip) in mips.iter().enumerate() {
        let (w, h) = ((width >> k).max(1), (height >> k).max(1));
        let needed = w.div_ceil(4) as usize * h.div_ceil(4) as usize * block_size(format);
        if (mip.width, mip.height) != (w, h) {
            break;
        }
        match unpack(mip)?.get(..needed) {
            Some(data) => levels.push(data.to_vec()),
            None => break,
        }
    }
    if levels.is_empty() {
        return Err(invalid("texture data too short"));
    }
    Ok(Image {
        width,
        height,
        pixels: Pixels::Blocks(levels),
        clamp: false,
        sheet: None,
        format,
    })
}

/// Reads the sprite-sheet frame table: its length, and the first frame.
fn frames(r: &mut Reader) -> io::Result<Frames> {
    let tag = r.tag()?;
    let count = r.u32()?;
    if count == 0 {
        return Err(invalid("sprite sheet without frames"));
    }
    if tag == "TEXS0003" {
        let _gif_size = (r.u32()?, r.u32()?);
    }
    let index = r.u32()? as usize;
    let _frame_time = r.f32()?;
    let mut field = || -> io::Result<f32> {
        match tag {
            "TEXS0001" => Ok(r.u32()? as f32),
            _ => r.f32(),
        }
    };
    let (x, y, width, _, _, height) = (field()?, field()?, field()?, field()?, field()?, field()?);
    Ok(Frames {
        count,
        image: index,
        first: [x, y, width.abs(), height.abs()],
    })
}

fn crop(img: &Image, [x, y, w, h]: [f32; 4]) -> Image {
    let clamp = |v: f32, max: u32| (v.max(0.) as u32).min(max);
    let (x0, y0) = (clamp(x, img.width), clamp(y, img.height));
    let (x1, y1) = (clamp(x + w, img.width), clamp(y + h, img.height));
    if (x0, y0, x1, y1) == (0, 0, img.width, img.height) {
        return img.clone();
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let pixels = match &img.pixels {
        // From the top-left corner whole blocks crop each level; elsewhere they would split.
        Pixels::Blocks(levels) if (x0, y0) == (0, 0) => {
            let size = block_size(img.format);
            let blocks = |v: u32, k: usize| (v >> k).max(1).div_ceil(4) as usize;
            let levels = levels.iter().enumerate().map(|(k, data)| {
                let (row, kept) = (blocks(img.width, k) * size, blocks(w, k) * size);
                let mut out = Vec::with_capacity(kept * blocks(h, k));
                for r in data.chunks(row).take(blocks(h, k)) {
                    out.extend_from_slice(&r[..kept]);
                }
                out
            });
            Pixels::Blocks(levels.collect())
        }
        _ => {
            let (src, row) = (img.rgba(), img.width as usize * 4);
            let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
            for y in y0..y1 {
                let start = y as usize * row + x0 as usize * 4;
                rgba.extend_from_slice(&src[start..start + w as usize * 4]);
            }
            Pixels::Rgba(rgba)
        }
    };
    Image {
        width: w,
        height: h,
        pixels,
        clamp: false,
        sheet: None,
        format: img.format,
    }
}

fn to_rgba(format: u32, width: u32, height: u32, data: &[u8]) -> io::Result<Image> {
    let pixels = width as usize * height as usize;
    let blocks = width.div_ceil(4) as usize * height.div_ceil(4) as usize;
    let needed = match format {
        RGBA8888 => pixels * 4,
        RG88 => pixels * 2,
        R8 => pixels,
        DXT1 => blocks * 8,
        DXT3 | DXT5 => blocks * 16,
        _ => return Err(invalid("unknown texture format")),
    };
    let data = data
        .get(..needed)
        .ok_or_else(|| invalid("texture data too short"))?;
    // R8 and RG88 hold masks, flow and normal maps: shaders read them as GPUs sample them.
    let rgba = match format {
        RGBA8888 => data.to_vec(),
        RG88 => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|[r, g]| [*r, *g, 0, 255])
            .collect(),
        R8 => data.iter().flat_map(|&r| [r, 0, 0, 255]).collect(),
        _ => decode_dxt(format, width, height, data),
    };
    Ok(Image {
        width,
        height,
        pixels: Pixels::Rgba(rgba),
        clamp: false,
        sheet: None,
        format,
    })
}

fn decode_dxt(format: u32, width: u32, height: u32, data: &[u8]) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let block_size = if format == DXT1 { 8 } else { 16 };
    let mut out = vec![0; w * h * 4];
    for (i, block) in data.chunks_exact(block_size).enumerate() {
        let (bx, by) = (i % w.div_ceil(4) * 4, i / w.div_ceil(4) * 4);
        let (alpha, color) = block.split_at(block_size - 8);
        let mut texels = color_block(color, format == DXT1);
        match format {
            DXT3 => {
                for (p, t) in texels.iter_mut().enumerate() {
                    let nibble = (alpha[p / 2] >> (p % 2 * 4)) & 0xf;
                    t[3] = nibble * 17;
                }
            }
            DXT5 => {
                let a = alpha_palette(alpha[0], alpha[1]);
                let bits = alpha[2..8]
                    .iter()
                    .rev()
                    .fold(0u64, |acc, &b| acc << 8 | b as u64);
                for (p, t) in texels.iter_mut().enumerate() {
                    t[3] = a[(bits >> (p * 3) & 7) as usize];
                }
            }
            _ => {}
        }
        for (p, t) in texels.iter().enumerate() {
            let (x, y) = (bx + p % 4, by + p / 4);
            if x < w && y < h {
                out[(y * w + x) * 4..][..4].copy_from_slice(t);
            }
        }
    }
    out
}

/// The 16 texels of a BC1 colour block. BC2/BC3 always use the four-colour mode.
fn color_block(b: &[u8], dxt1: bool) -> [[u8; 4]; 16] {
    let c = [
        u16::from_le_bytes([b[0], b[1]]),
        u16::from_le_bytes([b[2], b[3]]),
    ];
    let rgb = |c: u16| {
        let (r, g, b) = ((c >> 11) & 31, (c >> 5) & 63, c & 31);
        [
            (r << 3 | r >> 2) as u32,
            (g << 2 | g >> 4) as u32,
            (b << 3 | b >> 2) as u32,
        ]
    };
    let (p0, p1) = (rgb(c[0]), rgb(c[1]));
    let mix = |a: u32, b: u32, d: u32| -> [u8; 4] {
        let f = |i: usize| ((p0[i] * a + p1[i] * b) / d) as u8;
        [f(0), f(1), f(2), 255]
    };
    let palette = if !dxt1 || c[0] > c[1] {
        [mix(1, 0, 1), mix(0, 1, 1), mix(2, 1, 3), mix(1, 2, 3)]
    } else {
        [mix(1, 0, 1), mix(0, 1, 1), mix(1, 1, 2), [0, 0, 0, 0]]
    };
    let bits = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    std::array::from_fn(|p| palette[(bits >> (p * 2) & 3) as usize])
}

fn alpha_palette(a0: u8, a1: u8) -> [u8; 8] {
    let (a, b) = (a0 as u32, a1 as u32);
    let lerp = |i: u32, n: u32| ((a * (n - i) + b * i) / n) as u8;
    if a0 > a1 {
        std::array::from_fn(|i| match i {
            0 => a0,
            1 => a1,
            _ => lerp(i as u32 - 1, 7),
        })
    } else {
        std::array::from_fn(|i| match i {
            0 => a0,
            1 => a1,
            6 => 0,
            7 => 255,
            _ => lerp(i as u32 - 1, 5),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-image, one-mip texture in the given container version.
    fn tex(format: u32, w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"TEXV0005\0TEXI0001\0");
        for v in [format, 0, w, h, w, h, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(b"TEXB0003\0");
        for v in [1, u32::MAX, 1, w, h, 0, 0, pixels.len() as u32] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(pixels);
        out
    }

    #[test]
    fn raw_formats() {
        let img = decode(&tex(R8, 2, 1, &[0, 200])).unwrap();
        assert_eq!(*img.rgba(), [0, 0, 0, 255, 200, 0, 0, 255]);
        let img = decode(&tex(RG88, 1, 1, &[10, 20])).unwrap();
        assert_eq!(*img.rgba(), [10, 20, 0, 255]);
        assert!(decode(&tex(RGBA8888, 2, 2, &[0; 8])).is_err());
    }

    #[test]
    fn dxt_blocks() {
        // Red and blue endpoints; texel 0 = red, 1 = blue, 2 = 2/3 red, 3 = transparent (c0 <= c1).
        let red = 0xf800u16.to_le_bytes();
        let blue = 0x001fu16.to_le_bytes();
        let block = [red[0], red[1], blue[0], blue[1], 0b11_10_01_00, 0, 0, 0];
        let img = decode(&tex(DXT1, 4, 4, &block)).unwrap();
        assert_eq!(&img.rgba()[..8], [255, 0, 0, 255, 0, 0, 255, 255]);
        // c0 > c1 here, so texel 2 is the 2/3 mix rather than the 1/2 mix.
        assert_eq!(&img.rgba()[8..12], [170, 0, 85, 255]);
        let swapped = [blue[0], blue[1], red[0], red[1], 0b11_00_00_00, 0, 0, 0];
        let img = decode(&tex(DXT1, 4, 4, &swapped)).unwrap();
        assert_eq!(&img.rgba()[12..16], [0, 0, 0, 0]);

        // DXT5: alpha endpoints 255 and 0, texel 0 index 1 (= 0), others 0 (= 255).
        let mut block = vec![255, 0, 1, 0, 0, 0, 0, 0];
        block.extend_from_slice(&[red[0], red[1], blue[0], blue[1], 0, 0, 0, 0]);
        let img = decode(&tex(DXT5, 4, 4, &block)).unwrap();
        assert_eq!((img.rgba()[3], img.rgba()[7]), (0, 255));
    }

    #[test]
    fn video_textures() {
        let mut data = tex(RGBA8888, 2, 2, b"\0\0\0\x20ftypmp42");
        data[22..26].copy_from_slice(&FLAG_VIDEO.to_le_bytes());
        let video = decode_video(&data).unwrap().unwrap();
        assert_eq!((video.width, video.height), (2, 2));
        assert_eq!(&video.mp4[4..8], b"ftyp");
        assert!(decode(&data).is_err());
        assert!(decode_video(&tex(R8, 1, 1, &[0])).unwrap().is_none());
    }

    #[test]
    fn crops_to_rect() {
        let img = Image {
            width: 2,
            height: 2,
            pixels: Pixels::Rgba((0..16).collect()),
            clamp: false,
            sheet: None,
            format: RGBA8888,
        };
        assert_eq!(*crop(&img, [1., 1., 5., 5.]).rgba(), [12, 13, 14, 15]);
    }

    #[test]
    fn dxt_keeps_mips() {
        // An 8x4 DXT1 texture with two mips (2 blocks, then 1), cropped to its left 4x4.
        let mut data = tex(DXT1, 8, 4, &[1; 16]);
        let mips = 18 + 7 * 4 + 9 + 2 * 4;
        data[mips..mips + 4].copy_from_slice(&2u32.to_le_bytes());
        for v in [4, 2, 0, 0, 8] {
            data.extend_from_slice(&u32::to_le_bytes(v));
        }
        data.extend_from_slice(&[2; 8]);
        let img = decode(&data).unwrap();
        assert_eq!(img.pixels, Pixels::Blocks(vec![vec![1; 16], vec![2; 8]]));
        let left = crop(&img, [0., 0., 4., 4.]);
        assert_eq!(left.pixels, Pixels::Blocks(vec![vec![1; 8], vec![2; 8]]));
        assert_eq!(crop(&img, [4., 0., 4., 4.]).rgba().len(), 4 * 4 * 4);
    }
}
