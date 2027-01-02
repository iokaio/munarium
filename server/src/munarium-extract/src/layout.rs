// SPDX-License-Identifier: Apache-2.0
//! Where the extracted text stands in the original file: rectangles of a
//! PDF page, or the page breaks that a Word file keeps from its last save.

use serde::{Deserialize, Serialize};
use std::ops::Range;

/// What an extractor knows about the layout of its text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    /// The method reads text only.
    #[default]
    None,
    Measured(Box<PageRegions>),
    /// Text offsets where a new page began when the file was last saved.
    LastSaved(Vec<u32>),
    /// The file has no usable record of its pages.
    NoPages(PageMissing),
}

impl Layout {
    /// Bytes on the heap, for the memory budgets.
    pub fn bytes(&self) -> usize {
        match self {
            Self::None | Self::NoPages(_) => 0,
            Self::LastSaved(breaks) => breaks.capacity() * size_of::<u32>(),
            Self::Measured(regions) => regions.bytes(),
        }
    }

    /// Release what growing left unused.
    pub fn shrink(&mut self) {
        match self {
            Self::None | Self::NoPages(_) => {}
            Self::LastSaved(breaks) => breaks.shrink_to_fit(),
            Self::Measured(regions) => {
                regions.lines.shrink_to_fit();
                regions.cuts.shrink_to_fit();
                regions.gaps.shrink_to_fit();
            }
        }
    }
}

/// Rectangles of the lines of a text, and the text that has none.
/// Lines and gaps are in text order and never overlap. See [`Self::fits`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRegions {
    pub lines: Vec<LineRegion>,
    /// Left edge of every word after the first of its line, in tenths of a
    /// point from the left edge of the line.
    pub cuts: Vec<u16>,
    pub gaps: Vec<RegionGap>,
}

impl PageRegions {
    /// A text without a single rectangle, all for one reason.
    pub fn missing(len: usize, reason: RegionMissing) -> Self {
        let mut regions = Self::default();
        regions.gap(0..len, reason);
        regions
    }

    /// Whether these can be the records of `text`. For records that come from
    /// outside this process.
    pub fn fits(&self, text: &str) -> bool {
        let inside =
            |start: u32, end: u32| start < end && text.get(start as usize..end as usize).is_some();
        let mut gaps = self.gaps.iter().peekable();
        let mut line_end = 0;
        let mut gap_end = 0;
        for (index, line) in self.lines.iter().enumerate() {
            while let Some(gap) = gaps.next_if(|gap| gap.start < line.start) {
                if !inside(gap.start, gap.end) || gap.start < line_end.max(gap_end) {
                    return false;
                }
                gap_end = gap.end;
            }
            let next = self
                .lines
                .get(index + 1)
                .map_or(self.cuts.len(), |next| next.first_cut as usize);
            let Some(cuts) = self.cuts.get(line.first_cut as usize..next) else {
                return false;
            };
            let in_order = cuts.is_sorted()
                && cuts
                    .last()
                    .is_none_or(|last| u32::from(*last) <= line.right.saturating_sub(line.left));
            if !inside(line.start, line.end)
                || line.start < line_end.max(gap_end)
                || line.left >= line.right
                || line.top >= line.bottom
                || index == 0 && line.first_cut != 0
                || !in_order
            {
                return false;
            }
            line_end = line.end;
        }
        if self.lines.is_empty() && !self.cuts.is_empty() {
            return false;
        }
        gaps.all(|gap| {
            let fits = inside(gap.start, gap.end) && gap.start >= line_end.max(gap_end);
            gap_end = gap.end;
            fits
        })
    }

    pub(crate) fn bytes(&self) -> usize {
        self.lines.capacity() * size_of::<LineRegion>()
            + self.cuts.capacity() * size_of::<u16>()
            + self.gaps.capacity() * size_of::<RegionGap>()
    }

    /// Add a line. `cuts` is empty when its words have no certain places.
    pub(crate) fn line(&mut self, span: Range<usize>, rect: LineRegion, cuts: &[u16]) {
        let (Some((start, end)), Ok(first_cut)) = (offsets(&span), u32::try_from(self.cuts.len()))
        else {
            return;
        };
        self.cuts.extend_from_slice(cuts);
        self.lines.push(LineRegion {
            start,
            end,
            first_cut,
            ..rect
        });
    }

    /// The part of line `index` whose words lie in `range`, a range of `text`.
    /// A word that the range cuts is left out, so the rectangle never holds
    /// text outside the range. `None` when no whole word is left, or when
    /// the places of the words are not certain.
    pub fn part(&self, index: usize, text: &str, range: &Range<usize>) -> Option<LineRegion> {
        let line = *self.lines.get(index)?;
        let (start, end) = (line.start as usize, line.end as usize);
        if range.start <= start && end <= range.end {
            return Some(line);
        }
        let next = self
            .lines
            .get(index + 1)
            .map_or(self.cuts.len(), |next| next.first_cut as usize);
        let cuts = self.cuts.get(line.first_cut as usize..next)?;
        let words = words(text.get(start..end)?);
        if words.len() != cuts.len() + 1 {
            return None;
        }
        let cited = |word: &Range<usize>| {
            start + word.start >= range.start && start + word.end <= range.end
        };
        let first = words.iter().position(cited)?;
        let after = first + words[first..].iter().take_while(|word| cited(word)).count();
        let edge = |word: usize| match word.checked_sub(1) {
            Some(cut) => line.left + u32::from(cuts[cut]),
            None => line.left,
        };
        let part = LineRegion {
            start: line.start + words[first].start as u32,
            end: line.start + words[after - 1].end as u32,
            left: edge(first),
            right: if after == words.len() {
                line.right
            } else {
                edge(after)
            },
            ..line
        };
        // A word can have no width of its own.
        (part.left < part.right).then_some(part)
    }

    pub(crate) fn gap(&mut self, span: Range<usize>, reason: RegionMissing) {
        let Some((start, end)) = offsets(&span).filter(|(start, end)| start < end) else {
            return;
        };
        let line_end = self.lines.last().map_or(0, |line| line.end);
        match self.gaps.last_mut() {
            // A space between two such characters has no rectangle either.
            Some(last)
                if last.reason == reason && start <= last.end + 1 && line_end <= last.start =>
            {
                last.end = end;
            }
            _ => self.gaps.push(RegionGap { start, end, reason }),
        }
    }
}

/// The parts of a line that can have their own rectangle: words between
/// spaces, and single characters of scripts that are written without spaces.
pub(crate) fn words(text: &str) -> Vec<Range<usize>> {
    let mut words: Vec<Range<usize>> = Vec::new();
    let mut previous = ' ';
    for (at, c) in text.char_indices() {
        if !c.is_whitespace() {
            if starts_word(previous, c) {
                words.push(at..at);
            }
            if let Some(word) = words.last_mut() {
                word.end = at + c.len_utf8();
            }
        }
        previous = c;
    }
    words
}

pub(crate) fn starts_word(previous: char, next: char) -> bool {
    /// First of the Chinese, Japanese and Korean blocks.
    const WITHOUT_SPACES: char = '\u{2e80}';
    previous.is_whitespace() || previous >= WITHOUT_SPACES || next >= WITHOUT_SPACES
}

/// Extracted text is far below 4 GiB. Beyond it nothing would be recorded,
/// and text without a record counts as not measured.
fn offsets(span: &Range<usize>) -> Option<(u32, u32)> {
    Some((
        u32::try_from(span.start).ok()?,
        u32::try_from(span.end).ok()?,
    ))
}

/// One line of text and its rectangle on the page, in tenths of a point from
/// the top left of the media box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "[u32; 7]", into = "[u32; 7]")]
pub struct LineRegion {
    /// Byte range in the extracted text.
    pub start: u32,
    pub end: u32,
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    /// Index of its first entry in [`PageRegions::cuts`].
    pub first_cut: u32,
}

impl From<[u32; 7]> for LineRegion {
    fn from([start, end, left, top, right, bottom, first_cut]: [u32; 7]) -> Self {
        Self {
            start,
            end,
            left,
            top,
            right,
            bottom,
            first_cut,
        }
    }
}

impl From<LineRegion> for [u32; 7] {
    fn from(line: LineRegion) -> Self {
        [
            line.start,
            line.end,
            line.left,
            line.top,
            line.right,
            line.bottom,
            line.first_cut,
        ]
    }
}

/// Text whose place on the page is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionGap {
    pub start: u32,
    pub end: u32,
    pub reason: RegionMissing,
}

macro_rules! reasons {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $text:literal,)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$doc])* $variant,)* }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// The name that citations return.
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text,)* }
            }
        }
    };
}

reasons! {
    /// Why a text has no rectangle.
    RegionMissing {
        /// Recognized text, or text that a document service returned.
        NotMeasured = "not_measured",
        /// The page is shown rotated.
        RotatedPage = "rotated_page",
        /// The line does not run from left to right.
        RotatedText = "rotated_text",
        VerticalText = "vertical_text",
        /// The file does not say how wide or high the characters are.
        FontMetricsMissing = "font_metrics_missing",
        /// A command of the page shows text that the text reader skips.
        UnsupportedTextOperator = "unsupported_text_operator",
        /// Two readings of the page found different text strings.
        ReadingsDiffer = "readings_differ",
        /// Also text that a drawing or the crop box of the page cuts off.
        TextOutsidePage = "text_outside_page",
        /// More rectangles than a citation or the worker's result can hold.
        TooManyLines = "too_many_lines",
        /// A drawing hides a part of its text with an outline that is no
        /// upright rectangle. Which part is not certain.
        ClippedText = "clipped_text",
    }
}

reasons! {
    /// Why a Word file gives no page.
    PageMissing {
        NotRecorded = "not_recorded",
        /// The page breaks and the page count of the file contradict.
        RecordsDisagree = "records_disagree",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partly_cited_line_ends_at_its_last_whole_word() {
        let text = "one two three";
        let mut regions = PageRegions::default();
        let rect = LineRegion::from([0, 0, 100, 10, 300, 20, 0]);
        regions.line(0..13, rect, &[40, 90]);
        let part = |range| {
            regions
                .part(0, text, &range)
                .map(|part| (part.start, part.end, part.left, part.right))
        };
        assert_eq!(part(0..13), Some((0, 13, 100, 300)));
        assert_eq!(part(0..8), Some((0, 7, 100, 190)));
        // "two" and "three" are cut. Half a word gets no rectangle.
        assert_eq!(part(0..6), Some((0, 3, 100, 140)));
        assert_eq!(part(5..13), Some((8, 13, 190, 300)));
        assert_eq!(part(3..8), Some((4, 7, 140, 190)));
        assert_eq!(part(9..12), None);
        // Without the places of the words only the whole line is certain.
        regions.cuts.clear();
        assert_eq!(regions.part(0, text, &(0..8)), None);
        assert_eq!(regions.part(0, text, &(0..13)), Some(regions.lines[0]));
    }

    #[test]
    fn gaps_join_only_across_a_space() {
        let mut regions = PageRegions::default();
        let rect = LineRegion::from([0, 0, 0, 0, 10, 10, 0]);
        regions.gap(0..2, RegionMissing::RotatedText);
        regions.gap(3..5, RegionMissing::RotatedText);
        regions.line(5..6, rect, &[]);
        regions.gap(6..8, RegionMissing::RotatedText);
        let spans: Vec<_> = regions
            .gaps
            .iter()
            .map(|gap| (gap.start, gap.end))
            .collect();
        assert_eq!(spans, [(0, 5), (6, 8)]);
    }

    #[test]
    fn characters_of_a_script_without_spaces_stand_alone() {
        let text = "港の a1 記";
        let seen: Vec<_> = words(text).into_iter().map(|word| &text[word]).collect();
        assert_eq!(seen, ["港", "の", "a1", "記"]);
    }
}
