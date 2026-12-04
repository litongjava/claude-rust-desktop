//! DB text detection: probability map to scored, reading-order boxes.

use crate::geometry::{
    box_score, clip_quad, min_area_rect, offset_convex, order_points_clockwise, polygon_area,
    polygon_perimeter, quad_height, quad_width, Point, Quad,
};

pub const DET_THRESHOLD: f32 = 0.3;
pub const BOX_THRESHOLD: f32 = 0.5;
pub const UNCLIP_RATIO: f64 = 1.6;
pub const MAX_CANDIDATES: usize = 1000;
pub const MIN_BOX_SIDE: f64 = 3.0;
pub const MIN_FINAL_SIDE: f64 = 5.0;

#[derive(Debug, Clone, Copy)]
pub struct DetBox {
    pub quad: Quad,
    pub score: f32,
}

/// Converts a raw detection probability map into boxes in the detector input
/// coordinate space. The caller maps them back to the source image.
pub fn detect(
    probabilities: &[f32],
    width: usize,
    height: usize,
    destination_width: usize,
    destination_height: usize,
) -> Vec<DetBox> {
    if probabilities.len() < width * height || width == 0 || height == 0 {
        return Vec::new();
    }
    let mut mask = vec![false; width * height];
    for index in 0..width * height {
        mask[index] = probabilities[index] > DET_THRESHOLD;
    }
    // 2x2 dilation, matching the reference `use_dilation: true` kernel.
    let mut dilated = mask.clone();
    for y in 0..height {
        for x in 0..width {
            if mask[y * width + x] {
                dilated[y * width + x] = true;
                if x + 1 < width {
                    dilated[y * width + x + 1] = true;
                }
                if y + 1 < height {
                    dilated[(y + 1) * width + x] = true;
                    if x + 1 < width {
                        dilated[(y + 1) * width + x + 1] = true;
                    }
                }
            }
        }
    }

    let mut visited = vec![false; width * height];
    let mut candidates = Vec::new();
    let mut stack = Vec::new();
    for start_y in 0..height {
        for start_x in 0..width {
            let start = start_y * width + start_x;
            if !dilated[start] || visited[start] {
                continue;
            }
            let mut points = Vec::new();
            stack.push((start_x, start_y));
            visited[start] = true;
            while let Some((x, y)) = stack.pop() {
                points.push(Point::new(x as f64, y as f64));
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
                    let next_x = x as i32 + dx;
                    let next_y = y as i32 + dy;
                    if next_x < 0 || next_y < 0 || next_x >= width as i32 || next_y >= height as i32
                    {
                        continue;
                    }
                    let next = next_y as usize * width + next_x as usize;
                    if dilated[next] && !visited[next] {
                        visited[next] = true;
                        stack.push((next_x as usize, next_y as usize));
                    }
                }
            }
            candidates.push(points);
            if candidates.len() >= MAX_CANDIDATES {
                break;
            }
        }
        if candidates.len() >= MAX_CANDIDATES {
            break;
        }
    }

    let mut boxes = Vec::new();
    for points in candidates {
        let (mut quad, shorter) = min_area_rect(&points);
        if shorter < MIN_BOX_SIDE {
            continue;
        }
        let score = box_score(probabilities, width, height, &quad);
        if score < BOX_THRESHOLD {
            continue;
        }
        let distance = polygon_area(&quad) * UNCLIP_RATIO / polygon_perimeter(&quad).max(1.0);
        let expanded = offset_convex(&quad, distance);
        let (expanded, shorter) = min_area_rect(&expanded);
        if shorter < MIN_FINAL_SIDE {
            continue;
        }
        quad = order_points_clockwise(&expanded);
        for point in &mut quad {
            point.x = (point.x / width as f64 * destination_width as f64).round();
            point.y = (point.y / height as f64 * destination_height as f64).round();
            point.x = point.x.clamp(0.0, destination_width as f64);
            point.y = point.y.clamp(0.0, destination_height as f64);
        }
        boxes.push(DetBox { quad, score });
    }

    let boxes = boxes
        .into_iter()
        .filter_map(|item| {
            let quad = clip_quad(item.quad, destination_width, destination_height);
            if quad_width(&quad) <= 3.0 || quad_height(&quad) <= 3.0 {
                None
            } else {
                Some(DetBox {
                    quad,
                    score: item.score,
                })
            }
        })
        .collect::<Vec<_>>();
    sort_reading_order(boxes)
}

fn sort_reading_order(mut boxes: Vec<DetBox>) -> Vec<DetBox> {
    const LINE_THRESHOLD: f64 = 10.0;
    boxes.sort_by(|a, b| {
        a.quad[0]
            .y
            .partial_cmp(&b.quad[0].y)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut line = 0usize;
    let mut with_lines = Vec::with_capacity(boxes.len());
    for (index, item) in boxes.iter().enumerate() {
        if index > 0 {
            let previous = boxes[index - 1].quad[0].y;
            if item.quad[0].y - previous >= LINE_THRESHOLD {
                line += 1;
            }
        }
        with_lines.push((line, item.quad[0].x, *item));
    }
    with_lines.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    with_lines.into_iter().map(|(_, _, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_solid_rectangle_becomes_one_box() {
        let (width, height) = (64usize, 32usize);
        let mut probabilities = vec![0f32; width * height];
        for y in 8..24 {
            for x in 4..60 {
                probabilities[y * width + x] = 0.9;
            }
        }
        let boxes = detect(&probabilities, width, height, width, height);
        assert_eq!(boxes.len(), 1);
        assert!(boxes[0].score > 0.8);
        assert!(quad_width(&boxes[0].quad) >= 55.0);
    }

    #[test]
    fn two_lines_are_sorted_top_to_bottom_and_left_to_right() {
        let (width, height) = (80usize, 64usize);
        let mut probabilities = vec![0f32; width * height];
        for (x0, y0) in [(40, 40), (4, 8), (4, 40)] {
            for y in y0..y0 + 12 {
                for x in x0..x0 + 30 {
                    probabilities[y * width + x] = 0.9;
                }
            }
        }
        let boxes = detect(&probabilities, width, height, width, height);
        assert_eq!(boxes.len(), 3);
        assert!(boxes[0].quad[0].y < boxes[1].quad[0].y);
        assert!(boxes[1].quad[0].x < boxes[2].quad[0].x);
    }
}
