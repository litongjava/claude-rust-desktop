//! Optional seal text detection and curved-text geometric unwrapping
//! (`PP-OCRv4_server_seal_det.onnx`).
//!
//! Official seals often combine a curved outer arc (e.g. organization name)
//! with straight inner text (e.g. "办公室" or "财务专用章"). This stage runs
//! the DBNet seal detector on either the `seal` regions found by
//! `PP-DocLayoutV4` or the full page, fits a circle to each connected
//! component to distinguish curved arcs from straight lines, polar-unwraps
//! curved arcs into horizontal strips, and returns rectified crops ready for
//! `PP-OCRv6_rec_small.onnx`.

use crate::geometry::{
    crop_quad, min_area_rect, offset_convex, order_points_clockwise, polygon_area,
    polygon_perimeter, resize_bilinear, Point,
};
use crate::image_input::BgrImage;
use anyhow::{bail, Context, Result};
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::path::Path;

pub const SEAL_DET_SERVER_FILE: &str = "PP-OCRv4_server_seal_det.onnx";
pub const SEAL_DET_MOBILE_FILE: &str = "PP-OCRv4_mobile_seal_det.onnx";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealModelPreference {
    Auto,
    Mobile,
    Server,
}

impl SealModelPreference {
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("mobile") => Self::Mobile,
            Some("server") => Self::Server,
            _ => Self::Auto,
        }
    }

    pub fn from_env() -> Self {
        let value = std::env::var("DC_OCR_SEAL_MODEL").ok();
        Self::from_env_value(value.as_deref())
    }
}

/// Detects whether the worker is running in a mobile / Android / Termux / proot
/// environment where the lightweight `PP-OCRv4_mobile_seal_det.onnx` (~4.7 MB)
/// should be preferred over the ~108 MB server model.
pub fn is_mobile_environment() -> bool {
    if cfg!(target_os = "android") {
        return true;
    }
    for key in [
        "TERMUX_VERSION",
        "ANDROID_ROOT",
        "ANDROID_DATA",
        "PROOT_TMP_DIR",
        "PROOT_NO_SECCOMP",
    ] {
        if std::env::var_os(key).is_some() {
            return true;
        }
    }
    if let Ok(prefix) = std::env::var("PREFIX") {
        if prefix.contains("com.termux") {
            return true;
        }
    }
    if let Ok(preload) = std::env::var("LD_PRELOAD") {
        let lower = preload.to_ascii_lowercase();
        if lower.contains("termux") || lower.contains("proot") {
            return true;
        }
    }
    #[cfg(target_os = "linux")]
    if Path::new("/system/build.prop").is_file() {
        return true;
    }
    false
}

/// Returns the ordered seal model filenames to try. If only one variant is
/// installed in `model_dir`, it is always loaded regardless of platform.
pub fn candidate_seal_models(
    preference: SealModelPreference,
    mobile_env: bool,
) -> [&'static str; 2] {
    match preference {
        SealModelPreference::Mobile => [SEAL_DET_MOBILE_FILE, SEAL_DET_SERVER_FILE],
        SealModelPreference::Server => [SEAL_DET_SERVER_FILE, SEAL_DET_MOBILE_FILE],
        SealModelPreference::Auto if mobile_env => [SEAL_DET_MOBILE_FILE, SEAL_DET_SERVER_FILE],
        SealModelPreference::Auto => [SEAL_DET_SERVER_FILE, SEAL_DET_MOBILE_FILE],
    }
}

const SEAL_LIMIT_SIDE: usize = 736;
const SEAL_DET_THRESHOLD: f32 = 0.2;
const SEAL_BOX_THRESHOLD: f32 = 0.5;
const SEAL_MIN_COMPONENT_PIXELS: usize = 40;
const SEAL_MAX_CANDIDATES: usize = 64;
const SEAL_UNWRAP_HEIGHT: usize = 48;
const SEAL_STRAIGHT_UNCLIP: f64 = 1.5;
const ARC_POLY_SAMPLES: usize = 12;

/// One detected seal text strip (rectified for recognition) together with its
/// contour polygon in the working-page coordinate space.
#[derive(Debug, Clone)]
pub struct SealStrip {
    pub image: BgrImage,
    pub polygon: Vec<[f32; 2]>,
    pub det_score: f32,
    pub sort_y: f32,
}

pub struct SealDetector {
    session: Session,
}

impl SealDetector {
    /// Loads the preferred seal detection model (`PP-OCRv4_server_seal_det.onnx`
    /// on desktop, `PP-OCRv4_mobile_seal_det.onnx` on Android/Termux/proot, or
    /// overridden via `DC_OCR_SEAL_MODEL=mobile|server|auto`), falling back to
    /// whichever variant is present. A missing file is silent so the optional
    /// stage never blocks default OCR.
    pub fn load(model_dir: &Path, intra_threads: usize) -> Option<Self> {
        let candidates =
            candidate_seal_models(SealModelPreference::from_env(), is_mobile_environment());
        for file_name in candidates {
            let path = model_dir.join(file_name);
            if !path.is_file() {
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    eprintln!(
                        "dc-ocr-worker: ignoring unreadable seal det model {}: {error}",
                        path.display()
                    );
                    continue;
                }
            };
            let session = match Session::builder()
                .and_then(|builder| builder.with_optimization_level(GraphOptimizationLevel::Level3))
                .and_then(|builder| builder.with_intra_threads(intra_threads.max(1)))
                .and_then(|builder| builder.with_inter_threads(1))
                .and_then(|builder| builder.commit_from_memory(&bytes))
            {
                Ok(session) => session,
                Err(error) => {
                    eprintln!(
                        "dc-ocr-worker: ignoring seal det model {}: {error}",
                        path.display()
                    );
                    continue;
                }
            };
            eprintln!("dc-ocr-worker: optional seal detection model loaded ({file_name})");
            return Some(Self { session });
        }
        None
    }

    /// Detects seal text contours inside `crop` (which starts at `(offset_x,
    /// offset_y)` on the working page), geometrically unwraps curved arcs into
    /// horizontal strips, and returns strips sorted top-to-bottom.
    pub fn detect_and_unwrap(
        &mut self,
        crop: &BgrImage,
        offset_x: f32,
        offset_y: f32,
    ) -> Result<Vec<SealStrip>> {
        if crop.width < 8 || crop.height < 8 {
            return Ok(Vec::new());
        }
        let (tensor_data, in_w, in_h) = seal_det_input(crop);
        let input = Tensor::from_array(([1usize, 3, in_h, in_w], tensor_data))
            .context("seal detection input tensor failed")?;
        let input_name = self
            .session
            .inputs
            .first()
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "x".to_owned());
        let outputs = self
            .session
            .run(ort::inputs![input_name.as_str() => input])
            .context("seal detection inference failed")?;
        let output = outputs
            .get("fetch_name_0")
            .or_else(|| outputs.get("output"))
            .or_else(|| (outputs.len() > 0).then(|| &outputs[0]))
            .context("seal detection model returned no output")?;
        let (shape, prob) = output
            .try_extract_tensor::<f32>()
            .context("seal detection output is not float32")?;
        let dims = shape.as_ref();
        if dims.len() != 4 || dims[0] as usize != 1 || dims[1] as usize != 1 {
            bail!("unexpected seal detection output shape {dims:?}");
        }
        let (map_h, map_w) = (dims[2] as usize, dims[3] as usize);
        if prob.len() < map_h * map_w {
            bail!("seal detection output is shorter than its shape");
        }
        let prob_slice = &prob[..map_h * map_w];
        let components = extract_components(prob_slice, map_w, map_h);
        let scale_x = crop.width as f64 / map_w as f64;
        let scale_y = crop.height as f64 / map_h as f64;

        let mut strips = Vec::new();
        for (pixels, mean_score) in components {
            if mean_score < SEAL_BOX_THRESHOLD {
                continue;
            }
            let pts: Vec<(f64, f64)> = pixels
                .iter()
                .map(|&(x, y)| ((x as f64 + 0.5) * scale_x, (y as f64 + 0.5) * scale_y))
                .collect();
            if let Some(arc) = classify_curved_arc(&pts) {
                let (strip_img, local_poly) = unwrap_curved_arc(crop, &arc);
                if strip_img.width >= 8 && strip_img.height >= 8 {
                    let sort_y = local_poly
                        .iter()
                        .map(|p| p[1])
                        .fold(f32::INFINITY, f32::min)
                        + offset_y;
                    let polygon = local_poly
                        .into_iter()
                        .map(|[x, y]| [x + offset_x, y + offset_y])
                        .collect();
                    strips.push(SealStrip {
                        image: strip_img,
                        polygon,
                        det_score: mean_score,
                        sort_y,
                    });
                }
            } else if let Some((strip_img, local_poly)) = crop_straight_component(crop, &pts) {
                let sort_y = local_poly
                    .iter()
                    .map(|p| p[1])
                    .fold(f32::INFINITY, f32::min)
                    + offset_y;
                let polygon = local_poly
                    .into_iter()
                    .map(|[x, y]| [x + offset_x, y + offset_y])
                    .collect();
                strips.push(SealStrip {
                    image: strip_img,
                    polygon,
                    det_score: mean_score,
                    sort_y,
                });
            }
        }
        strips.sort_by(|a, b| {
            a.sort_y
                .partial_cmp(&b.sort_y)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(strips)
    }
}

/// Resizes `crop` so its long side is `SEAL_LIMIT_SIDE` (aligned to 32 px) and
/// normalizes BGR channels with ImageNet mean/std into NCHW float32.
fn seal_det_input(crop: &BgrImage) -> (Vec<f32>, usize, usize) {
    let long_side = crop.width.max(crop.height).max(1) as f64;
    let scale = SEAL_LIMIT_SIDE as f64 / long_side;
    let in_w = (((crop.width as f64 * scale) / 32.0).round() as usize * 32).max(32);
    let in_h = (((crop.height as f64 * scale) / 32.0).round() as usize * 32).max(32);
    let resized = resize_bilinear(crop, in_w, in_h);

    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    let plane = in_w * in_h;
    let mut data = vec![0.0f32; 3 * plane];
    for i in 0..plane {
        let base = i * 3;
        for c in 0..3 {
            let v = f32::from(resized.pixels[base + c]) / 255.0;
            data[c * plane + i] = (v - MEAN[c]) / STD[c];
        }
    }
    (data, in_w, in_h)
}

/// Extracts 8-connected components above `SEAL_DET_THRESHOLD`, returning
/// subsampled pixel coordinates (step 2 for large maps) and mean probability.
fn extract_components(prob: &[f32], w: usize, h: usize) -> Vec<(Vec<(usize, usize)>, f32)> {
    let step = if w.max(h) >= 400 { 2usize } else { 1usize };
    let gw = w.div_ceil(step);
    let gh = h.div_ceil(step);
    let mut visited = vec![false; gw * gh];
    let mut queue = VecDeque::new();
    let mut out = Vec::new();
    let min_pixels = if step == 2 {
        SEAL_MIN_COMPONENT_PIXELS / 2
    } else {
        SEAL_MIN_COMPONENT_PIXELS
    };

    for gy in 0..gh {
        for gx in 0..gw {
            let idx = gy * gw + gx;
            if visited[idx] {
                continue;
            }
            let px = (gx * step).min(w - 1);
            let py = (gy * step).min(h - 1);
            if prob[py * w + px] <= SEAL_DET_THRESHOLD {
                continue;
            }
            visited[idx] = true;
            queue.push_back((gx, gy));
            let mut pts = Vec::new();
            let mut sum = 0.0f64;
            while let Some((cx, cy)) = queue.pop_front() {
                let rx = (cx * step).min(w - 1);
                let ry = (cy * step).min(h - 1);
                pts.push((rx, ry));
                sum += f64::from(prob[ry * w + rx]);
                for (dx, dy) in [
                    (-1i32, -1i32),
                    (0, -1),
                    (1, -1),
                    (-1, 0),
                    (1, 0),
                    (-1, 1),
                    (0, 1),
                    (1, 1),
                ] {
                    let nx = cx as i32 + dx;
                    let ny = cy as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= gw as i32 || ny >= gh as i32 {
                        continue;
                    }
                    let nidx = ny as usize * gw + nx as usize;
                    if visited[nidx] {
                        continue;
                    }
                    let nrx = (nx as usize * step).min(w - 1);
                    let nry = (ny as usize * step).min(h - 1);
                    if prob[nry * w + nrx] > SEAL_DET_THRESHOLD {
                        visited[nidx] = true;
                        queue.push_back((nx as usize, ny as usize));
                    }
                }
            }
            if pts.len() >= min_pixels {
                let mean = (sum / pts.len() as f64) as f32;
                out.push((pts, mean));
                if out.len() >= SEAL_MAX_CANDIDATES {
                    return out;
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct CurvedArc {
    cx: f64,
    cy: f64,
    r_mid: f64,
    r_in: f64,
    r_out: f64,
    start_ang: f64,
    span: f64,
    /// True when the arc sits on the bottom of the seal so characters are
    /// upright when read counter-clockwise (left to right along the bottom).
    bottom_arc: bool,
}

/// Algebraic Kasa circle fit: minimizes `sum((x - cx)^2 + (y - cy)^2 - r^2)^2`.
fn fit_circle_kasa(pts: &[(f64, f64)]) -> Option<(f64, f64, f64)> {
    if pts.len() < 6 {
        return None;
    }
    let n = pts.len() as f64;
    let mut sx = 0.0;
    let mut sy = 0.0;
    let mut sxx = 0.0;
    let mut syy = 0.0;
    let mut sxy = 0.0;
    let mut sxb = 0.0;
    let mut syb = 0.0;
    let mut sb = 0.0;
    for &(x, y) in pts {
        let b = x * x + y * y;
        sx += x;
        sy += y;
        sxx += x * x;
        syy += y * y;
        sxy += x * y;
        sxb += x * b;
        syb += y * b;
        sb += b;
    }
    // Solve [2*sxx, 2*sxy, sx; 2*sxy, 2*syy, sy; 2*sx, 2*sy, n] * [cx, cy, c]^T = [sxb, syb, sb]^T
    let a = [
        [2.0 * sxx, 2.0 * sxy, sx],
        [2.0 * sxy, 2.0 * syy, sy],
        [2.0 * sx, 2.0 * sy, n],
    ];
    let rhs = [sxb, syb, sb];
    let sol = solve_3x3(a, rhs)?;
    let (cx, cy, c) = (sol[0], sol[1], sol[2]);
    let r_sq = c + cx * cx + cy * cy;
    if !r_sq.is_finite() || r_sq <= 1.0 {
        return None;
    }
    Some((cx, cy, r_sq.sqrt()))
}

fn solve_3x3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for col in 0..3 {
        let mut pivot_row = col;
        let mut pivot_val = a[col][col].abs();
        for row in (col + 1)..3 {
            let v = a[row][col].abs();
            if v > pivot_val {
                pivot_val = v;
                pivot_row = row;
            }
        }
        if pivot_val < 1e-9 {
            return None;
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
            b.swap(col, pivot_row);
        }
        let pivot = a[col][col];
        for row in (col + 1)..3 {
            let factor = a[row][col] / pivot;
            for k in col..3 {
                a[row][k] -= factor * a[col][k];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0; 3];
    for row in (0..3).rev() {
        let mut sum = b[row];
        for k in (row + 1)..3 {
            sum -= a[row][k] * x[k];
        }
        x[row] = sum / a[row][row];
        if !x[row].is_finite() {
            return None;
        }
    }
    Some(x)
}

fn classify_curved_arc(pts: &[(f64, f64)]) -> Option<CurvedArc> {
    let (cx, cy, r_mid) = fit_circle_kasa(pts)?;
    if r_mid < 12.0 {
        return None;
    }
    let mut radii: Vec<f64> = pts
        .iter()
        .map(|&(x, y)| (x - cx).hypot(y - cy))
        .collect();
    radii.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let r_min = radii[(radii.len() as f64 * 0.02) as usize];
    let r_max = radii[((radii.len() - 1) as f64 * 0.98) as usize];
    // Reject filled/straight blobs that cover the fitted center or have huge
    // radial spread relative to the fitted radius.
    if r_min / r_mid < 0.30 || (r_max - r_min) / r_mid > 1.15 {
        return None;
    }

    let mut angles: Vec<f64> = pts
        .iter()
        .map(|&(x, y)| (y - cy).atan2(x - cx))
        .collect();
    angles.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut max_gap = 0.0f64;
    let mut gap_idx = 0usize;
    for i in 0..angles.len() {
        let next = if i + 1 < angles.len() {
            angles[i + 1]
        } else {
            angles[0] + 2.0 * PI
        };
        let gap = next - angles[i];
        if gap > max_gap {
            max_gap = gap;
            gap_idx = i;
        }
    }
    let (mut start_ang, span) = if max_gap < 0.25 {
        // Near-complete 360-degree ring: start at bottom (90 deg) and sweep CW.
        if r_min / r_mid < 0.45 {
            return None;
        }
        (PI / 2.0, 2.0 * PI)
    } else {
        let start = angles[(gap_idx + 1) % angles.len()];
        let raw_span = (2.0 * PI - max_gap).max(0.0);
        if raw_span < 0.75 {
            return None;
        }
        let pad_ang = (max_gap * 0.25).min(0.18);
        (start - pad_ang, (raw_span + 2.0 * pad_ang).min(2.0 * PI))
    };

    let band = (r_max - r_min).max(4.0);
    let r_in = (r_min - band * 0.35).max(1.0);
    let r_out = r_max + band * 0.35;

    // Determine whether the arc is centered on the bottom half (sin > 0.35)
    // and shorter than 180 deg, which indicates bottom-curved text that reads
    // left-to-right counter-clockwise.
    let mid_ang = start_ang + span * 0.5;
    let bottom_arc = span < PI * 1.1 && mid_ang.sin() > 0.35;
    if bottom_arc {
        start_ang = start_ang.rem_euclid(2.0 * PI);
    }

    Some(CurvedArc {
        cx,
        cy,
        r_mid,
        r_in,
        r_out,
        start_ang,
        span,
        bottom_arc,
    })
}

fn unwrap_curved_arc(crop: &BgrImage, arc: &CurvedArc) -> (BgrImage, Vec<[f32; 2]>) {
    let band = (arc.r_out - arc.r_in).max(1.0);
    let arc_len = arc.r_mid * arc.span;
    let out_h = SEAL_UNWRAP_HEIGHT;
    let out_w = ((arc_len * (out_h as f64 / band)).round() as usize).clamp(48, 2048);

    let mut pixels = vec![255u8; out_w * out_h * 3];
    for row in 0..out_h {
        let v = if out_h > 1 {
            row as f64 / (out_h - 1) as f64
        } else {
            0.5
        };
        let r = if arc.bottom_arc {
            arc.r_in + (arc.r_out - arc.r_in) * v
        } else {
            arc.r_out - (arc.r_out - arc.r_in) * v
        };
        for col in 0..out_w {
            let u = if out_w > 1 {
                col as f64 / (out_w - 1) as f64
            } else {
                0.5
            };
            let ang = if arc.bottom_arc {
                arc.start_ang + arc.span * (1.0 - u)
            } else {
                arc.start_ang + arc.span * u
            };
            let sx = arc.cx + r * ang.cos();
            let sy = arc.cy + r * ang.sin();
            let bgr = sample_bilinear_clamped(crop, sx, sy);
            let dst = (row * out_w + col) * 3;
            pixels[dst] = bgr[0];
            pixels[dst + 1] = bgr[1];
            pixels[dst + 2] = bgr[2];
        }
    }

    // Build a closed multi-point polygon along outer arc then inner arc.
    let mut polygon = Vec::with_capacity(ARC_POLY_SAMPLES * 2);
    for i in 0..ARC_POLY_SAMPLES {
        let t = i as f64 / (ARC_POLY_SAMPLES - 1) as f64;
        let ang = arc.start_ang + arc.span * t;
        polygon.push([
            (arc.cx + arc.r_out * ang.cos()) as f32,
            (arc.cy + arc.r_out * ang.sin()) as f32,
        ]);
    }
    for i in (0..ARC_POLY_SAMPLES).rev() {
        let t = i as f64 / (ARC_POLY_SAMPLES - 1) as f64;
        let ang = arc.start_ang + arc.span * t;
        polygon.push([
            (arc.cx + arc.r_in * ang.cos()) as f32,
            (arc.cy + arc.r_in * ang.sin()) as f32,
        ]);
    }

    (
        BgrImage {
            width: out_w,
            height: out_h,
            pixels,
        },
        polygon,
    )
}

fn sample_bilinear_clamped(image: &BgrImage, x: f64, y: f64) -> [u8; 3] {
    let sx = x.clamp(0.0, (image.width - 1) as f64);
    let sy = y.clamp(0.0, (image.height - 1) as f64);
    let x0 = sx.floor() as usize;
    let y0 = sy.floor() as usize;
    let x1 = (x0 + 1).min(image.width - 1);
    let y1 = (y0 + 1).min(image.height - 1);
    let fx = sx - x0 as f64;
    let fy = sy - y0 as f64;
    let mut out = [0u8; 3];
    for c in 0..3 {
        let p00 = f64::from(image.pixels[(y0 * image.width + x0) * 3 + c]);
        let p01 = f64::from(image.pixels[(y0 * image.width + x1) * 3 + c]);
        let p10 = f64::from(image.pixels[(y1 * image.width + x0) * 3 + c]);
        let p11 = f64::from(image.pixels[(y1 * image.width + x1) * 3 + c]);
        let top = p00 + (p01 - p00) * fx;
        let bot = p10 + (p11 - p10) * fx;
        out[c] = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn crop_straight_component(
    crop: &BgrImage,
    pts: &[(f64, f64)],
) -> Option<(BgrImage, Vec<[f32; 2]>)> {
    let geom_pts: Vec<Point> = pts.iter().map(|&(x, y)| Point::new(x, y)).collect();
    let (quad, shorter) = min_area_rect(&geom_pts);
    if shorter < 4.0 {
        return None;
    }
    let distance = polygon_area(&quad) * SEAL_STRAIGHT_UNCLIP / polygon_perimeter(&quad).max(1.0);
    let expanded = offset_convex(&quad, distance);
    let (expanded_quad, shorter) = min_area_rect(&expanded);
    if shorter < 5.0 {
        return None;
    }
    let mut ordered = order_points_clockwise(&expanded_quad);
    for p in &mut ordered {
        p.x = p.x.clamp(0.0, crop.width as f64);
        p.y = p.y.clamp(0.0, crop.height as f64);
    }
    let stripped = crop_quad(crop, &ordered);
    if stripped.width < 8 || stripped.height < 8 {
        return None;
    }
    let poly = ordered
        .iter()
        .map(|p| [p.x as f32, p.y as f32])
        .collect();
    Some((stripped, poly))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_model_returns_none() {
        let dir = std::env::temp_dir().join("dc-ocr-seal-missing-test");
        assert!(SealDetector::load(&dir, 1).is_none());
    }

    #[test]
    fn seal_model_candidates_follow_platform_and_override() {
        assert_eq!(
            candidate_seal_models(SealModelPreference::Auto, false),
            [SEAL_DET_SERVER_FILE, SEAL_DET_MOBILE_FILE]
        );
        assert_eq!(
            candidate_seal_models(SealModelPreference::Auto, true),
            [SEAL_DET_MOBILE_FILE, SEAL_DET_SERVER_FILE]
        );
        assert_eq!(
            candidate_seal_models(SealModelPreference::Mobile, false),
            [SEAL_DET_MOBILE_FILE, SEAL_DET_SERVER_FILE]
        );
        assert_eq!(
            candidate_seal_models(SealModelPreference::Server, true),
            [SEAL_DET_SERVER_FILE, SEAL_DET_MOBILE_FILE]
        );
        assert_eq!(
            SealModelPreference::from_env_value(Some("MOBILE")),
            SealModelPreference::Mobile
        );
        assert_eq!(
            SealModelPreference::from_env_value(Some("server")),
            SealModelPreference::Server
        );
        assert_eq!(
            SealModelPreference::from_env_value(None),
            SealModelPreference::Auto
        );
    }

    #[test]
    fn kasa_circle_fit_recovers_center_and_radius() {
        let cx_true = 110.0;
        let cy_true = 105.0;
        let r_true = 56.0;
        let mut pts = Vec::new();
        for i in 0..100 {
            // Top 240-degree arc
            let ang = -PI * 1.15 + (i as f64 / 99.0) * (PI * 1.3);
            pts.push((cx_true + r_true * ang.cos(), cy_true + r_true * ang.sin()));
        }
        let (cx, cy, r) = fit_circle_kasa(&pts).expect("circle fit should succeed");
        assert!((cx - cx_true).abs() < 0.5, "cx={cx}");
        assert!((cy - cy_true).abs() < 0.5, "cy={cy}");
        assert!((r - r_true).abs() < 0.5, "r={r}");
    }

    #[test]
    fn curved_arc_unwraps_into_horizontal_strip_and_polygon() {
        let mut pts = Vec::new();
        for ri in [48.0, 56.0, 64.0] {
            for i in 0..80 {
                let ang = -PI * 1.1 + (i as f64 / 79.0) * (PI * 1.2);
                pts.push((100.0 + ri * ang.cos(), 100.0 + ri * ang.sin()));
            }
        }
        let arc = classify_curved_arc(&pts).expect("should classify as curved arc");
        assert!(!arc.bottom_arc);
        let img = BgrImage {
            width: 200,
            height: 200,
            pixels: vec![200u8; 200 * 200 * 3],
        };
        let (strip, poly) = unwrap_curved_arc(&img, &arc);
        assert_eq!(strip.height, SEAL_UNWRAP_HEIGHT);
        assert!(strip.width > strip.height * 2, "width={}", strip.width);
        assert_eq!(poly.len(), ARC_POLY_SAMPLES * 2);
    }
}
