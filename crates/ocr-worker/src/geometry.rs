//! Pure-Rust geometry shared by detection and cropping.
//!
//! This mirrors the reference OpenCV operations closely enough for parity
//! comparisons: 32-pixel-aligned resizing, letterbox padding bookkeeping,
//! minimum-area rectangles from a convex hull, convex polygon offset, box
//! scores on the probability map, and perspective cropping with bicubic
//! sampling and replicated borders.

use crate::image_input::BgrImage;

#[derive(Debug, Clone, Copy, Default)]
pub struct Transform {
    pub ratio_h: f64,
    pub ratio_w: f64,
    pub pad_top: usize,
    /// Extra upscale applied after padding. Boxes are divided by it before
    /// the padding and ratio are undone.
    pub scale: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

pub type Quad = [Point; 4];

fn round_to_32(value: f64) -> usize {
    ((value / 32.0).round() * 32.0).max(32.0) as usize
}

pub(crate) fn resize_bilinear(image: &BgrImage, width: usize, height: usize) -> BgrImage {
    if width == image.width && height == image.height {
        return image.clone();
    }
    let mut pixels = vec![0u8; width * height * 3];
    let scale_x = image.width as f64 / width as f64;
    let scale_y = image.height as f64 / height as f64;
    for y in 0..height {
        let src_y = ((y as f64 + 0.5) * scale_y - 0.5).clamp(0.0, image.height as f64 - 1.0);
        let y0 = src_y.floor() as usize;
        let y1 = (y0 + 1).min(image.height - 1);
        let fy = src_y - y0 as f64;
        for x in 0..width {
            let src_x = ((x as f64 + 0.5) * scale_x - 0.5).clamp(0.0, image.width as f64 - 1.0);
            let x0 = src_x.floor() as usize;
            let x1 = (x0 + 1).min(image.width - 1);
            let fx = src_x - x0 as f64;
            let dst = (y * width + x) * 3;
            for channel in 0..3 {
                let p00 = f64::from(image.pixels[(y0 * image.width + x0) * 3 + channel]);
                let p01 = f64::from(image.pixels[(y0 * image.width + x1) * 3 + channel]);
                let p10 = f64::from(image.pixels[(y1 * image.width + x0) * 3 + channel]);
                let p11 = f64::from(image.pixels[(y1 * image.width + x1) * 3 + channel]);
                let top = p00 + (p01 - p00) * fx;
                let bottom = p10 + (p11 - p10) * fx;
                pixels[dst + channel] = (top + (bottom - top) * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    BgrImage {
        width,
        height,
        pixels,
    }
}

/// Proportionally shrinks the long side to `max_side`, rounding both axes to a
/// multiple of 32. Returns the new image and the original/resized ratio.
pub fn reduce_max_side(image: BgrImage, max_side: usize) -> (BgrImage, f64, f64) {
    let (width, height) = (image.width, image.height);
    let ratio = if width.max(height) > max_side {
        max_side as f64 / width.max(height) as f64
    } else {
        1.0
    };
    let resize_w = round_to_32(width as f64 * ratio);
    let resize_h = round_to_32(height as f64 * ratio);
    let resized = resize_bilinear(&image, resize_w, resize_h);
    let ratio_h = height as f64 / resize_h as f64;
    let ratio_w = width as f64 / resize_w as f64;
    (resized, ratio_h, ratio_w)
}

/// Proportionally grows the short side to `min_side` before the 32-pixel
/// alignment. Returns the new image and the original/resized ratio.
pub fn increase_min_side(image: BgrImage, min_side: usize) -> (BgrImage, f64, f64) {
    let (width, height) = (image.width, image.height);
    let ratio = if width.min(height) < min_side {
        min_side as f64 / width.min(height) as f64
    } else {
        1.0
    };
    let resize_w = round_to_32(width as f64 * ratio);
    let resize_h = round_to_32(height as f64 * ratio);
    let resized = resize_bilinear(&image, resize_w, resize_h);
    let ratio_h = height as f64 / resize_h as f64;
    let ratio_w = width as f64 / resize_w as f64;
    (resized, ratio_h, ratio_w)
}

/// The reference whole-image bounds pass: shrink above 2000, then grow below
/// 30. Both steps re-align to 32 pixels and report their own ratio.
pub fn resize_within_bounds(
    image: BgrImage,
    min_side: usize,
    max_side: usize,
) -> (BgrImage, Transform) {
    let (image, ratio_h, ratio_w) = if image.width.max(image.height) > max_side {
        reduce_max_side(image, max_side)
    } else {
        (image, 1.0, 1.0)
    };
    let (image, ratio_h, ratio_w) = if image.width.min(image.height) < min_side {
        let (image, inner_h, inner_w) = increase_min_side(image, min_side);
        (image, ratio_h * inner_h, ratio_w * inner_w)
    } else {
        (image, ratio_h, ratio_w)
    };
    (
        image,
        Transform {
            ratio_h,
            ratio_w,
            pad_top: 0,
            scale: 1.0,
        },
    )
}

/// Adds symmetric black bands when the image is very short or extremely wide.
pub fn apply_vertical_padding(
    image: BgrImage,
    transform: Transform,
    width_height_ratio: f64,
    min_height: usize,
) -> (BgrImage, Transform) {
    let (height, width) = (image.height, image.width);
    let use_limit_ratio = width as f64 / height as f64 > width_height_ratio;
    if height > min_height && !use_limit_ratio {
        return (image, transform);
    }
    let new_height = ((width as f64 / width_height_ratio).max(min_height as f64) * 2.0) as usize;
    let pad = new_height.saturating_sub(height) / 2;
    if pad == 0 {
        return (image, transform);
    }
    let padded_height = height + pad * 2;
    let mut pixels = vec![0u8; width * padded_height * 3];
    pixels[pad * width * 3..(pad + height) * width * 3]
        .copy_from_slice(&image.pixels[..width * height * 3]);
    (
        BgrImage {
            width,
            height: padded_height,
            pixels,
        },
        Transform {
            pad_top: transform.pad_top + pad,
            ..transform
        },
    )
}

/// Maps a point from the unrotated image into the clockwise-rotated one.
/// Exposed for the rotation round-trip tests.
#[cfg(test)]
fn rotate_point_cw(x: f64, y: f64, width: usize, height: usize, degrees: u16) -> (f64, f64) {
    match degrees % 360 {
        90 => (height as f64 - 1.0 - y, x),
        180 => (width as f64 - 1.0 - x, height as f64 - 1.0 - y),
        270 => (y, width as f64 - 1.0 - x),
        _ => (x, y),
    }
}

/// Rotates an image clockwise by 0, 90, 180 or 270 degrees.
pub fn rotate_image_cw(image: &BgrImage, degrees: u16) -> BgrImage {
    let (width, height) = (image.width, image.height);
    let (new_width, new_height) = match degrees % 360 {
        0 => return image.clone(),
        180 => (width, height),
        90 | 270 => (height, width),
        _ => return image.clone(),
    };
    let mut pixels = vec![0u8; new_width * new_height * 3];
    for y in 0..new_height {
        for x in 0..new_width {
            // Inverse of the rotation, so every destination pixel is written
            // exactly once.
            let (source_x, source_y) = match degrees % 360 {
                90 => (y, height - 1 - x),
                180 => (width - 1 - x, height - 1 - y),
                _ => (width - 1 - y, x),
            };
            let source = (source_y * width + source_x) * 3;
            let destination = (y * new_width + x) * 3;
            pixels[destination..destination + 3].copy_from_slice(&image.pixels[source..source + 3]);
        }
    }
    BgrImage {
        width: new_width,
        height: new_height,
        pixels,
    }
}

/// Maps a quad from a clockwise-rotated image back to the unrotated one.
///
/// `original_width` and `original_height` describe the image *before* the
/// rotation, so `Line.quad` stays in source-image pixels for the host.
pub fn unrotate_quad(
    quad: Quad,
    original_width: usize,
    original_height: usize,
    degrees: u16,
) -> Quad {
    let max_x = original_width.saturating_sub(1) as f64;
    let max_y = original_height.saturating_sub(1) as f64;
    let mut out = quad;
    for point in &mut out {
        let (x, y) = (point.x, point.y);
        let (x, y) = match degrees % 360 {
            // The rotated pixel (x, y) holds source pixel (y, height-1-x).
            90 => (y, max_y - x),
            180 => (max_x - x, max_y - y),
            // The rotated pixel (x, y) holds source pixel (width-1-y, x).
            270 => (max_x - y, x),
            _ => (x, y),
        };
        point.x = x.clamp(0.0, max_x);
        point.y = y.clamp(0.0, max_y);
    }
    out
}

/// The aligned detection input size, without allocating or resizing anything.
///
/// Callers check the pixel budget with this before [`det_input`] allocates the
/// image and the normalized CHW tensor.
pub fn det_input_size(width: usize, height: usize, limit_side: usize) -> Option<(usize, usize)> {
    let ratio = if width.min(height) < limit_side {
        limit_side as f64 / width.min(height).max(1) as f64
    } else {
        1.0
    };
    let resize_w = round_to_32(width as f64 * ratio);
    let resize_h = round_to_32(height as f64 * ratio);
    (resize_w > 0 && resize_h > 0).then_some((resize_w, resize_h))
}

/// Detection input: grow the short side to `limit_side`, align both axes to
/// 32 pixels, and return normalized CHW float32 BGR data.
pub fn det_input(image: &BgrImage, limit_side: usize) -> Option<(Vec<f32>, usize, usize)> {
    let (resize_w, resize_h) = det_input_size(image.width, image.height, limit_side)?;
    let resized = resize_bilinear(image, resize_w, resize_h);
    let mut data = vec![0f32; 3 * resize_w * resize_h];
    for y in 0..resize_h {
        for x in 0..resize_w {
            let src = (y * resize_w + x) * 3;
            let dst = y * resize_w + x;
            for channel in 0..3 {
                // mean/std are both 0.5 in the reference configuration.
                data[channel * resize_w * resize_h + dst] =
                    f32::from(resized.pixels[src + channel]) / 127.5 - 1.0;
            }
        }
    }
    Some((data, resize_w, resize_h))
}

/// Resizes with bicubic sampling. Used to enlarge a small cropped region
/// before detection; the reference pipeline itself only uses bilinear resize.
pub fn resize_bicubic(image: &BgrImage, width: usize, height: usize) -> BgrImage {
    if width == image.width && height == image.height {
        return image.clone();
    }
    let scale_x = image.width as f64 / width as f64;
    let scale_y = image.height as f64 / height as f64;
    let mut pixels = vec![0u8; width * height * 3];
    for y in 0..height {
        let source_y = ((y as f64 + 0.5) * scale_y - 0.5).clamp(0.0, image.height as f64 - 1.0);
        for x in 0..width {
            let source_x = ((x as f64 + 0.5) * scale_x - 0.5).clamp(0.0, image.width as f64 - 1.0);
            let destination = (y * width + x) * 3;
            for channel in 0..3 {
                pixels[destination + channel] = sample_bicubic(image, source_x, source_y, channel);
            }
        }
    }
    BgrImage {
        width,
        height,
        pixels,
    }
}

/// Maps boxes from the padded, resized working image back to the source.
///
/// The reference undoes recorded operations in reverse order: remove the
/// letterbox offset first, then apply the resize ratio. Doing the arithmetic
/// the other way round shifts every box by `pad_top * ratio`.
pub fn map_boxes_to_original(
    boxes: &mut [Quad],
    transform: Transform,
    orientation_width: usize,
    orientation_height: usize,
) -> Vec<Quad> {
    let mut mapped = Vec::with_capacity(boxes.len());
    let scale = if transform.scale > 0.0 {
        transform.scale
    } else {
        1.0
    };
    for quad in boxes.iter_mut() {
        for point in quad.iter_mut() {
            point.x /= scale;
            point.y /= scale;
            point.y -= transform.pad_top as f64;
            point.x *= transform.ratio_w;
            point.y *= transform.ratio_h;
            point.x = point
                .x
                .clamp(0.0, orientation_width.saturating_sub(1) as f64);
            point.y = point
                .y
                .clamp(0.0, orientation_height.saturating_sub(1) as f64);
        }
        mapped.push(*quad);
    }
    mapped
}

/// Orders four points as top-left, top-right, bottom-right, bottom-left.
pub fn order_points_clockwise(points: &[Point]) -> Quad {
    let mut by_x = points.to_vec();
    by_x.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    let mut left = vec![by_x[0], by_x[1]];
    let mut right = vec![by_x[2], by_x[3]];
    left.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
    right.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
    [left[0], right[0], right[1], left[1]]
}

pub fn clip_quad(quad: Quad, width: usize, height: usize) -> Quad {
    let mut out = quad;
    for point in &mut out {
        point.x = point.x.max(0.0).min(width.saturating_sub(1) as f64);
        point.y = point.y.max(0.0).min(height.saturating_sub(1) as f64);
    }
    out
}

pub fn quad_width(quad: &Quad) -> f64 {
    distance(quad[0], quad[1]).max(distance(quad[2], quad[3]))
}

pub fn quad_height(quad: &Quad) -> f64 {
    distance(quad[0], quad[3]).max(distance(quad[1], quad[2]))
}

fn distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

pub fn polygon_area(points: &[Point]) -> f64 {
    let mut area = 0.0;
    for index in 0..points.len() {
        let a = points[index];
        let b = points[(index + 1) % points.len()];
        area += a.x * b.y - b.x * a.y;
    }
    area.abs() / 2.0
}

pub fn polygon_perimeter(points: &[Point]) -> f64 {
    let mut perimeter = 0.0;
    for index in 0..points.len() {
        perimeter += distance(points[index], points[(index + 1) % points.len()]);
    }
    perimeter
}

fn convex_hull(points: &[Point]) -> Vec<Point> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| {
        a.x.partial_cmp(&b.x)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
    });
    let cross =
        |o: Point, a: Point, b: Point| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut lower: Vec<Point> = Vec::new();
    for point in &sorted {
        while lower.len() >= 2
            && cross(lower[lower.len() - 2], lower[lower.len() - 1], *point) <= 0.0
        {
            lower.pop();
        }
        lower.push(*point);
    }
    let mut upper: Vec<Point> = Vec::new();
    for point in sorted.iter().rev() {
        while upper.len() >= 2
            && cross(upper[upper.len() - 2], upper[upper.len() - 1], *point) <= 0.0
        {
            upper.pop();
        }
        upper.push(*point);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    if lower.len() < 3 {
        sorted
    } else {
        lower
    }
}

/// Minimum-area enclosing rectangle via rotating calipers. Returns the four
/// corners in top-left, top-right, bottom-right, bottom-left order and the
/// shorter side length.
pub fn min_area_rect(points: &[Point]) -> (Quad, f64) {
    let hull = convex_hull(points);
    if hull.len() < 3 {
        return axis_aligned_rect(&hull);
    }
    let mut best_area = f64::INFINITY;
    let mut best: Option<(Point, Point, f64, f64, f64, f64)> = None;
    for index in 0..hull.len() {
        let a = hull[index];
        let b = hull[(index + 1) % hull.len()];
        let edge = distance(a, b);
        if edge <= f64::EPSILON {
            continue;
        }
        let ux = (b.x - a.x) / edge;
        let uy = (b.y - a.y) / edge;
        let vx = -uy;
        let vy = ux;
        let (mut min_u, mut max_u, mut min_v, mut max_v) = (
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        );
        for point in &hull {
            let dot_u = point.x * ux + point.y * uy;
            let dot_v = point.x * vx + point.y * vy;
            min_u = min_u.min(dot_u);
            max_u = max_u.max(dot_u);
            min_v = min_v.min(dot_v);
            max_v = max_v.max(dot_v);
        }
        let area = (max_u - min_u) * (max_v - min_v);
        if area < best_area {
            best_area = area;
            best = Some((
                Point::new(ux, uy),
                Point::new(vx, vy),
                min_u,
                max_u,
                min_v,
                max_v,
            ));
        }
    }
    let Some((u, v, min_u, max_u, min_v, max_v)) = best else {
        // Every hull edge is degenerate (all points coincide); the rotating
        // calipers have no direction to use, so reuse the bounding box.
        return axis_aligned_rect(&hull);
    };
    let corners = [
        (min_u, min_v),
        (max_u, min_v),
        (max_u, max_v),
        (min_u, max_v),
    ]
    .map(|(dot_u, dot_v)| Point::new(u.x * dot_u + v.x * dot_v, u.y * dot_u + v.y * dot_v));
    let quad = order_points_clockwise(&corners);
    let shorter = quad_width(&quad).min(quad_height(&quad));
    (quad, shorter)
}

fn axis_aligned_rect(points: &[Point]) -> (Quad, f64) {
    if points.is_empty() {
        return ([Point::new(0.0, 0.0); 4], 0.0);
    }
    let (xs, ys): (Vec<f64>, Vec<f64>) = (
        points.iter().map(|p| p.x).collect(),
        points.iter().map(|p| p.y).collect(),
    );
    let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min_y = ys.iter().copied().fold(f64::INFINITY, f64::min);
    let max_y = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let quad = [
        Point::new(min_x, min_y),
        Point::new(max_x, min_y),
        Point::new(max_x, max_y),
        Point::new(min_x, max_y),
    ];
    (quad, (max_x - min_x).min(max_y - min_y))
}

/// Offsets a convex polygon outward by `distance`. The reference uses a
/// round-join Clipper offset; miter joins differ only at sharp corners and
/// are stable for the near-rectangular DB boxes this pipeline receives.
pub fn offset_convex(quad: &Quad, distance: f64) -> Quad {
    if distance <= 0.0 {
        return *quad;
    }
    let mut offset_lines = [(Point::new(0.0, 0.0), Point::new(0.0, 0.0)); 4];
    for index in 0..4 {
        let a = quad[index];
        let b = quad[(index + 1) % 4];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let length = (dx * dx + dy * dy).sqrt();
        if length <= f64::EPSILON {
            return *quad;
        }
        // With points ordered clockwise in screen coordinates (y down), this
        // normal points away from the polygon interior.
        let nx = dy / length;
        let ny = -dx / length;
        offset_lines[index] = (
            Point::new(a.x + nx * distance, a.y + ny * distance),
            Point::new(dx, dy),
        );
    }
    let mut output = [Point::new(0.0, 0.0); 4];
    for index in 0..4 {
        let previous = offset_lines[(index + 3) % 4];
        let current = offset_lines[index];
        output[index] =
            intersect_lines(previous.0, previous.1, current.0, current.1).unwrap_or(current.0);
    }
    output
}

fn intersect_lines(p1: Point, d1: Point, p2: Point, d2: Point) -> Option<Point> {
    let denominator = d1.x * d2.y - d1.y * d2.x;
    if denominator.abs() < 1e-9 {
        return None;
    }
    let t = ((p2.x - p1.x) * d2.y - (p2.y - p1.y) * d2.x) / denominator;
    Some(Point::new(p1.x + d1.x * t, p1.y + d1.y * t))
}

pub fn point_in_polygon(point: Point, polygon: &[Point]) -> bool {
    let mut inside = false;
    let mut j = polygon.len() - 1;
    for i in 0..polygon.len() {
        let a = polygon[i];
        let b = polygon[j];
        if (a.y > point.y) != (b.y > point.y)
            && point.x < (b.x - a.x) * (point.y - a.y) / (b.y - a.y) + a.x
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Mean probability over the polygon mask, matching `box_score_fast`.
pub fn box_score(probabilities: &[f32], width: usize, height: usize, polygon: &[Point]) -> f32 {
    let min_x = polygon
        .iter()
        .map(|p| p.x)
        .fold(f64::INFINITY, f64::min)
        .floor() as isize;
    let max_x = polygon
        .iter()
        .map(|p| p.x)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil() as isize;
    let min_y = polygon
        .iter()
        .map(|p| p.y)
        .fold(f64::INFINITY, f64::min)
        .floor() as isize;
    let max_y = polygon
        .iter()
        .map(|p| p.y)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil() as isize;
    let min_x = min_x.clamp(0, width.saturating_sub(1) as isize) as usize;
    let max_x = max_x.clamp(0, width.saturating_sub(1) as isize) as usize;
    let min_y = min_y.clamp(0, height.saturating_sub(1) as isize) as usize;
    let max_y = max_y.clamp(0, height.saturating_sub(1) as isize) as usize;
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            if point_in_polygon(Point::new(x as f64 + 0.5, y as f64 + 0.5), polygon) {
                sum += f64::from(probabilities[y * width + x]);
                count += 1;
            }
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64) as f32
    }
}

/// Perspective-crops a quadrilateral into an upright text line.
pub fn crop_quad(source: &BgrImage, quad: &Quad) -> BgrImage {
    let width = quad_width(quad).round().max(1.0) as usize;
    let height = quad_height(quad).round().max(1.0) as usize;
    let homography = homography_from_rect(quad, width as f64, height as f64);
    let mut pixels = vec![0u8; width * height * 3];
    for y in 0..height {
        for x in 0..width {
            // The homography already maps crop pixels into source pixels.
            let denominator = homography[6] * x as f64 + homography[7] * y as f64 + homography[8];
            let source_x =
                (homography[0] * x as f64 + homography[1] * y as f64 + homography[2]) / denominator;
            let source_y =
                (homography[3] * x as f64 + homography[4] * y as f64 + homography[5]) / denominator;
            let dst = (y * width + x) * 3;
            for channel in 0..3 {
                pixels[dst + channel] = sample_bicubic(source, source_x, source_y, channel);
            }
        }
    }
    let mut cropped = BgrImage {
        width,
        height,
        pixels,
    };
    if cropped.height as f64 / cropped.width.max(1) as f64 >= 1.5 {
        cropped = rotate90(&cropped);
    }
    cropped
}

fn rotate90(image: &BgrImage) -> BgrImage {
    let mut pixels = vec![0u8; image.width * image.height * 3];
    let width = image.height;
    let height = image.width;
    for y in 0..image.height {
        for x in 0..image.width {
            // np.rot90 rotates counter-clockwise.
            let dst_x = y;
            let dst_y = image.width - 1 - x;
            let src = (y * image.width + x) * 3;
            let dst = (dst_y * width + dst_x) * 3;
            pixels[dst..dst + 3].copy_from_slice(&image.pixels[src..src + 3]);
        }
    }
    BgrImage {
        width,
        height,
        pixels,
    }
}

fn sample_bicubic(image: &BgrImage, x: f64, y: f64, channel: usize) -> u8 {
    let x_floor = x.floor();
    let y_floor = y.floor();
    let tx = x - x_floor;
    let ty = y - y_floor;
    let weights = cubic_weights(tx);
    let weights_y = cubic_weights(ty);
    let mut value = 0.0f64;
    for (offset_y, wy) in weights_y.iter().enumerate() {
        let source_y = (y_floor as isize + offset_y as isize - 1)
            .clamp(0, image.height.saturating_sub(1) as isize) as usize;
        for (offset_x, wx) in weights.iter().enumerate() {
            let source_x = (x_floor as isize + offset_x as isize - 1)
                .clamp(0, image.width.saturating_sub(1) as isize)
                as usize;
            value += f64::from(image.pixels[(source_y * image.width + source_x) * 3 + channel])
                * wx
                * wy;
        }
    }
    value.round().clamp(0.0, 255.0) as u8
}

fn cubic_weights(t: f64) -> [f64; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t3 + t2 - 0.5 * t,
        1.5 * t3 - 2.5 * t2 + 1.0,
        -1.5 * t3 + 2.0 * t2 + 0.5 * t,
        0.5 * t3 - 0.5 * t2,
    ]
}

/// Homography mapping `(0,0),(w,0),(w,h),(0,h)` to the quad.
fn homography_from_rect(quad: &Quad, width: f64, height: f64) -> [f64; 9] {
    let src = [(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)];
    let mut a = [[0.0f64; 8]; 8];
    let mut b = [0.0f64; 8];
    for index in 0..4 {
        let (u, v) = src[index];
        let point = quad[index];
        a[index * 2] = [u, v, 1.0, 0.0, 0.0, 0.0, -u * point.x, -v * point.x];
        b[index * 2] = point.x;
        a[index * 2 + 1] = [0.0, 0.0, 0.0, u, v, 1.0, -u * point.y, -v * point.y];
        b[index * 2 + 1] = point.y;
    }
    let Some(solution) = solve_linear(a, b) else {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    };
    [
        solution[0],
        solution[1],
        solution[2],
        solution[3],
        solution[4],
        solution[5],
        solution[6],
        solution[7],
        1.0,
    ]
}

fn solve_linear(mut a: [[f64; 8]; 8], mut b: [f64; 8]) -> Option<[f64; 8]> {
    for column in 0..8 {
        let mut pivot = column;
        for row in column + 1..8 {
            if a[row][column].abs() > a[pivot][column].abs() {
                pivot = row;
            }
        }
        if a[pivot][column].abs() < 1e-12 {
            return None;
        }
        a.swap(column, pivot);
        b.swap(column, pivot);
        let divisor = a[column][column];
        for value in &mut a[column][column..] {
            *value /= divisor;
        }
        b[column] /= divisor;
        for row in 0..8 {
            if row == column {
                continue;
            }
            let factor = a[row][column];
            if factor == 0.0 {
                continue;
            }
            for index in column..8 {
                a[row][index] -= factor * a[column][index];
            }
            b[row] -= factor * b[column];
        }
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bicubic_resize_keeps_the_corner_colors() {
        let image = BgrImage {
            width: 2,
            height: 2,
            pixels: vec![0, 0, 255, 255, 255, 255, 255, 255, 255, 0, 0, 255],
        };
        let resized = resize_bicubic(&image, 4, 4);
        assert_eq!((resized.width, resized.height), (4, 4));
        assert_eq!(&resized.pixels[0..3], &[0, 0, 255]);
        let last = (3 * 4 + 3) * 3;
        assert_eq!(&resized.pixels[last..last + 3], &[0, 0, 255]);
    }

    #[test]
    fn box_mapping_removes_padding_before_rescaling() {
        let mut boxes = [[Point::new(0.0, 0.0); 4]];
        boxes[0][0] = Point::new(10.0, 40.0);
        let transform = Transform {
            ratio_h: 2.0,
            ratio_w: 2.0,
            pad_top: 10,
            scale: 1.0,
        };
        let mapped = map_boxes_to_original(&mut boxes, transform, 200, 200);
        // (40 - 10) * 2 = 60, not 40 * 2 - 10 = 70.
        assert_eq!(mapped[0][0].x, 20.0);
        assert_eq!(mapped[0][0].y, 60.0);
    }

    #[test]
    fn min_area_rect_recovers_an_axis_aligned_box() {
        let points = [
            Point::new(10.0, 20.0),
            Point::new(110.0, 20.0),
            Point::new(110.0, 60.0),
            Point::new(10.0, 60.0),
        ];
        let (quad, shorter) = min_area_rect(&points);
        assert!((polygon_area(&quad) - 4000.0).abs() < 1.0);
        assert!((shorter - 40.0).abs() < 1.0);
        assert!((quad_width(&quad) - 100.0).abs() < 1.0);
    }

    #[test]
    fn det_input_size_matches_the_allocated_tensor() {
        let image = BgrImage {
            width: 1200,
            height: 1000,
            pixels: vec![0; 1200 * 1000 * 3],
        };
        let (width, height) = det_input_size(image.width, image.height, 736).unwrap();
        let (data, actual_width, actual_height) = det_input(&image, 736).unwrap();
        assert_eq!((width, height), (actual_width, actual_height));
        assert_eq!(data.len(), 3 * width * height);
        // The aligned short side grows to the limit and both axes stay on a
        // multiple of 32.
        assert_eq!(height % 32, 0);
        assert!(height >= 736);
    }

    #[test]
    fn min_area_rect_handles_degenerate_points() {
        // Three coincident points: no hull edge has a direction, so the
        // rotating calipers have no rectangle. This must not panic.
        let (quad, shorter) = min_area_rect(&[Point::new(5.0, 7.0); 3]);
        assert_eq!(quad, [Point::new(5.0, 7.0); 4]);
        assert_eq!(shorter, 0.0);
        let nearly = [
            Point::new(5.0, 7.0),
            Point::new(5.0 + f64::EPSILON / 2.0, 7.0),
            Point::new(5.0, 7.0 + f64::EPSILON / 2.0),
        ];
        let (quad, _) = min_area_rect(&nearly);
        assert!(quad.iter().all(|point| point.x >= 5.0 && point.y >= 7.0));
    }

    #[test]
    fn offset_expands_each_side() {
        let quad = [
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
            Point::new(0.0, 10.0),
        ];
        let expanded = offset_convex(&quad, 2.0);
        assert!((polygon_area(&expanded) - 196.0).abs() < 1.0);
    }

    #[test]
    fn crop_round_trips_an_axis_aligned_region() {
        let image = BgrImage {
            width: 4,
            height: 4,
            pixels: (0..48).map(|value| value as u8).collect(),
        };
        let quad = [
            Point::new(0.0, 0.0),
            Point::new(3.0, 0.0),
            Point::new(3.0, 3.0),
            Point::new(0.0, 3.0),
        ];
        let cropped = crop_quad(&image, &quad);
        assert_eq!((cropped.width, cropped.height), (3, 3));
        assert_eq!(&cropped.pixels[0..3], &image.pixels[0..3]);
    }

    #[test]
    fn homography_maps_the_unit_rectangle_to_the_quad() {
        let quad = [
            Point::new(10.0, 5.0),
            Point::new(29.0, 5.0),
            Point::new(29.0, 24.0),
            Point::new(10.0, 24.0),
        ];
        let h = homography_from_rect(&quad, 19.0, 19.0);
        let apply = |u: f64, v: f64| {
            let denominator = h[6] * u + h[7] * v + h[8];
            (
                (h[0] * u + h[1] * v + h[2]) / denominator,
                (h[3] * u + h[4] * v + h[5]) / denominator,
            )
        };
        assert_eq!(apply(0.0, 0.0), (10.0, 5.0));
        assert_eq!(apply(19.0, 19.0), (29.0, 24.0));
    }

    #[test]
    fn crop_samples_the_requested_offset_region() {
        let mut pixels = Vec::with_capacity(40 * 30 * 3);
        for y in 0..30u32 {
            for x in 0..40u32 {
                pixels.extend_from_slice(&[x as u8, y as u8, 7]);
            }
        }
        let image = BgrImage {
            width: 40,
            height: 30,
            pixels,
        };
        let quad = [
            Point::new(10.0, 5.0),
            Point::new(29.0, 5.0),
            Point::new(29.0, 24.0),
            Point::new(10.0, 24.0),
        ];
        let cropped = crop_quad(&image, &quad);
        assert_eq!((cropped.width, cropped.height), (19, 19));
        assert_eq!(&cropped.pixels[0..3], &[10, 5, 7]);
        let middle = (9 * 19 + 9) * 3;
        assert_eq!(&cropped.pixels[middle..middle + 3], &[19, 14, 7]);
    }

    /// A 4x3 image whose pixels encode their own (x, y) for rotation checks.
    fn encoded_image() -> BgrImage {
        let (width, height) = (4usize, 3usize);
        let mut pixels = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[x as u8, y as u8, 0]);
            }
        }
        BgrImage {
            width,
            height,
            pixels,
        }
    }

    fn pixel(image: &BgrImage, x: usize, y: usize) -> [u8; 3] {
        let offset = (y * image.width + x) * 3;
        [
            image.pixels[offset],
            image.pixels[offset + 1],
            image.pixels[offset + 2],
        ]
    }

    #[test]
    fn clockwise_rotation_moves_pixels_and_swaps_axes() {
        let image = encoded_image();
        let right = rotate_image_cw(&image, 90);
        assert_eq!((right.width, right.height), (3, 4));
        // Top-left of the result is the bottom-left of the source.
        assert_eq!(pixel(&right, 0, 0), [0, 2, 0]);
        assert_eq!(pixel(&right, 2, 0), [0, 0, 0]);
        assert_eq!(pixel(&right, 0, 3), [3, 2, 0]);

        let half = rotate_image_cw(&image, 180);
        assert_eq!((half.width, half.height), (4, 3));
        assert_eq!(pixel(&half, 0, 0), [3, 2, 0]);
        assert_eq!(pixel(&half, 3, 2), [0, 0, 0]);

        let left = rotate_image_cw(&image, 270);
        assert_eq!((left.width, left.height), (3, 4));
        assert_eq!(pixel(&left, 0, 0), [3, 0, 0]);
        assert_eq!(pixel(&left, 2, 3), [0, 2, 0]);

        assert_eq!(rotate_image_cw(&image, 0).pixels, image.pixels);
        assert_eq!(rotate_image_cw(&image, 360).pixels, image.pixels);
    }

    #[test]
    fn quads_round_trip_through_every_rotation() {
        let (width, height) = (4usize, 3usize);
        let corners = [
            (0.0, 0.0),
            (width as f64 - 1.0, 0.0),
            (width as f64 - 1.0, height as f64 - 1.0),
            (0.0, height as f64 - 1.0),
        ];
        for degrees in [0u16, 90, 180, 270] {
            let mut rotated = [Point::new(0.0, 0.0); 4];
            for (quad_point, (x, y)) in rotated.iter_mut().zip(corners) {
                let (rx, ry) = rotate_point_cw(x, y, width, height, degrees);
                *quad_point = Point::new(rx, ry);
            }
            let restored = unrotate_quad(rotated, width, height, degrees);
            for (index, (x, y)) in corners.iter().enumerate() {
                assert!(
                    (restored[index].x - x).abs() < 0.01 && (restored[index].y - y).abs() < 0.01,
                    "{degrees}° corner {index}: {:?} != ({x},{y})",
                    restored[index]
                );
            }
        }
        // The result is clamped to the source image even for an inflated quad.
        let clamped = unrotate_quad([Point::new(-10.0, 999.0); 4], width, height, 90);
        for point in clamped {
            // A 90-degree turn maps rotated y onto the source width (4) and
            // rotated x onto the source height (3).
            assert!((0.0..=3.0).contains(&point.x));
            assert!((0.0..=2.0).contains(&point.y));
        }
    }
}
