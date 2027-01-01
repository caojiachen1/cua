//! Cache the filtered picture across cursor, border and window repaints.
use fast_image_resize::{
    images::{Image, ImageRef},
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
};

#[derive(Default)]
pub(super) struct Scaler {
    resizer: Resizer,
    buffer: Vec<u8>,
    key: Option<(u64, u32, u32, u32, u32)>,
}
impl Scaler {
    pub(super) fn image(
        &mut self,
        revision: u64,
        pixels: &[u8],
        (sw, sh): (u32, u32),
        (w, h): (u32, u32),
    ) -> Option<&[u8]> {
        if (sw, sh) == (w, h) || w > 8192 || h > 8192 || w == 0 || h == 0 {
            return None;
        }
        let key = (revision, sw, sh, w, h);
        if self.key != Some(key) {
            self.key = None;
            self.buffer.resize(w as usize * h as usize * 4, 0);
            let src = ImageRef::new(sw, sh, pixels, PixelType::U8x4).ok()?;
            let mut dst = Image::from_slice_u8(w, h, &mut self.buffer, PixelType::U8x4).ok()?;
            // BGRX has no meaningful alpha. Use a widening low-pass filter
            // when shrinking and a sharp cubic kernel for near-native sizes.
            let filter = if w * 2 < sw {
                FilterType::Lanczos3
            } else {
                FilterType::CatmullRom
            };
            let options = ResizeOptions::new()
                .use_alpha(false)
                .resize_alg(ResizeAlg::Convolution(filter));
            self.resizer.resize(&src, &mut dst, &options).ok()?;
            self.key = Some(key);
        }
        Some(&self.buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_thin_lines_even_when_gdi_alpha_is_zero() {
        let mut scale = Scaler::default();
        let mut pixels = [0u8; 256 * 4];
        for p in pixels.chunks_exact_mut(8) {
            p[..3].fill(255);
        }
        let out = scale.image(1, &pixels, (64, 4), (12, 1)).unwrap();
        for p in out.chunks_exact(4) {
            assert!((110..=145).contains(&p[0]));
        }
        pixels.fill(0);
        assert!(scale
            .image(2, &pixels, (64, 4), (12, 1))
            .unwrap()
            .iter()
            .all(|v| *v == 0));
        assert!(scale.image(3, &pixels, (64, 4), (64, 4)).is_none());
    }
}
