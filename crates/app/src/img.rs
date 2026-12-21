//! Bytes <-> pixels, the one place that turns one into the other.
//!
//! Three callers, three different sources: the kitty graphics protocol (a
//! program sends a PNG, raw RGBA or a sixel and the picture goes to the screen;
//! an animation frame is composed here too, because the core keeps recipes and
//! not pixels), the window icon (a PNG that travels inside the binary, decoded
//! once before the window opens) and the clipboard (`B100`, which takes a picture
//! back out of the screen as a PNG). The codec is the same, so it lives here
//! instead of being written twice.

use tortty_core::graphics::{Format, Image};

/// PNG → `(width, height, RGBA8)`. The core carries no decoder on purpose: a
/// picture from the wire is the app's business.
#[must_use]
pub fn decode_png(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    // Everything below reads bytes as one eight-bit sample each. A 16-bit PNG
    // gives two, and `png_size` still names the right size, so without this it
    // was drawn as if it were RGBA8: the top-left quarter of itself, in the
    // colours of its own high bytes. `EXPAND` comes along and turns a palette or
    // a 1/2/4-bit gray into eight bits, which the arms below can then read.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let (pw, ph) = (info.width, info.height);
    let mut out = Vec::with_capacity((pw as usize) * (ph as usize) * 4);
    match info.color_type {
        png::ColorType::Rgba => out.extend_from_slice(&buf[..info.buffer_size()]),
        png::ColorType::Rgb => {
            for px in buf[..info.buffer_size()].as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        },
        png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha => {
            let n = if info.color_type == png::ColorType::Grayscale {
                1
            } else {
                2
            };
            for px in buf[..info.buffer_size()].chunks_exact(n) {
                let a = if n == 2 { px[1] } else { 255 };
                out.extend_from_slice(&[px[0], px[0], px[0], a]);
            }
        },
        // unreachable under `normalize_to_color8`, which expands a palette
        png::ColorType::Indexed => return None,
    }
    Some((pw, ph, out))
}

/// One rectangle's bytes → RGBA8. `f=100` carries its own size in the PNG header,
/// so `width`/`height` are only a hint for it — the core reads the same header,
/// and the two agreeing is what keeps a picture from being drawn as its corner.
pub fn decode_pixels(
    format: Format,
    data: &[u8],
    width: u32,
    height: u32,
    background: [u8; 3],
) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h) = (width as usize, height as usize);
    match format {
        Format::Png => decode_png(data),
        _ if width == 0 || height == 0 => None,
        Format::Rgba => {
            let need = w * h * 4;
            (data.len() >= need).then(|| (width, height, data[..need].to_vec()))
        },
        Format::Rgb => {
            let need = w * h * 3;
            if data.len() < need {
                return None;
            }
            let mut out = Vec::with_capacity(w * h * 4);
            for px in data[..need].as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Some((width, height, out))
        },
        // `P2=0` draws the terminal's own background behind the picture;
        // `P2=1` leaves it transparent, so the text behind shows through
        Format::Sixel => sixel(data, Some(background), width, height),
        Format::SixelAlpha => sixel(data, None, width, height),
    }
}

/// A sixel stream → RGBA8 (`B3`). The picture's own raster is what counts; the
/// `width`/`height` the core measured are the same numbers, so a stream whose
/// walk disagrees with them is not drawn at all.
fn sixel(
    data: &[u8],
    under: Option<[u8; 3]>,
    width: u32,
    height: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let raster = tortty_core::sixel::decode(data, under, (width, height), u32::MAX)?;
    if (raster.width, raster.height) != (width, height) {
        return None;
    }
    Some((raster.width, raster.height, raster.rgba))
}

/// The first frame of a picture as RGBA8, in whatever format it arrived: the
/// clipboard takes the picture out, the renderer puts it on the screen, and both
/// want the same bytes.
#[must_use]
pub fn rgba(img: &Image, background: [u8; 3]) -> Option<(u32, u32, Vec<u8>)> {
    decode_pixels(img.format, &img.data, img.width, img.height, background)
}

/// The rectangle `at` of an RGBA8 raster — `(x, y, width, height)` in pixels. A
/// rectangle that leaves the raster is refused rather than clamped.
#[must_use]
pub fn crop(
    width: u32,
    height: u32,
    px: &[u8],
    at: (u32, u32, u32, u32),
) -> Option<(u32, u32, Vec<u8>)> {
    let (x, y, w, h) = at;
    if w == 0 || h == 0 || x.checked_add(w)? > width || y.checked_add(h)? > height {
        return None;
    }
    let stride = width as usize * 4;
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let from = row as usize * stride + x as usize * 4;
        out.extend_from_slice(&px[from..from + w as usize * 4]);
    }
    Some((w, h, out))
}

/// RGBA8 → PNG bytes, for handing the picture to another program.
#[must_use]
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(out)
}

/// The picture to upload for an image: its current animation frame (`B2`),
/// composed from what the client sent, as (width, height, RGBA8).
///
/// The core keeps every transmission as a recipe — rectangle, base frame, blend
/// mode, background — because composing is pixel work and the PNG decoder lives
/// here. Frame 1 is the image's own data; the rest start from the frame their
/// `c=` names (or from their background colour) and have their rectangles
/// painted over it.
#[must_use]
pub fn compose(img: &Image, background: [u8; 3]) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = (img.width, img.height);
    if width == 0 || height == 0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let mut canvas = vec![0u8; (width as usize) * (height as usize) * 4];
    let mut seen = vec![false; img.frames.len().max(1)];
    if paint(img, img.current(), &mut canvas, &mut seen, background) {
        Some((width, height, canvas))
    } else {
        None
    }
}

fn paint(img: &Image, k: u32, canvas: &mut [u8], seen: &mut [bool], background: [u8; 3]) -> bool {
    let index = usize::try_from(k.saturating_sub(1)).unwrap_or(0);
    if index >= seen.len() || std::mem::replace(&mut seen[index], true) {
        return false; // no such frame, or a `c=` chain that bites its own tail
    }
    let full = (img.width, img.height);
    if index == 0 {
        let Some((w, h, px)) = decode_pixels(img.format, &img.data, full.0, full.1, background)
        else {
            return false;
        };
        blit(canvas, full, (0, 0), true, (w, h), &px);
        return true;
    }
    let frame = &img.frames[index];
    let Some(first) = frame.steps.first() else {
        return false;
    };
    if let Some(base) = first.base {
        if !paint(img, base, canvas, seen, background) {
            return false;
        }
    } else {
        // a canvas nobody provides starts as one colour: black and transparent,
        // or whatever `Y=` asked for
        let rgba = first.background.to_be_bytes();
        for px in canvas.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&rgba);
        }
    }
    for step in &frame.steps {
        let Some((w, h, px)) =
            decode_pixels(step.format, &step.data, step.width, step.height, background)
        else {
            return false;
        };
        blit(canvas, full, step.at, step.replace, (w, h), &px);
    }
    true
}

/// Paints one rectangle into the canvas at `at`, clipped to the image. `replace`
/// overwrites; otherwise it is source-over, in the same 8-bit space as the rest.
fn blit(
    canvas: &mut [u8],
    image: (u32, u32),
    at: (u32, u32),
    replace: bool,
    part: (u32, u32),
    px: &[u8],
) {
    let (iw, ih) = (image.0 as usize, image.1 as usize);
    let (pw, ph) = (part.0 as usize, part.1 as usize);
    let (x0, y0) = (at.0 as usize, at.1 as usize);
    for row in 0..ph {
        let y = y0 + row;
        if y >= ih {
            break;
        }
        for col in 0..pw {
            let x = x0 + col;
            if x >= iw {
                break;
            }
            let Some(src) = px.get((row * pw + col) * 4..(row * pw + col) * 4 + 4) else {
                return;
            };
            let dst = (y * iw + x) * 4;
            if replace || src[3] == 255 {
                canvas[dst..dst + 4].copy_from_slice(src);
                continue;
            }
            let sa = u32::from(src[3]);
            for c in 0..3 {
                let s = u32::from(src[c]);
                let d = u32::from(canvas[dst + c]);
                canvas[dst + c] = u8::try_from((s * sa + d * (255 - sa)) / 255).unwrap_or(255);
            }
            let da = u32::from(canvas[dst + 3]);
            canvas[dst + 3] = u8::try_from(sa + da * (255 - sa) / 255).unwrap_or(255);
        }
    }
}

#[cfg(test)]
mod checks_img {
    use super::{compose, crop, decode_png, encode_png};
    use tortty_core::graphics::{Animation, Format, Frame, Image, Step};

    /// A 2x2 PNG of the given shape. `trns` is the transparent colour of the
    /// format (RGB or gray), which the decoder is expected to turn into alpha.
    fn png_bytes(
        color: png::ColorType,
        depth: png::BitDepth,
        data: &[u8],
        trns: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 2, 2);
            enc.set_color(color);
            enc.set_depth(depth);
            if let Some(t) = trns {
                enc.set_trns(t.to_vec());
            }
            let mut writer = enc.write_header().expect("header");
            writer.write_image_data(data).expect("data");
        }
        out
    }

    #[test]
    fn every_shape_of_png_arrives_as_four_bytes_a_pixel() {
        // The app uploads `w * h * 4` and nothing else, so a sample that arrived
        // any wider was drawn as the corner of the picture, in the colours of its
        // own high bytes.
        let cases: [(png::ColorType, png::BitDepth, usize, Option<&[u8]>); 13] = [
            // (colour, depth, bytes of raw data for 2x2, tRNS)
            (png::ColorType::Grayscale, png::BitDepth::One, 2, None),
            (png::ColorType::Grayscale, png::BitDepth::Two, 2, None),
            (png::ColorType::Grayscale, png::BitDepth::Four, 2, None),
            (png::ColorType::Grayscale, png::BitDepth::Eight, 4, None),
            (
                png::ColorType::Grayscale,
                png::BitDepth::Eight,
                4,
                Some(&[0x00, 0x00]),
            ),
            (png::ColorType::Grayscale, png::BitDepth::Sixteen, 8, None),
            (
                png::ColorType::GrayscaleAlpha,
                png::BitDepth::Eight,
                8,
                None,
            ),
            (
                png::ColorType::GrayscaleAlpha,
                png::BitDepth::Sixteen,
                16,
                None,
            ),
            (png::ColorType::Rgb, png::BitDepth::Eight, 12, None),
            (
                png::ColorType::Rgb,
                png::BitDepth::Eight,
                12,
                Some(&[0, 0x10, 0, 0x20, 0, 0x30]),
            ),
            (png::ColorType::Rgb, png::BitDepth::Sixteen, 24, None),
            (png::ColorType::Rgba, png::BitDepth::Eight, 16, None),
            (png::ColorType::Rgba, png::BitDepth::Sixteen, 32, None),
        ];
        for (color, depth, len, trns) in cases {
            let png = png_bytes(color, depth, &vec![0x7f; len], trns);
            let (w, h, px) =
                decode_png(&png).unwrap_or_else(|| panic!("{color:?} at {depth:?} must decode"));
            assert_eq!((w, h), (2, 2));
            assert_eq!(px.len(), 2 * 2 * 4, "{color:?} at {depth:?}");
        }
    }

    #[test]
    fn sixteen_bit_samples_arrive_as_eight() {
        // four pixels of 16-bit RGBA: the high byte is the one that survives
        let px: [u16; 16] = [
            0x1200, 0x3400, 0x5600, 0xff00, 0x1200, 0x3400, 0x5600, 0xff00, 0x1200, 0x3400, 0x5600,
            0xff00, 0x1200, 0x3400, 0x5600, 0xff00,
        ];
        let mut raw = Vec::new();
        for v in px {
            raw.extend_from_slice(&v.to_be_bytes());
        }
        let png = png_bytes(png::ColorType::Rgba, png::BitDepth::Sixteen, &raw, None);
        let (w, h, out) = decode_png(&png).expect("decodes");
        assert_eq!((w, h), (2, 2));
        assert_eq!(out, [0x12, 0x34, 0x56, 0xff].repeat(4));
    }

    #[test]
    fn an_indexed_png_is_expanded_instead_of_refused() {
        // two colours, one bit each: 0b0100_0000 is the row "A B" with the two
        // spare bits of the byte left as they fell
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 2, 2);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::One);
            enc.set_palette(vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60]);
            let mut writer = enc.write_header().expect("header");
            writer
                .write_image_data(&[0b0100_0000, 0b0100_0000])
                .expect("data");
        }
        let (w, h, out) = decode_png(&out).expect("decodes");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            out,
            [0x10, 0x20, 0x30, 0xff, 0x40, 0x50, 0x60, 0xff].repeat(2)
        );
    }

    #[test]
    fn a_picture_leaves_as_the_png_it_was() {
        // what the clipboard hands over is decoded by other programs with the
        // same decoder: the round trip is the contract
        let px: Vec<u8> = (0..3 * 2 * 4).map(|i| (i * 7) as u8).collect();
        let png = encode_png(3, 2, &px).expect("encodes");
        let (w, h, back) = decode_png(&png).expect("decodes");
        assert_eq!((w, h), (3, 2));
        assert_eq!(back, px);
    }

    #[test]
    fn a_crop_takes_the_rows_and_columns_it_names() {
        // 3x2, each pixel one byte: 0 1 2 / 3 4 5
        let px: Vec<u8> = (0..6u8).flat_map(|v| [v, 0, 0, 255]).collect();
        let (w, h, out) = crop(3, 2, &px, (1, 0, 2, 2)).expect("inside the raster");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            out,
            [1, 0, 0, 255, 2, 0, 0, 255, 4, 0, 0, 255, 5, 0, 0, 255]
        );
        assert!(
            crop(3, 2, &px, (2, 0, 2, 1)).is_none(),
            "past the right edge"
        );
        assert!(crop(3, 2, &px, (0, 1, 1, 2)).is_none(), "past the bottom");
        assert!(crop(3, 2, &px, (0, 0, 0, 1)).is_none(), "nothing to take");
    }

    /// A 2x1 red picture whose second frame paints a half-transparent green
    /// pixel over the first one: `X=1` keeps the source bytes, `X=0` blends them
    /// source-over onto the base frame.
    fn two_frames(replace: bool) -> Image {
        Image {
            id: 1,
            version: 1,
            width: 2,
            height: 1,
            format: Format::Rgba,
            data: vec![255, 0, 0, 255, 255, 0, 0, 255],
            frames: vec![
                Frame::default(),
                Frame {
                    steps: vec![Step {
                        data: vec![0, 255, 0, 128],
                        format: Format::Rgba,
                        width: 1,
                        height: 1,
                        at: (0, 0),
                        replace,
                        background: 0,
                        base: Some(1),
                    }],
                    gap: None,
                },
            ],
            anim: Animation {
                current: 2,
                ..Animation::default()
            },
        }
    }

    #[test]
    fn a_frame_step_overwrites_or_blends_over_its_base() {
        let (w, h, over) = compose(&two_frames(false), [0, 0, 0]).expect("composes");
        assert_eq!((w, h), (2, 1));
        assert_eq!(
            over,
            [127, 128, 0, 255, 255, 0, 0, 255],
            "half alpha blends over the base"
        );
        let (_, _, replaced) = compose(&two_frames(true), [0, 0, 0]).expect("composes");
        assert_eq!(
            replaced,
            [0, 255, 0, 128, 255, 0, 0, 255],
            "replace keeps the source bytes"
        );
    }
}
