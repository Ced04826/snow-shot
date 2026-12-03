//! Recognizes a freehand stroke as a line, rectangle, ellipse or polygon.
//!
//! Pure geometry. Thresholds are relative to the size of the stroke; the only absolute
//! lengths are `min_len` and `step`, which callers convert from screen pixels.

use snow_draw_engine_core::Point;

type P = Point<f64>;

/// Samples on a closed outline after arc-length resampling.
const SAMPLES: usize = 72;
const LINE_CURL: f64 = 0.12;
const LINE_DEVIATION: f64 = 0.07;
const CLOSE_GAP: f64 = 0.22;
const CORNER_DEGREES: f64 = 55.0;
const ELLIPSE_ERROR: f64 = 0.08;
const RECT_ERROR: f64 = 0.07;
const POLYGON_ERROR: f64 = 0.07;
/// Squares are easier to draw evenly than circles.
const SQUARE_FACTOR: f64 = 2.0 / 3.0;
/// An ellipse's axes are harder to judge than an edge.
const ELLIPSE_SNAP_FACTOR: f64 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InkShapeConfig {
    /// Scales every deviation a stroke may have from its shape.
    pub looseness: f64,
    /// Lines and boxes this close to an axis are aligned with it.
    pub snap_degrees: f64,
    /// Relative difference of the axes below which an ellipse becomes a circle. Rectangles
    /// become squares at two thirds of it.
    pub even_ratio: f64,
}

impl Default for InkShapeConfig {
    fn default() -> Self {
        Self {
            looseness: 1.0,
            snap_degrees: 4.0,
            even_ratio: 0.12,
        }
    }
}

impl InkShapeConfig {
    pub(crate) fn is_valid(&self) -> bool {
        (0.1..=4.0).contains(&self.looseness)
            && (0.0..=45.0).contains(&self.snap_degrees)
            && (0.0..=1.0).contains(&self.even_ratio)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum InkShape {
    Line([P; 2]),
    /// Vertices without the closing duplicate.
    Polygon(Vec<P>),
    Rectangle(InkBox),
    Ellipse(InkBox),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InkBox {
    pub center: P,
    pub width: f64,
    pub height: f64,
    /// Radians, clockwise in y-down coordinates.
    pub rotation: f64,
}

fn dist(a: P, b: P) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

pub(crate) fn path_length(points: &[P]) -> f64 {
    points.windows(2).map(|pair| dist(pair[0], pair[1])).sum()
}

fn lerp(a: P, b: P, t: f64) -> P {
    Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

fn dedupe(points: &[P], step: f64) -> Vec<P> {
    let mut out: Vec<P> = Vec::with_capacity(points.len());
    for &point in points {
        if out.last().is_none_or(|&last| dist(point, last) >= step) {
            out.push(point);
        }
    }
    out
}

fn resample_closed(points: &[P], count: usize) -> Vec<P> {
    let mut path = points.to_vec();
    path.push(points[0]);
    let mut lengths = vec![0.0];
    for pair in path.windows(2) {
        lengths.push(lengths[lengths.len() - 1] + dist(pair[0], pair[1]));
    }
    let step = lengths[lengths.len() - 1] / count as f64;
    let mut segment = 1;
    (0..count)
        .map(|index| {
            let target = index as f64 * step;
            while segment < path.len() - 1 && lengths[segment] < target {
                segment += 1;
            }
            let span = lengths[segment] - lengths[segment - 1];
            let t = if span > 0.0 {
                ((target - lengths[segment - 1]) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            lerp(path[segment - 1], path[segment], t)
        })
        .collect()
}

/// Extents of the points in a frame rotated by `degrees`.
struct Frame {
    degrees: f64,
    uv: Vec<(f64, f64)>,
    half_u: f64,
    half_v: f64,
    mid_u: f64,
    mid_v: f64,
    center: P,
}

impl Frame {
    fn new(points: &[P], degrees: f64) -> Self {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let uv: Vec<_> = points
            .iter()
            .map(|p| (p.x * cos + p.y * sin, -p.x * sin + p.y * cos))
            .collect();
        let (mut u0, mut u1) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut v0, mut v1) = (f64::INFINITY, f64::NEG_INFINITY);
        for &(u, v) in &uv {
            u0 = u0.min(u);
            u1 = u1.max(u);
            v0 = v0.min(v);
            v1 = v1.max(v);
        }
        let (mid_u, mid_v) = ((u0 + u1) / 2.0, (v0 + v1) / 2.0);
        Self {
            degrees,
            uv,
            half_u: (u1 - u0) / 2.0,
            half_v: (v1 - v0) / 2.0,
            mid_u,
            mid_v,
            center: Point::new(mid_u * cos - mid_v * sin, mid_u * sin + mid_v * cos),
        }
    }

    fn area(&self) -> f64 {
        self.half_u * self.half_v
    }

    fn degenerate(&self) -> bool {
        self.half_u <= 0.0 || self.half_v <= 0.0
    }

    fn ellipse_error(&self) -> f64 {
        if self.degenerate() {
            return f64::INFINITY;
        }
        let sum: f64 = self
            .uv
            .iter()
            .map(|&(u, v)| {
                (((u - self.mid_u) / self.half_u).hypot((v - self.mid_v) / self.half_v) - 1.0).abs()
            })
            .sum();
        sum / self.uv.len() as f64
    }

    fn rect_error(&self) -> f64 {
        if self.degenerate() {
            return f64::INFINITY;
        }
        let sum: f64 = self
            .uv
            .iter()
            .map(|&(u, v)| {
                (self.half_u - (u - self.mid_u).abs()).min(self.half_v - (v - self.mid_v).abs())
            })
            .sum();
        sum / (self.uv.len() as f64 * (self.half_u + self.half_v) / 2.0)
    }
}

/// Folds an angle into (-90, 90].
fn fold90(degrees: f64) -> f64 {
    let folded = degrees.rem_euclid(180.0);
    if folded > 90.0 {
        folded - 180.0
    } else {
        folded
    }
}

/// Smallest-area oriented box. Less sensitive to uneven sampling and overlapping ends
/// than the covariance axis.
fn oriented_frame(points: &[P]) -> Frame {
    let mut best = Frame::new(points, -45.0);
    for degrees in -44..45 {
        let frame = Frame::new(points, f64::from(degrees));
        if frame.area() < best.area() {
            best = frame;
        }
    }
    best
}

fn find_corners(points: &[P]) -> Vec<usize> {
    let n = points.len();
    let window = (n as f64 / 14.0).round() as usize;
    let turn: Vec<f64> = (0..n)
        .map(|i| {
            let (a, b, c) = (
                points[(i + n - window) % n],
                points[i],
                points[(i + window) % n],
            );
            let (v1, v2) = ((b.x - a.x, b.y - a.y), (c.x - b.x, c.y - b.y));
            (v1.0 * v2.1 - v1.1 * v2.0)
                .atan2(v1.0 * v2.0 + v1.1 * v2.1)
                .abs()
                .to_degrees()
        })
        .collect();
    let mut corners: Vec<usize> = Vec::new();
    for i in 0..n {
        if turn[i] < CORNER_DEGREES {
            continue;
        }
        let peak = (1..=window).all(|k| {
            let (before, after) = (turn[(i + n - k) % n], turn[(i + k) % n]);
            before < turn[i] && after <= turn[i]
        });
        if !peak {
            continue;
        }
        match corners.last_mut() {
            Some(last) if i - *last < n / 12 => {
                if turn[i] > turn[*last] {
                    *last = i;
                }
            }
            _ => corners.push(i),
        }
    }
    if corners.len() > 1 {
        let (first, last) = (corners[0], corners[corners.len() - 1]);
        if first + n - last < n / 12 {
            if turn[last] > turn[first] {
                corners.remove(0);
            } else {
                corners.pop();
            }
        }
    }
    corners
}

/// Least-squares line as a point and a direction.
fn fit_line(points: &[P]) -> (P, P) {
    let n = points.len() as f64;
    let mx = points.iter().map(|p| p.x).sum::<f64>() / n;
    let my = points.iter().map(|p| p.y).sum::<f64>() / n;
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for p in points {
        sxx += (p.x - mx).powi(2);
        syy += (p.y - my).powi(2);
        sxy += (p.x - mx) * (p.y - my);
    }
    let (sin, cos) = (0.5 * (2.0 * sxy).atan2(sxx - syy)).sin_cos();
    (Point::new(mx, my), Point::new(cos, sin))
}

fn intersect((c1, d1): (P, P), (c2, d2): (P, P)) -> Option<P> {
    let cross = d1.x * d2.y - d1.y * d2.x;
    if cross.abs() < 0.2 {
        return None;
    }
    let t = ((c2.x - c1.x) * d2.y - (c2.y - c1.y) * d2.x) / cross;
    Some(Point::new(c1.x + d1.x * t, c1.y + d1.y * t))
}

/// Vertices are intersections of lines fitted to neighbouring edges, because hand-drawn
/// corners are usually rounded off.
fn polygon_from(points: &[P], corners: &[usize], diagonal: f64) -> Vec<P> {
    let (n, k) = (points.len(), corners.len());
    let lines: Vec<_> = (0..k)
        .map(|j| {
            let start = corners[j];
            let length = match (corners[(j + 1) % k] + n - start) % n {
                0 => n,
                length => length,
            };
            let cut = if length >= 8 {
                (length as f64 * 0.2).round() as usize
            } else {
                0
            };
            let edge: Vec<P> = (cut..=length - cut)
                .map(|offset| points[(start + offset) % n])
                .collect();
            fit_line(&edge)
        })
        .collect();
    (0..k)
        .map(|j| {
            let corner = points[corners[j]];
            intersect(lines[(j + k - 1) % k], lines[j])
                .filter(|&vertex| dist(vertex, corner) < 0.3 * diagonal)
                .unwrap_or(corner)
        })
        .collect()
}

fn distance_to_edge(p: P, a: P, b: P) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let squared = dx * dx + dy * dy;
    let t = if squared > 0.0 {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.x - a.x - dx * t).hypot(p.y - a.y - dy * t)
}

fn polygon_error(points: &[P], polygon: &[P]) -> f64 {
    let edges = || (0..polygon.len()).map(|i| (polygon[i], polygon[(i + 1) % polygon.len()]));
    let error: f64 = points
        .iter()
        .map(|&p| {
            edges()
                .map(|(a, b)| distance_to_edge(p, a, b))
                .fold(f64::INFINITY, f64::min)
        })
        .sum();
    let area = edges()
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum::<f64>()
        .abs()
        / 2.0;
    if area > 0.0 {
        error / points.len() as f64 / area.sqrt()
    } else {
        f64::INFINITY
    }
}

/// Drops the tail drawn past the starting point.
fn trim_overlap(points: &[P]) -> &[P] {
    let mut best = points.len() - 1;
    for index in points.len() * 3 / 5..points.len() {
        if dist(points[0], points[index]) < dist(points[0], points[best]) {
            best = index;
        }
    }
    &points[..=best]
}

fn recognize_line(
    points: &[P],
    length: f64,
    min_len: f64,
    config: &InkShapeConfig,
) -> Option<InkShape> {
    let (a, b) = (points[0], points[points.len() - 1]);
    let chord = dist(a, b);
    if chord < min_len / 2.0 || chord / length < 1.0 - LINE_CURL * config.looseness {
        return None;
    }
    let (dx, dy) = ((b.x - a.x) / chord, (b.y - a.y) / chord);
    let deviation = points
        .iter()
        .map(|p| ((p.x - a.x) * dy - (p.y - a.y) * dx).abs())
        .fold(0.0, f64::max);
    if deviation > LINE_DEVIATION * config.looseness * chord {
        return None;
    }
    let angle = fold90((b.y - a.y).atan2(b.x - a.x).to_degrees());
    let middle = lerp(a, b, 0.5);
    Some(InkShape::Line(if angle.abs() <= config.snap_degrees {
        [Point::new(a.x, middle.y), Point::new(b.x, middle.y)]
    } else if (angle.abs() - 90.0).abs() <= config.snap_degrees {
        [Point::new(middle.x, a.y), Point::new(middle.x, b.y)]
    } else {
        [a, b]
    }))
}

pub(crate) fn recognize(
    points: &[P],
    min_len: f64,
    step: f64,
    config: &InkShapeConfig,
) -> Option<InkShape> {
    let raw = dedupe(points, step);
    if raw.len() < 3 {
        return None;
    }
    let length = path_length(&raw);
    if length < min_len {
        return None;
    }
    if let Some(line) = recognize_line(&raw, length, min_len, config) {
        return Some(line);
    }
    let outline = trim_overlap(&raw);
    if outline.len() < 3
        || dist(outline[0], outline[outline.len() - 1])
            > CLOSE_GAP * config.looseness * path_length(outline)
    {
        return None;
    }
    let samples = resample_closed(outline, SAMPLES);
    let upright = Frame::new(&samples, 0.0);
    let diagonal = 2.0 * upright.half_u.hypot(upright.half_v);
    if diagonal < min_len / 4.0 {
        return None;
    }
    let frame = oriented_frame(&samples);
    let (ellipse, rect) = (frame.ellipse_error(), frame.rect_error());
    let corners = find_corners(&samples);

    let ellipse_snap = config.snap_degrees * ELLIPSE_SNAP_FACTOR;
    if ellipse <= ELLIPSE_ERROR * config.looseness && ellipse < rect && corners.len() <= 2 {
        let (mut a, mut b, mut degrees) = (frame.half_u, frame.half_v, frame.degrees);
        if a < b {
            (a, b) = (b, a);
            degrees = fold90(degrees + 90.0);
        }
        if (a - b) / a <= config.even_ratio {
            a = (a + b) / 2.0;
            b = a;
            degrees = 0.0;
        } else if degrees.abs() <= ellipse_snap {
            degrees = 0.0;
        } else if degrees.abs() >= 90.0 - ellipse_snap {
            (a, b) = (b, a);
            degrees = 0.0;
        }
        return Some(InkShape::Ellipse(InkBox {
            center: frame.center,
            width: a * 2.0,
            height: b * 2.0,
            rotation: degrees.to_radians(),
        }));
    }
    if rect <= RECT_ERROR * config.looseness && rect < ellipse && corners.len() >= 3 {
        let (mut width, mut height) = (frame.half_u * 2.0, frame.half_v * 2.0);
        if (width - height).abs() <= config.even_ratio * SQUARE_FACTOR * width.max(height) {
            width = (width + height) / 2.0;
            height = width;
        }
        let degrees = if frame.degrees.abs() <= config.snap_degrees {
            0.0
        } else {
            frame.degrees
        };
        return Some(InkShape::Rectangle(InkBox {
            center: frame.center,
            width,
            height,
            rotation: degrees.to_radians(),
        }));
    }
    if (3..=8).contains(&corners.len()) {
        let polygon = polygon_from(&samples, &corners, diagonal);
        if polygon_error(&samples, &polygon) <= POLYGON_ERROR * config.looseness {
            return Some(InkShape::Polygon(polygon));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic jitter, so failures reproduce.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % 2001) as f64 / 1000.0 - 1.0
        }
    }

    fn rough(corners: &[(f64, f64)], closed: bool, jitter: f64, seed: u64) -> Vec<P> {
        let mut noise = Noise(seed * 7919 + 1);
        let mut path = corners.to_vec();
        if closed {
            path.push(corners[0]);
        }
        let mut out = Vec::new();
        for pair in path.windows(2) {
            for i in 0..40 {
                let t = f64::from(i) / 40.0;
                out.push(Point::new(
                    pair[0].0 + (pair[1].0 - pair[0].0) * t + noise.next() * jitter,
                    pair[0].1 + (pair[1].1 - pair[0].1) * t + noise.next() * jitter,
                ));
            }
        }
        out
    }

    fn rough_ellipse(a: f64, b: f64, degrees: f64, turns: f64, jitter: f64, seed: u64) -> Vec<P> {
        let mut noise = Noise(seed * 104_729 + 1);
        let (sin, cos) = degrees.to_radians().sin_cos();
        (0..160)
            .map(|i| {
                let t = f64::from(i) / 159.0 * turns * std::f64::consts::TAU;
                let (u, v) = (a * t.cos(), b * t.sin());
                Point::new(
                    300.0 + u * cos - v * sin + noise.next() * jitter,
                    300.0 + u * sin + v * cos + noise.next() * jitter,
                )
            })
            .collect()
    }

    fn recognized(points: &[P]) -> Option<InkShape> {
        recognize(points, 40.0, 1.0, &InkShapeConfig::default())
    }

    #[test]
    fn configuration_scales_recognition() {
        let rough_line = rough(
            &[(100.0, 100.0), (300.0, 130.0), (500.0, 100.0)],
            false,
            1.0,
            4,
        );
        let with = |config: InkShapeConfig| recognize(&rough_line, 40.0, 1.0, &config);
        let strict = InkShapeConfig {
            looseness: 0.5,
            ..Default::default()
        };
        let loose = InkShapeConfig {
            looseness: 2.0,
            ..Default::default()
        };
        assert!(!matches!(with(strict), Some(InkShape::Line(_))));
        assert!(matches!(with(loose), Some(InkShape::Line(_))));

        let flat = rough(&[(100.0, 100.0), (500.0, 112.0)], false, 2.0, 1);
        let unsnapped = InkShapeConfig {
            snap_degrees: 0.0,
            ..Default::default()
        };
        assert!(
            matches!(recognize(&flat, 40.0, 1.0, &unsnapped), Some(InkShape::Line([a, b])) if a.y != b.y)
        );

        let circle = rough_ellipse(120.0, 116.0, 0.0, 1.06, 2.5, 1);
        let uneven = InkShapeConfig {
            even_ratio: 0.0,
            ..Default::default()
        };
        assert!(
            matches!(recognize(&circle, 40.0, 1.0, &uneven), Some(InkShape::Ellipse(e)) if e.width != e.height)
        );
    }

    #[test]
    fn rectangles_survive_jitter_and_rotation() {
        for seed in 0..20 {
            let shape = recognized(&rough(
                &[
                    (100.0, 100.0),
                    (420.0, 104.0),
                    (417.0, 290.0),
                    (98.0, 286.0),
                ],
                true,
                2.5,
                seed,
            ));
            let Some(InkShape::Rectangle(rect)) = shape else {
                panic!("seed {seed}: {shape:?}");
            };
            assert_eq!(rect.rotation, 0.0);
            assert!((rect.width - 320.0).abs() < 15.0, "{rect:?}");
            assert!((rect.height - 186.0).abs() < 15.0, "{rect:?}");
        }
        let (sin, cos) = 25f64.to_radians().sin_cos();
        let rotated: Vec<_> = [
            (-150.0, -80.0),
            (150.0, -80.0),
            (150.0, 80.0),
            (-150.0, 80.0),
        ]
        .map(|(u, v): (f64, f64)| (300.0 + u * cos - v * sin, 300.0 + u * sin + v * cos))
        .to_vec();
        let Some(InkShape::Rectangle(rect)) = recognized(&rough(&rotated, true, 2.0, 3)) else {
            panic!("rotated rectangle");
        };
        // Width and height may swap with a quarter turn.
        let degrees = rect.rotation.to_degrees().rem_euclid(90.0);
        assert!((degrees - 25.0).abs() < 3.0, "{rect:?}");
    }

    #[test]
    fn circles_and_ellipses_including_overdrawn_ones() {
        for seed in 0..20 {
            let Some(InkShape::Ellipse(circle)) =
                recognized(&rough_ellipse(120.0, 116.0, 0.0, 1.06, 2.5, seed))
            else {
                panic!("circle, seed {seed}");
            };
            assert_eq!(circle.width, circle.height);
            assert!((circle.width - 236.0).abs() < 14.0, "{circle:?}");
            let Some(InkShape::Ellipse(ellipse)) =
                recognized(&rough_ellipse(180.0, 80.0, 0.0, 0.97, 2.0, seed))
            else {
                panic!("ellipse, seed {seed}");
            };
            assert!(ellipse.width > 1.8 * ellipse.height, "{ellipse:?}");
            assert_eq!(ellipse.rotation, 0.0);
        }
    }

    #[test]
    fn lines_snap_to_axes() {
        let flat = recognized(&rough(&[(100.0, 100.0), (500.0, 112.0)], false, 2.0, 1));
        let Some(InkShape::Line([a, b])) = flat else {
            panic!("{flat:?}");
        };
        assert_eq!(a.y, b.y);
        let slanted = recognized(&rough(&[(100.0, 100.0), (400.0, 300.0)], false, 2.0, 1));
        assert!(matches!(slanted, Some(InkShape::Line([a, b])) if a.y != b.y));
    }

    #[test]
    fn triangles_become_polygons() {
        let shape = recognized(&rough(
            &[(300.0, 100.0), (480.0, 400.0), (120.0, 400.0)],
            true,
            2.0,
            5,
        ));
        assert!(
            matches!(&shape, Some(InkShape::Polygon(vertices)) if vertices.len() == 3),
            "{shape:?}"
        );
    }

    #[test]
    fn scribbles_and_short_strokes_stay_freehand() {
        let wave: Vec<_> = (0..200)
            .map(|i| {
                let x = f64::from(i) * 2.0;
                Point::new(100.0 + x, 200.0 + 60.0 * (x / 30.0).sin())
            })
            .collect();
        assert_eq!(recognized(&wave), None);
        assert_eq!(
            recognized(&rough(&[(0.0, 0.0), (10.0, 0.0)], false, 0.5, 1)),
            None
        );
        assert_eq!(recognized(&[]), None);
        // Open three-sided bracket.
        let open = rough(
            &[
                (100.0, 100.0),
                (100.0, 300.0),
                (400.0, 300.0),
                (400.0, 100.0),
            ],
            false,
            1.0,
            2,
        );
        assert_eq!(recognized(&open), None);
    }
}
