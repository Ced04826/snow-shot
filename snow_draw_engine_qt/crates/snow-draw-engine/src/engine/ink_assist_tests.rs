use super::*;
use snow_draw_engine_core::Camera;
use snow_draw_engine_document::HighlightShape;
use snow_draw_engine_editor::InkAssistConfig;
use snow_draw_engine_interaction::{
    Modifiers, PointerButton, PointerButtons, PointerDevice, PointerEvent, PointerEventType,
};

struct Pen {
    engine: Engine,
    view: ViewportId,
    now: u64,
}

impl Pen {
    fn new(config: InkAssistConfig, zoom: f64) -> Self {
        let mut engine = Engine::default();
        let view = engine.create_viewport(ViewportConfig::default()).unwrap();
        engine.set_viewport_surface_size(view, 800, 600).unwrap();
        engine
            .set_viewport_camera(
                view,
                Camera {
                    center: Point::new(400.0, 300.0),
                    zoom,
                },
            )
            .unwrap();
        engine
            .set_viewport_active_tool(view, ActiveTool::FreeDraw)
            .unwrap();
        engine.set_ink_assist(config).unwrap();
        Self {
            engine,
            view,
            now: 1_000,
        }
    }

    fn send(&mut self, event_type: PointerEventType, position: Point<f64>, shift: bool) {
        self.engine
            .process_input(
                self.view,
                InputEvent::Pointer(PointerEvent {
                    pointer_id: 1,
                    event_type,
                    device: PointerDevice::Mouse,
                    position,
                    button: Some(PointerButton::Primary),
                    buttons: PointerButtons(PointerButtons::PRIMARY),
                    modifiers: Modifiers {
                        shift,
                        ..Default::default()
                    },
                    pressure: None,
                    timestamp_ms: self.now,
                }),
            )
            .unwrap();
        self.now += 4;
    }

    fn trace(&mut self, path: &[Point<f64>]) {
        self.send(PointerEventType::Down, path[0], false);
        for &point in &path[1..] {
            self.send(PointerEventType::Move, point, false);
        }
    }

    /// The resting pointer produces no events, so the host resends the last move.
    fn hold(&mut self, at: Point<f64>, ms: u64) {
        self.now += ms;
        self.send(PointerEventType::Move, at, false);
    }

    fn release(&mut self, at: Point<f64>) {
        self.send(PointerEventType::Up, at, false);
    }

    fn created(&self) -> ElementId {
        assert_eq!(self.engine.model.paint_order().len(), 1);
        self.engine.model.paint_order()[0]
    }
}

fn recognizing() -> InkAssistConfig {
    InkAssistConfig {
        lazy_radius: 12.0,
        hold_ms: 700,
        ..Default::default()
    }
}

fn rectangle() -> Vec<Point<f64>> {
    let corners = [
        (200.0, 150.0),
        (600.0, 150.0),
        (600.0, 400.0),
        (200.0, 400.0),
        (200.0, 150.0),
    ];
    corners
        .windows(2)
        .flat_map(|pair| {
            (0..40).map(move |i| {
                let t = f64::from(i) / 40.0;
                Point::new(
                    pair[0].0 + (pair[1].0 - pair[0].0) * t,
                    pair[0].1 + (pair[1].1 - pair[0].1) * t,
                )
            })
        })
        .chain([Point::new(200.0, 150.0)])
        .collect()
}

fn circle() -> Vec<Point<f64>> {
    (0..=120)
        .map(|i| {
            let (sin, cos) = (f64::from(i) / 120.0 * std::f64::consts::TAU).sin_cos();
            Point::new(400.0 + 150.0 * cos, 300.0 + 150.0 * sin)
        })
        .collect()
}

#[test]
fn holding_turns_the_stroke_into_one_undoable_rectangle() {
    for zoom in [1.0, 2.0] {
        let mut pen = Pen::new(recognizing(), zoom);
        let path = rectangle();
        pen.trace(&path);
        pen.hold(path[160], 700);
        pen.release(path[160]);
        let id = pen.created();
        let rect = pen.engine.model.rectangle(id).unwrap();
        assert_eq!(rect.highlight_shape, HighlightShape::Rectangle);
        assert!((rect.width - 400.0 / zoom).abs() < 30.0 / zoom, "{rect:?}");
        assert!((rect.height - 250.0 / zoom).abs() < 30.0 / zoom, "{rect:?}");
        assert_eq!(rect.rotation, 0.0);
        assert!(pen.engine.undo().unwrap());
        assert!(pen.engine.model.paint_order().is_empty());
    }
}

#[test]
fn shapes_keep_the_brush_style() {
    let mut pen = Pen::new(recognizing(), 1.0);
    let style = pen.engine.viewport_style_toolbar_state(pen.view).unwrap();
    let path = circle();
    pen.trace(&path);
    pen.hold(path[120], 700);
    pen.release(path[120]);
    let ellipse = pen.engine.model.rectangle(pen.created()).unwrap();
    assert_eq!(ellipse.highlight_shape, HighlightShape::Ellipse);
    assert_eq!(ellipse.width, ellipse.height);
    assert_eq!(ellipse.stroke, style.shape_style.stroke);
    assert_eq!(ellipse.stroke_width, style.shape_style.stroke_width);
}

#[test]
fn straight_strokes_become_lines() {
    let mut pen = Pen::new(recognizing(), 1.0);
    let path: Vec<_> = (0..=60)
        .map(|i| Point::new(150.0 + f64::from(i) * 6.0, 300.0 + f64::from(i % 3)))
        .collect();
    pen.trace(&path);
    pen.hold(path[60], 700);
    pen.release(path[60]);
    assert!(pen.engine.model.arrow(pen.created()).unwrap().is_line());
}

#[test]
fn releasing_early_dragging_on_or_shift_stays_freehand() {
    let path = rectangle();
    let end = path[160];

    let mut early = Pen::new(recognizing(), 1.0);
    early.trace(&path);
    early.hold(end, 300);
    early.release(end);
    assert!(early.engine.model.free_draw(early.created()).is_ok());

    let mut reverted = Pen::new(recognizing(), 1.0);
    reverted.trace(&path);
    reverted.hold(end, 700);
    let away = Point::new(120.0, 90.0);
    reverted.send(PointerEventType::Move, away, false);
    reverted.release(away);
    assert!(reverted.engine.model.free_draw(reverted.created()).is_ok());

    let mut straight = Pen::new(recognizing(), 1.0);
    straight.trace(&path);
    straight.send(PointerEventType::Move, Point::new(260.0, 90.0), true);
    straight.hold(Point::new(260.0, 90.0), 900);
    straight.release(Point::new(260.0, 90.0));
    assert!(straight.engine.model.free_draw(straight.created()).is_ok());
}

#[test]
fn cancelling_a_recognized_stroke_creates_nothing() {
    let mut pen = Pen::new(recognizing(), 1.0);
    let path = circle();
    pen.trace(&path);
    pen.hold(path[120], 700);
    pen.send(PointerEventType::Cancel, path[120], false);
    assert!(pen.engine.model.paint_order().is_empty());
}

#[test]
fn hand_tremor_neither_blocks_nor_undoes_recognition() {
    let mut pen = Pen::new(recognizing(), 1.0);
    let path = circle();
    pen.trace(&path);
    let end = path[120];
    for i in 0..100 {
        pen.now += 6;
        let wobble = f64::from(i % 3) - 1.0;
        pen.send(
            PointerEventType::Move,
            Point::new(end.x + wobble, end.y - wobble),
            false,
        );
    }
    pen.release(end);
    assert!(pen.engine.model.rectangle(pen.created()).is_ok());
}

#[test]
fn the_rope_smooths_jitter_and_catches_up_on_release() {
    let jittered: Vec<_> = (0..=200)
        .map(|i| {
            let wobble = if i % 2 == 0 { 4.0 } else { -4.0 };
            Point::new(150.0 + f64::from(i) * 2.0, 300.0 + wobble)
        })
        .collect();
    let end = jittered[200];
    // Ignore the ends: the stroke starts and finishes exactly at the pointer.
    let spread = |config: InkAssistConfig| {
        let mut pen = Pen::new(config, 1.0);
        pen.trace(&jittered);
        pen.release(end);
        let stroke = pen.engine.model.free_draw(pen.created()).unwrap().clone();
        let points: Vec<_> = stroke
            .vertices
            .iter()
            .map(|[x, y]| Point::new(stroke.x + x * stroke.width, stroke.y + y * stroke.height))
            .collect();
        let inner = points
            .iter()
            .filter(|point| point.x > 200.0 && point.x < 500.0);
        let (low, high) = inner.fold((f64::MAX, f64::MIN), |(low, high), point| {
            (low.min(point.y), high.max(point.y))
        });
        (high - low, points[points.len() - 1])
    };
    let lazy = |catch_up| InkAssistConfig {
        lazy_radius: 28.0,
        hold_ms: 0,
        catch_up,
        ..Default::default()
    };
    let (plain, _) = spread(InkAssistConfig::default());
    let (smooth, caught_up) = spread(lazy(true));
    let (_, left_behind) = spread(lazy(false));
    assert!(smooth < plain * 0.4, "plain {plain}, smoothed {smooth}");
    assert!((caught_up.x - end.x).abs() < 2.0, "{caught_up:?}");
    assert!(
        (left_behind.x - (end.x - 28.0)).abs() < 4.0,
        "{left_behind:?}"
    );
}

#[test]
fn invalid_settings_are_rejected() {
    let mut engine = Engine::default();
    for config in [
        InkAssistConfig {
            lazy_radius: f64::NAN,
            ..Default::default()
        },
        InkAssistConfig {
            lazy_radius: -1.0,
            ..Default::default()
        },
        InkAssistConfig {
            hold_ms: 60_000,
            ..Default::default()
        },
        InkAssistConfig {
            min_stroke: f64::NAN,
            ..Default::default()
        },
        InkAssistConfig {
            shape: snow_draw_engine_editor::InkShapeConfig {
                looseness: 0.0,
                ..Default::default()
            },
            ..Default::default()
        },
    ] {
        assert!(engine.set_ink_assist(config).is_err());
    }
    assert_eq!(engine.ink_assist(), InkAssistConfig::default());
}
