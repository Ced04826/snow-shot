//! Freehand assistance: a rope-style stabilizer and hold-to-recognize.
//!
//! Distances in the configuration are screen pixels; the stroke itself works in canvas
//! units. Holding still is measured with event timestamps, so hosts that want the shape to
//! appear while the pointer rests resend the last move with a newer timestamp.

use snow_draw_engine_core::{ErrorCode, Point, arrow::ArrowType};
use snow_draw_engine_document::{ArrowData, HighlightShape, RectangleData, RectangleElementKind};

use crate::ink_shape::{InkBox, InkShape, InkShapeConfig, path_length, recognize};
use crate::{ElementCreationPreview, ShapeStyle};

/// Dragging this far after recognition returns to freehand.
const REVERT_DISTANCE: f64 = 10.0;
/// Keeps resting jitter from undoing the shape when more of it is tolerated.
const REVERT_FACTOR: f64 = 2.5;
const MIN_STEP: f64 = 1.5;
const MAX_LAZY_RADIUS: f64 = 400.0;
const MAX_HOLD_MS: u64 = 10_000;
const MAX_HOLD_TOLERANCE: f64 = 100.0;
const MAX_MIN_STROKE: f64 = 1_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InkAssistConfig {
    /// Rope length in screen pixels; zero disables the stabilizer.
    pub lazy_radius: f64,
    /// How long the pointer rests before the stroke is recognized; zero disables it.
    pub hold_ms: u64,
    /// Whether releasing draws the rest of the way to the pointer.
    pub catch_up: bool,
    /// Pointer movement in screen pixels that still counts as resting.
    pub hold_tolerance: f64,
    /// Strokes shorter than this, in screen pixels, stay freehand.
    pub min_stroke: f64,
    pub shape: InkShapeConfig,
}

impl Default for InkAssistConfig {
    fn default() -> Self {
        Self {
            lazy_radius: 0.0,
            hold_ms: 0,
            catch_up: true,
            hold_tolerance: 4.0,
            min_stroke: 40.0,
            shape: InkShapeConfig::default(),
        }
    }
}

impl InkAssistConfig {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.lazy_radius.is_finite()
            && (0.0..=MAX_LAZY_RADIUS).contains(&self.lazy_radius)
            && self.hold_ms <= MAX_HOLD_MS
            && (0.0..=MAX_HOLD_TOLERANCE).contains(&self.hold_tolerance)
            && (0.0..=MAX_MIN_STROKE).contains(&self.min_stroke)
            && self.shape.is_valid()
        {
            Ok(())
        } else {
            Err(ErrorCode::InvalidArgument)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Recognized {
    element: ElementCreationPreview,
    at: Point<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InkSample {
    /// Where the pen tip is now.
    pub tip: Point<f64>,
    /// Whether the stroke should receive the tip.
    pub draw: bool,
    /// Whether the recognized shape appeared or was dropped.
    pub shape_changed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct InkAssist {
    config: InkAssistConfig,
    zoom: f64,
    recognizes: bool,
    tip: Point<f64>,
    points: Vec<Point<f64>>,
    straight: bool,
    anchor: Point<f64>,
    anchor_ms: u64,
    attempted: bool,
    recognized: Option<Recognized>,
}

impl InkAssist {
    pub(crate) fn new(
        config: InkAssistConfig,
        start: Point<f64>,
        zoom: f64,
        timestamp_ms: u64,
        recognizes: bool,
    ) -> Self {
        Self {
            config,
            zoom,
            recognizes: recognizes && config.hold_ms > 0,
            tip: start,
            points: vec![start],
            straight: false,
            anchor: start,
            anchor_ms: timestamp_ms,
            attempted: false,
            recognized: None,
        }
    }

    fn screen_distance(&self, a: Point<f64>, b: Point<f64>) -> f64 {
        (a.x - b.x).hypot(a.y - b.y) * self.zoom
    }

    pub(crate) fn recognized(&self) -> Option<&ElementCreationPreview> {
        self.recognized.as_ref().map(|shape| &shape.element)
    }

    pub(crate) fn into_recognized(self) -> Option<ElementCreationPreview> {
        self.recognized.map(|shape| shape.element)
    }

    /// Where the stroke ends when the pointer is released.
    pub(crate) fn release_point(&self, cursor: Point<f64>) -> Point<f64> {
        if self.config.catch_up || self.config.lazy_radius <= 0.0 {
            cursor
        } else {
            self.tip
        }
    }

    pub(crate) fn sample(
        &mut self,
        cursor: Point<f64>,
        shift: bool,
        has_pressure: bool,
        timestamp_ms: u64,
        style: &ShapeStyle,
    ) -> InkSample {
        let mut shape_changed = false;
        if let Some(recognized) = &self.recognized {
            if self.screen_distance(cursor, recognized.at)
                < REVERT_DISTANCE.max(self.config.hold_tolerance * REVERT_FACTOR)
            {
                return InkSample {
                    tip: self.tip,
                    draw: false,
                    shape_changed: false,
                };
            }
            self.recognized = None;
            shape_changed = true;
            self.rest_at(cursor, timestamp_ms);
        } else if self.screen_distance(cursor, self.anchor) >= self.config.hold_tolerance {
            self.rest_at(cursor, timestamp_ms);
        }
        // Shift owns the stroke's geometry, so it neither lags nor becomes a shape.
        self.straight |= shift;
        let previous = self.tip;
        self.tip = if shift {
            cursor
        } else {
            rope_step(self.tip, cursor, self.config.lazy_radius / self.zoom)
        };
        if self.recognizes
            && self
                .points
                .last()
                .is_none_or(|&last| self.screen_distance(last, self.tip) >= MIN_STEP)
        {
            self.points.push(self.tip);
        }
        if self.try_recognize(cursor, timestamp_ms, style) {
            shape_changed = true;
        }
        InkSample {
            tip: self.tip,
            // Pen pressure can change while the tip rests.
            draw: shift || has_pressure || self.tip != previous,
            shape_changed,
        }
    }

    fn rest_at(&mut self, cursor: Point<f64>, timestamp_ms: u64) {
        self.anchor = cursor;
        self.anchor_ms = timestamp_ms;
        self.attempted = false;
    }

    fn try_recognize(&mut self, cursor: Point<f64>, timestamp_ms: u64, style: &ShapeStyle) -> bool {
        if !self.recognizes
            || self.straight
            || self.attempted
            || self.recognized.is_some()
            || timestamp_ms.saturating_sub(self.anchor_ms) < self.config.hold_ms
        {
            return false;
        }
        self.attempted = true;
        if self.points.len() < 3 || path_length(&self.points) * self.zoom < self.config.min_stroke {
            return false;
        }
        let mut points = self.points.clone();
        points.push(self.release_point(cursor));
        self.recognized = recognize(
            &points,
            self.config.min_stroke / self.zoom,
            1.0 / self.zoom,
            &self.config.shape,
        )
        .and_then(|shape| shape_element(shape, style))
        .map(|element| Recognized {
            element,
            at: cursor,
        });
        self.recognized.is_some()
    }
}

/// The tip follows only when the rope is taut.
fn rope_step(tip: Point<f64>, cursor: Point<f64>, radius: f64) -> Point<f64> {
    if radius <= 0.0 {
        return cursor;
    }
    let (dx, dy) = (cursor.x - tip.x, cursor.y - tip.y);
    let distance = dx.hypot(dy);
    if distance <= radius {
        return tip;
    }
    let t = (distance - radius) / distance;
    Point::new(tip.x + dx * t, tip.y + dy * t)
}

fn shape_element(shape: InkShape, style: &ShapeStyle) -> Option<ElementCreationPreview> {
    match shape {
        InkShape::Line(ends) => line_element(&ends, style),
        InkShape::Polygon(mut vertices) => {
            vertices.push(vertices[0]);
            line_element(&vertices, style)
        }
        InkShape::Rectangle(frame) => Some(box_element(frame, HighlightShape::Rectangle, style)),
        InkShape::Ellipse(frame) => Some(box_element(frame, HighlightShape::Ellipse, style)),
    }
}

fn line_element(points: &[Point<f64>], style: &ShapeStyle) -> Option<ElementCreationPreview> {
    let mut line = ArrowData::from_global_points(
        points,
        style.stroke,
        style.stroke_width,
        style.stroke_style,
        ArrowType::Straight,
        None,
        None,
    )?
    .into_line(style.fill, style.fill_style);
    line.opacity = style.opacity;
    Some(ElementCreationPreview::Arrow(line))
}

fn box_element(
    frame: InkBox,
    highlight_shape: HighlightShape,
    style: &ShapeStyle,
) -> ElementCreationPreview {
    ElementCreationPreview::Rectangle(RectangleData {
        text_element_id: None,
        rectangle_kind: RectangleElementKind::Rectangle,
        highlight_shape,
        center: frame.center,
        width: frame.width,
        height: frame.height,
        rotation: frame.rotation,
        fill: style.fill,
        fill_style: style.fill_style,
        stroke: style.stroke,
        stroke_width: style.stroke_width,
        stroke_style: style.stroke_style,
        stroke_rendering_style: Default::default(),
        stroke_rendering_seed: 0,
        corner_radii: Default::default(),
        opacity: style.opacity,
    })
}
