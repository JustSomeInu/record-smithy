//! Reads the text in a picture, on this computer. Two small models do it, the same ones PDF Smithy
//! uses: `ocrs` finds the words, PaddleOCR's PP-OCRv5 Latin recognizer reads them (English, German
//! and other languages in Latin letters). They are downloaded once, for all apps together.
//! Keep this file the same in every app that has it.

use std::fmt::Display;
use std::fs;
use std::io::{Error, Read, Result, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::{DynamicImage, Rgb, RgbImage, imageops};
use ocrs::{ImageSource, OcrEngine, OcrEngineParams};
use rten::{Model, ModelOptions, op_registry};
use rten_imageproc::{BoundingRect, Point, RetrievalMode, RotatedRect, find_contours, min_area_rect, simplify_polygon};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;
use sha2::{Digest, Sha256};

struct ModelFile {
    name: &'static str,
    url: &'static str,
    size: u64,
    sha256: &'static str,
}

const DETECTION: ModelFile = ModelFile {
    name: "text-detection.onnx",
    url: "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx",
    size: 2_499_479,
    sha256: "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
};
const RECOGNITION: ModelFile = ModelFile {
    name: "latin-ppocrv5-rec.onnx",
    url: "https://huggingface.co/monkt/paddleocr-onnx/resolve/7b02d0a30a07ba2b92ad1ff5a8941ae2c633de65/languages/latin/rec.onnx",
    size: 7_862_832,
    sha256: "614ffc2d6d3902d360fad7f1b0dd455ee45e877069d14c4e51a99dc4ef144409",
};
const LETTERS: ModelFile = ModelFile {
    name: "latin-ppocrv5-dict.txt",
    url: "https://huggingface.co/monkt/paddleocr-onnx/resolve/7b02d0a30a07ba2b92ad1ff5a8941ae2c633de65/languages/latin/dict.txt",
    size: 1_634,
    sha256: "3c0a8a79b612653c25f765271714f71281e4e955962c153e272b7b8c1d2b13ff",
};
const FILES: [&ModelFile; 3] = [&DETECTION, &RECOGNITION, &LETTERS];

/// Where the models are kept for all apps, and where PDF Smithy may already have put them.
fn folders() -> [PathBuf; 2] {
    let cache = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    [cache.join("forge-suite").join("ocr"), cache.join("pdf-anvil").join("models")]
}

fn matches(data: &[u8], file: &ModelFile) -> bool {
    let sum: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
    sum == file.sha256
}

/// The contents of a model file that is there and undamaged.
fn stored(folders: &[PathBuf], file: &ModelFile) -> Option<Vec<u8>> {
    folders.iter().filter_map(|dir| fs::read(dir.join(file.name)).ok()).find(|data| matches(data, file))
}

/// Whether text can be read without a download.
pub fn ready() -> bool {
    FILES.iter().all(|f| stored(&folders(), f).is_some())
}

/// Downloads what is missing. `progress` gets the bytes that are there and the bytes of all files.
pub fn download(progress: impl FnMut(u64, u64)) -> Result<()> {
    download_to(&folders(), &FILES, progress)
}

fn download_to(folders: &[PathBuf], files: &[&ModelFile], mut progress: impl FnMut(u64, u64)) -> Result<()> {
    let total = files.iter().map(|f| f.size).sum();
    let mut done = 0;
    for file in files {
        if stored(folders, file).is_none() {
            let data = fetch(file, |n| progress(done + n, total))?;
            keep(&folders[0], file.name, &data)
                .map_err(|e| Error::other(format!("The text recognition could not be saved: {e}")))?;
        }
        done += file.size;
        progress(done, total);
    }
    Ok(())
}

fn fetch(file: &ModelFile, mut progress: impl FnMut(u64)) -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(600)))
        .build()
        .into();
    let failed = |e: &dyn Display| Error::other(format!("The text recognition could not be downloaded: {e}"));
    let response = agent.get(file.url).call().map_err(|e| failed(&e))?;
    // One byte more than expected is enough to know that it is another file.
    let mut body = response.into_body().into_reader().take(file.size + 1);
    let mut data = Vec::new();
    let mut part = vec![0; 1 << 16];
    loop {
        match body.read(&mut part).map_err(|e| failed(&e))? {
            0 => break,
            n => data.extend_from_slice(&part[..n]),
        }
        progress(data.len() as u64);
    }
    if !matches(&data, file) {
        return Err(Error::other("The downloaded text recognition is damaged. Try again."));
    }
    Ok(data)
}

/// Another app may be saving the same file, so each writes one of its own and moves it into place.
fn keep(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    fs::create_dir_all(dir)?;
    let part = dir.join(format!("{name}.{}.part", std::process::id()));
    let written = fs::File::create(&part).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()
    });
    let done = written.and_then(|()| fs::rename(&part, dir.join(name)));
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done
}

/// The text in the picture, line by line; empty when there is none. Takes a moment, so call it off
/// the GUI thread.
pub fn read(picture: &DynamicImage) -> Result<String> {
    let (w, h) = (picture.width(), picture.height());
    let scale = (f64::from(PIXELS) / (f64::from(w) * f64::from(h)).max(1.0)).sqrt();
    if scale >= 1.0 {
        return Reader::load()?.read(&flat(picture));
    }
    let side = |v: u32| ((f64::from(v) * scale) as u32).max(1);
    Reader::load()?.read(&flat(&picture.resize_exact(side(w), side(h), imageops::FilterType::Triangle)))
}

/// The picture without transparency, on whichever ground its contents stand out from.
fn flat(picture: &DynamicImage) -> RgbImage {
    if !picture.color().has_alpha() {
        return picture.to_rgb8();
    }
    let picture = picture.to_rgba8();
    let (mut light, mut weight) = (0u64, 0u64);
    for p in picture.pixels() {
        let [r, g, b, a] = p.0.map(u64::from);
        light += (r + g + b) / 3 * a;
        weight += a;
    }
    let ground: u32 = if light > weight * 128 { 0 } else { 255 };
    RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
        let [r, g, b, a] = picture.get_pixel(x, y).0.map(u32::from);
        Rgb([r, g, b].map(|v| ((v * a + ground * (255 - a)) / 255) as u8))
    })
}

/// The size of picture the detection works on.
const TILE: (u32, u32) = (800, 600);
/// How far tiles overlap. The outer half of it is left to the neighbour, which sees more around it.
const OVERLAP: u32 = 64;
/// Pictures with more pixels than this are read in a smaller size; a screenshot in 4K has fewer.
const PIXELS: u32 = 10_000_000;
/// Words higher than this are looked for in a smaller copy, where they fit into a tile.
const TALL: f32 = 56.0;
/// The height the recognizer reads lines at.
const LINE: u32 = 48;

struct Reader {
    engine: OcrEngine,
    model: Model,
    letters: Vec<String>,
}

/// Anything that goes wrong while reading; there is nothing the user can do about the details.
fn unread(e: impl Display) -> Error {
    Error::other(format!("The text could not be read: {e}"))
}

/// Only what the two models need, because all of it would make the app several MB larger.
fn model(data: Vec<u8>) -> Result<Model> {
    let parts = op_registry!(
        Add, AveragePool, BatchNormalization, Concat, Conv, ConvTranspose, Div, GlobalAveragePool, HardSigmoid, HardSwish, MatMul, MaxPool,
        Mul, Pow, ReduceMean, Relu, Reshape, Shape, Sigmoid, Slice, Softmax, Sqrt, Squeeze, Sub, Transpose, Unsqueeze
    );
    ModelOptions::with_ops(parts).load(data).map_err(unread)
}

impl Reader {
    fn load() -> Result<Self> {
        let get = |f: &ModelFile| stored(&folders(), f).ok_or_else(|| unread(f.name));
        Self::new(get(&DETECTION)?, get(&RECOGNITION)?, &get(&LETTERS)?)
    }

    fn new(detection: Vec<u8>, recognition: Vec<u8>, letters: &[u8]) -> Result<Self> {
        let params = OcrEngineParams { detection_model: Some(model(detection)?), ..Default::default() };
        let letters = String::from_utf8_lossy(letters).lines().map(str::to_string).collect();
        Ok(Self { engine: OcrEngine::new(params).map_err(unread)?, model: model(recognition)?, letters })
    }

    fn read(&self, picture: &RgbImage) -> Result<String> {
        let words = self.words(picture)?;
        if words.is_empty() {
            return Ok(String::new());
        }
        let mut lines = Vec::new();
        for words in lines_of(words) {
            let text = self.line(picture, &words)?;
            if !text.is_empty() {
                lines.push(Line::new(&words, text));
            }
        }
        Ok(in_order(lines).join("\n"))
    }

    /// Finds the words: small ones in the picture as it is, large ones in smaller and smaller copies.
    fn words(&self, picture: &RgbImage) -> Result<Vec<RotatedRect>> {
        let mut found: Vec<RotatedRect> = Vec::new();
        let mut scale = 1.0;
        let mut copy = picture.clone();
        loop {
            let last = copy.width() <= TILE.0 && copy.height() <= TILE.1;
            for word in self.marked(&copy)? {
                let height = word.height().min(word.width());
                // What is small in a smaller copy was already found where it is sharp.
                if (height > TALL && !last) || (height < TALL / 3.0 && scale > 1.0) {
                    continue;
                }
                let c = word.center();
                let center = Point::from_yx(c.y * scale, c.x * scale);
                let word = RotatedRect::new(center, word.up_axis(), word.width() * scale, word.height() * scale);
                if height * scale > TALL {
                    // Pieces of large letters look like small words.
                    found.retain(|f| f.height().min(f.width()) > TALL / 2.0 * scale || !same(f, &word));
                }
                if !found.iter().any(|f| same(f, &word)) {
                    found.push(word);
                }
            }
            if last {
                return Ok(found);
            }
            scale *= 2.0;
            copy = imageops::resize(&copy, copy.width().div_ceil(2), copy.height().div_ceil(2), imageops::FilterType::Triangle);
        }
    }

    /// The words the detection marks. It works in tiles, because it would otherwise shrink a
    /// screenshot until small text is gone.
    fn marked(&self, picture: &RgbImage) -> Result<Vec<RotatedRect>> {
        let (w, h) = picture.dimensions();
        let mut mask = NdTensor::<bool, 2>::zeros([h as usize, w as usize]);
        for y in starts(h, TILE.1) {
            for x in starts(w, TILE.0) {
                let (tw, th) = (TILE.0.min(w - x), TILE.1.min(h - y));
                let tile = imageops::crop_imm(picture, x, y, tw, th).to_image();
                // Much of a screenshot is empty.
                if tile.pixels().all(|p| p == tile.get_pixel(0, 0)) {
                    continue;
                }
                let source = ImageSource::from_bytes(tile.as_raw(), tile.dimensions()).map_err(unread)?;
                let input = self.engine.prepare_input(source).map_err(unread)?;
                let score = self.engine.detect_text_pixels(&input).map_err(unread)?;
                let inner = |at: u32, tile: u32, side: u32| {
                    let from = if at > 0 { OVERLAP / 2 } else { 0 };
                    let to = if at + tile < side { tile - OVERLAP / 2 } else { tile };
                    from as usize..to as usize
                };
                for ty in inner(y, th, h) {
                    for tx in inner(x, tw, w) {
                        mask[[y as usize + ty, x as usize + tx]] |= score[[ty, tx]] > self.engine.detection_threshold();
                    }
                }
            }
        }
        let outlines = find_contours(mask.view(), RetrievalMode::External);
        let words = outlines.iter().filter_map(|outline| {
            let outline: Vec<_> = outline.iter().map(|p| p.to_f32()).collect();
            let mut word = min_area_rect(&simplify_polygon(&outline, 2.0))?;
            // The model marks a little less than the letters take up.
            word.resize(word.width() + 6.0, word.height() + 6.0);
            (word.area() >= 60.0).then_some(word)
        });
        Ok(words.collect())
    }

    /// Reads one line of words.
    fn line(&self, picture: &RgbImage, words: &[RotatedRect]) -> Result<String> {
        let Some(strip) = straight(picture, words) else { return Ok(String::new()) };
        let (w, h) = (strip.width() as usize, strip.height() as usize);
        // As PaddleOCR does: blue first, from -1 to 1.
        let mut data = vec![0f32; 3 * w * h];
        for (x, y, p) in strip.enumerate_pixels() {
            for (plane, channel) in [2, 1, 0].into_iter().enumerate() {
                data[(plane * h + y as usize) * w + x as usize] = f32::from(p[channel]) / 127.5 - 1.0;
            }
        }
        let input = NdTensor::from_data([1, 3, h, w], data);
        let out = self.model.run_one(input.view().into(), None).map_err(unread)?;
        let out: NdTensor<f32, 3> = out.try_into().map_err(|_| unread("unexpected output"))?;
        let [_, steps, classes] = out.shape();
        // Each step names a letter or none (0); a letter that goes on over several steps counts once.
        let mut text = String::new();
        let mut before = 0;
        for step in 0..steps {
            let score = |c: &usize| out[[0, step, *c]];
            let best = (0..classes).max_by(|a, b| score(a).total_cmp(&score(b))).unwrap_or(0);
            if best != before && best != 0 {
                text += self.letters.get(best - 1).map_or(" ", String::as_str);
            }
            before = best;
        }
        Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// Where tiles begin along a side.
fn starts(side: u32, tile: u32) -> Vec<u32> {
    let end = side.saturating_sub(tile);
    let mut all: Vec<u32> = (0..end).step_by((tile - OVERLAP) as usize).collect();
    all.push(end);
    all
}

/// Whether two finds are the same word, or one is a part of the other.
fn same(a: &RotatedRect, b: &RotatedRect) -> bool {
    let (a, b) = (a.bounding_rect(), b.bounding_rect());
    let w = a.right().min(b.right()) - a.left().max(b.left());
    let h = a.bottom().min(b.bottom()) - a.top().max(b.top());
    w > 0.0 && h > 0.0 && w * h > 0.5 * (a.width() * a.height()).min(b.width() * b.height())
}

/// Words next to each other, from left to right.
fn lines_of(mut words: Vec<RotatedRect>) -> Vec<Vec<RotatedRect>> {
    words.sort_by(|a, b| a.bounding_rect().left().total_cmp(&b.bounding_rect().left()));
    let mut lines: Vec<Vec<RotatedRect>> = Vec::new();
    for word in words {
        let b = word.bounding_rect();
        let distance = |line: &Vec<RotatedRect>| {
            let end = line.last()?.bounding_rect();
            let (low, high) = (end.height().min(b.height()), end.height().max(b.height()));
            let shared = end.bottom().min(b.bottom()) - end.top().max(b.top());
            let gap = b.left() - end.right();
            // The gap between words is narrow, the one between columns or buttons is not.
            (shared > 0.5 * low && high < 2.5 * low && gap < 1.1 * high && gap > -high).then_some(gap)
        };
        let next = lines.iter_mut().filter_map(|l| Some((distance(l)?, l))).min_by(|a, b| a.0.total_cmp(&b.0));
        match next {
            Some((_, line)) => line.push(word),
            None => lines.push(vec![word]),
        }
    }
    lines
}

/// A line that was read, and the place it takes up.
#[derive(Clone, Debug)]
struct Line {
    x: (f32, f32),
    y: (f32, f32),
    text: String,
}

impl Line {
    fn new(words: &[RotatedRect], text: String) -> Self {
        let all = words.iter().map(|w| w.bounding_rect());
        let (mut x, mut y) = ((f32::MAX, f32::MIN), (f32::MAX, f32::MIN));
        for b in all {
            x = (x.0.min(b.left()), x.1.max(b.right()));
            y = (y.0.min(b.top()), y.1.max(b.bottom()));
        }
        Self { x, y, text }
    }

    fn height(&self) -> f32 {
        self.y.1 - self.y.0
    }

    fn beside(&self, other: &Line) -> bool {
        let shared = self.y.1.min(other.y.1) - self.y.0.max(other.y.0);
        shared > 0.6 * self.height().min(other.height())
    }
}

/// The lines as a person would read them: column after column, but the rows of a table or a
/// receipt from left to right, with tabs between their cells.
fn in_order(mut lines: Vec<Line>) -> Vec<String> {
    if lines.len() < 2 {
        return lines.into_iter().map(|l| l.text).collect();
    }
    let mut heights: Vec<f32> = lines.iter().map(Line::height).collect();
    heights.sort_by(f32::total_cmp);
    let height = heights[heights.len() / 2];
    if let Some((_, at)) = widest_gap(lines.iter().map(|l| l.x)).filter(|(gap, _)| *gap > height) {
        let (left, right): (Vec<_>, Vec<_>) = lines.iter().cloned().partition(|l| l.x.1 <= at);
        let rows = right.iter().filter(|r| left.iter().any(|l| l.beside(r))).count();
        let width = right.iter().map(|r| r.x.1 - r.x.0).sum::<f32>() / right.len() as f32;
        let table = rows * 10 >= right.len() * 7 && width < 9.0 * height;
        if left.len() > 1 && right.len() > 1 && !table {
            return [in_order(left), in_order(right)].concat();
        }
    }
    if let Some((_, at)) = widest_gap(lines.iter().map(|l| l.y)) {
        let (above, below) = lines.into_iter().partition(|l| l.y.1 <= at);
        return [in_order(above), in_order(below)].concat();
    }
    // Nothing separates these: rows by their middle, and in each of them from left to right.
    lines.sort_by(|a, b| (a.y.0 + a.y.1).total_cmp(&(b.y.0 + b.y.1)));
    let mut rows: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        match rows.last_mut() {
            Some(row) if row.iter().all(|l| l.beside(&line)) => row.push(line),
            _ => rows.push(vec![line]),
        }
    }
    let joined = rows.into_iter().map(|mut row| {
        row.sort_by(|a, b| a.x.0.total_cmp(&b.x.0));
        row.into_iter().map(|l| l.text).collect::<Vec<_>>().join("\t")
    });
    joined.collect()
}

/// The widest gap that no part reaches into, and where its first part ends.
fn widest_gap(parts: impl Iterator<Item = (f32, f32)>) -> Option<(f32, f32)> {
    let mut parts: Vec<_> = parts.collect();
    parts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut end = parts.first()?.1;
    let mut widest = None;
    for (from, to) in parts {
        if from > end && widest.is_none_or(|(gap, _)| from - end > gap) {
            widest = Some((from - end, end));
        }
        end = end.max(to);
    }
    widest
}

/// The line cut out of the picture, level and as high as the recognizer wants it.
fn straight(picture: &RgbImage, words: &[RotatedRect]) -> Option<RgbImage> {
    let corners: Vec<_> = words.iter().flat_map(RotatedRect::corners).collect();
    // The way from the first word to the last one shows how far a photo of a page is tilted.
    let centers: Vec<_> = words.iter().map(RotatedRect::center).collect();
    let (first, last) = (centers.iter().min_by(|a, b| a.x.total_cmp(&b.x))?, centers.iter().max_by(|a, b| a.x.total_cmp(&b.x))?);
    let height = words.iter().map(|w| w.height().min(w.width())).fold(0.0, f32::max);
    let (dx, dy) = (last.x - first.x, last.y - first.y);
    // Over a short way, a comma or a "g" more would look like a slope.
    let angle = if dx > 8.0 * height && dy.abs() > 0.3 * height { dy.atan2(dx) } else { 0.0 };
    let (sin, cos) = angle.sin_cos();
    let turned: Vec<(f32, f32)> = corners.iter().map(|c| (c.x * cos + c.y * sin, c.y * cos - c.x * sin)).collect();
    let min = |f: fn(&(f32, f32)) -> f32| turned.iter().map(f).fold(f32::MAX, f32::min);
    let max = |f: fn(&(f32, f32)) -> f32| turned.iter().map(f).fold(f32::MIN, f32::max);
    let (y0, y1) = (min(|p| p.1), max(|p| p.1));
    // Room for a full stop or a bracket that was not marked.
    let room = 0.2 * (y1 - y0);
    let (x0, x1) = (min(|p| p.0) - room, max(|p| p.0) + room);
    if x1 - x0 < 2.0 || y1 - y0 < 2.0 {
        return None;
    }
    let (w, h) = ((x1 - x0).ceil() as u32, (y1 - y0).ceil() as u32);
    let edge = |v: f32, side: u32| v.clamp(0.0, side as f32 - 1.0);
    let cut = RgbImage::from_fn(w, h, |x, y| {
        let (u, v) = (x0 + x as f32, y0 + y as f32);
        let (px, py) = (edge(u * cos - v * sin, picture.width()), edge(u * sin + v * cos, picture.height()));
        imageops::interpolate_bilinear(picture, px, py).unwrap_or(Rgb([255; 3]))
    });
    let width = (w as f32 * LINE as f32 / h as f32).ceil().clamp(16.0, 4096.0) as u32;
    Some(imageops::resize(&cut, width, LINE, imageops::FilterType::Triangle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(x: f32, y: f32, w: f32, h: f32) -> RotatedRect {
        RotatedRect::new(Point::from_yx(y + h / 2.0, x + w / 2.0), rten_imageproc::Vec2::from_yx(-1.0, 0.0), w, h)
    }

    fn line(x: f32, y: f32, w: f32, text: &str) -> Line {
        Line { x: (x, x + w), y: (y, y + 16.0), text: text.into() }
    }

    #[test]
    fn words_join_into_lines_but_not_across_columns() {
        let words = vec![word(60.0, 11.0, 30.0, 15.0), word(0.0, 10.0, 50.0, 16.0), word(200.0, 10.0, 50.0, 16.0), word(0.0, 34.0, 50.0, 16.0)];
        let lines = lines_of(words);
        let starts: Vec<Vec<i32>> = lines.iter().map(|l| l.iter().map(|w| w.bounding_rect().left().round() as i32).collect()).collect();
        assert_eq!(starts, [vec![0, 60], vec![0], vec![200]]);
    }

    #[test]
    fn columns_are_read_one_after_the_other() {
        let mut lines = vec![line(0.0, 0.0, 500.0, "title")];
        for (i, (a, b)) in [("a1", "b1"), ("a2", "b2"), ("a3", "b3")].into_iter().enumerate() {
            lines.push(line(260.0, 40.0 + 20.0 * i as f32, 240.0, b));
            lines.push(line(0.0, 40.0 + 20.0 * i as f32, 230.0, a));
        }
        assert_eq!(in_order(lines), ["title", "a1", "a2", "a3", "b1", "b2", "b3"]);
    }

    #[test]
    fn a_receipt_is_read_row_by_row() {
        let rows = [("Milk", "1,29"), ("Bread", "3,49"), ("Total", "4,78")];
        let lines = rows.iter().enumerate().flat_map(|(i, (what, price))| {
            let y = 24.0 * i as f32;
            [line(300.0, y + 1.0, 40.0, price), line(0.0, y, 60.0, what)]
        });
        assert_eq!(in_order(lines.collect()), ["Milk\t1,29", "Bread\t3,49", "Total\t4,78"]);
        assert!(in_order(Vec::new()).is_empty());
    }

    #[test]
    fn tiles_cover_a_side_to_its_end() {
        assert_eq!(starts(500, 800), [0]);
        assert_eq!(starts(800, 800), [0]);
        assert_eq!(starts(801, 800), [0, 1]);
        assert_eq!(starts(2560, 800), [0, 736, 1472, 1760]);
    }

    #[test]
    fn transparent_pictures_get_a_ground_the_text_stands_out_from() {
        let logo = |v: u8| DynamicImage::ImageRgba8(image::RgbaImage::from_fn(2, 1, |x, _| image::Rgba([v, v, v, if x == 0 { 255 } else { 0 }])));
        assert_eq!(flat(&logo(0)).into_raw(), [0, 0, 0, 255, 255, 255]);
        assert_eq!(flat(&logo(255)).into_raw(), [255, 255, 255, 0, 0, 0]);
    }

    #[test]
    fn a_tilted_line_is_made_level() {
        let slope = 0.1f32;
        let picture = RgbImage::from_fn(600, 200, |x, y| if (y as f32 - 60.0 - x as f32 * slope).abs() < 3.0 { Rgb([0; 3]) } else { Rgb([255; 3]) });
        let up = rten_imageproc::Vec2::from_yx(-1.0, slope);
        let words: Vec<_> = [100.0f32, 300.0, 500.0].map(|x| RotatedRect::new(Point::from_yx(60.0 + x * slope, x), up, 150.0, 20.0)).into();
        let strip = straight(&picture, &words).unwrap();
        assert_eq!(strip.height(), LINE);
        let dark = |x: u32| (0..LINE).filter(|y| strip.get_pixel(x, *y)[0] < 128).map(|y| y as f32).sum::<f32>() / (0..LINE).filter(|y| strip.get_pixel(x, *y)[0] < 128).count() as f32;
        let (left, right) = (dark(strip.width() / 8), dark(strip.width() * 7 / 8));
        assert!((left - right).abs() < 2.0, "{left} {right}");
    }

    /// Serves `body` once for each of `times` requests.
    fn serve(body: &'static [u8], times: usize) -> &'static str {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for _ in 0..times {
                let (mut out, _) = listener.accept().unwrap();
                BufReader::new(out.try_clone().unwrap()).lines().map_while(std::result::Result::ok).take_while(|l| !l.is_empty()).for_each(drop);
                write!(out, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                out.write_all(body).unwrap();
            }
        });
        Box::leak(url.into_boxed_str())
    }

    #[test]
    fn files_are_downloaded_once_and_only_kept_undamaged() {
        let root = std::env::temp_dir().join(format!("smithy-ocr-test-{}", std::process::id()));
        let (ours, pdf) = (root.join("ours"), root.join("pdf"));
        let folders = [ours.clone(), pdf.clone()];
        // The SHA-256 of "abc".
        const SUM: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let good = ModelFile { name: "good", url: serve(b"abc", 1), size: 3, sha256: SUM };
        let mut seen = Vec::new();
        download_to(&folders, &[&good], |done, all| seen.push((done, all))).unwrap();
        assert_eq!(seen.last(), Some(&(3, 3)));
        assert_eq!(fs::read(ours.join("good")).unwrap(), b"abc");
        // Nobody answers a second time.
        download_to(&folders, &[&good], |_, _| {}).unwrap();

        for body in [b"abd".as_slice(), b"abcabc", b"a"] {
            let bad = ModelFile { name: "bad", url: serve(body, 1), size: 3, sha256: SUM };
            assert!(download_to(&folders, &[&bad], |_, _| {}).is_err());
            assert!(stored(&folders, &bad).is_none() && !ours.join("bad").exists());
        }
        // What PDF Smithy has downloaded is used, unless it is damaged.
        fs::create_dir_all(&pdf).unwrap();
        let there = ModelFile { name: "there", url: "http://127.0.0.1:9/none", size: 3, sha256: SUM };
        fs::write(pdf.join("there"), b"abc").unwrap();
        download_to(&folders, &[&there], |_, _| {}).unwrap();
        fs::write(pdf.join("there"), b"xyz").unwrap();
        assert!(download_to(&folders, &[&there], |_, _| {}).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    /// `OCR_PICTURE=a.png cargo test --release -- --ignored --nocapture reads_a_real_picture`
    #[test]
    #[ignore = "downloads the models"]
    fn reads_a_real_picture() {
        let picture = image::open(std::env::var("OCR_PICTURE").unwrap()).unwrap();
        download(|_, _| {}).unwrap();
        assert!(ready());
        let start = std::time::Instant::now();
        let text = read(&picture).unwrap();
        println!("{text}\n({:?})", start.elapsed());
        assert!(!text.is_empty());
    }
}
