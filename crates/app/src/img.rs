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
    let mut reader = png::Decoder::new(std::io::Cursor::new(data))
        .read_info()
        .ok()?;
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
        png::ColorType::Indexed => return None, // rare: icat sends RGBA
    }
    Some((pw, ph, out))
}
