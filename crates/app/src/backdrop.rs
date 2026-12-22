use serde::{Deserialize, Serialize};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::ffi::c_void;
use std::ptr;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    RGBQUAD, SRCCOPY,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlurIntensity {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl BlurIntensity {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Low => 1,
            Self::Medium => 2,
            Self::High => 3,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Off,
            1 => Self::Low,
            3 => Self::High,
            _ => Self::Medium,
        }
    }

    fn downsampled_radius(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Low => 5,
            Self::Medium => 14,
            Self::High => 26,
        }
    }
}

/// Cached unblurred desktop capture used for flicker-free live blur previews
/// when the user changes `BlurIntensity` inside `SettingsWindow`.
#[derive(Clone)]
pub struct RawBackdropCapture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Blurred backdrop image paired with its average perceived luminance (`0.0..=1.0`)
/// so `GlassSurface` can adaptively strengthen its contrast scrim.
pub struct BackdropCapture {
    pub image: Image,
    pub luminance: f32,
}

/// Computes average perceived luminance (`0.0` black .. `1.0` pure white) from an RGBA buffer
/// using Rec. 709 coefficients (`0.2126 R + 0.7152 G + 0.0722 B`).
pub fn compute_perceived_luminance(rgba: &[u8]) -> f32 {
    if rgba.len() < 4 {
        return 0.5;
    }
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for px in rgba.chunks_exact(4) {
        let r = px[0] as f64 / 255.0;
        let g = px[1] as f64 / 255.0;
        let b = px[2] as f64 / 255.0;
        sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
        count += 1;
    }
    if count == 0 {
        0.5
    } else {
        (sum / count as f64).clamp(0.0, 1.0) as f32
    }
}

/// Computes an adaptive scrim opacity (`0.0..=1.0`) for `GlassSurface` based on
/// the active theme and the captured backdrop luminance.
#[cfg(test)]
pub fn adaptive_scrim_alpha(is_light_theme: bool, luminance: f32) -> f32 {
    let lum = luminance.clamp(0.0, 1.0);
    if is_light_theme {
        // Light mode over dark backgrounds: strengthen white frosted scrim (0.58 -> 0.86)
        if lum < 0.45 {
            let t = (0.45 - lum) / 0.45;
            0.58 + t * (0.86 - 0.58)
        } else {
            0.58
        }
    } else {
        // Dark mode over bright backgrounds: strengthen dark frosted scrim (0.45 -> 0.78)
        if lum > 0.55 {
            let t = (lum - 0.55) / 0.45;
            0.45 + t * (0.78 - 0.45)
        } else {
            0.45
        }
    }
}

/// Captures the exact physical screen rectangle `(x, y, width, height)` beneath a
/// hidden overlay window without applying blur yet.
pub fn capture_raw_region(x: i32, y: i32, width: u32, height: u32) -> Option<RawBackdropCapture> {
    let rgba = capture_screen_rgba(x, y, width, height)?;
    Some(RawBackdropCapture {
        width,
        height,
        rgba,
    })
}

/// Renders a blurred `BackdropCapture` from a cached `RawBackdropCapture` at the
/// requested `BlurIntensity`. When `BlurIntensity::Off`, skips blurring and
/// returns a clean base image with neutral luminance.
pub fn blur_from_raw(
    raw: Option<&RawBackdropCapture>,
    intensity: BlurIntensity,
    fallback_w: u32,
    fallback_h: u32,
) -> BackdropCapture {
    if intensity == BlurIntensity::Off {
        return BackdropCapture {
            image: fallback_backdrop(fallback_w.max(2), fallback_h.max(2)),
            luminance: 0.5,
        };
    }

    let Some(capture) = raw else {
        return BackdropCapture {
            image: fallback_backdrop(fallback_w.max(2), fallback_h.max(2)),
            luminance: 0.5,
        };
    };

    let w = capture.width as usize;
    let h = capture.height as usize;
    let radius = intensity.downsampled_radius();

    // Downsample 2x before blurring for both speed (<3ms) and an ultra-smooth
    // Figma-style frosted glass radius when Slint bilinearly scales it back.
    let (mut buf, bw, bh, eff_radius) = if w >= 64 && h >= 64 {
        let (down, dw, dh) = downsample_2x(&capture.rgba, w, h);
        (down, dw, dh, radius)
    } else {
        (capture.rgba.clone(), w, h, (radius / 2).max(2))
    };

    box_blur_3pass(&mut buf, bw, bh, eff_radius);
    let luminance = compute_perceived_luminance(&buf);

    let pixel_buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&buf, bw as u32, bh as u32);
    BackdropCapture {
        image: Image::from_rgba8(pixel_buffer),
        luminance,
    }
}

/// Captures the exact physical screen rectangle `(x, y, width, height)` beneath the
/// hidden overlay window, applies a fast Figma-style 3-pass Gaussian-approximated
/// box blur in memory according to `intensity`, and returns a `BackdropCapture`.
pub fn capture_blurred_backdrop(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    intensity: BlurIntensity,
) -> BackdropCapture {
    if intensity == BlurIntensity::Off {
        return BackdropCapture {
            image: fallback_backdrop(width.max(2), height.max(2)),
            luminance: 0.5,
        };
    }
    let raw = capture_raw_region(x, y, width, height);
    blur_from_raw(raw.as_ref(), intensity, width, height)
}

fn fallback_backdrop(width: u32, height: u32) -> Image {
    let w = (width / 4).max(2);
    let h = (height / 4).max(2);
    let mut data = vec![0u8; (w * h * 4) as usize];
    for chunk in data.chunks_exact_mut(4) {
        chunk[0] = 24;
        chunk[1] = 27;
        chunk[2] = 36;
        chunk[3] = 235;
    }
    let pixel_buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data, w, h);
    Image::from_rgba8(pixel_buffer)
}

fn capture_screen_rgba(x: i32, y: i32, width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let w = width as i32;
    let h = height as i32;

    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        if screen_dc.is_null() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
            return None;
        }
        let bitmap = CreateCompatibleBitmap(screen_dc, w, h);
        if bitmap.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            return None;
        }

        let old_obj = SelectObject(mem_dc, bitmap);
        let blt_ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT) != 0;

        let mut rgba = None;
        if blt_ok {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD {
                    rgbBlue: 0,
                    rgbGreen: 0,
                    rgbRed: 0,
                    rgbReserved: 0,
                }],
            };

            let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
            let lines = GetDIBits(
                mem_dc,
                bitmap,
                0,
                height,
                pixels.as_mut_ptr() as *mut c_void,
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines > 0 {
                // Convert BGRA -> RGBA with opaque alpha
                for px in pixels.chunks_exact_mut(4) {
                    px.swap(0, 2);
                    px[3] = 255;
                }
                rgba = Some(pixels);
            }
        }

        SelectObject(mem_dc, old_obj);
        DeleteObject(bitmap);
        DeleteDC(mem_dc);
        ReleaseDC(ptr::null_mut(), screen_dc);

        rgba
    }
}

fn downsample_2x(src: &[u8], w: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let dw = (w / 2).max(1);
    let dh = (h / 2).max(1);
    let mut dst = vec![0u8; dw * dh * 4];

    for y in 0..dh {
        let sy0 = (y * 2).min(h - 1);
        let sy1 = (sy0 + 1).min(h - 1);
        for x in 0..dw {
            let sx0 = (x * 2).min(w - 1);
            let sx1 = (sx0 + 1).min(w - 1);

            let i00 = (sy0 * w + sx0) * 4;
            let i10 = (sy0 * w + sx1) * 4;
            let i01 = (sy1 * w + sx0) * 4;
            let i11 = (sy1 * w + sx1) * 4;

            let out = (y * dw + x) * 4;
            for c in 0..3 {
                let sum = src[i00 + c] as u32
                    + src[i10 + c] as u32
                    + src[i01 + c] as u32
                    + src[i11 + c] as u32;
                dst[out + c] = (sum >> 2) as u8;
            }
            dst[out + 3] = 255;
        }
    }

    (dst, dw, dh)
}

/// Three-pass separable box blur closely approximates a true Gaussian blur in O(W*H) time.
fn box_blur_3pass(rgba: &mut [u8], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let mut scratch = vec![0u8; rgba.len()];
    for _ in 0..3 {
        box_blur_h(rgba, &mut scratch, w, h, radius);
        box_blur_v(&scratch, rgba, w, h, radius);
    }
}

fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize) {
    let r = radius.min(w.saturating_sub(1));
    let div = (2 * r + 1) as u32;

    for y in 0..h {
        let row = y * w;
        let first = row * 4;
        let last = (row + w - 1) * 4;

        let mut sr = src[first] as u32 * (r as u32 + 1);
        let mut sg = src[first + 1] as u32 * (r as u32 + 1);
        let mut sb = src[first + 2] as u32 * (r as u32 + 1);

        for i in 1..=r {
            let idx = (row + i.min(w - 1)) * 4;
            sr += src[idx] as u32;
            sg += src[idx + 1] as u32;
            sb += src[idx + 2] as u32;
        }

        for x in 0..w {
            let out = (row + x) * 4;
            dst[out] = (sr / div) as u8;
            dst[out + 1] = (sg / div) as u8;
            dst[out + 2] = (sb / div) as u8;
            dst[out + 3] = 255;

            let add_idx = if x + r + 1 < w {
                (row + x + r + 1) * 4
            } else {
                last
            };
            let sub_idx = if x >= r {
                (row + x - r) * 4
            } else {
                first
            };

            sr = sr + src[add_idx] as u32 - src[sub_idx] as u32;
            sg = sg + src[add_idx + 1] as u32 - src[sub_idx + 1] as u32;
            sb = sb + src[add_idx + 2] as u32 - src[sub_idx + 2] as u32;
        }
    }
}

fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize) {
    let r = radius.min(h.saturating_sub(1));
    let div = (2 * r + 1) as u32;

    for x in 0..w {
        let first = x * 4;
        let last = ((h - 1) * w + x) * 4;

        let mut sr = src[first] as u32 * (r as u32 + 1);
        let mut sg = src[first + 1] as u32 * (r as u32 + 1);
        let mut sb = src[first + 2] as u32 * (r as u32 + 1);

        for i in 1..=r {
            let idx = (i.min(h - 1) * w + x) * 4;
            sr += src[idx] as u32;
            sg += src[idx + 1] as u32;
            sb += src[idx + 2] as u32;
        }

        for y in 0..h {
            let out = (y * w + x) * 4;
            dst[out] = (sr / div) as u8;
            dst[out + 1] = (sg / div) as u8;
            dst[out + 2] = (sb / div) as u8;
            dst[out + 3] = 255;

            let add_idx = if y + r + 1 < h {
                ((y + r + 1) * w + x) * 4
            } else {
                last
            };
            let sub_idx = if y >= r {
                ((y - r) * w + x) * 4
            } else {
                first
            };

            sr = sr + src[add_idx] as u32 - src[sub_idx] as u32;
            sg = sg + src[add_idx + 1] as u32 - src[sub_idx + 1] as u32;
            sb = sb + src[add_idx + 2] as u32 - src[sub_idx + 2] as u32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perceived_luminance_handles_black_white_and_midtones() {
        let black = vec![0u8, 0, 0, 255, 0, 0, 0, 255];
        let white = vec![255u8, 255, 255, 255, 255, 255, 255, 255];
        let green = vec![0u8, 255, 0, 255];
        assert!(compute_perceived_luminance(&black) < 0.01);
        assert!(compute_perceived_luminance(&white) > 0.99);
        assert!((compute_perceived_luminance(&green) - 0.7152).abs() < 0.01);
    }

    #[test]
    fn adaptive_scrim_boosts_contrast_on_opposing_backgrounds() {
        // Dark mode: low luminance keeps base 0.45, bright white ramps to 0.78
        assert!((adaptive_scrim_alpha(false, 0.2) - 0.45).abs() < 0.01);
        assert!((adaptive_scrim_alpha(false, 1.0) - 0.78).abs() < 0.01);
        assert!(adaptive_scrim_alpha(false, 0.8) > adaptive_scrim_alpha(false, 0.5));

        // Light mode: bright luminance keeps base 0.58, dark black ramps to 0.86
        assert!((adaptive_scrim_alpha(true, 0.8) - 0.58).abs() < 0.01);
        assert!((adaptive_scrim_alpha(true, 0.0) - 0.86).abs() < 0.01);
        assert!(adaptive_scrim_alpha(true, 0.1) > adaptive_scrim_alpha(true, 0.5));
    }
}
