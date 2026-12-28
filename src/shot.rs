//! Screenshots: the picture that was taken, what is changed on it, and the panel to do that in.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use image::codecs::jpeg::JpegEncoder;
use image::{ImageFormat, Rgb, RgbImage, RgbaImage, imageops};

use crate::advanced::cover_row;
use crate::app::{ClipForgeApp, EditTool, Phase};
use crate::draw::{self, Mark};
use crate::encoder::{Cover, Crop, cover_cell};
use crate::i18n::t;
use crate::marks::{Marker, Shape, View};
use crate::ui::{Areas, BG, CONTROL_H, DIM, LINE_STRONG, MUTED, btn, caps, crop_row, is_busy, mono, panel, primary_btn, segmented, undo_keys};
use crate::undo::Undo;

/// Changes to the picture, applied when it is saved or copied.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShotEdit {
    pub marks: Vec<Mark>,
    pub hidden: Vec<Crop>,
    pub cover: Cover,
    pub crop: Option<Crop>,
}

impl ShotEdit {
    /// The finished picture. Takes a moment, so call it off the GUI thread.
    pub fn apply(&self, taken: &RgbaImage) -> RgbaImage {
        let mut picture = taken.clone();
        let cell = (self.cover == Cover::Blur).then(|| cover_cell(taken.height()) as f32);
        for c in &self.hidden {
            draw::hide(&mut picture, [c.x, c.y, c.width, c.height], cell);
        }
        draw::draw(&mut picture, &self.marks);
        match self.crop {
            Some(c) => imageops::crop_imm(&picture, c.x, c.y, c.width, c.height).to_image(),
            None => picture,
        }
    }

    /// The part of the picture to read text from: what is hidden stays hidden, but arrows and
    /// boxes would only be in the way.
    pub fn to_read(&self, taken: &RgbaImage) -> RgbaImage {
        Self { marks: Vec::new(), ..self.clone() }.apply(taken)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Png,
    Jpeg,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg => "jpg",
        }
    }

    pub fn write(self, picture: &RgbaImage, out: &Path) -> Result<()> {
        match self {
            Format::Png => picture.save_with_format(out, ImageFormat::Png)?,
            Format::Jpeg => {
                // JPEG has no transparency: the round corners of a window become white.
                let flat = RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
                    let [r, g, b, a] = picture.get_pixel(x, y).0;
                    let on_white = |v: u8| ((u32::from(v) * u32::from(a) + 255 * (255 - u32::from(a)) + 127) / 255) as u8;
                    Rgb([r, g, b].map(on_white))
                });
                let mut file = std::io::BufWriter::new(std::fs::File::create(out)?);
                JpegEncoder::new_with_quality(&mut file, 92).encode_image(&flat)?;
                std::io::Write::flush(&mut file).context("writing the picture")?;
            }
        }
        Ok(())
    }
}

/// A picture fresh from the screen, with a smaller copy to show.
pub struct Taken {
    picture: RgbaImage,
    small: RgbaImage,
}

impl Taken {
    /// Takes a moment, so call it off the GUI thread.
    pub fn new(picture: RgbaImage) -> Self {
        const MAX: u32 = 2048;
        let (w, h) = picture.dimensions();
        let scale = (f64::from(MAX) / f64::from(w.max(h))).min(1.0);
        let small = if scale < 1.0 {
            let side = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
            imageops::resize(&picture, side(w), side(h), imageops::FilterType::Triangle)
        } else {
            picture.clone()
        };
        Self { picture, small }
    }
}

/// A hidden part as it is shown.
struct Patch {
    area: Crop,
    cover: Cover,
    texture: egui::TextureHandle,
}

/// The screenshot being edited.
pub struct Shot {
    pub taken: Arc<RgbaImage>,
    pub edit: ShotEdit,
    pub format: Format,
    small: RgbaImage,
    texture: egui::TextureHandle,
    patches: Vec<Patch>,
    tool: EditTool,
    selected: Option<usize>,
    marker: Marker,
    history: Undo<ShotEdit>,
}

impl Shot {
    pub fn new(ctx: &egui::Context, taken: Taken) -> Self {
        let edit = ShotEdit::default();
        Self {
            texture: ctx.load_texture("screenshot", color_image(&taken.small), egui::TextureOptions::LINEAR),
            taken: Arc::new(taken.picture),
            small: taken.small,
            history: Undo::new(edit.clone()),
            edit,
            format: Format::default(),
            patches: Vec::new(),
            tool: EditTool::Mark(Shape::Arrow),
            selected: None,
            marker: Marker::default(),
        }
    }

    fn undo(&mut self) {
        // Text may have been typed until just now.
        self.history.note(&self.edit, false);
        if let Some(edit) = self.history.undo() {
            self.edit = edit;
            (self.selected, self.marker.selected) = (None, None);
        }
    }

    /// Bring the pictures of the hidden parts up to date.
    fn refresh_patches(&mut self, ctx: &egui::Context) {
        let scale = self.small.width() as f32 / self.taken.width().max(1) as f32;
        self.patches.truncate(self.edit.hidden.len());
        for (i, area) in self.edit.hidden.iter().enumerate() {
            if self.patches.get(i).is_some_and(|p| p.area == *area && p.cover == self.edit.cover) {
                continue;
            }
            let at = |v: u32| (v as f32 * scale).round() as u32;
            let (x, y) = (at(area.x).min(self.small.width() - 1), at(area.y).min(self.small.height() - 1));
            let (w, h) = (at(area.width).max(1), at(area.height).max(1));
            let mut part = imageops::crop_imm(&self.small, x, y, w, h).to_image();
            let cell = (self.edit.cover == Cover::Blur).then(|| cover_cell(self.taken.height()) as f32 * scale);
            let (w, h) = part.dimensions();
            draw::hide(&mut part, [0, 0, w, h], cell);
            let texture = ctx.load_texture(format!("hidden-{i}"), color_image(&part), egui::TextureOptions::LINEAR);
            let patch = Patch { area: *area, cover: self.edit.cover, texture };
            match self.patches.get_mut(i) {
                Some(p) => *p = patch,
                None => self.patches.push(patch),
            }
        }
    }

    fn picture(&mut self, ui: &mut Ui, enabled: bool) {
        let size = self.taken.dimensions();
        let width = ui.available_width();
        // As high as the picture needs, within limits that leave room on small screens.
        let height = (width * size.1 as f32 / size.0.max(1) as f32).min(size.1 as f32).clamp(120.0, 400.0);
        let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
        let mut view = View::fit(rect, size);
        if view.scale > 1.0 {
            // A small window is not blown up.
            let middle = size_of(size);
            view = View { rect: Rect::from_center_size(rect.center(), middle), scale: 1.0, picture: size };
        }
        let mut areas = Areas {
            crop: &mut self.edit.crop,
            hidden: &mut self.edit.hidden,
            selected: &mut self.selected,
            tool: self.tool,
        };
        match self.tool {
            EditTool::Mark(shape) if enabled => self.marker.edit(ui, &resp, &mut self.edit.marks, shape, view),
            EditTool::Mark(_) => {}
            _ => areas.edit(ui, &resp, view, enabled),
        }
        self.refresh_patches(ui.ctx());

        let p = ui.painter();
        let whole = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        p.rect_filled(rect, CornerRadius::ZERO, BG);
        p.image(self.texture.id(), view.rect, whole, Color32::WHITE);
        for patch in &self.patches {
            p.image(patch.texture.id(), view.area(patch.area), whole, Color32::WHITE);
        }
        let marking = enabled && matches!(self.tool, EditTool::Mark(_));
        self.marker.paint(p, &self.edit.marks, view, marking, |_| true);
        p.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.0, LINE_STRONG), egui::StrokeKind::Inside);
        let areas = Areas {
            crop: &mut self.edit.crop,
            hidden: &mut self.edit.hidden,
            selected: &mut self.selected,
            tool: self.tool,
        };
        areas.paint(p, view);
    }

    fn tools(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(caps(t("Drag to"), MUTED));
            let tools = [
                (EditTool::Mark(Shape::Arrow), t("Arrow")),
                (EditTool::Mark(Shape::Box), t("Box")),
                (EditTool::Mark(Shape::Text), t("Text")),
                (EditTool::Hide, t("Hide")),
                (EditTool::Crop, t("Crop")),
            ];
            segmented(ui, &mut self.tool, &tools, true);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let undo = ui.add_enabled(self.history.can_undo(), btn(t("Undo")));
                if undo.on_hover_text(t("Take back the last change")).clicked() {
                    self.undo();
                }
            });
        });
        match self.tool {
            EditTool::Mark(shape) => {
                ui.horizontal(|ui| {
                    self.marker.look(ui, &mut self.edit.marks);
                    ui.add_space(4.0);
                    self.marker.content(ui, &mut self.edit.marks, shape);
                });
            }
            EditTool::Hide => {
                ui.horizontal(|ui| cover_row(ui, &mut self.edit.hidden, &mut self.edit.cover, &mut self.selected, false));
            }
            EditTool::Crop => crop_row(ui, &mut self.edit.crop, self.taken.dimensions()),
        }
    }
}

fn size_of((w, h): (u32, u32)) -> Vec2 {
    Vec2::new(w as f32, h as f32)
}

fn color_image(picture: &RgbaImage) -> egui::ColorImage {
    let size = [picture.width() as usize, picture.height() as usize];
    egui::ColorImage::from_rgba_unmultiplied(size, picture.as_raw())
}

enum Press {
    Save,
    Copy,
    CopyText,
    Discard,
}

/// The editor, in place of the recording panels.
pub fn shot_panel(app: &mut ClipForgeApp, ui: &mut Ui, ctx: &egui::Context) {
    let saving = matches!(app.phase, Phase::ShotSaving(..));
    let reading = app.is_reading();
    let (Phase::Shot(shot) | Phase::ShotSaving(shot, _)) = &mut app.phase else { return };
    let mut press = None;
    let (w, h) = shot.edit.crop.map_or(shot.taken.dimensions(), |c| (c.width, c.height));
    panel(ui, "01", t("Screenshot"), Some(format!("{w}×{h}")), |ui| {
        shot.picture(ui, !saving);
        ui.add_enabled_ui(!saving, |ui| {
            shot.tools(ui);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(primary_btn(t("Save"))).clicked() {
                        press = Some(Press::Save);
                    }
                    let formats = [Format::Png, Format::Jpeg].map(|f| (f, f.label()));
                    let left = Layout::left_to_right(Align::Center);
                    ui.allocate_ui_with_layout(Vec2::new(98.0, CONTROL_H), left, |ui| {
                        segmented(ui, &mut shot.format, &formats, true);
                    });
                    ui.add_space(8.0);
                    let copy = ui.add(btn(t("Copy picture")));
                    if copy.on_hover_text(t("Copy the picture, to paste it into a chat or a document")).clicked() {
                        press = Some(Press::Copy);
                    }
                    let text = ui.add_enabled(!reading, btn(t("Copy text")));
                    let tip = t("Copy the words in the picture. The first time, the text recognition is downloaded (10 MB). The picture stays on this computer.");
                    if text.on_hover_text(tip).clicked() {
                        press = Some(Press::CopyText);
                    }
                    if ui.add(btn(t("Discard"))).clicked() {
                        press = Some(Press::Discard);
                    }
                    if saving || reading {
                        ui.spinner();
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let note = if shot.edit.hidden.is_empty() { "" } else { t("Hidden parts are gone for good once saved") };
                        ui.add(egui::Label::new(mono(note, 11.0, DIM)).truncate());
                    });
                });
            });
        });
        if !saving && undo_keys(ui) {
            shot.undo();
        }
        shot.history.note(&shot.edit, is_busy(ui));
    });
    match press {
        Some(Press::Save) => app.save_shot(ctx),
        Some(Press::Copy) => app.copy_shot(ctx),
        Some(Press::CopyText) => app.copy_shot_text(ctx),
        Some(Press::Discard) => app.discard(),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::{COLORS, Kind, Size};
    use image::Rgba;

    fn edit() -> ShotEdit {
        let mark = Mark {
            kind: Kind::Box,
            from: (100.0, 50.0),
            to: (200.0, 120.0),
            color: COLORS[2],
            size: Size::Large,
            when: None,
        };
        ShotEdit {
            marks: vec![mark],
            hidden: vec![Crop { x: 0, y: 0, width: 60, height: 60 }],
            cover: Cover::Solid,
            crop: Some(Crop { x: 40, y: 20, width: 200, height: 121 }),
        }
    }

    #[test]
    fn changes_are_applied_in_the_place_they_were_made() {
        let taken = RgbaImage::from_pixel(301, 201, Rgba([90, 90, 90, 255]));
        let done = edit().apply(&taken);
        assert_eq!(done.dimensions(), (200, 121));
        assert_eq!(done.get_pixel(0, 0).0, [0, 0, 0, 255], "hidden");
        let green = [COLORS[2][0], COLORS[2][1], COLORS[2][2], 255];
        assert_eq!(done.get_pixel(60, 60).0, green, "the left side of the box");
        assert_eq!(done.get_pixel(110, 60).0, [90, 90, 90, 255]);
        assert_eq!(ShotEdit::default().apply(&taken), taken);

        let read = edit().to_read(&taken);
        assert_eq!((read.dimensions(), read.get_pixel(0, 0).0), ((200, 121), [0, 0, 0, 255]), "still hidden");
        assert_eq!(read.get_pixel(60, 60).0, [90, 90, 90, 255], "no box in the way");
    }

    #[test]
    fn files_can_be_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut picture = RgbaImage::from_pixel(64, 48, Rgba([200, 30, 60, 255]));
        picture.put_pixel(0, 0, Rgba([0, 0, 0, 0]));
        let read = |f: Format| {
            let out = dir.path().join(format!("a.{}", f.extension()));
            f.write(&picture, &out).unwrap();
            image::open(out).unwrap().to_rgba8()
        };
        assert_eq!(read(Format::Png), picture);
        let jpeg = read(Format::Jpeg);
        let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 12);
        assert!(near(jpeg.get_pixel(40, 30).0, [200, 30, 60, 255]), "{:?}", jpeg.get_pixel(40, 30));
        assert!(jpeg.get_pixel(0, 0)[1] > 120, "transparent parts are white: {:?}", jpeg.get_pixel(0, 0));
    }

    #[test]
    fn the_shown_copy_of_a_large_picture_is_smaller() {
        let taken = Taken::new(RgbaImage::new(4096, 1000));
        assert_eq!((taken.picture.dimensions(), taken.small.dimensions()), ((4096, 1000), (2048, 500)));
        assert_eq!(Taken::new(RgbaImage::new(30, 1)).small.dimensions(), (30, 1));
    }
}
