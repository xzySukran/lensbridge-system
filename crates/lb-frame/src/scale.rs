//! Pixel conversion helpers (fixed-point, no dependencies).

/// A borrowed planar I420 image (what H.264 decoders output).
pub struct I420<'a> {
    pub width: usize,
    pub height: usize,
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub stride_y: usize,
    pub stride_uv: usize,
}

/// Destination rectangle of `src` fitted into `dst` keeping aspect ratio (even coordinates).
pub fn fit_rect(sw: usize, sh: usize, dw: usize, dh: usize) -> (usize, usize, usize, usize) {
    if sw == 0 || sh == 0 {
        return (0, 0, 0, 0);
    }
    let (w, h) = if sw * dh > sh * dw {
        (dw, (sh * dw / sw).max(2))
    } else {
        ((sw * dh / sh).max(2), dh)
    };
    let (w, h) = (w & !1, h & !1);
    let x = ((dw - w) / 2) & !1;
    let y = ((dh - h) / 2) & !1;
    (x, y, w, h)
}

pub fn fill_black_nv12(dst: &mut [u8], w: usize, h: usize) {
    let (yp, uv) = dst[..w * h * 3 / 2].split_at_mut(w * h);
    yp.fill(16);
    uv.fill(128);
}

/// Precomputed bilinear sampling for one axis: (index0, index1, weight of index1 in 1/256).
fn axis(src: usize, dst: usize) -> Vec<(u32, u32, u32)> {
    (0..dst)
        .map(|i| {
            // centre-aligned mapping
            let pos = (((2 * i + 1) * src * 256) / (2 * dst)).saturating_sub(128);
            let i0 = (pos >> 8).min(src - 1);
            let i1 = (i0 + 1).min(src - 1);
            (i0 as u32, i1 as u32, (pos & 255) as u32)
        })
        .collect()
}

#[inline(always)]
fn lerp2(p00: u8, p01: u8, p10: u8, p11: u8, fx: u32, fy: u32) -> u8 {
    let top = p00 as u32 * (256 - fx) + p01 as u32 * fx;
    let bot = p10 as u32 * (256 - fx) + p11 as u32 * fx;
    ((top * (256 - fy) + bot * fy + (1 << 15)) >> 16) as u8
}

#[allow(clippy::too_many_arguments)]
fn scale_plane(src: &[u8], sstride: usize, sw: usize, sh: usize, dst: &mut [u8], dstride: usize, ox: usize, oy: usize, w: usize, h: usize) {
    if sw == w && sh == h {
        for row in 0..h {
            let s = &src[row * sstride..row * sstride + w];
            dst[(oy + row) * dstride + ox..(oy + row) * dstride + ox + w].copy_from_slice(s);
        }
        return;
    }
    let xs = axis(sw, w);
    let ys = axis(sh, h);
    for (row, &(y0, y1, fy)) in ys.iter().enumerate() {
        let r0 = &src[y0 as usize * sstride..];
        let r1 = &src[y1 as usize * sstride..];
        let d = &mut dst[(oy + row) * dstride + ox..(oy + row) * dstride + ox + w];
        for (o, &(x0, x1, fx)) in d.iter_mut().zip(xs.iter()) {
            *o = lerp2(r0[x0 as usize], r0[x1 as usize], r1[x0 as usize], r1[x1 as usize], fx, fy);
        }
    }
}

/// Scale + letterbox an I420 frame into an NV12 buffer of `dw`x`dh` (bilinear).
pub fn i420_to_nv12_fit(src: &I420<'_>, dst: &mut [u8], dw: usize, dh: usize) {
    let (ox, oy, w, h) = fit_rect(src.width, src.height, dw, dh);
    if w != dw || h != dh {
        fill_black_nv12(dst, dw, dh);
    }
    let (yplane, uvplane) = dst[..dw * dh * 3 / 2].split_at_mut(dw * dh);
    scale_plane(src.y, src.stride_y, src.width, src.height, yplane, dw, ox, oy, w, h);

    let (scw, sch) = (src.width.div_ceil(2), src.height.div_ceil(2));
    let (cw, ch, cox, coy) = (w / 2, h / 2, ox / 2, oy / 2);
    // scale U and V into temporary planes then interleave
    let mut u = vec![0u8; cw * ch];
    let mut v = vec![0u8; cw * ch];
    scale_plane(src.u, src.stride_uv, scw, sch, &mut u, cw, 0, 0, cw, ch);
    scale_plane(src.v, src.stride_uv, scw, sch, &mut v, cw, 0, 0, cw, ch);
    for row in 0..ch {
        let d = &mut uvplane[(coy + row) * dw + cox * 2..(coy + row) * dw + cox * 2 + cw * 2];
        let (ur, vr) = (&u[row * cw..(row + 1) * cw], &v[row * cw..(row + 1) * cw]);
        for (i, px) in d.chunks_exact_mut(2).enumerate() {
            px[0] = ur[i];
            px[1] = vr[i];
        }
    }
}

/// Nearest-neighbour NV12 -> NV12 resize with letterbox (used by the DLL when the
/// producer has not caught up with a resolution change yet).
pub fn nv12_fit_nearest(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], dw: usize, dh: usize) {
    if sw == dw && sh == dh {
        dst[..dw * dh * 3 / 2].copy_from_slice(&src[..sw * sh * 3 / 2]);
        return;
    }
    fill_black_nv12(dst, dw, dh);
    let (ox, oy, w, h) = fit_rect(sw, sh, dw, dh);
    let (dy, duv) = dst[..dw * dh * 3 / 2].split_at_mut(dw * dh);
    let (sy, suv) = src[..sw * sh * 3 / 2].split_at(sw * sh);
    for row in 0..h {
        let srow = row * sh / h;
        for col in 0..w {
            dy[(oy + row) * dw + ox + col] = sy[srow * sw + col * sw / w];
        }
    }
    for row in 0..h / 2 {
        let srow = row * (sh / 2) / (h / 2);
        for col in 0..w / 2 {
            let scol = col * (sw / 2) / (w / 2);
            let d = (oy / 2 + row) * dw + (ox / 2 + col) * 2;
            let s = srow * sw + scol * 2;
            duv[d] = suv[s];
            duv[d + 1] = suv[s + 1];
        }
    }
}

/// "Waiting for phone" placeholder: dark background with a ring (the app logo).
pub fn placeholder_nv12(dst: &mut [u8], w: usize, h: usize, phase: u32) {
    let (yp, uv) = dst[..w * h * 3 / 2].split_at_mut(w * h);
    yp.fill(28);
    uv.fill(128);
    let (cx, cy) = (w as i64 / 2, h as i64 / 2);
    let r = (h.min(w) / 8) as i64;
    let t = (r / 5).max(2);
    // gentle pulse so apps can see the stream is alive
    let glow = 140 + ((phase % 60) as i64 - 30).abs() * 2;
    for y in (cy - r - t).max(0)..(cy + r + t).min(h as i64) {
        for x in (cx - r - t).max(0)..(cx + r + t).min(w as i64) {
            let d2 = (x - cx).pow(2) + (y - cy).pow(2);
            if d2 <= (r + t / 2).pow(2) && d2 >= (r - t / 2).pow(2) {
                yp[y as usize * w + x as usize] = glow as u8;
            }
        }
    }
    // tint the ring green-ish in chroma
    for y in ((cy - r - t).max(0) / 2)..((cy + r + t).min(h as i64) / 2) {
        for x in ((cx - r - t).max(0) / 2)..((cx + r + t).min(w as i64) / 2) {
            let d2 = (x * 2 - cx).pow(2) + (y * 2 - cy).pow(2);
            if d2 <= (r + t / 2).pow(2) && d2 >= (r - t / 2).pow(2) {
                let i = y as usize * w + x as usize * 2;
                uv[i] = 110;
                uv[i + 1] = 100;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit() {
        assert_eq!(fit_rect(1920, 1080, 1280, 720), (0, 0, 1280, 720));
        assert_eq!(fit_rect(1080, 1920, 1280, 720), (438, 0, 404, 720));
        assert_eq!(fit_rect(640, 480, 1280, 720), (160, 0, 960, 720));
    }

    #[test]
    fn uniform_colour_survives_scaling() {
        let (sw, sh) = (1280, 720);
        let y = vec![200u8; sw * sh];
        let u = vec![90u8; sw * sh / 4];
        let v = vec![170u8; sw * sh / 4];
        let src = I420 { width: sw, height: sh, y: &y, u: &u, v: &v, stride_y: sw, stride_uv: sw / 2 };
        for &(dw, dh) in crate::MODES {
            let mut dst = vec![0u8; dw as usize * dh as usize * 3 / 2];
            i420_to_nv12_fit(&src, &mut dst, dw as usize, dh as usize);
            let (yp, uv) = dst.split_at(dw as usize * dh as usize);
            assert!(yp.iter().all(|&p| p == 200), "{dw}x{dh}");
            assert!(uv.chunks(2).all(|c| c == [90, 170]));
        }
        // portrait into landscape: borders black, centre coloured
        let (pw, ph) = (720, 1280);
        let src = I420 { width: pw, height: ph, y: &y, u: &u, v: &v, stride_y: pw, stride_uv: pw / 2 };
        let mut dst = vec![0u8; 1280 * 720 * 3 / 2];
        i420_to_nv12_fit(&src, &mut dst, 1280, 720);
        assert_eq!(dst[0], 16);
        assert_eq!(dst[360 * 1280 + 640], 200);
    }

    #[test]
    fn nearest_handles_all_modes() {
        let src = vec![77u8; 1920 * 1080 * 3 / 2];
        for &(dw, dh) in crate::MODES {
            let mut dst = vec![0u8; dw as usize * dh as usize * 3 / 2];
            nv12_fit_nearest(&src, 1920, 1080, &mut dst, dw as usize, dh as usize);
            assert!(dst.iter().all(|&p| p == 77));
        }
        let mut dst = vec![0u8; 640 * 360 * 3 / 2];
        placeholder_nv12(&mut dst, 640, 360, 3);
    }
}
