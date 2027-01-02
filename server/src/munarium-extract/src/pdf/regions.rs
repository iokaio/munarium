// SPDX-License-Identifier: Apache-2.0
//! Line rectangles for the text of a PDF page.
//!
//! The text reader reports characters but no fonts, ignores the matrix of a
//! nested drawing and reads some width tables wrongly. So the positions come
//! from a second reading of the same drawing commands. Both readings must
//! agree on the text strings of the page. If they differ, or if a position
//! is uncertain, the text has no rectangle and a gap names the reason.

use crate::layout::{starts_word, words};
use crate::{LineRegion, PageRegions, RegionMissing};
use pdf_extract::content::Content;
use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream};
use std::collections::HashMap;
use std::ops::Range;

/// Nested drawings deeper than this give no rectangles for their page. A page
/// attribute that only a parent further up than this declares counts as absent.
const MAX_DEPTH: usize = 32;
/// Largest distance, in points, between the two readings of one position.
const AGREEMENT: f64 = 0.05;
/// Part of a line's height by which two neighboring words may overlap.
const OVERLAP: f64 = 0.05;

/// One page as the text reader reported it, before its lines are joined.
#[derive(Default)]
pub(super) struct ReaderPage {
    strings: Vec<ReaderString>,
    chars: Vec<ReaderChar>,
    /// Bytes that the records of one page may take.
    room: usize,
    too_long: bool,
}

struct ReaderString {
    first_char: usize,
    origin: Option<(f64, f64)>,
}

struct ReaderChar {
    /// Byte range in the page text as the reader wrote it.
    start: u32,
    end: u32,
    width: f32,
}

impl ReaderPage {
    pub(super) fn new(room: usize) -> Self {
        Self {
            room,
            ..Self::default()
        }
    }

    pub(super) fn string(&mut self) {
        if !self.has_room() {
            return;
        }
        self.strings.push(ReaderString {
            first_char: self.chars.len(),
            origin: None,
        });
    }

    pub(super) fn character(&mut self, origin: (f64, f64), width: f64, text: Range<usize>) {
        if !self.has_room() {
            return;
        }
        if let Some(string) = self.strings.last_mut() {
            string.origin.get_or_insert(origin);
        }
        self.chars.push(ReaderChar {
            start: u32::try_from(text.start).unwrap_or(u32::MAX),
            end: u32::try_from(text.end).unwrap_or(u32::MAX),
            width: width as f32,
        });
    }

    fn has_room(&mut self) -> bool {
        // The second reading adds a rectangle for each character.
        let character = size_of::<ReaderChar>() + size_of::<Result<Glyph, RegionMissing>>();
        let bytes = self.strings.len() * size_of::<ReaderString>() + self.chars.len() * character;
        if !self.too_long && bytes >= self.room {
            *self = Self {
                too_long: true,
                ..Self::default()
            };
        }
        !self.too_long
    }
}

/// A part of the reader's page text that was copied into the final text.
pub(super) struct Copied {
    pub(super) from: usize,
    pub(super) to: usize,
    pub(super) len: usize,
}

/// Matrix `[a b c d e f]` in PDF order. Points are row vectors.
#[derive(Clone, Copy, PartialEq)]
struct Matrix([f64; 6]);

impl Matrix {
    const IDENTITY: Self = Self([1., 0., 0., 1., 0., 0.]);

    /// `self` applied first, then `next`.
    fn then(self, next: Self) -> Self {
        let ([a, b, c, d, e, f], [g, h, i, j, k, l]) = (self.0, next.0);
        Self([
            a * g + b * i,
            a * h + b * j,
            c * g + d * i,
            c * h + d * j,
            e * g + f * i + k,
            e * h + f * j + l,
        ])
    }

    /// A move by `(x, y)` applied first, then `self`.
    fn moved(self, x: f64, y: f64) -> Self {
        let [a, b, c, d, ..] = self.0;
        let (e, f) = self.apply(x, y);
        Self([a, b, c, d, e, f])
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (x * a + y * c + e, x * b + y * d + f)
    }

    /// The four corners of a box that is given by two opposite ones.
    fn corners(self, [x0, y0, x1, y1]: [f64; 4]) -> [(f64, f64); 4] {
        [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| self.apply(x, y))
    }
}

#[derive(Clone, Copy)]
struct Rect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

/// The part of a character that shows, and how high the character is.
#[derive(Clone, Copy)]
struct Glyph {
    rect: Rect,
    height: f64,
}

/// In the coordinates of the file, where `top` is the larger value.
impl Rect {
    const EVERYTHING: Self = Self {
        left: f64::NEG_INFINITY,
        top: f64::INFINITY,
        right: f64::INFINITY,
        bottom: f64::NEG_INFINITY,
    };

    fn around(points: &[(f64, f64)]) -> Self {
        let none = Self {
            left: f64::INFINITY,
            top: f64::NEG_INFINITY,
            right: f64::NEG_INFINITY,
            bottom: f64::INFINITY,
        };
        points.iter().fold(none, |rect, (x, y)| Self {
            left: rect.left.min(*x),
            top: rect.top.max(*y),
            right: rect.right.max(*x),
            bottom: rect.bottom.min(*y),
        })
    }

    fn within(self, outer: Self) -> Self {
        Self {
            left: self.left.max(outer.left),
            top: self.top.min(outer.top),
            right: self.right.min(outer.right),
            bottom: self.bottom.max(outer.bottom),
        }
    }
}

/// Why the whole page has no rectangles.
type PageResult<T> = Result<T, RegionMissing>;

enum Widths {
    /// One of the 14 standard fonts. Its widths are not in the file.
    Standard,
    Simple {
        first: i64,
        widths: Vec<Option<f64>>,
        missing: Option<f64>,
    },
    Composite {
        widths: Vec<WidthRange>,
        default: f64,
    },
}

/// The glyphs `first..=last` have this width.
struct WidthRange {
    first: u32,
    last: u32,
    width: f64,
}

struct Metrics {
    widths: Widths,
    ascent: f64,
    descent: f64,
}

impl Metrics {
    fn bytes(&self) -> usize {
        match &self.widths {
            Widths::Standard => 0,
            Widths::Simple { widths, .. } => widths.capacity() * size_of::<Option<f64>>(),
            Widths::Composite { widths, .. } => widths.capacity() * size_of::<WidthRange>(),
        }
    }
}

struct Font {
    id: FontId,
    metrics: Result<Metrics, RegionMissing>,
    composite: bool,
}

/// The dictionary of a font. Two names can lead to the same one.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FontId(usize);

/// State of the document that outlives a page.
pub(super) struct Fonts {
    known: HashMap<FontId, std::rc::Rc<Font>>,
    /// Bytes of the fonts in `known`, and how many they may take.
    bytes: usize,
    room: usize,
    /// The text reader keeps the first font that it meets under a name and
    /// uses it for the same name on every later page.
    reader: HashMap<Vec<u8>, FontId>,
}

impl Fonts {
    pub(super) fn new(room: usize) -> Self {
        Self {
            known: HashMap::new(),
            bytes: 0,
            room,
            reader: HashMap::new(),
        }
    }

    /// Many fonts can share one long table in the file. Forget the fonts of
    /// earlier pages before they take the room of this one.
    fn start_page(&mut self) {
        if self.bytes > self.room / 2 {
            self.known.clear();
            self.bytes = 0;
        }
    }

    fn get(
        &mut self,
        doc: &Document,
        resources: &Dictionary,
        name: &[u8],
    ) -> PageResult<(std::rc::Rc<Font>, FontId)> {
        let font = dictionary(doc, resources, b"Font")
            .and_then(|fonts| dictionary(doc, fonts, name))
            .ok_or(RegionMissing::ReadingsDiffer)?;
        let id = FontId(std::ptr::from_ref(font) as usize);
        let reader = *self.reader.entry(name.to_vec()).or_insert(id);
        if let Some(font) = self.known.get(&id) {
            return Ok((std::rc::Rc::clone(font), reader));
        }
        if self.bytes > self.room {
            return Err(RegionMissing::TooManyLines);
        }
        let font = std::rc::Rc::new(read_font(doc, font, id));
        self.bytes += size_of::<Font>() + font.metrics.as_ref().map_or(0, Metrics::bytes);
        self.known.insert(id, std::rc::Rc::clone(&font));
        Ok((font, reader))
    }
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, object)| object)
}

fn value<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    resolve(doc, dict.get(key).ok()?)
}

fn dictionary<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    match value(doc, dict, key)? {
        Object::Dictionary(found) => Some(found),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

fn number(object: &Object) -> Option<f64> {
    let value = match object {
        Object::Integer(n) => *n as f64,
        Object::Real(n) => f64::from(*n),
        _ => return None,
    };
    value.is_finite().then_some(value)
}

fn number_at(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<f64> {
    number(value(doc, dict, key)?)
}

fn numbers<const N: usize>(doc: &Document, object: &Object) -> Option<[f64; N]> {
    let values = resolve(doc, object)?.as_array().ok()?;
    let mut out = [0.; N];
    if values.len() != N {
        return None;
    }
    for (slot, value) in out.iter_mut().zip(values) {
        *slot = number(resolve(doc, value)?)?;
    }
    Some(out)
}

/// A page attribute, also when one of the page's parents declares it.
fn inherited<'a>(doc: &'a Document, page: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    let mut node = page;
    for _ in 0..MAX_DEPTH {
        if let Some(found) = value(doc, node, key) {
            return Some(found);
        }
        node = dictionary(doc, node, b"Parent")?;
    }
    None
}

/// Ascent and descent that Adobe publishes for the 14 standard fonts, in
/// thousandths of the font size. Symbol fonts declare only their bounds.
fn standard_font(name: &str) -> Option<(f64, f64)> {
    Some(match name {
        "Courier" | "Courier-Bold" | "Courier-Oblique" | "Courier-BoldOblique" => (629., -157.),
        "Helvetica" | "Helvetica-Bold" | "Helvetica-Oblique" | "Helvetica-BoldOblique" => {
            (718., -207.)
        }
        "Times-Roman" | "Times-Bold" | "Times-Italic" | "Times-BoldItalic" => (683., -217.),
        "Symbol" => (1010., -293.),
        "ZapfDingbats" => (820., -143.),
        _ => return None,
    })
}

/// Height of a line in this font as the file declares it. Some producers
/// write zeros, or a descent without its minus sign.
fn declared_height(doc: &Document, descriptor: &Dictionary) -> Option<(f64, f64)> {
    let usable = |ascent: f64, descent: f64| {
        (ascent > 0. && ascent <= 3000. && (-3000. ..=0.).contains(&descent))
            .then_some((ascent, descent))
    };
    let ascent = number_at(doc, descriptor, b"Ascent").unwrap_or(0.);
    let descent = number_at(doc, descriptor, b"Descent").unwrap_or(0.);
    usable(ascent, -descent.abs()).or_else(|| {
        let [_, bottom, _, top] = numbers(doc, descriptor.get(b"FontBBox").ok()?)?;
        usable(bottom.max(top), bottom.min(top).min(0.))
    })
}

fn read_font(doc: &Document, font: &Dictionary, id: FontId) -> Font {
    let name = |dict: &Dictionary, key: &[u8]| {
        value(doc, dict, key)
            .and_then(|found| found.as_name().ok())
            .map(|found| String::from_utf8_lossy(found).into_owned())
            .unwrap_or_default()
    };
    let kind = name(font, b"Subtype");
    let composite = kind == "Type0";
    let metrics = match kind.as_str() {
        "Type0" => composite_metrics(doc, font, &name(font, b"Encoding")),
        "Type3" => Err(RegionMissing::FontMetricsMissing),
        _ => simple_metrics(doc, font, &name(font, b"BaseFont"))
            .ok_or(RegionMissing::FontMetricsMissing),
    };
    Font {
        id,
        metrics,
        composite,
    }
}

fn simple_metrics(doc: &Document, font: &Dictionary, base: &str) -> Option<Metrics> {
    let descriptor = dictionary(doc, font, b"FontDescriptor");
    let (ascent, descent) = descriptor
        .and_then(|descriptor| declared_height(doc, descriptor))
        .or_else(|| standard_font(base))?;
    let declared = value(doc, font, b"Widths").and_then(|widths| widths.as_array().ok());
    let widths = match (declared, value(doc, font, b"FirstChar")) {
        (Some(widths), Some(Object::Integer(first))) => Widths::Simple {
            first: *first,
            widths: widths
                .iter()
                .map(|width| resolve(doc, width).and_then(number))
                .collect(),
            // Zero is the value of a file that declares none.
            missing: descriptor
                .and_then(|found| number_at(doc, found, b"MissingWidth"))
                .filter(|width| *width > 0.),
        },
        _ if standard_font(base).is_some() => Widths::Standard,
        _ => return None,
    };
    Some(Metrics {
        widths,
        ascent,
        descent,
    })
}

fn composite_metrics(doc: &Document, font: &Dictionary, encoding: &str) -> PageResult<Metrics> {
    match encoding {
        "Identity-H" => {}
        "Identity-V" => return Err(RegionMissing::VerticalText),
        _ => return Err(RegionMissing::FontMetricsMissing),
    }
    let read = || {
        let descendants = value(doc, font, b"DescendantFonts")?.as_array().ok()?;
        let descendant = resolve(doc, descendants.first()?)?.as_dict().ok()?;
        let descriptor = dictionary(doc, descendant, b"FontDescriptor")?;
        let (ascent, descent) = declared_height(doc, descriptor)?;
        let widths = match value(doc, descendant, b"W") {
            Some(list) => glyph_widths(doc, list.as_array().ok()?)?,
            None => Vec::new(),
        };
        let default = match value(doc, descendant, b"DW") {
            Some(width) => number(width)?,
            None => 1000.,
        };
        Some(Metrics {
            widths: Widths::Composite { widths, default },
            ascent,
            descent,
        })
    };
    read().ok_or(RegionMissing::FontMetricsMissing)
}

/// The two forms of a width list: `first [w w w]` and `first last w`. `None`
/// also when it gives a glyph two different widths.
fn glyph_widths(doc: &Document, list: &[Object]) -> Option<Vec<WidthRange>> {
    let mut ranges = Vec::new();
    let mut items = list.iter().map(|item| resolve(doc, item));
    while let Some(first) = items.next() {
        let first = u32::try_from(first?.as_i64().ok()?).ok()?;
        match items.next()?? {
            Object::Array(values) => {
                for (code, width) in (first..).zip(values) {
                    ranges.push(WidthRange {
                        first: code,
                        last: code,
                        width: number(resolve(doc, width)?)?,
                    });
                }
            }
            last => {
                let last = u32::try_from(last.as_i64().ok()?).ok()?;
                let width = number(items.next()??)?;
                if first <= last {
                    ranges.push(WidthRange { first, last, width });
                }
            }
        }
    }
    ranges.sort_by_key(|range| range.first);
    let mut joined: Vec<WidthRange> = Vec::new();
    for next in ranges {
        match joined.last_mut() {
            Some(last) if next.width == last.width && next.first <= last.last.saturating_add(1) => {
                last.last = last.last.max(next.last);
            }
            Some(last) if next.first <= last.last => return None,
            _ => joined.push(next),
        }
    }
    joined.shrink_to_fit();
    Some(joined)
}

fn glyph_width(widths: &[WidthRange], code: u32) -> Option<f64> {
    let after = widths.partition_point(|range| range.first <= code);
    let range = widths.get(after.checked_sub(1)?)?;
    (code <= range.last).then_some(range.width)
}

/// An outline that the drawing commands build, for use as a clip.
#[derive(Default)]
struct Outline {
    bounds: Option<Rect>,
    /// Finished rectangles, and whether there is anything else.
    rectangles: usize,
    other: bool,
    /// The straight lines since the last move.
    open: Vec<(f64, f64)>,
}

impl Outline {
    fn hold(&mut self, points: &[(f64, f64)]) {
        let bounds = Rect::around(points);
        self.bounds = Some(match self.bounds {
            Some(before) => Rect {
                left: before.left.min(bounds.left),
                top: before.top.max(bounds.top),
                right: before.right.max(bounds.right),
                bottom: before.bottom.min(bounds.bottom),
            },
            None => bounds,
        });
    }

    fn start(&mut self, point: (f64, f64)) {
        // A point that no line leaves encloses nothing, so it is held only
        // with the line.
        self.end();
        self.open.push(point);
    }

    fn hold_start(&mut self) {
        if let Some(start) = self.open.first().copied() {
            self.hold(&[start]);
        }
    }

    fn straight(&mut self, point: (f64, f64)) {
        self.hold_start();
        // A rectangle has four corners and returns to the first.
        if (1..5).contains(&self.open.len()) {
            self.open.push(point);
        } else {
            self.other = true;
        }
        self.hold(&[point]);
    }

    fn curve(&mut self, points: &[(f64, f64)]) {
        self.other = true;
        self.hold_start();
        self.hold(points);
    }

    fn rectangle(&mut self, corners: [(f64, f64); 4]) {
        self.end();
        let [a, b, c, d] = corners;
        if upright_rectangle(&[a, b, d, c]) {
            self.rectangles += 1;
        } else {
            self.other = true;
        }
        self.hold(&corners);
    }

    fn end(&mut self) {
        if self.open.len() > 1 {
            if upright_rectangle(&self.open) {
                self.rectangles += 1;
            } else {
                self.other = true;
            }
        }
        self.open.clear();
    }

    /// The bounds, and whether the outline is exactly this one rectangle.
    fn finish(mut self) -> Option<(Rect, bool)> {
        self.end();
        let only = self.rectangles == 1 && !self.other;
        self.bounds.map(|bounds| (bounds, only))
    }
}

/// Whether the points, in drawing order, are the corners of a rectangle whose
/// sides are parallel to those of the page.
fn upright_rectangle(points: &[(f64, f64)]) -> bool {
    let same = |a: f64, b: f64| (a - b).abs() <= AGREEMENT;
    let (corners, back) = points.split_at(points.len().min(4));
    let [a, b, c, d] = corners else {
        return false;
    };
    back.iter().all(|end| same(end.0, a.0) && same(end.1, a.1))
        && (same(a.0, b.0) && same(b.1, c.1) && same(c.0, d.0) && same(d.1, a.1)
            || same(a.1, b.1) && same(b.0, c.0) && same(c.1, d.1) && same(d.0, a.0))
}

#[derive(Clone)]
struct State {
    /// Inside a nested drawing, only the part that the drawing itself set.
    local: Matrix,
    text: Matrix,
    font: Option<(std::rc::Rc<Font>, FontId)>,
    size: f64,
    char_space: f64,
    word_space: f64,
    stretch: f64,
    leading: f64,
    rise: f64,
    /// What the drawing leaves visible, in the coordinates of the page. For
    /// an outline that is no rectangle this is the rectangle around it, and
    /// text inside it may still be hidden.
    clip: Rect,
    clip_is_exact: bool,
}

impl State {
    fn new(clip: Rect) -> Self {
        Self {
            local: Matrix::IDENTITY,
            text: Matrix::IDENTITY,
            font: None,
            size: 0.,
            char_space: 0.,
            word_space: 0.,
            stretch: 1.,
            leading: 0.,
            rise: 0.,
            clip,
            clip_is_exact: true,
        }
    }
}

struct Reading<'a, 'b> {
    doc: &'a Document,
    fonts: &'b mut Fonts,
    reader: &'b ReaderPage,
    next_string: usize,
    /// One entry for each character, in the reader's order.
    boxes: Vec<Result<Glyph, RegionMissing>>,
}

fn operand(operands: &[Object], index: usize) -> PageResult<f64> {
    operands
        .get(index)
        .and_then(number)
        .ok_or(RegionMissing::ReadingsDiffer)
}

fn matrix(operands: &[Object]) -> PageResult<Matrix> {
    let mut out = [0.; 6];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = operand(operands, index)?;
    }
    Ok(Matrix(out))
}

impl<'a> Reading<'a, '_> {
    /// Follow the drawing commands that place text. `outer` is the matrix of
    /// the drawing that contains this one.
    fn content(
        &mut self,
        content: &[u8],
        resources: &'a Dictionary,
        outer: Matrix,
        mut state: State,
        depth: usize,
    ) -> PageResult<()> {
        if depth > MAX_DEPTH {
            return Err(RegionMissing::ReadingsDiffer);
        }
        let content = Content::decode(content).map_err(|_| RegionMissing::ReadingsDiffer)?;
        let mut saved = Vec::new();
        let mut line = Matrix::IDENTITY;
        // Whether the next string starts where a command placed it. Later
        // strings of a line also depend on the widths of the earlier ones.
        let mut placed = false;
        // Programs disagree whether `Q` also restores the text position.
        let mut uncertain = false;
        let mut path = Outline::default();
        let mut clips = false;
        for operation in &content.operations {
            let operands = operation.operands.as_slice();
            match operation.operator.as_str() {
                "BT" | "ET" => {
                    line = Matrix::IDENTITY;
                    state.text = line;
                    placed = true;
                    uncertain = false;
                }
                "q" => saved.push(state.clone()),
                "Q" => {
                    if let Some(previous) = saved.pop() {
                        uncertain |= previous.text != state.text;
                        state = previous;
                        placed = false;
                    }
                }
                command @ ("m" | "l" | "c" | "v" | "y") => {
                    let place = state.local.then(outer);
                    let mut points = [(0., 0.); 3];
                    let count = operands.len().div_ceil(2);
                    let points = points
                        .get_mut(..count)
                        .ok_or(RegionMissing::ReadingsDiffer)?;
                    for (index, point) in points.iter_mut().enumerate() {
                        let (x, y) = (
                            operand(operands, index * 2)?,
                            operand(operands, index * 2 + 1)?,
                        );
                        *point = place.apply(x, y);
                    }
                    match (command, &*points) {
                        ("m", [point]) => path.start(*point),
                        ("l", [point]) => path.straight(*point),
                        (_, []) => {}
                        (_, points) => path.curve(points),
                    }
                }
                "re" => {
                    let [x, y, width, height] = [0, 1, 2, 3].map(|at| operand(operands, at));
                    let (x, y) = (x?, y?);
                    let place = state.local.then(outer);
                    path.rectangle(place.corners([x, y, x + width?, y + height?]));
                }
                "W" | "W*" => clips = true,
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                    let outline = std::mem::take(&mut path).finish();
                    if std::mem::take(&mut clips) {
                        // Programs disagree about a clip without an outline.
                        let (bounds, exact) = outline.unwrap_or((Rect::EVERYTHING, false));
                        state.clip = state.clip.within(bounds);
                        state.clip_is_exact &= exact;
                    }
                }
                "gs" => {
                    let settings = operands
                        .first()
                        .and_then(|name| name.as_name().ok())
                        .and_then(|name| {
                            let all = dictionary(self.doc, resources, b"ExtGState")?;
                            dictionary(self.doc, all, name)
                        });
                    // The text reader ignores a font that is set here.
                    if settings.is_some_and(|settings| settings.has(b"Font")) {
                        state.font = None;
                    }
                }
                "cm" => state.local = matrix(operands)?.then(state.local),
                "Tc" => state.char_space = operand(operands, 0)?,
                "Tw" => state.word_space = operand(operands, 0)?,
                "Tz" => state.stretch = operand(operands, 0)? / 100.,
                "TL" => state.leading = operand(operands, 0)?,
                "Ts" => state.rise = operand(operands, 0)?,
                "Tf" => {
                    let name = operands
                        .first()
                        .and_then(|name| name.as_name().ok())
                        .ok_or(RegionMissing::ReadingsDiffer)?;
                    state.font = Some(self.fonts.get(self.doc, resources, name)?);
                    state.size = operand(operands, 1)?;
                }
                "Tm" => {
                    line = matrix(operands)?;
                    state.text = line;
                    placed = true;
                    uncertain = false;
                }
                "Td" | "TD" | "T*" => {
                    let (x, y) = match operation.operator.as_str() {
                        "T*" => (0., -state.leading),
                        _ => (operand(operands, 0)?, operand(operands, 1)?),
                    };
                    if operation.operator == "TD" {
                        state.leading = -y;
                    }
                    line = line.moved(x, y);
                    state.text = line;
                    placed = true;
                    uncertain = false;
                }
                "Tj" | "TJ" if uncertain => return Err(RegionMissing::ReadingsDiffer),
                "Tj" => {
                    let text = operands
                        .first()
                        .and_then(|text| text.as_str().ok())
                        .ok_or(RegionMissing::ReadingsDiffer)?;
                    self.show(text, &mut state, outer, placed)?;
                    placed = false;
                }
                "TJ" => {
                    for part in operands
                        .first()
                        .and_then(|o| o.as_array().ok())
                        .into_iter()
                        .flatten()
                    {
                        if let Object::String(text, _) = part {
                            self.show(text, &mut state, outer, placed)?;
                            placed = false;
                        } else if let Some(shift) = number(part) {
                            let x = -shift / 1000. * state.size * state.stretch;
                            state.text = state.text.moved(x, 0.);
                        }
                    }
                }
                // The text reader skips the text of these two commands.
                "'" | "\"" => return Err(RegionMissing::UnsupportedTextOperator),
                "Do" => {
                    let drawing = operands
                        .first()
                        .and_then(|name| name.as_name().ok())
                        .and_then(|name| {
                            let objects = dictionary(self.doc, resources, b"XObject")?;
                            value(self.doc, objects, name)?.as_stream().ok()
                        });
                    if let Some(drawing) = drawing {
                        self.drawing(drawing, resources, outer, &state, depth)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn drawing(
        &mut self,
        drawing: &'a Stream,
        resources: &'a Dictionary,
        outer: Matrix,
        state: &State,
        depth: usize,
    ) -> PageResult<()> {
        let subtype = drawing.dict.get(b"Subtype").and_then(Object::as_name);
        if subtype.ok() != Some(b"Form") {
            return Ok(());
        }
        let own = match drawing.dict.get(b"Matrix") {
            Ok(found) => Matrix(numbers(self.doc, found).ok_or(RegionMissing::ReadingsDiffer)?),
            Err(_) => Matrix::IDENTITY,
        };
        let resources = dictionary(self.doc, &drawing.dict, b"Resources").unwrap_or(resources);
        let content = drawing
            .decompressed_content()
            .unwrap_or_else(|_| drawing.content.clone());
        let mut inner = state.clone();
        inner.local = Matrix::IDENTITY;
        let outer = own.then(state.local).then(outer);
        if let Ok(bounds) = drawing.dict.get(b"BBox") {
            let bounds = numbers(self.doc, bounds).ok_or(RegionMissing::ReadingsDiffer)?;
            let mut outline = Outline::default();
            outline.rectangle(outer.corners(bounds));
            if let Some((bounds, exact)) = outline.finish() {
                inner.clip = inner.clip.within(bounds);
                inner.clip_is_exact &= exact;
            }
        }
        self.content(&content, resources, outer, inner, depth + 1)
    }

    fn show(
        &mut self,
        text: &[u8],
        state: &mut State,
        outer: Matrix,
        placed: bool,
    ) -> PageResult<()> {
        let differ = RegionMissing::ReadingsDiffer;
        let (font, reader_font) = state.font.clone().ok_or(differ)?;
        let string = self.reader.strings.get(self.next_string).ok_or(differ)?;
        let end = self
            .reader
            .strings
            .get(self.next_string + 1)
            .map_or(self.reader.chars.len(), |next| next.first_char);
        let chars = self
            .reader
            .chars
            .get(string.first_char..end)
            .ok_or(differ)?;
        let bytes = if font.composite { 2 } else { 1 };
        if text.len() / bytes != chars.len() || self.boxes.len() != string.first_char {
            return Err(differ);
        }
        self.next_string += 1;
        if let (true, Some((x, y))) = (placed, string.origin) {
            let start = state.text.then(state.local).apply(0., state.rise);
            if (start.0 - x).abs() > AGREEMENT || (start.1 - y).abs() > AGREEMENT {
                return Err(differ);
            }
        }
        let same_font = reader_font == font.id;
        let mut text_to_page = state.text.then(state.local).then(outer);
        for (code, seen) in text.chunks_exact(bytes).zip(chars) {
            let code = code
                .iter()
                .fold(0, |code, byte| code << 8 | u32::from(*byte));
            let width = font.metrics.as_ref().map_err(|reason| *reason);
            let width = width.and_then(|metrics| {
                let width = match &metrics.widths {
                    // The reader holds the published widths.
                    Widths::Standard if same_font && seen.width > 0. => {
                        Some(f64::from(seen.width) * 1000.)
                    }
                    Widths::Standard => None,
                    Widths::Simple {
                        first,
                        widths,
                        missing,
                    } => usize::try_from(i64::from(code) - first)
                        .ok()
                        .and_then(|index| widths.get(index).copied().flatten())
                        .or(*missing),
                    Widths::Composite { widths, default } => {
                        Some(glyph_width(widths, code).unwrap_or(*default))
                    }
                };
                width
                    .filter(|width| *width >= 0.)
                    .map(|width| (width / 1000. * state.size, metrics))
                    .ok_or(RegionMissing::FontMetricsMissing)
            });
            let placed = width.and_then(|(width, metrics)| {
                let place = Matrix([state.stretch, 0., 0., 1., 0., state.rise]).then(text_to_page);
                glyph(
                    place,
                    width,
                    metrics.ascent / 1000. * state.size,
                    metrics.descent / 1000. * state.size,
                )
            });
            let placed = placed.and_then(|glyph| visible(glyph, state.clip, state.clip_is_exact));
            self.boxes.push(placed);
            let Ok((width, _)) = width else {
                // Every later position on this line is unknown as well.
                state.text = Matrix([f64::NAN; 6]);
                text_to_page = state.text;
                continue;
            };
            let mut advance = width + state.char_space;
            if bytes == 1 && code == 32 {
                advance += state.word_space;
            }
            state.text = state.text.moved(advance * state.stretch, 0.);
            text_to_page = text_to_page.moved(advance * state.stretch, 0.);
        }
        Ok(())
    }
}

/// The rectangle around one character, in the coordinates of the page.
fn glyph(place: Matrix, width: f64, ascent: f64, descent: f64) -> Result<Glyph, RegionMissing> {
    let corners = place.corners([0., descent, width, ascent]);
    let unknown = |(x, y): &(f64, f64)| !x.is_finite() || !y.is_finite();
    if ascent == descent || corners.iter().any(unknown) {
        return Err(RegionMissing::FontMetricsMissing);
    }
    let [a, b, c, d, ..] = place.0;
    // A negative size mirrors both axes back.
    let sign = if ascent < descent { -1. } else { 1. };
    let upright = a * sign > 0. && d * sign > 0. && b.abs() <= a.abs() * 1e-3;
    // A slanted font is upright text. Its glyphs lean, its line does not.
    if !upright || c.abs() > d.abs() * 0.5 {
        return Err(RegionMissing::RotatedText);
    }
    let rect = Rect::around(&corners);
    Ok(Glyph {
        rect,
        height: rect.top - rect.bottom,
    })
}

/// The part of a character that the drawing does not cut off. `exact` says
/// whether everything inside `clip` shows.
fn visible(glyph: Glyph, clip: Rect, exact: bool) -> Result<Glyph, RegionMissing> {
    let rect = glyph.rect;
    // Two clips side by side leave nothing. The first two checks see that.
    if clip.left >= clip.right
        || clip.bottom >= clip.top
        || rect.right <= clip.left
        || rect.left >= clip.right
        || rect.top <= clip.bottom
        || rect.bottom >= clip.top
    {
        return Err(RegionMissing::TextOutsidePage);
    }
    if !exact {
        return Err(RegionMissing::ClippedText);
    }
    Ok(Glyph {
        rect: rect.within(clip),
        ..glyph
    })
}

/// The media box of a page, the size of its unit and the part that shows.
struct Frame {
    shown: Rect,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    unit: f64,
}

impl Frame {
    fn read(doc: &Document, page: &Dictionary) -> PageResult<Self> {
        let differ = RegionMissing::ReadingsDiffer;
        if let Some(rotate) = inherited(doc, page, b"Rotate") {
            if number(rotate).ok_or(differ)? % 360. != 0. {
                return Err(RegionMissing::RotatedPage);
            }
        }
        let [x0, y0, x1, y1] = inherited(doc, page, b"MediaBox")
            .and_then(|found| numbers(doc, found))
            .ok_or(differ)?;
        let unit = match value(doc, page, b"UserUnit") {
            Some(unit) => number(unit).filter(|unit| *unit > 0.).ok_or(differ)?,
            None => 1.,
        };
        let shown = inherited(doc, page, b"CropBox")
            .and_then(|found| numbers(doc, found))
            .map_or(Rect::EVERYTHING, |[x0, y0, x1, y1]| {
                Rect::around(&[(x0, y0), (x1, y1)])
            });
        if x0 == x1 || y0 == y1 {
            return Err(differ);
        }
        Ok(Self {
            shown,
            left: x0.min(x1),
            top: y0.max(y1),
            width: (x1 - x0).abs(),
            height: (y1 - y0).abs(),
            unit,
        })
    }

    /// Measured from the top left of the page, downward.
    fn place(&self, Glyph { rect, height }: Glyph) -> Result<Glyph, RegionMissing> {
        let placed = Rect {
            left: rect.left - self.left,
            right: rect.right - self.left,
            top: self.top - rect.top,
            bottom: self.top - rect.bottom,
        };
        // Text that crosses the edge keeps the part on the page.
        if placed.right <= 0.
            || placed.bottom <= 0.
            || placed.left >= self.width
            || placed.top >= self.height
        {
            return Err(RegionMissing::TextOutsidePage);
        }
        Ok(Glyph {
            rect: Rect {
                left: placed.left.max(0.) * self.unit,
                right: placed.right.min(self.width) * self.unit,
                top: placed.top.max(0.) * self.unit,
                bottom: placed.bottom.min(self.height) * self.unit,
            },
            height: height * self.unit,
        })
    }
}

/// Add the lines of one page to `out`. `span` is the page in the final text
/// and `copied` says which parts of the reader's page text it consists of.
/// A page after `out` has used up `room` bytes gives no rectangles.
pub(super) fn add_page(
    out: &mut PageRegions,
    (doc, page, fonts): (&Document, ObjectId, &mut Fonts),
    (reader, page_text): (&ReaderPage, &str),
    (span, copied): (Range<usize>, &[Copied]),
    room: usize,
) {
    if reader.too_long || out.bytes() >= room {
        out.gap(span, RegionMissing::TooManyLines);
        return;
    }
    fonts.start_page();
    // An unexpected object must not cost the page its text.
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let differ = RegionMissing::ReadingsDiffer;
        let dict = doc.get_dictionary(page).map_err(|_| differ)?;
        let frame = Frame::read(doc, dict)?;
        let none = Dictionary::new();
        let resources = match inherited(doc, dict, b"Resources") {
            Some(Object::Dictionary(found)) => found,
            _ => &none,
        };
        let content = doc.get_page_content(page).map_err(|_| differ)?;
        let mut reading = Reading {
            doc,
            fonts,
            reader,
            next_string: 0,
            boxes: Vec::with_capacity(reader.chars.len()),
        };
        reading.content(
            &content,
            resources,
            Matrix::IDENTITY,
            State::new(frame.shown),
            0,
        )?;
        if reading.next_string != reader.strings.len() {
            return Err(differ);
        }
        Ok((frame, reading.boxes))
    }))
    .unwrap_or(Err(RegionMissing::ReadingsDiffer));
    match read {
        Ok((frame, boxes)) => {
            add_lines(out, &frame, &boxes, reader, page_text, span.start, copied);
        }
        Err(reason) => out.gap(span, reason),
    }
}

fn add_lines(
    out: &mut PageRegions,
    frame: &Frame,
    boxes: &[Result<Glyph, RegionMissing>],
    reader: &ReaderPage,
    page_text: &str,
    page_start: usize,
    copied: &[Copied],
) {
    let mut copied = copied.iter().peekable();
    let mut line: Option<Line> = None;
    for (seen, glyph) in reader.chars.iter().zip(boxes) {
        let (start, end) = (seen.start as usize, seen.end as usize);
        let text = page_text.get(start..end).unwrap_or_default();
        if text.trim().is_empty() {
            continue;
        }
        // Spaces around a character belong to no line. Skip to its letters.
        let start = start + (text.len() - text.trim_start().len());
        while copied
            .next_if(|part| part.from + part.len <= start)
            .is_some()
        {}
        let Some(part) = copied.peek().filter(|part| part.from <= start) else {
            continue;
        };
        let at = page_start + part.to + (start - part.from);
        let text = text.trim();
        // One character of a font can stand for several lines of text.
        let end = start + text.len();
        while copied.next_if(|part| part.from + part.len < end).is_some() {}
        let Some(part) = copied.peek().filter(|part| part.from < end) else {
            continue;
        };
        let span = at..page_start + part.to + (end - part.from);
        match glyph.and_then(|glyph| frame.place(glyph)) {
            Ok(glyph) => match &mut line {
                Some(line) if line.continues(&glyph) => line.add(span, text, glyph),
                _ => {
                    if let Some(line) = line.replace(Line::new(span, text, glyph)) {
                        line.finish(out);
                    }
                }
            },
            Err(reason) => {
                if let Some(line) = line.take() {
                    line.finish(out);
                }
                out.gap(span, reason);
            }
        }
    }
    if let Some(line) = line {
        line.finish(out);
    }
}

/// Almost every text here is a single character.
fn one_word(text: &str) -> bool {
    text.chars().nth(1).is_none() || words(text).len() == 1
}

/// A line while its characters are added.
struct Line {
    span: Range<usize>,
    rect: Rect,
    /// Its last character with its place, and the left edge of its last word.
    last: (char, Glyph),
    word: f64,
    /// Left edges of its words after the first. `None` when they overlap or
    /// do not follow each other from left to right.
    cuts: Option<Vec<f64>>,
}

impl Line {
    fn new(span: Range<usize>, text: &str, glyph: Glyph) -> Self {
        let rect = glyph.rect;
        Self {
            span,
            rect,
            last: (text.chars().next_back().unwrap_or('\u{2e80}'), glyph),
            word: rect.left,
            cuts: one_word(text).then(Vec::new),
        }
    }

    /// Whether a character belongs to the line so far: beside it and at the
    /// height of its last character. A wide space, as between two columns,
    /// starts a new rectangle.
    fn continues(&self, next: &Glyph) -> bool {
        let (_, last) = &self.last;
        let height = last.height.min(next.height);
        let (last, next) = (&last.rect, &next.rect);
        let shared = last.bottom.min(next.bottom) - last.top.max(next.top);
        shared >= (last.bottom - last.top).min(next.bottom - next.top) * 0.5
            && next.left >= self.rect.right - height
            && next.left <= self.rect.right + height * 1.5
    }

    fn add(&mut self, span: Range<usize>, text: &str, glyph: Glyph) {
        let rect = glyph.rect;
        let starts = text
            .chars()
            .next()
            .is_some_and(|first| span.start > self.span.end || starts_word(self.last.0, first));
        let slack = (self.rect.bottom - self.rect.top) * OVERLAP;
        let follows = if starts {
            rect.left >= self.rect.right - slack && rect.left >= self.word
        } else {
            rect.left >= self.word - slack
        };
        if !follows || !one_word(text) {
            self.cuts = None;
        }
        if starts {
            self.word = rect.left;
            if let Some(cuts) = &mut self.cuts {
                cuts.push(rect.left);
            }
        }
        self.last = (text.chars().next_back().unwrap_or(self.last.0), glyph);
        self.span.end = span.end;
        self.rect = Rect {
            left: self.rect.left.min(rect.left),
            top: self.rect.top.min(rect.top),
            right: self.rect.right.max(rect.right),
            bottom: self.rect.bottom.max(rect.bottom),
        };
    }

    fn finish(self, out: &mut PageRegions) {
        let rect = LineRegion::from(self.rect);
        if rect.left == rect.right || rect.top == rect.bottom {
            out.gap(self.span, RegionMissing::FontMetricsMissing);
            return;
        }
        let cuts: Option<Vec<u16>> = self
            .cuts
            .into_iter()
            .flatten()
            .map(|left| u16::try_from(tenths_down(left).checked_sub(rect.left)?).ok())
            .collect();
        out.line(self.span, rect, &cuts.unwrap_or_default());
    }
}

/// Tenths of a point. The values lie on the page, so they fit.
fn tenths_down(value: f64) -> u32 {
    (value * 10. + 1e-6).floor() as u32
}

impl From<Rect> for LineRegion {
    /// Tenths of a point, rounded outward.
    fn from(rect: Rect) -> Self {
        let up = |value: f64| (value * 10. - 1e-6).ceil() as u32;
        Self {
            start: 0,
            end: 0,
            left: tenths_down(rect.left),
            top: tenths_down(rect.top),
            right: up(rect.right),
            bottom: up(rect.bottom),
            first_cut: 0,
        }
    }
}
