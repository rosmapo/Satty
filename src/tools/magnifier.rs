use std::cell::Cell;

use anyhow::Result;
use femtovg::{ImageId, Paint, Path};

use relm4::Sender;

use crate::{
    configuration::APP_CONFIG,
    math::{self, Vec2D},
    sketch_board::{MouseButton, MouseEventMsg, MouseEventType, SketchBoardInput},
    style::Style,
    tools::{SelectionType, hit_test_ellipse, hit_test_rectangle},
};

use super::{
    Drawable, Tool, ToolUpdateResult, Tools,
    drag_box::{DragBox, draw_center_marker},
};

/// Smallest focus area in pixels that is kept as a magnifier.
const MIN_FOCUS_SIZE: f32 = 4.0;

/// A magnifier: the area the user dragged (the focus) is shown enlarged by the
/// zoom factor (the style size) in a lens that sits next to it. The focus is an
/// ellipse, or a rounded rectangle when the style has fill.
#[derive(Clone, Debug)]
pub struct Magnifier {
    origin: Vec2D,
    focus_tl: Vec2D,
    focus_size: Vec2D,
    lens_tl: Vec2D,
    image_size: Vec2D,
    style: Style,
    centered: bool,
    editing: bool,
    /// which part the last hit test found, `translate` moves that part
    grab_focus: Cell<bool>,
}

impl Magnifier {
    fn zoom(&self) -> f32 {
        self.style.size.at_least(1.0)
    }

    fn focus_rect(&self) -> (Vec2D, Vec2D) {
        math::rect_ensure_positive_size(self.focus_tl, self.focus_size)
    }

    fn lens_size(&self) -> Vec2D {
        self.focus_rect().1 * self.zoom()
    }

    fn place_lens(&mut self) {
        let (tl, size) = self.focus_rect();
        self.lens_tl = place_lens(tl, size, size * self.zoom(), self.image_size);
    }

    fn calculate_shape(&mut self, sender: &Sender<SketchBoardInput>, event: &MouseEventMsg) {
        let drag_box = DragBox::from_delta(self.origin, self.focus_size, event.pos, event.modifier);
        self.centered = drag_box.centered;
        self.focus_tl = drag_box.top_left;
        self.focus_size = drag_box.size;
        self.place_lens();
        sender
            .send(SketchBoardInput::ShapeDimensionsUpdate(
                self.focus_size * self.zoom(),
            ))
            .ok();
    }

    fn shape_path(&self, tl: Vec2D, size: Vec2D, corner_radius: f32) -> Path {
        let mut path = Path::new();
        if self.style.fill {
            path.rounded_rect(tl.x, tl.y, size.x, size.y, corner_radius);
        } else {
            let (center, radii) = (tl + size / 2.0, size / 2.0);
            path.ellipse(center.x, center.y, radii.x, radii.y);
        }
        path
    }
}

/// Puts the lens next to the focus, on the first side where it fits in the image.
fn place_lens(focus_tl: Vec2D, focus_size: Vec2D, lens_size: Vec2D, image_size: Vec2D) -> Vec2D {
    let gap = (focus_size.x.min(focus_size.y) * 0.25).max(12.0);
    let focus_center = focus_tl + focus_size / 2.0;
    let has_image = image_size.x > 0.0 && image_size.y > 0.0;

    // the position along the free axis is clamped into the image
    let clamp = |value: f32, size: f32, max: f32| -> f32 {
        if has_image {
            value.min(max - size).max(0.0)
        } else {
            value
        }
    };

    let right = Vec2D::new(
        focus_tl.x + focus_size.x + gap,
        clamp(
            focus_center.y - lens_size.y / 2.0,
            lens_size.y,
            image_size.y,
        ),
    );
    let left = Vec2D::new(
        focus_tl.x - gap - lens_size.x,
        clamp(
            focus_center.y - lens_size.y / 2.0,
            lens_size.y,
            image_size.y,
        ),
    );
    let below = Vec2D::new(
        clamp(
            focus_center.x - lens_size.x / 2.0,
            lens_size.x,
            image_size.x,
        ),
        focus_tl.y + focus_size.y + gap,
    );
    let above = Vec2D::new(
        clamp(
            focus_center.x - lens_size.x / 2.0,
            lens_size.x,
            image_size.x,
        ),
        focus_tl.y - gap - lens_size.y,
    );

    if !has_image {
        return right;
    }

    let fits = |p: Vec2D| {
        p.x >= 0.0
            && p.y >= 0.0
            && p.x + lens_size.x <= image_size.x
            && p.y + lens_size.y <= image_size.y
    };

    [right, below, left, above]
        .into_iter()
        .find(|p| fits(*p))
        .unwrap_or_else(|| {
            // does not fit anywhere, keep it on the image as far as possible
            Vec2D::new(
                right.x.min(image_size.x - lens_size.x).max(0.0),
                right.y.min(image_size.y - lens_size.y).max(0.0),
            )
        })
}

/// The point where the ray from the center of a shape in the direction `dir`
/// leaves the shape (ellipse or box with the given radii).
fn edge_point(center: Vec2D, radii: Vec2D, dir: Vec2D, ellipse: bool) -> Vec2D {
    if radii.x <= 0.0 || radii.y <= 0.0 {
        return center;
    }
    let t = if ellipse {
        let (a, b) = (dir.x / radii.x, dir.y / radii.y);
        1.0 / (a * a + b * b).sqrt().max(f32::EPSILON)
    } else {
        let tx = if dir.x.abs() > f32::EPSILON {
            radii.x / dir.x.abs()
        } else {
            f32::INFINITY
        };
        let ty = if dir.y.abs() > f32::EPSILON {
            radii.y / dir.y.abs()
        } else {
            f32::INFINITY
        };
        tx.min(ty)
    };
    center + dir * t
}

impl Drawable for Magnifier {
    fn anchors(&self) -> Option<(Vec2D, Vec2D)> {
        Some(math::ensure_bounding_box(
            self.lens_tl,
            self.lens_tl + self.lens_size(),
        ))
    }

    fn get_selection_type(&self) -> SelectionType {
        match self.style.fill {
            false => SelectionType::Ellipse,
            true => SelectionType::Rectangle,
        }
    }

    fn hit_test(&self, pos: Vec2D, tolerance: f32) -> bool {
        let hit = |tl: Vec2D, size: Vec2D| {
            if self.style.fill {
                hit_test_rectangle(pos, tl, size, tolerance, true)
            } else {
                hit_test_ellipse(pos, tl, size, tolerance, true)
            }
        };

        // the lens wins where it overlaps the focus
        if hit(self.lens_tl, self.lens_size()) {
            self.grab_focus.set(false);
            return true;
        }
        let (focus_tl, focus_size) = self.focus_rect();
        if hit(focus_tl, focus_size) {
            self.grab_focus.set(true);
            return true;
        }
        false
    }

    /// Moves the lens, or the focus area when that was what got hit.
    /// The lens shows what is under the focus, so moving the focus
    /// changes the enlarged content and the lens stays.
    fn translate(&mut self, delta: Vec2D) {
        if self.grab_focus.get() {
            self.focus_tl += delta;
            self.origin += delta;
        } else {
            self.lens_tl += delta;
        }
    }

    /// Resizes the lens around its center, which changes the focus area
    /// since the zoom factor stays the same. The focus stays centered where it is.
    fn resize(&mut self, tl: Vec2D, br: Vec2D, _keep_aspect: bool) {
        let (tl, br) = math::ensure_bounding_box(tl, br);
        let (old_tl, old_size) = self.focus_rect();
        let center = old_tl + old_size / 2.0;
        let new_size = (br - tl) / self.zoom();
        self.focus_size = new_size;
        self.focus_tl = center - new_size / 2.0;
        self.lens_tl = tl;
    }

    fn get_style(&self) -> Option<&Style> {
        Some(&self.style)
    }

    fn set_style(&mut self, style: Style) {
        // the size is the zoom, the lens grows or shrinks with it
        let old_lens = self.lens_size();
        let old_center = self.lens_tl + old_lens / 2.0;
        self.style = style;
        let new_lens = self.lens_size();
        self.lens_tl = old_center - new_lens / 2.0;
    }

    fn draw(
        &self,
        _canvas: &mut femtovg::Canvas<femtovg::renderer::OpenGl>,
        _font: femtovg::FontId,
        _bounds: (Vec2D, Vec2D),
    ) -> Result<()> {
        // needs the background, see draw_with_background
        Ok(())
    }

    fn draw_with_background(
        &self,
        canvas: &mut femtovg::Canvas<femtovg::renderer::OpenGl>,
        background_image_id: ImageId,
        _font: femtovg::FontId,
        bounds: (Vec2D, Vec2D),
    ) -> Result<()> {
        let zoom = self.zoom();
        let (focus_tl, focus_size) = self.focus_rect();
        if focus_size.x <= 0.0 || focus_size.y <= 0.0 {
            return Ok(());
        }

        let lens_tl = self.lens_tl;
        let lens_size = focus_size * zoom;
        let focus_center = focus_tl + focus_size / 2.0;
        let lens_center = lens_tl + lens_size / 2.0;
        let ellipse = !self.style.fill;

        let image_pos = bounds.0;
        let image_size = bounds.1 - bounds.0;

        let border_width = (lens_size.x.min(lens_size.y) * 0.015).clamp(2.0, 6.0);

        let base: Paint = self.style.into();

        // connection between the focus and the lens
        let dir = lens_center - focus_center;
        if dir.norm() > f32::EPSILON {
            let start = edge_point(focus_center, focus_size / 2.0, dir, ellipse);
            let end = edge_point(lens_center, lens_size / 2.0, dir * -1.0, ellipse);
            // only when the two are apart
            if (end - focus_center).norm() > (start - focus_center).norm()
                && (start - lens_center).norm() > (end - lens_center).norm()
            {
                let mut line = Path::new();
                line.move_to(start.x, start.y);
                line.line_to(end.x, end.y);
                canvas.stroke_path(&line, &base.clone().with_line_width(border_width * 0.5));
            }
        }

        // focus outline
        let focus_path = self.shape_path(
            focus_tl,
            focus_size,
            self.style.effective_corner_radius() / zoom,
        );
        canvas.stroke_path(
            &focus_path,
            &base.clone().with_line_width(border_width * 0.5),
        );

        // the lens shows the background enlarged around the focus center
        let lens_path = self.shape_path(lens_tl, lens_size, self.style.effective_corner_radius());
        canvas.fill_path(
            &lens_path,
            &Paint::image(
                background_image_id,
                lens_center.x + (image_pos.x - focus_center.x) * zoom,
                lens_center.y + (image_pos.y - focus_center.y) * zoom,
                image_size.x * zoom,
                image_size.y * zoom,
                0f32,
                1f32,
            ),
        );
        canvas.stroke_path(&lens_path, &base.clone().with_line_width(border_width));

        if self.editing && self.centered {
            draw_center_marker(canvas, self.origin);
        }

        Ok(())
    }

    fn set_editing(&mut self, editing: bool) {
        self.editing = editing;
    }
}

pub struct MagnifierTool {
    magnifier: Option<Magnifier>,
    style: Style,
    image_size: Vec2D,
    input_enabled: bool,
    sender: Option<Sender<SketchBoardInput>>,
}

impl Default for MagnifierTool {
    fn default() -> Self {
        MagnifierTool {
            magnifier: None,
            style: APP_CONFIG.read().style_for(Tools::Magnifier),
            image_size: Vec2D::zero(),
            input_enabled: true,
            sender: None,
        }
    }
}

impl Tool for MagnifierTool {
    fn input_enabled(&self) -> bool {
        self.input_enabled
    }

    fn set_input_enabled(&mut self, value: bool) {
        self.input_enabled = value;
    }

    fn active(&self) -> bool {
        self.magnifier.is_some()
    }

    fn get_tool_type(&self) -> Tools {
        Tools::Magnifier
    }

    fn set_image_size(&mut self, size: Vec2D) {
        self.image_size = size;
    }

    fn handle_mouse_event(&mut self, event: MouseEventMsg) -> ToolUpdateResult {
        if event.button == MouseButton::Middle {
            return ToolUpdateResult::Unmodified;
        }

        match event.type_ {
            MouseEventType::BeginDrag => {
                self.magnifier = Some(Magnifier {
                    origin: event.pos,
                    focus_tl: event.pos,
                    focus_size: Vec2D::zero(),
                    lens_tl: event.pos,
                    image_size: self.image_size,
                    style: self.style,
                    centered: false,
                    editing: true,
                    grab_focus: Cell::new(false),
                });

                ToolUpdateResult::Redraw
            }
            MouseEventType::UpdateDrag => {
                if let Some(m) = &mut self.magnifier {
                    if event.pos == Vec2D::zero() {
                        return ToolUpdateResult::Unmodified;
                    }
                    if let Some(sender) = self.sender.as_ref() {
                        m.calculate_shape(sender, &event);
                    }

                    ToolUpdateResult::Redraw
                } else {
                    ToolUpdateResult::Unmodified
                }
            }
            MouseEventType::EndDrag => {
                if let Some(m) = &mut self.magnifier {
                    m.editing = false;
                    if event.pos != Vec2D::zero()
                        && let Some(sender) = self.sender.as_ref()
                    {
                        m.calculate_shape(sender, &event);
                    }

                    let (_, size) = m.focus_rect();
                    let result = m.clone_box_if_valid(size);
                    self.magnifier = None;

                    match result {
                        Some(drawable) => ToolUpdateResult::Commit(drawable),
                        None => ToolUpdateResult::Redraw,
                    }
                } else {
                    ToolUpdateResult::Unmodified
                }
            }
            _ => ToolUpdateResult::Unmodified,
        }
    }

    fn handle_style_event(&mut self, style: Style) -> ToolUpdateResult {
        self.style = style;
        ToolUpdateResult::Unmodified
    }

    fn get_drawable(&self) -> Option<&dyn Drawable> {
        match &self.magnifier {
            Some(d) => Some(d),
            None => None,
        }
    }

    fn set_sender(&mut self, sender: Sender<SketchBoardInput>) {
        self.sender = Some(sender);
    }
}

impl Magnifier {
    /// The finished drawable, unless the dragged focus is too small to be useful.
    fn clone_box_if_valid(&self, focus_size: Vec2D) -> Option<Box<dyn Drawable>> {
        (focus_size.x >= MIN_FOCUS_SIZE && focus_size.y >= MIN_FOCUS_SIZE)
            .then(|| Box::new(self.clone()) as Box<dyn Drawable>)
    }
}
