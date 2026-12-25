//! Marks on a picture: arrows, boxes and text, drawn by this app itself, so that they look the same
//! on every system, in the preview, in clips and in screenshots. Everything here works on plain RGBA
//! pictures and knows nothing about clips or windows.

use std::sync::{Arc, LazyLock, Mutex};

use eframe::egui::epaint::FontColorTransferFunction;
use eframe::egui::epaint::text::{FontDefinitions, Fonts, TextOptions};
use eframe::egui::{Color32, FontId};
use image::{Rgba, RgbaImage, imageops};

/// A place in the picture, in pixels.
pub type Point = (f32, f32);

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Points at `to`.
    Arrow,
    /// Outline with the corners `from` and `to`.
    Box,
    /// Begins at `from`, its top left corner; `to` is not used.
    Text(String),
}

/// Thickness of lines and height of letters, in proportion to the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Size {
    Small,
    #[default]
    Medium,
    Large,
}

pub const COLORS: [[u8; 3]; 6] =
    [[0xFF, 0x3B, 0x30], [0xFF, 0xCC, 0x00], [0x34, 0xC7, 0x59], [0x2F, 0x8C, 0xFF], [255, 255, 255], [0, 0, 0]];

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub kind: Kind,
    pub from: Point,
    pub to: Point,
    pub color: [u8; 3],
    pub size: Size,
    /// Seconds of the clip during which it is shown; `None` is always.
    pub when: Option<(f64, f64)>,
}

impl Mark {
    /// Without text there is nothing to see.
    pub fn is_empty(&self) -> bool {
        matches!(&self.kind, Kind::Text(text) if text.trim().is_empty())
    }

    /// Thickness of the lines in a picture of this size.
    pub fn line(&self, picture: (u32, u32)) -> f32 {
        let share = match self.size {
            Size::Small => 0.004,
            Size::Medium => 0.0075,
            Size::Large => 0.013,
        };
        (unit(picture) * share).max(2.0)
    }

    /// Font size in a picture of this size.
    pub fn letters(&self, picture: (u32, u32)) -> f32 {
        let share = match self.size {
            Size::Small => 0.035,
            Size::Medium => 0.055,
            Size::Large => 0.09,
        };
        (unit(picture) * share).max(11.0)
    }

    /// Left, top, right and bottom of a box.
    pub fn sides(&self) -> [f32; 4] {
        let ((x0, y0), (x1, y1)) = (self.from, self.to);
        [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
    }
}

fn unit((w, h): (u32, u32)) -> f32 {
    w.min(h).max(200) as f32
}

/// A drawn mark on a transparent picture just large enough for it.
pub struct Sprite {
    /// Where its top left corner belongs. Always even, because video keeps colour for pairs of pixels.
    pub x: i32,
    pub y: i32,
    pub image: RgbaImage,
}

/// Draw one mark for a picture of size `picture` that is shown `scale` times as large.
pub fn sprite(mark: &Mark, picture: (u32, u32), scale: f32) -> Option<Sprite> {
    if mark.is_empty() {
        return None;
    }
    let at = |(x, y): Point| (x * scale, y * scale);
    let (from, to) = (at(mark.from), at(mark.to));
    let line = mark.line(picture) * scale;
    match &mark.kind {
        Kind::Arrow => {
            let length = distance(from, to).max(0.01);
            // The head gets smaller on a very short arrow.
            let head = (line * 4.5).min(length);
            let half = head * 0.5;
            let along = ((to.0 - from.0) / length, (to.1 - from.1) / length);
            let neck = (to.0 - along.0 * head, to.1 - along.1 * head);
            let side = (-along.1 * half, along.0 * half);
            let corners = [to, (neck.0 + side.0, neck.1 + side.1), (neck.0 - side.0, neck.1 - side.1)];
            let width = line.min(head * 0.5);
            // The shaft ends inside the head.
            let end = (neck.0 + along.0 * head * 0.3, neck.1 + along.1 * head * 0.3);
            Some(shape(&[from, to, corners[1], corners[2]], line, mark.color, |p| {
                (to_segment(p, from, end) - width / 2.0).min(to_triangle(p, corners))
            }))
        }
        Kind::Box => {
            let [x0, y0, x1, y1] = mark.sides().map(|v| v * scale);
            let (middle, half) = (((x0 + x1) / 2.0, (y0 + y1) / 2.0), ((x1 - x0) / 2.0, (y1 - y0) / 2.0));
            let round = line.min(half.0).min(half.1);
            Some(shape(&[(x0, y0), (x1, y1)], line, mark.color, |p| {
                let q = ((p.0 - middle.0).abs() - half.0 + round, (p.1 - middle.1).abs() - half.1 + round);
                let outside = q.0.max(0.0).hypot(q.1.max(0.0)) + q.0.max(q.1).min(0.0) - round;
                outside.abs() - line / 2.0
            }))
        }
        Kind::Text(text) => letters(text, from, mark.letters(picture) * scale, mark.color),
    }
}

/// Draw marks onto a picture, the last one on top.
pub fn draw(image: &mut RgbaImage, marks: &[Mark]) {
    let size = image.dimensions();
    for s in marks.iter().filter_map(|m| sprite(m, size, 1.0)) {
        for (x, y, color) in s.image.enumerate_pixels() {
            let (x, y) = (x as i32 + s.x, y as i32 + s.y);
            if color[3] > 0 && x >= 0 && y >= 0 && (x as u32) < size.0 && (y as u32) < size.1 {
                blend(image.get_pixel_mut(x as u32, y as u32), *color);
            }
        }
    }
}

/// Hide a part of the picture for good. With `cell`, only the average colour of blocks of about that
/// size is left, blurred; without it the part becomes black.
pub fn hide(image: &mut RgbaImage, [x, y, w, h]: [u32; 4], cell: Option<f32>) {
    let (x, y) = (x.min(image.width()), y.min(image.height()));
    let (w, h) = (w.min(image.width() - x), h.min(image.height() - y));
    if w == 0 || h == 0 {
        return;
    }
    let Some(cell) = cell.map(|c| c.max(1.0)) else {
        let black = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        imageops::replace(image, &black, x.into(), y.into());
        return;
    };
    let cells = |side: u32| ((side as f32 / cell).round() as u32).clamp(1, side);
    let (columns, rows) = (cells(w), cells(h));
    // Only the averages go on from here; the pixels themselves are not looked at again.
    let mut sums = vec![[0u64; 5]; (columns * rows) as usize];
    let block = |at: u32, side: u32, count: u32| (u64::from(at) * u64::from(count) / u64::from(side)) as u32;
    for dy in 0..h {
        for dx in 0..w {
            let sum = &mut sums[(block(dy, h, rows) * columns + block(dx, w, columns)) as usize];
            let p = image.get_pixel(x + dx, y + dy);
            for (sum, v) in sum.iter_mut().zip(p.0) {
                *sum += u64::from(v);
            }
            sum[4] += 1;
        }
    }
    let part = RgbaImage::from_fn(w, h, |dx, dy| {
        let [r, g, b, a, n] = sums[(block(dy, h, rows) * columns + block(dx, w, columns)) as usize];
        Rgba([r, g, b, a].map(|v| (v / n.max(1)) as u8))
    });
    let part = imageops::fast_blur(&part, cell * 0.3);
    imageops::replace(image, &part, x.into(), y.into());
}

/// Put `top` over `under`; neither is multiplied with its alpha.
fn blend(under: &mut Rgba<u8>, top: Rgba<u8>) {
    let (a, b) = (f32::from(top[3]) / 255.0, f32::from(under[3]) / 255.0);
    let all = a + b * (1.0 - a);
    if all <= 0.0 {
        return;
    }
    for i in 0..3 {
        let v = (f32::from(top[i]) * a + f32::from(under[i]) * b * (1.0 - a)) / all;
        under[i] = v.round() as u8;
    }
    under[3] = (all * 255.0).round() as u8;
}

/// An empty picture around `points` with `margin` to spare, and its place.
fn canvas(points: &[Point], margin: f32) -> Sprite {
    let low = |pick: fn(&Point) -> f32| {
        let v = points.iter().map(pick).fold(f32::MAX, f32::min) - margin;
        (v / 2.0).floor() as i32 * 2
    };
    let high = |pick: fn(&Point) -> f32| (points.iter().map(pick).fold(f32::MIN, f32::max) + margin).ceil() as i32;
    let (x, y) = (low(|p| p.0), low(|p| p.1));
    let side = |from: i32, to: i32| (to - from).clamp(1, 16_384) as u32;
    Sprite { x, y, image: RgbaImage::new(side(x, high(|p| p.0)), side(y, high(|p| p.1))) }
}

/// Fill where `distance` is negative, with soft edges.
fn shape(points: &[Point], margin: f32, [r, g, b]: [u8; 3], distance: impl Fn(Point) -> f32) -> Sprite {
    let mut s = canvas(points, margin + 1.0);
    for (x, y, out) in s.image.enumerate_pixels_mut() {
        let d = distance(((x as i32 + s.x) as f32 + 0.5, (y as i32 + s.y) as f32 + 0.5));
        *out = Rgba([r, g, b, ((0.5 - d).clamp(0.0, 1.0) * 255.0).round() as u8]);
    }
    s
}

pub fn distance(a: Point, b: Point) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Distance of `p` from the line between `a` and `b`.
pub fn to_segment(p: Point, a: Point, b: Point) -> f32 {
    let (ab, ap) = ((b.0 - a.0, b.1 - a.1), (p.0 - a.0, p.1 - a.1));
    let length = ab.0 * ab.0 + ab.1 * ab.1;
    let t = if length > 0.0 { ((ap.0 * ab.0 + ap.1 * ab.1) / length).clamp(0.0, 1.0) } else { 0.0 };
    distance(p, (a.0 + ab.0 * t, a.1 + ab.1 * t))
}

/// Distance of `p` from a triangle, negative inside.
fn to_triangle(p: Point, [a, b, c]: [Point; 3]) -> f32 {
    let side = |a: Point, b: Point| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
    let sides = [side(a, b), side(b, c), side(c, a)];
    let inside = sides.iter().all(|s| *s >= 0.0) || sides.iter().all(|s| *s <= 0.0);
    let edge = to_segment(p, a, b).min(to_segment(p, b, c)).min(to_segment(p, c, a));
    if inside { -edge } else { edge }
}

/// One line of text in the font of the app, a little bolder, with a contrasting rim so that it can be
/// read on any picture.
fn letters(text: &str, at: Point, size: f32, color: [u8; 3]) -> Option<Sprite> {
    // Reading the fonts takes a moment, so they are kept. Starting over now and then keeps the
    // picture with all letters used so far small.
    static FONTS: LazyLock<Mutex<Option<Fonts>>> = LazyLock::new(Mutex::default);
    let options = TextOptions {
        max_texture_side: 8192,
        color_transfer_function: FontColorTransferFunction::Off,
        font_hinting: false,
        ..TextOptions::default()
    };
    let mut kept = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    if kept.as_ref().is_some_and(|f| f.font_atlas_fill_ratio() > 0.5) {
        *kept = None;
    }
    let fonts = kept.get_or_insert_with(|| Fonts::new(options, FontDefinitions::default()));
    let line = text.trim().replace(['\n', '\r', '\t'], " ");
    let galley: Arc<_> =
        fonts.with_pixels_per_point(1.0).layout_no_wrap(line, FontId::proportional(size), Color32::WHITE);
    let atlas = fonts.texture_atlas().image();

    let rim = (size / 13.0).max(1.0);
    let bold = size / 45.0;
    let far = (at.0 + galley.size().x, at.1 + galley.size().y);
    let mut s = canvas(&[at, far], rim + bold + 2.0);
    let (w, h) = s.image.dimensions();
    // How much of every pixel the letters cover.
    let mut ink = vec![0f32; (w * h) as usize];
    for row in &galley.rows {
        for glyph in row.row.glyphs.iter().filter(|g| !g.uv_rect.is_nothing()) {
            let uv = glyph.uv_rect;
            let left = at.0 + row.pos.x + glyph.pos.x + uv.offset.x - s.x as f32;
            let top = at.1 + row.pos.y + glyph.pos.y + uv.offset.y - s.y as f32;
            let (left, top) = (left.round() as i32, top.round() as i32);
            for v in uv.min[1]..uv.max[1] {
                for u in uv.min[0]..uv.max[0] {
                    let (x, y) = (left + i32::from(u - uv.min[0]), top + i32::from(v - uv.min[1]));
                    if (0..w as i32).contains(&x) && (0..h as i32).contains(&y) {
                        let cover = f32::from(atlas.pixels()[usize::from(v) * atlas.resolution()[0] + usize::from(u)].a()) / 255.0;
                        let i = (y as u32 * w + x as u32) as usize;
                        ink[i] = ink[i].max(cover);
                    }
                }
            }
        }
    }
    let ink = widen(&ink, w as usize, bold);
    let edge = widen(&ink, w as usize, rim);
    let light = color.iter().map(|c| u32::from(*c)).sum::<u32>() > 200;
    let under = if light { [0, 0, 0] } else { [255, 255, 255] };
    for ((out, ink), edge) in s.image.pixels_mut().zip(ink).zip(edge) {
        *out = Rgba([under[0], under[1], under[2], (edge * 0.8 * 255.0).round() as u8]);
        blend(out, Rgba([color[0], color[1], color[2], (ink * 255.0).round() as u8]));
    }
    Some(s)
}

/// Let what is covered grow by `by` pixels in every direction.
fn widen(ink: &[f32], width: usize, by: f32) -> Vec<f32> {
    let reach = by.ceil() as i32;
    // Which neighbours count, and how much; the outermost ones only in part.
    let near: Vec<(i32, i32, f32)> = (-reach..=reach)
        .flat_map(|y| (-reach..=reach).map(move |x| (x, y)))
        .map(|(x, y)| (x, y, (by + 1.0 - (x as f32).hypot(y as f32)).clamp(0.0, 1.0)))
        .filter(|(.., share)| *share > 0.0)
        .collect();
    let height = ink.len() / width.max(1);
    let mut out = vec![0f32; ink.len()];
    for (i, v) in ink.iter().enumerate().filter(|(_, v)| **v > 0.0) {
        let (x, y) = ((i % width) as i32, (i / width) as i32);
        for (dx, dy, share) in &near {
            let (x, y) = (x + dx, y + dy);
            if (0..width as i32).contains(&x) && (0..height as i32).contains(&y) {
                let to = &mut out[y as usize * width + x as usize];
                *to = to.max(v * share);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 3] = COLORS[0];
    const PICTURE: (u32, u32) = (640, 480);

    fn mark(kind: Kind, from: Point, to: Point) -> Mark {
        Mark { kind, from, to, color: RED, size: Size::Medium, when: None }
    }

    fn drawn(m: Mark) -> RgbaImage {
        let mut p = RgbaImage::from_pixel(PICTURE.0, PICTURE.1, Rgba([10, 20, 30, 255]));
        draw(&mut p, &[m]);
        p
    }

    fn is_red(p: &RgbaImage, x: u32, y: u32) -> bool {
        p.get_pixel(x, y).0 == [RED[0], RED[1], RED[2], 255]
    }

    #[test]
    fn an_arrow_runs_from_start_to_tip() {
        let p = drawn(mark(Kind::Arrow, (100.0, 100.0), (300.0, 100.0)));
        assert!(is_red(&p, 101, 100) && is_red(&p, 200, 100) && is_red(&p, 296, 100));
        assert!(!is_red(&p, 304, 100) && !is_red(&p, 90, 100));
        // The head is wider than the shaft, and only at the tip.
        assert!(is_red(&p, 286, 105) && !is_red(&p, 200, 105));
        assert_eq!(p.get_pixel(200, 200).0, [10, 20, 30, 255], "the rest is untouched");
    }

    #[test]
    fn a_box_is_an_outline_whichever_way_it_was_drawn() {
        let one = drawn(mark(Kind::Box, (50.0, 60.0), (250.0, 160.0)));
        assert!(is_red(&one, 150, 60) && is_red(&one, 50, 100) && is_red(&one, 250, 100));
        assert!(!is_red(&one, 150, 100), "empty inside");
        assert_eq!(one, drawn(mark(Kind::Box, (250.0, 160.0), (50.0, 60.0))));
    }

    #[test]
    fn text_has_its_umlauts_and_a_rim() {
        let red = |text: &str| {
            let m = Mark { size: Size::Large, ..mark(Kind::Text(text.into()), (100.0, 100.0), (0.0, 0.0)) };
            drawn(m).pixels().filter(|p| p.0 == [RED[0], RED[1], RED[2], 255]).count()
        };
        for (with, without) in [("Ä", "A"), ("ö", "o"), ("Ü", "U"), ("Maß €", "Ma €")] {
            assert!(red(with) > red(without) + 5, "{with}");
        }
        let p = drawn(mark(Kind::Text("I".into()), (100.0, 100.0), (0.0, 0.0)));
        assert!(p.pixels().any(|p| p.0[..3].iter().all(|c| *c < 8)), "a dark rim");
        assert!(sprite(&mark(Kind::Text(" ".into()), (0.0, 0.0), (0.0, 0.0)), PICTURE, 1.0).is_none());
    }

    #[test]
    fn a_smaller_preview_shows_the_same_place() {
        let text = Kind::Text("Größe ändern: Übersicht".into());
        for m in [
            mark(Kind::Arrow, (400.0, 500.0), (900.0, 200.0)),
            mark(Kind::Box, (301.0, 303.0), (1001.0, 707.0)),
            mark(text, (300.0, 500.0), (0.0, 0.0)),
        ] {
            // Where the visible part begins and ends.
            let ends = |scale: f32| {
                let s = sprite(&m, (1920, 1080), scale).unwrap();
                let seen = s.image.enumerate_pixels().filter(|(.., p)| p[3] > 100);
                seen.fold([f32::MAX, f32::MAX, 0.0, 0.0], |e, (x, y, _)| {
                    let (x, y) = ((x as i32 + s.x) as f32 / scale, (y as i32 + s.y) as f32 / scale);
                    [e[0].min(x), e[1].min(y), e[2].max(x), e[3].max(y)]
                })
            };
            let (full, small) = (ends(1.0), ends(0.25));
            assert!(full.iter().zip(small).all(|(a, b)| (a - b).abs() <= 8.0), "{full:?} {small:?}");
        }
    }

    /// Pictures that differ only in what is hidden come out the same.
    #[test]
    fn what_is_hidden_cannot_be_told_apart() {
        let area = [40, 30, 200, 90];
        let inside = |x: u32, y: u32| (40..240).contains(&x) && (30..120).contains(&y);
        let picture = |secret: u32| {
            let mut p = RgbaImage::from_fn(300, 200, |x, y| match (inside(x, y), (x + secret) / 4 % 2) {
                (true, 0) => Rgba([16, 16, 16, 255]),
                (true, _) => Rgba([235, 235, 235, 255]),
                _ => Rgba([40, 160, 90, 255]),
            });
            let open = p.clone();
            hide(&mut p, area, Some(32.0));
            assert!(p.enumerate_pixels().all(|(x, y, c)| inside(x, y) || c == open.get_pixel(x, y)), "the rest stays");
            p
        };
        let (a, b) = (picture(0), picture(4));
        let most = a.iter().zip(b.iter()).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(most.unwrap() <= 24, "{most:?}");
        let mut black = a;
        hide(&mut black, [250, 150, 999, 999], None);
        assert_eq!((black.get_pixel(299, 199).0, black.get_pixel(249, 199).0), ([0, 0, 0, 255], [40, 160, 90, 255]));
        hide(&mut black, [999, 0, 5, 5], Some(32.0));
    }

    #[test]
    fn sprites_begin_at_even_pixels() {
        for x in 0..4 {
            let s = sprite(&mark(Kind::Box, (31.0 + x as f32, 40.0), (90.0, 91.0)), PICTURE, 1.0).unwrap();
            assert_eq!((s.x % 2, s.y % 2), (0, 0));
        }
        // Also left of the picture.
        let s = sprite(&mark(Kind::Box, (0.0, 0.0), (90.0, 91.0)), PICTURE, 1.0).unwrap();
        assert!(s.x < 0 && s.x % 2 == 0);
    }
}
