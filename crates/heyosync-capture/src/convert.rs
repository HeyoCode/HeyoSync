//! 高性能像素转换管线：
//! 1) Win11 HDR (RGBA16F scRGB) -> 通透高对比 SDR 64KB 预计算查表 (LUT)；
//! 2) 原生 1:1 点对点零缩放极速 BT.709 NV12 直通（2560x1440 文字边缘 100% 锐利无损）；
//! 3) 跨分辨率 2x2 双线性区域抗锯齿缩放（彻底消除非整数缩放文字断笔与锯齿）。

use std::cell::RefCell;
use std::sync::OnceLock;

/// 将 IEEE 754 半精度浮点（f16）转为 f32（零外部 crate 依赖）
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = (bits & 0x03FF) as u32;

    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            let mut m = frac;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | (e << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (frac << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (frac << 13)
    };

    f32::from_bits(f32_bits)
}

/// 桌面与影视兼顾的高清 HDR scRGB -> SDR 映射曲线：
/// - Win11 scRGB 中 SDR 桌面常规白点位于 1.0~2.5（80~200 nits），保持通透白底与锐利文字对比度，拒绝发灰；
/// - 对 > 1.2 的 HDR 高光执行平滑 ACES 肩部压缩，保留 400~1000 nits 细节不过曝死白。
#[inline]
pub fn aces_tonemap_channel(x: f32) -> f32 {
    if !x.is_finite() {
        return if x.is_sign_positive() && x.is_infinite() {
            1.0
        } else {
            0.0
        };
    }
    let v = x.max(0.0);
    let e = v * 0.88;
    let num = e * (2.51 * e + 0.03);
    let den = e * (2.43 * e + 0.59) + 0.14;
    (num / den).clamp(0.0, 1.0)
}

/// 线性光转 sRGB 8-bit
#[inline]
pub fn linear_to_srgb_u8(c: f32) -> u8 {
    let clamped = c.clamp(0.0, 1.0);
    let s = if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// 64 KB 静态预计算查表：O(1) 将 16-bit half-float 映射为通透 sRGB 8-bit
fn hdr_f16_lut() -> &'static [u8; 65536] {
    static LUT: OnceLock<Box<[u8; 65536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = vec![0u8; 65536].into_boxed_slice();
        for (bits, slot) in table.iter_mut().enumerate() {
            let f = f16_to_f32(bits as u16);
            *slot = linear_to_srgb_u8(aces_tonemap_channel(f));
        }
        table.try_into().expect("65536 LUT size")
    })
}

/// 将 Win11 HDR `DXGI_FORMAT_R16G16B16A16_FLOAT` 帧通过 64KB LUT 极速映射为标准 SDR BGRA8
pub fn rgba16f_hdr_to_bgra8_sdr(
    src: &[u8],
    src_pitch: usize,
    width: u32,
    height: u32,
    dst_bgra: &mut Vec<u8>,
) {
    let lut = hdr_f16_lut();
    let w = width as usize;
    let h = height as usize;
    dst_bgra.resize(w * h * 4, 255);

    for y in 0..h {
        let row = &src[y * src_pitch..y * src_pitch + w * 8];
        let out_row = &mut dst_bgra[y * w * 4..(y + 1) * w * 4];
        for (px_in, px_out) in row
            .as_chunks::<8>()
            .0
            .iter()
            .zip(out_row.as_chunks_mut::<4>().0.iter_mut())
        {
            let r_bits = u16::from_le_bytes([px_in[0], px_in[1]]) as usize;
            let g_bits = u16::from_le_bytes([px_in[2], px_in[3]]) as usize;
            let b_bits = u16::from_le_bytes([px_in[4], px_in[5]]) as usize;

            px_out[0] = lut[b_bits];
            px_out[1] = lut[g_bits];
            px_out[2] = lut[r_bits];
            px_out[3] = 255;
        }
    }
}

/// 原地填充或复用标准广播级纯黑 NV12 帧（隐私遮罩用：Y = 16，U/V = 128，零重复堆分配）
pub fn make_black_nv12_into(width: u32, height: u32, buf: &mut Vec<u8>) {
    let w = (width & !1).max(2) as usize;
    let h = (height & !1).max(2) as usize;
    let y_len = w * h;
    let total = y_len + y_len / 2;
    if buf.len() != total {
        buf.clear();
        buf.resize(total, 16);
        buf[y_len..].fill(128);
    }
}

/// 生成标准广播级纯黑 NV12 帧（隐私遮罩用：Y = 16，U/V = 128，零桌面内容泄漏）
pub fn make_black_nv12(width: u32, height: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    make_black_nv12_into(width, height, &mut buf);
    buf
}

/// 原生 1:1 点对点零缩放极速转换（`src_w == dst_w && src_h == dst_h`）：
/// 每一个像素亮度 Y 100% 原生对准零插值损失，桌面 1px 文字笔画锐利如刀！
fn bgra_to_nv12_1to1_into(
    src_bgra: &[u8],
    w: usize,
    h: usize,
    src_pitch: usize,
    nv12: &mut Vec<u8>,
) {
    let y_len = w * h;
    let total_len = y_len + y_len / 2;
    if nv12.len() != total_len {
        nv12.resize(total_len, 16);
    }
    let (y_plane, uv_plane) = nv12.split_at_mut(y_len);

    for y in (0..h).step_by(2) {
        let row0 = &src_bgra[y * src_pitch..y * src_pitch + w * 4];
        let row1 = &src_bgra[(y + 1) * src_pitch..(y + 1) * src_pitch + w * 4];
        let (y_row0, y_row1) = y_plane[y * w..(y + 2) * w].split_at_mut(w);
        let uv_row = &mut uv_plane[(y / 2) * w..((y / 2) + 1) * w];

        for x in (0..w).step_by(2) {
            let p0 = x * 4;
            let p1 = p0 + 4;

            let (b00, g00, r00) = (row0[p0] as i32, row0[p0 + 1] as i32, row0[p0 + 2] as i32);
            let (b01, g01, r01) = (row0[p1] as i32, row0[p1 + 1] as i32, row0[p1 + 2] as i32);
            let (b10, g10, r10) = (row1[p0] as i32, row1[p0 + 1] as i32, row1[p0 + 2] as i32);
            let (b11, g11, r11) = (row1[p1] as i32, row1[p1 + 1] as i32, row1[p1 + 2] as i32);

            y_row0[x] = (((47 * r00 + 157 * g00 + 16 * b00 + 128) >> 8) + 16).clamp(16, 235) as u8;
            y_row0[x + 1] =
                (((47 * r01 + 157 * g01 + 16 * b01 + 128) >> 8) + 16).clamp(16, 235) as u8;
            y_row1[x] = (((47 * r10 + 157 * g10 + 16 * b10 + 128) >> 8) + 16).clamp(16, 235) as u8;
            y_row1[x + 1] =
                (((47 * r11 + 157 * g11 + 16 * b11 + 128) >> 8) + 16).clamp(16, 235) as u8;

            let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
            let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

            uv_row[x] =
                (((-26 * r_avg - 87 * g_avg + 112 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
            uv_row[x + 1] =
                (((112 * r_avg - 102 * g_avg - 10 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
        }
    }
}

#[derive(Clone, Copy)]
struct BilinearTap {
    i0: usize,
    i1: usize,
    w0: i32, // 0..=256
    w1: i32, // 256 - w0
}

fn build_bilinear_taps(dst_len: usize, src_len: usize, elem_stride: usize) -> Vec<BilinearTap> {
    let mut taps = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        // 像素中心对齐：src_f = (d + 0.5) * src_len / dst_len - 0.5
        let num = (2 * d + 1) * src_len;
        let den = 2 * dst_len;
        let (idx0, frac_256) = if num <= den {
            (0usize, 0i32)
        } else {
            let shifted = num - den;
            let idx = (shifted / den).min(src_len - 1);
            let rem = shifted % den;
            let frac = ((rem * 256 + den / 2) / den).min(256) as i32;
            (idx, frac)
        };
        let idx1 = (idx0 + 1).min(src_len - 1);
        taps.push(BilinearTap {
            i0: idx0 * elem_stride,
            i1: idx1 * elem_stride,
            w0: 256 - frac_256,
            w1: frac_256,
        });
    }
    taps
}

#[inline]
fn sample_bilinear_bgr(row_a: &[u8], row_b: &[u8], xt: BilinearTap, wy0: i32, wy1: i32) -> (i32, i32, i32) {
    let b_top = row_a[xt.i0] as i32 * xt.w0 + row_a[xt.i1] as i32 * xt.w1;
    let g_top = row_a[xt.i0 + 1] as i32 * xt.w0 + row_a[xt.i1 + 1] as i32 * xt.w1;
    let r_top = row_a[xt.i0 + 2] as i32 * xt.w0 + row_a[xt.i1 + 2] as i32 * xt.w1;

    let b_bot = row_b[xt.i0] as i32 * xt.w0 + row_b[xt.i1] as i32 * xt.w1;
    let g_bot = row_b[xt.i0 + 1] as i32 * xt.w0 + row_b[xt.i1 + 1] as i32 * xt.w1;
    let r_bot = row_b[xt.i0 + 2] as i32 * xt.w0 + row_b[xt.i1 + 2] as i32 * xt.w1;

    let b = (b_top * wy0 + b_bot * wy1 + 32768) >> 16;
    let g = (g_top * wy0 + g_bot * wy1 + 32768) >> 16;
    let r = (r_top * wy0 + r_bot * wy1 + 32768) >> 16;
    (b, g, r)
}

struct CachedTaps {
    dims: (usize, usize, usize, usize),
    x_taps: Vec<BilinearTap>,
    y_taps: Vec<BilinearTap>,
}

thread_local! {
    static BILINEAR_TAP_CACHE: RefCell<Option<CachedTaps>> = const { RefCell::new(None) };
}

/// 复用目标缓冲区与双线性插值系数表的 BGRA32 -> 等比居中 BT.709 NV12 转换：
/// - 同尺寸自动走 1:1 点对点无损快速路径；
/// - 跨尺寸走缓存系数表的整数定点双线性抗锯齿插值（零每帧堆分配），彻底消除 2K->1080p/720p 文字断笔与锯齿。
pub fn bgra_to_nv12_scaled_into(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    src_pitch: usize,
    dst_w: u32,
    dst_h: u32,
    nv12: &mut Vec<u8>,
) {
    let dw = (dst_w & !1).max(2) as usize;
    let dh = (dst_h & !1).max(2) as usize;
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;

    if sw == dw && sh == dh {
        bgra_to_nv12_1to1_into(src_bgra, dw, dh, src_pitch, nv12);
        return;
    }

    let y_len = dw * dh;
    let total_len = y_len + y_len / 2;
    if nv12.len() != total_len {
        nv12.resize(total_len, 16);
    }

    let scale = (dw as f64 / sw as f64).min(dh as f64 / sh as f64);
    let fit_w = ((sw as f64 * scale).round() as usize).clamp(2, dw) & !1;
    let fit_h = ((sh as f64 * scale).round() as usize).clamp(2, dh) & !1;
    let off_x = ((dw - fit_w) / 2) & !1;
    let off_y = ((dh - fit_h) / 2) & !1;

    if fit_w != dw || fit_h != dh {
        nv12[..y_len].fill(16);
        nv12[y_len..].fill(128);
    }

    BILINEAR_TAP_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let need_rebuild = guard
            .as_ref()
            .is_none_or(|c| c.dims != (sw, sh, fit_w, fit_h));
        if need_rebuild {
            *guard = Some(CachedTaps {
                dims: (sw, sh, fit_w, fit_h),
                x_taps: build_bilinear_taps(fit_w, sw, 4),
                y_taps: build_bilinear_taps(fit_h, sh, 1),
            });
        }
        let cached = guard.as_ref().unwrap();
        let x_taps = &cached.x_taps;
        let y_taps = &cached.y_taps;

        let (y_plane, uv_plane) = nv12.split_at_mut(y_len);

        for fy in (0..fit_h).step_by(2) {
            let yt0 = y_taps[fy];
            let yt1 = y_taps[fy + 1];

            let row0_a = &src_bgra[yt0.i0 * src_pitch..yt0.i0 * src_pitch + sw * 4];
            let row0_b = &src_bgra[yt0.i1 * src_pitch..yt0.i1 * src_pitch + sw * 4];
            let row1_a = &src_bgra[yt1.i0 * src_pitch..yt1.i0 * src_pitch + sw * 4];
            let row1_b = &src_bgra[yt1.i1 * src_pitch..yt1.i1 * src_pitch + sw * 4];

            let dy0 = off_y + fy;
            let (y_row0, y_row1) = y_plane[dy0 * dw..(dy0 + 2) * dw].split_at_mut(dw);
            let uv_row = &mut uv_plane[(dy0 / 2) * dw..((dy0 / 2) + 1) * dw];

            for fx in (0..fit_w).step_by(2) {
                let xt0 = x_taps[fx];
                let xt1 = x_taps[fx + 1];

                let (b00, g00, r00) = sample_bilinear_bgr(row0_a, row0_b, xt0, yt0.w0, yt0.w1);
                let (b01, g01, r01) = sample_bilinear_bgr(row0_a, row0_b, xt1, yt0.w0, yt0.w1);
                let (b10, g10, r10) = sample_bilinear_bgr(row1_a, row1_b, xt0, yt1.w0, yt1.w1);
                let (b11, g11, r11) = sample_bilinear_bgr(row1_a, row1_b, xt1, yt1.w0, yt1.w1);

                let dx0 = off_x + fx;
                y_row0[dx0] =
                    (((47 * r00 + 157 * g00 + 16 * b00 + 128) >> 8) + 16).clamp(16, 235) as u8;
                y_row0[dx0 + 1] =
                    (((47 * r01 + 157 * g01 + 16 * b01 + 128) >> 8) + 16).clamp(16, 235) as u8;
                y_row1[dx0] =
                    (((47 * r10 + 157 * g10 + 16 * b10 + 128) >> 8) + 16).clamp(16, 235) as u8;
                y_row1[dx0 + 1] =
                    (((47 * r11 + 157 * g11 + 16 * b11 + 128) >> 8) + 16).clamp(16, 235) as u8;

                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

                uv_row[dx0] = (((-26 * r_avg - 87 * g_avg + 112 * b_avg + 128) >> 8) + 128)
                    .clamp(16, 240) as u8;
                uv_row[dx0 + 1] = (((112 * r_avg - 102 * g_avg - 10 * b_avg + 128) >> 8) + 128)
                    .clamp(16, 240) as u8;
            }
        }
    });
}

/// 一步完成 BGRA32 等比居中贴合缩放并转为标准 BT.709 NV12
pub fn bgra_to_nv12_scaled(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    src_pitch: usize,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let mut out = Vec::new();
    bgra_to_nv12_scaled_into(src_bgra, src_w, src_h, src_pitch, dst_w, dst_h, &mut out);
    out
}

/// 生成极轻量缩略 RGBA 像素供前端低频预览舞台编码
pub fn downsample_bgra_to_rgba(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    src_pitch: usize,
    thumb_w: u32,
    thumb_h: u32,
) -> Vec<u8> {
    let tw = thumb_w.max(2) as usize;
    let th = thumb_h.max(2) as usize;
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;
    let mut out = vec![0u8; tw * th * 4];

    for y in 0..th {
        let sy = (y * sh) / th;
        let row = &src_bgra[sy * src_pitch..sy * src_pitch + sw * 4];
        for x in 0..tw {
            let sx = ((x * sw) / tw) * 4;
            let di = (y * tw + x) * 4;
            out[di] = row[sx + 2];
            out[di + 1] = row[sx + 1];
            out[di + 2] = row[sx];
            out[di + 3] = 255;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_tonemap_and_64kb_lut_match_exactly() {
        let sdr_mid = aces_tonemap_channel(0.5);
        let sdr_white = aces_tonemap_channel(1.5);
        let hdr_peak = aces_tonemap_channel(6.0);
        assert!(sdr_mid < sdr_white);
        assert!(sdr_white < hdr_peak);
        assert!(hdr_peak <= 1.0);
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-4);
        assert!((f16_to_f32(0x4400) - 4.0).abs() < 1e-4);

        let lut = hdr_f16_lut();
        for bits in [0x0000u16, 0x3800, 0x3C00, 0x4200, 0x4600, 0xBC00, 0x7C00] {
            let expected = linear_to_srgb_u8(aces_tonemap_channel(f16_to_f32(bits)));
            assert_eq!(lut[bits as usize], expected);
        }
    }

    #[test]
    fn bgra_to_nv12_1to1_and_bilinear_and_black_mask_are_sharp_and_exact() {
        // 1:1 点对点无损路径验证
        let mut src_1to1 = vec![0u8; 64 * 36 * 4];
        // 在第 (10, 10) 画一颗纯白 1px 像素点，验证 1:1 路径绝不丢失或糊化单像素笔画
        let idx = (10 * 64 + 10) * 4;
        src_1to1[idx] = 255;
        src_1to1[idx + 1] = 255;
        src_1to1[idx + 2] = 255;
        let nv12_1to1 = bgra_to_nv12_scaled(&src_1to1, 64, 36, 64 * 4, 64, 36);
        assert_eq!(nv12_1to1.len(), 64 * 36 * 3 / 2);
        assert_eq!(nv12_1to1[10 * 64 + 10], 235, "1:1 点对点单像素纯白亮度必须达到峰值 235");
        assert_eq!(nv12_1to1[10 * 64 + 11], 16, "相邻黑底像素必须保持锐利边界 16");

        // 0.75x 跨分辨率双线性缩放路径（模拟 2560->1920）验证单像素竖线绝不被跳点抽丢
        let mut src_line = vec![0u8; 40 * 20 * 4];
        for y in 0..20 {
            for x in [3usize, 7, 11, 15] {
                let p = (y * 40 + x) * 4;
                src_line[p] = 255;
                src_line[p + 1] = 255;
                src_line[p + 2] = 255;
            }
        }
        let nv12_scaled = bgra_to_nv12_scaled(&src_line, 40, 20, 40 * 4, 30, 16);
        let non_black_cols = (0..30).filter(|&x| nv12_scaled[8 * 30 + x] > 40).count();
        assert!(non_black_cols >= 4, "双线性抗锯齿缩放必须完整保留全部 4 条 1px 细竖线笔画");

        let black = make_black_nv12(1920, 1080);
        assert_eq!(black.len(), 1920 * 1080 * 3 / 2);
        assert_eq!(black[0], 16);
        assert_eq!(black[1920 * 1080], 128);
    }
}
