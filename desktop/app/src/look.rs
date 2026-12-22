//! "Tampilan & Percantik": orientation handling and beauty/colour effects applied on
//! the PC to every decoded frame before it reaches the virtual camera.
//!
//! Pipeline per frame (I420 in, NV12 out at the size the camera app asked for):
//! 1. geometry – rotation (manual + automatic from the phone's sensor), mirror,
//!    and framing: fit (bars), fit on a blurred copy of the frame, or fill (crop);
//! 2. skin smoothing on luma, restricted to skin-coloured chroma and flat areas;
//! 3. brightness/contrast (luma LUT) and saturation/warmth (chroma LUTs).
//!
//! With the default [`Look`] only step 1 runs, so the cost is the same as before.
use lb_frame::scale::{fit_rect, I420};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Framing {
    /// Whole picture, black bars.
    Fit,
    /// Whole picture on a blurred, zoomed copy of itself (no black bars).
    #[default]
    FitBlur,
    /// Fill the output, cropping the edges.
    Fill,
}

impl Framing {
    pub const ALL: [Framing; 3] = [Framing::FitBlur, Framing::Fill, Framing::Fit];
    pub fn label(self) -> &'static str {
        match self {
            Framing::Fit => "Utuh (bingkai hitam)",
            Framing::FitBlur => "Utuh (latar blur)",
            Framing::Fill => "Penuh (dipotong)",
        }
    }
}

/// How the phone is physically held (from its motion sensor), as reported by the phone page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PhoneOrientation {
    #[default]
    Unknown,
    Portrait,
    /// Rotated 90° clockwise from portrait (top of the phone points right).
    LandscapeCw,
    /// Rotated 90° counter-clockwise (top points left).
    LandscapeCcw,
}

impl PhoneOrientation {
    pub fn parse(s: &str) -> Self {
        match s {
            "portrait" | "portrait-upside" => Self::Portrait,
            "landscape-cw" => Self::LandscapeCw,
            "landscape-ccw" | "landscape" => Self::LandscapeCcw,
            _ => Self::Unknown,
        }
    }
    pub fn is_landscape(self) -> bool {
        matches!(self, Self::LandscapeCw | Self::LandscapeCcw)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// -50..=50
    pub brightness: i32,
    /// -50..=50
    pub contrast: i32,
    /// -100..=100
    pub saturation: i32,
    /// -50..=50 (negative = cooler)
    pub warmth: i32,
    /// 0..=100 skin smoothing
    pub smooth: u32,
    pub mirror: bool,
    /// Extra clockwise rotation chosen by the user: 0, 90, 180 or 270.
    pub rotate: u32,
    pub framing: Framing,
    /// "Landscape-kan": always deliver a landscape picture that fills the frame.
    pub landscape: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self { brightness: 0, contrast: 0, saturation: 0, warmth: 0, smooth: 0, mirror: false, rotate: 0, framing: Framing::FitBlur, landscape: true }
    }
}

impl Look {
    pub fn presets() -> [(&'static str, Look); 4] {
        let d = Look::default();
        [
            ("Asli", Look { ..d.clone() }),
            ("Natural", Look { brightness: 4, contrast: 6, saturation: 8, warmth: 4, smooth: 35, ..d.clone() }),
            ("Cerah", Look { brightness: 12, contrast: 8, saturation: 14, warmth: 6, smooth: 50, ..d.clone() }),
            ("Lembut", Look { brightness: 8, contrast: -6, saturation: 4, warmth: 10, smooth: 75, ..d }),
        ]
    }

    /// Keep geometry, replace only the beauty values.
    pub fn with_beauty_of(&self, p: &Look) -> Look {
        Look { brightness: p.brightness, contrast: p.contrast, saturation: p.saturation, warmth: p.warmth, smooth: p.smooth, ..self.clone() }
    }

    pub fn same_beauty(&self, p: &Look) -> bool {
        (self.brightness, self.contrast, self.saturation, self.warmth, self.smooth) == (p.brightness, p.contrast, p.saturation, p.warmth, p.smooth)
    }

    fn has_color(&self) -> bool {
        self.brightness != 0 || self.contrast != 0 || self.saturation != 0 || self.warmth != 0
    }

    /// Total clockwise rotation and framing for a source of `sw`x`sh`.
    /// `front`: the picture comes from the front (selfie) camera, whose image x axis
    /// runs opposite to the phone's.
    pub fn plan(&self, sw: usize, sh: usize, phone: PhoneOrientation, front: bool) -> (u32, Framing) {
        let mut rot = self.rotate % 360;
        // Orientation lock on the iPhone: picture arrives in portrait although the phone is
        // sideways. "Up" in the world is then at the image's right edge (back camera, phone
        // turned counter-clockwise) and must be rotated back to the top.
        if self.landscape && sh > sw {
            let ccw_fix = if front { 90 } else { 270 };
            rot = (rot
                + match phone {
                    PhoneOrientation::LandscapeCcw => ccw_fix,
                    PhoneOrientation::LandscapeCw => 360 - ccw_fix,
                    _ => 0,
                })
                % 360;
        }
        let (rw, rh) = if rot.is_multiple_of(180) { (sw, sh) } else { (sh, sw) };
        let framing = if self.landscape && rh > rw { Framing::Fill } else { self.framing };
        (rot, framing)
    }
}

/// Reusable buffers (avoid allocations per frame).
#[derive(Default)]
pub struct Scratch {
    small: Vec<u8>,
    tmp: Vec<u32>,
    half: Vec<u8>,
    blur: Vec<u8>,
}

/// Render `src` into the NV12 buffer `dst` (`dw`x`dh`).
#[allow(clippy::too_many_arguments)]
pub fn render(src: &I420<'_>, look: &Look, phone: PhoneOrientation, front: bool, dst: &mut [u8], dw: usize, dh: usize, s: &mut Scratch) {
    let (rot, framing) = look.plan(src.width, src.height, phone, front);
    let view = View { rot, mirror: look.mirror };
    let (rw, rh) = view.dims(src.width, src.height);
    let (yp, uv) = dst[..dw * dh * 3 / 2].split_at_mut(dw * dh);

    match framing {
        Framing::Fill => {
            let crop = fill_crop(rw, rh, dw, dh);
            draw(src, &view, crop, yp, uv, dw, (0, 0, dw, dh));
        }
        Framing::Fit | Framing::FitBlur => {
            let rect = fit_rect(rw, rh, dw, dh);
            if rect != (0, 0, dw, dh) {
                if framing == Framing::FitBlur {
                    blurred_background(src, &view, rw, rh, yp, uv, dw, dh, s);
                } else {
                    yp.fill(16);
                    uv.fill(128);
                }
            }
            draw(src, &view, (0, 0, rw, rh), yp, uv, dw, rect);
        }
    }

    if look.smooth > 0 {
        smooth_skin(yp, uv, dw, dh, look.smooth, s);
    }
    if look.has_color() {
        color(yp, uv, look);
    }
}

/// Source rectangle (in rotated coordinates) that fills `dw`x`dh` with the same aspect.
fn fill_crop(rw: usize, rh: usize, dw: usize, dh: usize) -> (usize, usize, usize, usize) {
    if rw * dh > rh * dw {
        let w = (rh * dw / dh).max(2) & !1;
        (((rw - w) / 2) & !1, 0, w, rh)
    } else {
        let h = (rw * dh / dw).max(2) & !1;
        (0, ((rh - h) / 2) & !1, rw, h)
    }
}

/// Rotation (clockwise, multiple of 90) and mirror applied when reading the source.
struct View {
    rot: u32,
    mirror: bool,
}

impl View {
    fn dims(&self, sw: usize, sh: usize) -> (usize, usize) {
        if self.rot.is_multiple_of(180) {
            (sw, sh)
        } else {
            (sh, sw)
        }
    }
    /// Map a point of the rotated+mirrored view (in 1/256 px) to source coordinates.
    #[inline(always)]
    fn map(&self, x: i64, y: i64, sw: i64, sh: i64, vw: i64) -> (i64, i64) {
        let x = if self.mirror { vw - 256 - x } else { x };
        match self.rot {
            90 => (y, sh - 256 - x),
            180 => (sw - 256 - x, sh - 256 - y),
            270 => (sw - 256 - y, x),
            _ => (x, y),
        }
        .clamp_pair(sw, sh)
    }
}

trait ClampPair {
    fn clamp_pair(self, sw: i64, sh: i64) -> (i64, i64);
}
impl ClampPair for (i64, i64) {
    #[inline(always)]
    fn clamp_pair(self, sw: i64, sh: i64) -> (i64, i64) {
        (self.0.clamp(0, sw - 256), self.1.clamp(0, sh - 256))
    }
}

/// Draw the `crop` part of the (rotated) source into `rect` of the output, bilinear.
fn draw(src: &I420<'_>, view: &View, crop: (usize, usize, usize, usize), yp: &mut [u8], uv: &mut [u8], dw: usize, rect: (usize, usize, usize, usize)) {
    let (cx, cy, cw, ch) = crop;
    let (ox, oy, w, h) = rect;
    if w == 0 || h == 0 || cw == 0 || ch == 0 {
        return;
    }
    let (vw, _vh) = view.dims(src.width, src.height);
    // luma
    plane(src.y, src.stride_y, src.width, src.height, vw, view, (cx, cy, cw, ch), yp, dw, (ox, oy, w, h), 1, 0);
    // chroma (NV12 interleaved: U at even, V at odd bytes)
    let (sw2, sh2) = (src.width.div_ceil(2), src.height.div_ceil(2));
    let crop2 = (cx / 2, cy / 2, (cw / 2).max(1), (ch / 2).max(1));
    let rect2 = (ox / 2, oy / 2, w / 2, h / 2);
    plane(src.u, src.stride_uv, sw2, sh2, vw.div_ceil(2), view, crop2, uv, dw, rect2, 2, 0);
    plane(src.v, src.stride_uv, sw2, sh2, vw.div_ceil(2), view, crop2, uv, dw, rect2, 2, 1);
}

/// Bilinear resample of one plane through `view`. `step`/`off` select NV12 interleaving.
#[allow(clippy::too_many_arguments)]
fn plane(
    src: &[u8],
    stride: usize,
    sw: usize,
    sh: usize,
    vw: usize,
    view: &View,
    crop: (usize, usize, usize, usize),
    dst: &mut [u8],
    dstride: usize,
    rect: (usize, usize, usize, usize),
    step: usize,
    off: usize,
) {
    let (cx, cy, cw, ch) = crop;
    let (ox, oy, w, h) = rect;
    if w == 0 || h == 0 {
        return;
    }
    let (sw_, sh_, vw_) = ((sw as i64) << 8, (sh as i64) << 8, (vw as i64) << 8);
    // destination pixel centre -> view coordinate (1/256 px)
    let pos = |i: usize, n: usize, c0: usize, cn: usize| -> i64 {
        (c0 as i64 * 256 + ((2 * i as i64 + 1) * cn as i64 * 256) / (2 * n as i64) - 128).max(0)
    };
    let fast = view.rot == 0 && !view.mirror;
    if fast && cw == w && ch == h {
        // 1:1 copy (the usual case: phone resolution == camera resolution)
        for row in 0..h {
            let s = &src[(cy + row) * stride + cx..(cy + row) * stride + cx + w];
            let d = &mut dst[(oy + row) * dstride + ox * step..];
            if step == 1 {
                d[..w].copy_from_slice(s);
            } else {
                for (i, &v) in s.iter().enumerate() {
                    d[i * step + off] = v;
                }
            }
        }
        return;
    }
    if fast {
        let xs: Vec<(u32, u32, u32)> = (0..w)
            .map(|i| {
                let sx = pos(i, w, cx, cw).min(sw_ - 256);
                let x0 = (sx >> 8) as u32;
                (x0, (x0 + 1).min(sw as u32 - 1), (sx & 255) as u32)
            })
            .collect();
        for row in 0..h {
            let sy = pos(row, h, cy, ch).min(sh_ - 256);
            let (y0, fy) = ((sy >> 8) as usize, (sy & 255) as u32);
            let y1 = (y0 + 1).min(sh - 1);
            let (r0, r1) = (&src[y0 * stride..], &src[y1 * stride..]);
            let d = &mut dst[(oy + row) * dstride + ox * step..];
            if step == 1 {
                for (o, &(x0, x1, fx)) in d[..w].iter_mut().zip(&xs) {
                    *o = lerp(r0[x0 as usize], r0[x1 as usize], r1[x0 as usize], r1[x1 as usize], fx, fy);
                }
            } else {
                for (i, &(x0, x1, fx)) in xs.iter().enumerate() {
                    d[i * step + off] = lerp(r0[x0 as usize], r0[x1 as usize], r1[x0 as usize], r1[x1 as usize], fx, fy);
                }
            }
        }
        return;
    }
    let xs: Vec<i64> = (0..w).map(|i| pos(i, w, cx, cw)).collect();
    for row in 0..h {
        let vy = pos(row, h, cy, ch);
        let drow = &mut dst[(oy + row) * dstride + ox * step..];
        for (i, &vx) in xs.iter().enumerate() {
            let (sx, sy) = view.map(vx, vy, sw_, sh_, vw_);
            let (x0, fx, y0, fy) = ((sx >> 8) as usize, (sx & 255) as u32, (sy >> 8) as usize, (sy & 255) as u32);
            let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
            drow[i * step + off] =
                lerp(src[y0 * stride + x0], src[y0 * stride + x1], src[y1 * stride + x0], src[y1 * stride + x1], fx, fy);
        }
    }
}

#[inline(always)]
fn lerp(p00: u8, p01: u8, p10: u8, p11: u8, fx: u32, fy: u32) -> u8 {
    let top = p00 as u32 * (256 - fx) + p01 as u32 * fx;
    let bot = p10 as u32 * (256 - fx) + p11 as u32 * fx;
    ((top * (256 - fy) + bot * fy + (1 << 15)) >> 16) as u8
}

/// Fill the whole output with a darkened, heavily blurred "fill" crop of the picture.
#[allow(clippy::too_many_arguments)]
fn blurred_background(src: &I420<'_>, view: &View, rw: usize, rh: usize, yp: &mut [u8], uv: &mut [u8], dw: usize, dh: usize, s: &mut Scratch) {
    // render the fill crop at 1/8 size, blur it, then upscale
    let (bw, bh) = ((dw / 8).max(4) & !1, (dh / 8).max(4) & !1);
    s.small.resize(bw * bh * 3 / 2, 0);
    let crop = fill_crop(rw, rh, bw, bh);
    {
        let (sy, suv) = s.small.split_at_mut(bw * bh);
        draw(src, view, crop, sy, suv, bw, (0, 0, bw, bh));
        let r = (bw / 40).max(2);
        for _ in 0..3 {
            box_blur(sy, bw, bh, r, &mut s.tmp);
        }
        // darken luma a bit so the subject stands out
        for p in sy.iter_mut() {
            *p = (16 + (*p as u32 - 16.min(*p as u32)) * 3 / 4) as u8;
        }
    }
    let (sy, suv) = s.small.split_at(bw * bh);
    let fake = I420 { width: bw, height: bh, y: sy, u: &[], v: &[], stride_y: bw, stride_uv: 0 };
    let id = View { rot: 0, mirror: false };
    plane(fake.y, bw, bw, bh, bw, &id, (0, 0, bw, bh), yp, dw, (0, 0, dw, dh), 1, 0);
    // chroma of the small image is interleaved: resample U and V separately
    let (cw, ch) = (bw / 2, bh / 2);
    let mut u = vec![0u8; cw * ch];
    let mut v = vec![0u8; cw * ch];
    for i in 0..cw * ch {
        u[i] = suv[i * 2];
        v[i] = suv[i * 2 + 1];
    }
    plane(&u, cw, cw, ch, cw, &id, (0, 0, cw, ch), uv, dw, (0, 0, dw / 2, dh / 2), 2, 0);
    plane(&v, cw, cw, ch, cw, &id, (0, 0, cw, ch), uv, dw, (0, 0, dw / 2, dh / 2), 2, 1);
}

/// In-place box blur (separable running sums), radius `r`; both passes walk rows
/// so memory is read sequentially.
fn box_blur(p: &mut [u8], w: usize, h: usize, r: usize, tmp: &mut Vec<u32>) {
    if w == 0 || h == 0 || r == 0 {
        return;
    }
    let win = (2 * r + 1) as u32;
    // horizontal
    let mut line = vec![0u8; w + 2 * r];
    for row in p.chunks_exact_mut(w).take(h) {
        line[..r].fill(row[0]);
        line[r..r + w].copy_from_slice(row);
        line[r + w..].fill(row[w - 1]);
        let mut sum: u32 = line[..win as usize].iter().map(|&v| v as u32).sum();
        for x in 0..w {
            row[x] = ((sum + win / 2) / win) as u8;
            if x + 1 < w {
                sum += line[x + win as usize] as u32;
                sum -= line[x] as u32;
            }
        }
    }
    // vertical: running column sums over a copy of the horizontally blurred plane
    let src = p[..w * h].to_vec();
    tmp.clear();
    tmp.resize(w, 0);
    let rowi = |y: isize| y.clamp(0, h as isize - 1) as usize * w;
    for y in -(r as isize)..=(r as isize) {
        let ry = rowi(y);
        for (t, &v) in tmp.iter_mut().zip(&src[ry..ry + w]) {
            *t += v as u32;
        }
    }
    for y in 0..h {
        for (o, &t) in p[y * w..(y + 1) * w].iter_mut().zip(tmp.iter()) {
            *o = ((t + win / 2) / win) as u8;
        }
        let (add, sub) = (rowi(y as isize + r as isize + 1), rowi(y as isize - r as isize));
        for ((t, &a), &b) in tmp.iter_mut().zip(&src[add..add + w]).zip(&src[sub..sub + w]) {
            *t = *t + a as u32 - b as u32;
        }
    }
}

/// Edge-preserving skin smoothing on luma, computed from a half-size blurred copy.
fn smooth_skin(yp: &mut [u8], uv: &[u8], w: usize, h: usize, amount: u32, s: &mut Scratch) {
    let (hw, hh) = (w / 2, h / 2);
    if hw < 4 || hh < 4 {
        return;
    }
    s.half.resize(hw * hh, 0);
    for y in 0..hh {
        let (r0, r1) = (&yp[2 * y * w..], &yp[(2 * y + 1) * w..]);
        for x in 0..hw {
            let sum = r0[2 * x] as u32 + r0[2 * x + 1] as u32 + r1[2 * x] as u32 + r1[2 * x + 1] as u32;
            s.half[y * hw + x] = ((sum + 2) / 4) as u8;
        }
    }
    s.blur.clear();
    s.blur.extend_from_slice(&s.half);
    // radius grows with the picture size and the slider
    let r = ((w as u32 * (2 + amount / 20)) / 1280).max(1) as usize;
    box_blur(&mut s.blur, hw, hh, r, &mut s.tmp);
    box_blur(&mut s.blur, hw, hh, r, &mut s.tmp);

    // weight(|diff|): strong in flat areas, zero across edges (eyes, hair, outlines)
    let k = amount.min(100) as i32 * 230 / 100; // up to 0.9 in 1/256
    let t = 14 + amount as i32 / 6;
    let mut lut = [0i32; 256];
    for (d, l) in lut.iter_mut().enumerate() {
        *l = (k * (t - d as i32).max(0)) / t;
    }
    let blur = &s.blur;
    let rows_per = h.div_ceil(threads()).max(2) & !1;
    std::thread::scope(|sc| {
        for (chunk_i, chunk) in yp[..w * h].chunks_mut(rows_per * w).enumerate() {
            let lut = &lut;
            sc.spawn(move || {
                let y0 = chunk_i * rows_per;
                for (ry, row) in chunk.chunks_exact_mut(w).enumerate() {
                    let y = y0 + ry;
                    let crow = (y / 2) * w;
                    let brow = (y / 2).min(hh - 1) * hw;
                    for (x, p) in row.iter_mut().enumerate() {
                        let c = crow + (x / 2) * 2;
                        let (u, v) = (uv[c] as i32, uv[c + 1] as i32);
                        // YCbCr skin range (incl. darker and lighter skin tones)
                        if !(77..=135).contains(&u) || !(130..=180).contains(&v) {
                            continue;
                        }
                        let b = blur[brow + (x / 2).min(hw - 1)] as i32;
                        let d = b - *p as i32;
                        let wgt = lut[d.unsigned_abs().min(255) as usize];
                        *p = (*p as i32 + ((d * wgt) >> 8)).clamp(0, 255) as u8;
                    }
                }
            });
        }
    });
}

fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4)
}

fn color(yp: &mut [u8], uv: &mut [u8], look: &Look) {
    let c = 1.0 + look.contrast as f32 / 100.0;
    let b = look.brightness as f32 * 1.1;
    let ylut: [u8; 256] = std::array::from_fn(|i| ((i as f32 - 128.0) * c + 128.0 + b).round().clamp(16.0, 235.0) as u8);
    let sat = (1.0 + look.saturation as f32 / 100.0).max(0.0);
    let warm = look.warmth as f32 * 0.35;
    let ulut: [u8; 256] = std::array::from_fn(|i| ((i as f32 - 128.0) * sat + 128.0 - warm * 0.8).round().clamp(16.0, 240.0) as u8);
    let vlut: [u8; 256] = std::array::from_fn(|i| ((i as f32 - 128.0) * sat + 128.0 + warm).round().clamp(16.0, 240.0) as u8);
    let n = threads();
    std::thread::scope(|sc| {
        for c in yp.chunks_mut(yp.len().div_ceil(n).max(1)) {
            let ylut = &ylut;
            sc.spawn(move || c.iter_mut().for_each(|p| *p = ylut[*p as usize]));
        }
        for c in uv.chunks_mut((uv.len().div_ceil(n) + 1) & !1) {
            let (ulut, vlut) = (&ulut, &vlut);
            sc.spawn(move || {
                for px in c.chunks_exact_mut(2) {
                    px[0] = ulut[px[0] as usize];
                    px[1] = vlut[px[1] as usize];
                }
            });
        }
    });
}

/// NV12 -> small RGBA thumbnail (BT.601 limited range, nearest sampling).
pub fn nv12_to_rgba_thumb(nv12: &[u8], w: usize, h: usize, tw: usize) -> (usize, usize, Vec<u8>) {
    let tw = tw.min(w).max(1);
    let th = ((h * tw) / w.max(1)).max(1);
    let mut out = vec![0u8; tw * th * 4];
    let (yp, uv) = nv12.split_at(w * h);
    for py in 0..th {
        let sy = py * h / th;
        for px in 0..tw {
            let sx = px * w / tw;
            let y = yp[sy * w + sx] as i32 - 16;
            let c = (sy / 2) * w + (sx / 2) * 2;
            let (u, v) = (uv[c] as i32 - 128, uv[c + 1] as i32 - 128);
            let cc = 298 * y;
            let o = (py * tw + px) * 4;
            out[o] = ((cc + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            out[o + 1] = ((cc - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            out[o + 2] = ((cc + 516 * u + 128) >> 8).clamp(0, 255) as u8;
            out[o + 3] = 255;
        }
    }
    (tw, th, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Portrait test picture: left half dark, right half bright, top rows marked.
    fn portrait(w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut y = vec![0u8; w * h];
        for r in 0..h {
            for c in 0..w {
                y[r * w + c] = if r < h / 8 { 235 } else if c < w / 2 { 40 } else { 180 };
            }
        }
        (y, vec![128; (w / 2) * (h / 2)], vec![128; (w / 2) * (h / 2)])
    }

    fn img<'a>(w: usize, h: usize, p: &'a (Vec<u8>, Vec<u8>, Vec<u8>)) -> I420<'a> {
        I420 { width: w, height: h, y: &p.0, u: &p.1, v: &p.2, stride_y: w, stride_uv: w / 2 }
    }

    #[test]
    fn plan_landscape() {
        let l = Look::default();
        assert_eq!(l.plan(1280, 720, PhoneOrientation::Portrait, false), (0, Framing::FitBlur));
        // portrait video + phone held sideways (orientation lock) -> rotate back upright
        assert_eq!(l.plan(720, 1280, PhoneOrientation::LandscapeCcw, false), (270, Framing::FitBlur));
        assert_eq!(l.plan(720, 1280, PhoneOrientation::LandscapeCw, false), (90, Framing::FitBlur));
        assert_eq!(l.plan(720, 1280, PhoneOrientation::LandscapeCcw, true), (90, Framing::FitBlur));
        // portrait video, phone upright -> crop to fill
        assert_eq!(l.plan(720, 1280, PhoneOrientation::Portrait, false), (0, Framing::Fill));
        let off = Look { landscape: false, framing: Framing::Fit, ..Look::default() };
        assert_eq!(off.plan(720, 1280, PhoneOrientation::LandscapeCcw, false), (0, Framing::Fit));
    }

    #[test]
    fn fill_crops_portrait_into_landscape() {
        let (w, h) = (360, 640);
        let p = portrait(w, h);
        let (dw, dh) = (320, 180);
        let mut out = vec![0u8; dw * dh * 3 / 2];
        render(&img(w, h, &p), &Look::default(), PhoneOrientation::Portrait, false, &mut out, dw, dh, &mut Scratch::default());
        // no black bars: left part dark, right part bright, across the whole width
        let row = &out[(dh / 2) * dw..(dh / 2 + 1) * dw];
        assert!(row[5] < 60 && row[dw - 5] > 160, "{} {}", row[5], row[dw - 5]);
    }

    #[test]
    fn rotation_moves_the_top_edge() {
        let (w, h) = (360, 640);
        let p = portrait(w, h);
        let (dw, dh) = (640, 360);
        let mut out = vec![0u8; dw * dh * 3 / 2];
        // manual 90° clockwise rotation: the bright top rows end up on the right
        let look = Look { framing: Framing::Fit, rotate: 90, ..Look::default() };
        render(&img(w, h, &p), &look, PhoneOrientation::Unknown, false, &mut out, dw, dh, &mut Scratch::default());
        let mid = &out[(dh / 2) * dw..(dh / 2 + 1) * dw];
        assert!(mid[dw - 3] > 220, "right edge {}", mid[dw - 3]);
        assert!(mid[3] < 200, "left edge {}", mid[3]);
    }

    #[test]
    fn fit_blur_has_no_black_bars() {
        let (w, h) = (360, 640);
        let p = portrait(w, h);
        let (dw, dh) = (640, 360);
        let mut out = vec![0u8; dw * dh * 3 / 2];
        let look = Look { landscape: false, ..Look::default() };
        render(&img(w, h, &p), &look, PhoneOrientation::Portrait, false, &mut out, dw, dh, &mut Scratch::default());
        let row = &out[(dh / 2) * dw..(dh / 2 + 1) * dw];
        assert!(row[10] > 20 && row[dw - 10] > 60, "{} {}", row[10], row[dw - 10]);
    }

    #[test]
    fn smoothing_keeps_edges_and_smooths_skin_noise() {
        let (w, h) = (128, 72);
        let mut nv = vec![0u8; w * h * 3 / 2];
        for y in 0..h {
            for x in 0..w {
                let base = if x < w / 2 { 150 } else { 60 };
                nv[y * w + x] = (base + if (x + y) % 2 == 0 { 6 } else { -6 }) as u8;
            }
        }
        for px in nv[w * h..].chunks_exact_mut(2) {
            px[0] = 110; // skin-like chroma
            px[1] = 150;
        }
        let before = nv.clone();
        let mut y = before[..w * h].to_vec();
        smooth_skin(&mut y, &before[w * h..], w, h, 100, &mut Scratch::default());
        let noise = |p: &[u8]| (1..30).map(|x| (p[20 * w + x] as i32 - p[20 * w + x - 1] as i32).abs()).sum::<i32>();
        assert!(noise(&y) < noise(&before) / 2, "{} vs {}", noise(&y), noise(&before));
        // the strong edge in the middle survives
        assert!(y[20 * w + w / 2 - 4] as i32 - y[20 * w + w / 2 + 4] as i32 > 60);
    }

    #[test]
    fn color_luts() {
        let mut y = vec![128u8; 4];
        let mut uv = vec![128u8, 128, 150, 100];
        color(&mut y, &mut uv, &Look { brightness: 20, saturation: -100, ..Look::default() });
        assert!(y[0] > 140);
        assert_eq!(&uv[2..], &[128, 128]);
    }

    #[test]
    #[ignore]
    fn bench_1080p() {
        let (w, h) = (1920, 1080);
        let p = (vec![120u8; w * h], vec![110u8; w * h / 4], vec![150u8; w * h / 4]);
        let mut out = vec![0u8; w * h * 3 / 2];
        let mut s = Scratch::default();
        let look = Look { smooth: 60, brightness: 10, saturation: 10, ..Look::default() };
        for (name, l) in [("plain", Look::default()), ("beauty", look)] {
            let t = std::time::Instant::now();
            for _ in 0..30 {
                render(&img(w, h, &p), &l, PhoneOrientation::Unknown, false, &mut out, w, h, &mut s);
            }
            eprintln!("{name}: {:.2} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / 30.0);
        }
    }
}
