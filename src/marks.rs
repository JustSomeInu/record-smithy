//! Placing marks (arrows, boxes, text) on a picture with the pointer, and the controls for the
//! selected one. Used for clips and for screenshots.

use eframe::egui::{self, Align, Color32, CornerRadius, CursorIcon, Id, Layout, Painter, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};

use crate::draw::{self, COLORS, Kind, Mark, Point, Size};
use crate::encoder::Crop;
use crate::i18n::t;
use crate::ui::{BG, CONTROL_H, CropPart, LINE_STRONG, MUTED, TEXT, btn, caps, grab_part, handles, segmented};

/// What the next drag on the picture draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Arrow,
    Box,
    Text,
}

/// How close the pointer has to be, in points.
const REACH: f32 = 8.0;

/// The part of a mark that follows the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    Move,
    From,
    To,
    /// Edges of a box.
    Edges(i8, i8),
}

#[derive(Clone)]
struct Grab {
    part: Part,
    /// Where the button went down, in the picture.
    from: Point,
    before: Mark,
}

/// A drawn mark, kept until the mark or the zoom changes.
struct Drawn {
    mark: Mark,
    scale: f32,
    /// The texture and its place in the picture; `None` when there is nothing to see.
    shown: Option<(egui::TextureHandle, Rect)>,
}

/// The state of the tool; the marks themselves belong to what is edited.
pub struct Marker {
    pub selected: Option<usize>,
    color: [u8; 3],
    size: Size,
    grab: Option<Grab>,
    /// Put the cursor into the text field.
    focus: bool,
    drawn: Vec<Drawn>,
}

impl Default for Marker {
    fn default() -> Self {
        Self { selected: None, color: COLORS[0], size: Size::default(), grab: None, focus: false, drawn: Vec::new() }
    }
}

/// The picture on the screen.
#[derive(Clone, Copy)]
pub struct View {
    pub rect: Rect,
    /// Points on the screen per pixel of the picture.
    pub scale: f32,
    pub picture: (u32, u32),
}

impl View {
    /// The largest one in the middle of `space`.
    pub fn fit(space: Rect, picture: (u32, u32)) -> Self {
        let size = Vec2::new(picture.0.max(1) as f32, picture.1.max(1) as f32);
        let scale = (space.width() / size.x).min(space.height() / size.y);
        Self { rect: Rect::from_center_size(space.center(), size * scale), scale, picture }
    }

    /// Where a part of the picture is on the screen.
    pub fn area(&self, c: Crop) -> Rect {
        let min = self.on_screen((c.x as f32, c.y as f32));
        Rect::from_min_size(min, Vec2::new(c.width as f32, c.height as f32) * self.scale)
    }

    fn on_screen(&self, p: Point) -> Pos2 {
        self.rect.min + Vec2::new(p.0, p.1) * self.scale
    }

    fn in_picture(&self, p: Pos2) -> Point {
        let v = (p - self.rect.min) / self.scale;
        (v.x.clamp(0.0, self.picture.0 as f32), v.y.clamp(0.0, self.picture.1 as f32))
    }

    fn box_on_screen(&self, mark: &Mark) -> Rect {
        let [x0, y0, x1, y1] = mark.sides();
        Rect::from_min_max(self.on_screen((x0, y0)), self.on_screen((x1, y1)))
    }
}

impl Marker {
    /// Let the pointer draw, select, move and resize marks.
    pub fn edit(&mut self, ui: &Ui, resp: &Response, marks: &mut Vec<Mark>, shape: Shape, view: View) {
        let pressed = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
        if (resp.drag_started() || resp.clicked())
            && let Some(at) = pressed
        {
            self.press(marks, shape, view, at, resp.drag_started());
        }
        if resp.dragged()
            && let (Some(pos), Some(grab), Some(i)) = (resp.interact_pointer_pos(), &self.grab, self.selected)
            && let Some(mark) = marks.get_mut(i)
        {
            *mark = moved(grab, view.in_picture(pos), view.picture);
        }
        if resp.drag_stopped() {
            self.grab = None;
            // A twitch of the hand is not an arrow.
            if let Some(i) = self.selected
                && let Some(m) = marks.get(i)
                && !matches!(m.kind, Kind::Text(_))
                && draw::distance(m.from, m.to) * view.scale < 4.0
            {
                marks.remove(i);
                self.selected = None;
            }
        }
        if let Some(pos) = resp.hover_pos() {
            let part = match &self.grab {
                Some(grab) if resp.dragged() => Some(grab.part),
                _ => self.hit(marks, view, pos).map(|(_, part)| part),
            };
            ui.ctx().set_cursor_icon(cursor(part, shape));
        }
        let delete = |i: &egui::InputState| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace);
        if !ui.ctx().text_edit_focused() && ui.input(delete) {
            self.remove(marks);
        }
    }

    fn press(&mut self, marks: &mut Vec<Mark>, shape: Shape, view: View, at: Pos2, drag: bool) {
        let from = view.in_picture(at);
        if let Some((i, part)) = self.hit(marks, view, at) {
            self.select(marks, i);
            self.focus = !drag && matches!(marks[i].kind, Kind::Text(_));
            self.grab = drag.then(|| Grab { part, from, before: marks[i].clone() });
            return;
        }
        // Text that was never typed is of no use.
        marks.retain(|m| !m.is_empty());
        self.selected = None;
        let kind = match shape {
            Shape::Arrow | Shape::Box if !drag => return,
            Shape::Arrow => Kind::Arrow,
            Shape::Box => Kind::Box,
            Shape::Text => Kind::Text(String::new()),
        };
        let mut mark = Mark { kind, from, to: from, color: self.color, size: self.size, when: None };
        let part = match shape {
            Shape::Text => {
                // The letters stand where the pointer is, not below it.
                mark.from.1 = (from.1 - mark.letters(view.picture) * 0.6).max(0.0);
                mark.to = mark.from;
                self.focus = true;
                Part::Move
            }
            _ => Part::To,
        };
        marks.push(mark.clone());
        self.selected = Some(marks.len() - 1);
        self.grab = drag.then_some(Grab { part, from, before: mark });
    }

    /// The mark at `at` and the part of it: the selected one first, then the ones on top.
    fn hit(&self, marks: &[Mark], view: View, at: Pos2) -> Option<(usize, Part)> {
        let all = self.selected.into_iter().chain((0..marks.len()).rev());
        all.filter_map(|i| Some((i, self.part_at(i, marks.get(i)?, view, at)?))).next()
    }

    fn part_at(&self, i: usize, mark: &Mark, view: View, at: Pos2) -> Option<Part> {
        match mark.kind {
            Kind::Arrow => {
                let (from, to) = (view.on_screen(mark.from), view.on_screen(mark.to));
                if at.distance(to) <= REACH {
                    return Some(Part::To);
                }
                if at.distance(from) <= REACH {
                    return Some(Part::From);
                }
                let point = |p: Pos2| (p.x, p.y);
                let reach = REACH.max(mark.line(view.picture) * view.scale);
                (draw::to_segment(point(at), point(from), point(to)) <= reach).then_some(Part::Move)
            }
            Kind::Box => match grab_part(Some(view.box_on_screen(mark)), at) {
                CropPart::New => None,
                CropPart::Move => Some(Part::Move),
                CropPart::Edges(x, y) => Some(Part::Edges(x, y)),
            },
            Kind::Text(_) => self.place(i, mark, view).expand(3.0).contains(at).then_some(Part::Move),
        }
    }

    /// Where a mark is on the screen.
    fn place(&self, i: usize, mark: &Mark, view: View) -> Rect {
        if !matches!(mark.kind, Kind::Text(_)) {
            return view.box_on_screen(mark);
        }
        match self.drawn.get(i).and_then(|d| d.shown.as_ref()) {
            Some((_, r)) => {
                Rect::from_min_max(view.on_screen((r.left(), r.top())), view.on_screen((r.right(), r.bottom())))
            }
            // Nothing typed yet: as much as a few letters.
            None => {
                let high = mark.letters(view.picture);
                Rect::from_min_size(view.on_screen(mark.from), Vec2::new(high * 3.0, high * 1.2) * view.scale)
            }
        }
    }

    pub fn select(&mut self, marks: &[Mark], i: usize) {
        self.selected = Some(i);
        (self.color, self.size) = (marks[i].color, marks[i].size);
    }

    fn remove(&mut self, marks: &mut Vec<Mark>) {
        if let Some(i) = self.selected.take().filter(|i| *i < marks.len()) {
            marks.remove(i);
        }
    }

    /// Paint the marks as they will be saved. `seen` tells which ones are there at the moment; the
    /// selected one stays visible, faintly, so that it can still be edited.
    pub fn paint(&mut self, p: &Painter, marks: &[Mark], view: View, editing: bool, seen: impl Fn(&Mark) -> bool) {
        let dots = p.ctx().pixels_per_point();
        let scale = view.scale * dots;
        self.drawn.truncate(marks.len());
        for (i, mark) in marks.iter().enumerate() {
            let kept = self.drawn.get(i).is_some_and(|d| d.scale == scale && same_look(&d.mark, mark));
            if !kept {
                let shown = draw::sprite(mark, view.picture, scale).map(|s| {
                    let (w, h) = s.image.dimensions();
                    let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], s.image.as_raw());
                    let place = Rect::from_min_size(Pos2::new(s.x as f32, s.y as f32) / scale, Vec2::new(w as f32, h as f32) / scale);
                    (p.ctx().load_texture(format!("mark-{i}"), image, egui::TextureOptions::LINEAR), place)
                });
                let drawn = Drawn { mark: mark.clone(), scale, shown };
                match self.drawn.get_mut(i) {
                    Some(d) => *d = drawn,
                    None => self.drawn.push(drawn),
                }
            }
            let selected = editing && self.selected == Some(i);
            let here = seen(mark);
            let place = self.place(i, mark, view);
            if let Some((texture, r)) = &self.drawn[i].shown
                && (here || selected)
            {
                let r = Rect::from_min_max(view.on_screen((r.left(), r.top())), view.on_screen((r.right(), r.bottom())));
                let tint = if here { Color32::WHITE } else { Color32::WHITE.gamma_multiply(0.35) };
                p.with_clip_rect(view.rect).image(texture.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
            }
            if !selected {
                continue;
            }
            match mark.kind {
                Kind::Arrow => {
                    for end in [mark.from, mark.to] {
                        p.rect_filled(Rect::from_center_size(view.on_screen(end), Vec2::splat(6.0)), CornerRadius::same(1), TEXT);
                    }
                }
                Kind::Box => handles(p, place),
                Kind::Text(_) => {
                    p.rect_stroke(place, CornerRadius::ZERO, Stroke::new(1.0, TEXT), egui::StrokeKind::Outside);
                }
            }
        }
    }

    /// Colour and size of the selected mark and of the next ones.
    pub fn look(&mut self, ui: &mut Ui, marks: &mut [Mark]) {
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let names = [t("Red"), t("Yellow"), t("Green"), t("Blue"), t("White"), t("Black")];
            for (color, name) in COLORS.into_iter().zip(names) {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(24.0, CONTROL_H), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, self.color == color, name));
                let on = self.color == color;
                let edge = if on || resp.has_focus() { TEXT } else { LINE_STRONG };
                let p = ui.painter();
                let dot = Rect::from_center_size(rect.center(), Vec2::splat(22.0));
                p.rect(dot, CornerRadius::same(4), BG, Stroke::new(if on { 2.0 } else { 1.0 }, edge), egui::StrokeKind::Inside);
                p.rect_filled(dot.shrink(4.0), CornerRadius::same(2), Color32::from_rgb(color[0], color[1], color[2]));
                if resp.on_hover_text(name).clicked() {
                    self.color = color;
                    self.with_selected(marks, |m| m.color = color);
                }
            }
        });
        ui.add_space(4.0);
        let before = self.size;
        segmented(ui, &mut self.size, &[(Size::Small, "S"), (Size::Medium, "M"), (Size::Large, "L")], true);
        if self.size != before {
            let size = self.size;
            self.with_selected(marks, |m| m.size = size);
        }
    }

    fn with_selected(&self, marks: &mut [Mark], change: impl FnOnce(&mut Mark)) {
        if let Some(m) = self.selected.and_then(|i| marks.get_mut(i)) {
            change(m);
        }
    }

    /// The text of the selected mark, and the button that removes it.
    pub fn content(&mut self, ui: &mut Ui, marks: &mut Vec<Mark>, shape: Shape) {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let some = self.selected.is_some_and(|i| i < marks.len());
            if ui.add_enabled(some, btn(t("Remove"))).on_hover_text(t("Remove the selected mark")).clicked() {
                self.remove(marks);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let Some(mark) = self.selected.and_then(|i| marks.get_mut(i)) else {
                    ui.add(egui::Label::new(egui::RichText::new(hint(shape)).size(12.0).color(MUTED)).truncate());
                    return;
                };
                if let Kind::Text(text) = &mut mark.kind {
                    let field = egui::TextEdit::singleline(text)
                        .id(Id::unique("mark-text"))
                        .hint_text(t("Type the text here"))
                        .char_limit(200)
                        .desired_width(ui.available_width())
                        .margin(egui::Margin::symmetric(8, 6));
                    let field = ui.add(field);
                    if std::mem::take(&mut self.focus) {
                        field.request_focus();
                    }
                } else {
                    ui.label(caps(if mark.kind == Kind::Arrow { t("Arrow") } else { t("Box") }, MUTED));
                }
            });
        });
    }
}

fn hint(shape: Shape) -> &'static str {
    match shape {
        Shape::Arrow => t("Drag on the picture to draw an arrow"),
        Shape::Box => t("Drag on the picture to draw a box"),
        Shape::Text => t("Click on the picture to place text"),
    }
}

/// The texture can be used again when only the times differ.
fn same_look(a: &Mark, b: &Mark) -> bool {
    a.kind == b.kind && (a.from, a.to) == (b.from, b.to) && (a.color, a.size) == (b.color, b.size)
}

fn cursor(part: Option<Part>, shape: Shape) -> CursorIcon {
    match part {
        None if shape == Shape::Text => CursorIcon::Text,
        None => CursorIcon::Crosshair,
        Some(Part::Move) => CursorIcon::Move,
        Some(Part::From | Part::To) => CursorIcon::Crosshair,
        Some(Part::Edges(x, y)) => CropPart::Edges(x, y).cursor(),
    }
}

/// The grabbed mark with the pointer at `to`.
fn moved(grab: &Grab, to: Point, picture: (u32, u32)) -> Mark {
    let mut m = grab.before.clone();
    let by = (to.0 - grab.from.0, to.1 - grab.from.1);
    match grab.part {
        Part::Move => {
            let [x0, y0, x1, y1] = m.sides();
            // The middle stays in the picture; for text, where it begins.
            let hold = |by: f32, lo: f32, hi: f32, max: u32| {
                let middle = (lo + hi) / 2.0;
                by.clamp((-middle).min(0.0), (max as f32 - middle).max(0.0))
            };
            let by = (hold(by.0, x0, x1, picture.0), hold(by.1, y0, y1, picture.1));
            for p in [&mut m.from, &mut m.to] {
                *p = (p.0 + by.0, p.1 + by.1);
            }
        }
        Part::From => m.from = to,
        Part::To => m.to = to,
        Part::Edges(x, y) => {
            let [mut x0, mut y0, mut x1, mut y1] = m.sides();
            match x {
                -1 => x0 = to.0,
                1 => x1 = to.0,
                _ => {}
            }
            match y {
                -1 => y0 = to.1,
                1 => y1 = to.1,
                _ => {}
            }
            (m.from, m.to) = ((x0, y0), (x1, y1));
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: (u32, u32) = (1000, 500);

    fn view() -> View {
        View::fit(Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(500.0, 400.0)), PICTURE)
    }

    fn mark(kind: Kind, from: Point, to: Point) -> Mark {
        Mark { kind, from, to, color: COLORS[1], size: Size::Medium, when: None }
    }

    #[test]
    fn the_view_keeps_the_shape_and_maps_both_ways() {
        let v = view();
        assert_eq!((v.scale, v.rect.height(), v.rect.top()), (0.5, 250.0, 95.0));
        assert_eq!(v.on_screen((100.0, 50.0)), Pos2::new(60.0, 120.0));
        assert_eq!(v.in_picture(Pos2::new(60.0, 120.0)), (100.0, 50.0));
        assert_eq!(v.in_picture(Pos2::new(-60.0, 9999.0)), (0.0, 500.0), "stays in the picture");
    }

    #[test]
    fn drags_draw_move_and_resize() {
        let v = view();
        let mut marker = Marker::default();
        let mut marks = Vec::new();
        // Draws a new arrow from where the button went down.
        marker.press(&mut marks, Shape::Arrow, v, v.on_screen((100.0, 100.0)), true);
        let grab = marker.grab.clone().unwrap();
        marks[0] = moved(&grab, (400.0, 300.0), PICTURE);
        assert_eq!((marks[0].from, marks[0].to), ((100.0, 100.0), (400.0, 300.0)));
        // Its tip, its middle and next to it.
        assert_eq!(marker.hit(&marks, v, v.on_screen((400.0, 300.0))), Some((0, Part::To)));
        assert_eq!(marker.hit(&marks, v, v.on_screen((250.0, 200.0))), Some((0, Part::Move)));
        assert_eq!(marker.hit(&marks, v, v.on_screen((250.0, 400.0))), None);
        // Moving takes both ends along, whichever tool is chosen.
        marker.press(&mut marks, Shape::Text, v, v.on_screen((250.0, 200.0)), true);
        marks[0] = moved(&marker.grab.clone().unwrap(), (260.0, 230.0), PICTURE);
        assert_eq!((marks[0].from, marks[0].to), ((110.0, 130.0), (410.0, 330.0)));
        let far = moved(&marker.grab.clone().unwrap(), (9999.0, 200.0), PICTURE);
        assert_eq!((far.from.0 + far.to.0) / 2.0, 1000.0, "not out of the picture");
    }

    #[test]
    fn boxes_are_pulled_by_their_edges() {
        let before = mark(Kind::Box, (300.0, 200.0), (100.0, 100.0));
        let grab = |part| Grab { part, from: (0.0, 0.0), before: before.clone() };
        assert_eq!(moved(&grab(Part::Edges(1, 0)), (500.0, 9.0), PICTURE).sides(), [100.0, 100.0, 500.0, 200.0]);
        assert_eq!(moved(&grab(Part::Edges(-1, -1)), (50.0, 60.0), PICTURE).sides(), [50.0, 60.0, 300.0, 200.0]);
    }

    #[test]
    fn a_click_places_text_but_no_arrow() {
        let v = view();
        let mut marker = Marker::default();
        let mut marks = Vec::new();
        marker.press(&mut marks, Shape::Arrow, v, v.on_screen((100.0, 100.0)), false);
        assert!(marks.is_empty());
        marker.press(&mut marks, Shape::Text, v, v.on_screen((100.0, 100.0)), false);
        assert!(marker.focus && marks[0].is_empty());
        // Clicking elsewhere without typing leaves nothing behind.
        marker.press(&mut marks, Shape::Text, v, v.on_screen((700.0, 400.0)), false);
        assert_eq!(marks.len(), 1);
        marker.remove(&mut marks);
        assert!(marks.is_empty() && marker.selected.is_none());
    }
}
