//! PNG decoding, the one place that turns bytes into RGBA8.
//!
//! Two callers, two very different sources: the kitty graphics protocol (a
//! program sends a PNG and the picture goes to the screen) and the window icon
//! (a PNG that travels inside the binary, decoded once before the window opens).
//! The decoder is the same, so it lives here instead of being written twice.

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

#[cfg(test)]
mod checks_img {
    use super::decode_png;

    fn png_bytes(color: png::ColorType, depth: png::BitDepth, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 2, 2);
            enc.set_color(color);
            enc.set_depth(depth);
            let mut writer = enc.write_header().expect("header");
            writer.write_image_data(data).expect("data");
        }
        out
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
        let png = png_bytes(png::ColorType::Rgba, png::BitDepth::Sixteen, &raw);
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
}
