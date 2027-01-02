// SPDX-License-Identifier: Apache-2.0
//! Rectangles of hand-written pages, compared with positions that follow
//! from the drawing commands and the published widths of the fonts.

use crate::{
    Cancellation, Extracted, Layout, LineRegion, PageRegions, PdfTextExtractor, RegionMissing,
    TextExtractor,
};

/// Helvetica: ascent 718, descent -207.
const ASCENT: f64 = 0.718;
const DESCENT: f64 = 0.207;

/// Published Helvetica widths of the letters that the tests use.
fn width(text: &str, size: f64) -> f64 {
    let units: f64 = text
        .chars()
        .map(|c| match c {
            ' ' | 'f' | 't' | '.' | 'I' => 278.,
            'i' | 'l' | 'j' => 222.,
            'r' => 333.,
            's' | 'c' | 'k' | 'v' | 'x' | 'y' | 'z' => 500.,
            'm' => 833.,
            'w' => 722.,
            'T' | 'F' => 611.,
            'A' | 'P' | 'S' | 'B' | 'E' | 'K' | 'V' => 667.,
            _ => 556.,
        })
        .sum();
    units / 1000. * size
}

/// A PDF of numbered objects. The first is the catalog, the second the page
/// tree, the third a Helvetica font.
fn pdf(pages: &str, objects: &[String]) -> Vec<u8> {
    let mut all = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        pages.to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    all.extend(objects.iter().cloned());
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, body) in all.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", all.len() + 1));
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        all.len() + 1
    ));
    out.into_bytes()
}

fn stream(dict: &str, content: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    )
}

/// One page with the given entries. Object 5 is its content.
fn page(entries: &str, content: &str, more: &[String]) -> Vec<u8> {
    let mut objects = vec![
        format!("<< /Type /Page /Parent 2 0 R /Contents 5 0 R {entries} >>"),
        stream("", content),
    ];
    objects.extend(more.iter().cloned());
    pdf("<< /Type /Pages /Kids [4 0 R] /Count 1 >>", &objects)
}

const PLAIN: &str = "/MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >>";

fn read(bytes: &[u8]) -> (Extracted, PageRegions) {
    let out = PdfTextExtractor
        .extract_located(bytes, &Cancellation::new())
        .unwrap();
    // The rectangles are an addition. They never change the text. Only the
    // space between two pages differs in a plain reading.
    let plain = PdfTextExtractor.extract(bytes).unwrap();
    let letters = |text: &str| text.replace(char::is_whitespace, "");
    assert_eq!(letters(&out.text), letters(&plain.text));
    let Layout::Measured(regions) = out.layout.clone() else {
        panic!("no layout: {:?}", out.note);
    };
    (out, *regions)
}

/// `(text, x, y, width, height)` of each line in points.
fn lines<'a>(out: &'a Extracted, regions: &PageRegions) -> Vec<(&'a str, [f64; 4])> {
    regions
        .lines
        .iter()
        .map(|line: &LineRegion| {
            let rect = [
                line.left,
                line.top,
                line.right - line.left,
                line.bottom - line.top,
            ];
            (
                &out.text[line.start as usize..line.end as usize],
                rect.map(|tenths| f64::from(tenths) / 10.),
            )
        })
        .collect()
}

/// A tenth of a point on each side comes from rounding outward.
fn near(seen: [f64; 4], expected: [f64; 4]) {
    for (seen, expected) in seen.into_iter().zip(expected) {
        assert!((seen - expected).abs() <= 0.21, "{seen} is not {expected}");
    }
}

/// The rectangle of Helvetica text whose baseline starts at `(x, y)`,
/// measured from the top left of a page that is 792 points high.
fn helvetica(text: &str, size: f64, x: f64, y: f64) -> [f64; 4] {
    [
        x,
        792. - y - ASCENT * size,
        width(text, size),
        (ASCENT + DESCENT) * size,
    ]
}

fn reasons(regions: &PageRegions) -> Vec<RegionMissing> {
    regions.gaps.iter().map(|gap| gap.reason).collect()
}

#[test]
fn each_line_has_the_rectangle_that_the_page_gives_it() {
    let (first, second) = ("The harbor notes are open", "and a second line follows");
    let bytes = page(
        PLAIN,
        &format!("BT /F1 12 Tf 72 720 Td ({first}) Tj 0 -14 Td ({second}) Tj ET"),
        &[],
    );
    let (out, regions) = read(&bytes);
    assert_eq!(out.text, format!("{first} {second}"));
    let seen = lines(&out, &regions);
    assert_eq!(
        seen.iter().map(|l| l.0).collect::<Vec<_>>(),
        [first, second]
    );
    near(seen[0].1, helvetica(first, 12., 72., 720.));
    near(seen[1].1, helvetica(second, 12., 72., 706.));
    assert!(regions.gaps.is_empty());
}

#[test]
fn spacing_stretch_kerning_and_columns_move_the_rectangles() {
    let bytes = page(
        PLAIN,
        "BT /F1 10 Tf 2 Tc 2 Tw 150 Tz 50 700 Td (ab cd) Tj ET \
         BT 0 Tc 0 Tw 100 Tz 50 650 Td [(left) -1000 (side)] TJ 250 0 Td (right side) Tj ET",
        &[],
    );
    let (out, regions) = read(&bytes);
    let seen = lines(&out, &regions);
    let texts: Vec<_> = seen.iter().map(|l| l.0).collect();
    assert_eq!(texts, ["ab cd", "left side", "right side"]);
    // Four letters and a space, five character spaces without the last one,
    // one word space, all half as wide again.
    let spaced = (width("ab cd", 10.) + 4. * 2. + 2.) * 1.5;
    near(seen[0].1, [50., 792. - 700. - 7.18, spaced, 9.25]);
    let joined = width("left", 10.) + 10. + width("side", 10.);
    near(seen[1].1, [50., 792. - 650. - 7.18, joined, 9.25]);
    near(seen[2].1, helvetica("right side", 10., 300., 650.));
}

#[test]
fn a_page_inherits_its_box_rotation_and_resources() {
    let text = "Inherited entries of a page";
    let tree = |entries: &str| {
        pdf(
            &format!("<< /Type /Pages /Kids [6 0 R] /Count 1 {entries} >>"),
            &[
                "<< /Type /Page /Parent 6 0 R /Contents 5 0 R >>".into(),
                stream("", &format!("BT /F1 12 Tf 172 720 Td ({text}) Tj ET")),
                "<< /Type /Pages /Parent 2 0 R /Kids [4 0 R] /Count 1 >>".into(),
            ],
        )
    };
    let inherited = "/Resources << /Font << /F1 3 0 R >> >> /MediaBox [100 50 712 842]";
    let (out, regions) = read(&tree(inherited));
    let seen = lines(&out, &regions);
    // The box starts at (100, 50), so its top left corner is (100, 842).
    near(
        seen[0].1,
        [
            72.,
            842. - 720. - 12. * ASCENT,
            width(text, 12.),
            12. * (ASCENT + DESCENT),
        ],
    );
    let (out, regions) = read(&tree(&format!("{inherited} /Rotate 90")));
    assert_eq!(out.text, text);
    assert!(regions.lines.is_empty());
    assert_eq!(reasons(&regions), [RegionMissing::RotatedPage]);
    let (_, regions) = read(&tree(&format!("{inherited} /Rotate 360")));
    assert_eq!(regions.lines.len(), 1);
}

#[test]
fn a_larger_unit_gives_points() {
    let bytes = page(
        &format!("{PLAIN} /UserUnit 2"),
        "BT /F1 12 Tf 72 720 Td (Twice as large on paper) Tj ET",
        &[],
    );
    let (out, regions) = read(&bytes);
    let plain = helvetica("Twice as large on paper", 12., 72., 720.);
    near(lines(&out, &regions)[0].1, plain.map(|v| v * 2.));
}

#[test]
fn a_nested_drawing_is_placed_by_its_own_matrix() {
    let text = "Text inside a nested drawing";
    let bytes = page(
        "/MediaBox [0 0 612 792] /Resources << /XObject << /X1 6 0 R >> >>",
        "q 1 0 0 1 10 20 cm /X1 Do Q",
        &[stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 600 700] /Matrix [2 0 0 2 30 40] \
             /Resources << /Font << /F1 3 0 R >> >>",
            &format!("BT /F1 6 Tf 20 300 Td ({text}) Tj ET"),
        )],
    );
    let (out, regions) = read(&bytes);
    near(
        lines(&out, &regions)[0].1,
        helvetica(text, 12., 20. * 2. + 30. + 10., 300. * 2. + 40. + 20.),
    );
}

#[test]
fn a_page_whose_two_readings_differ_has_no_rectangle() {
    // The text reader also reads commands in the data of an image. A viewer
    // shows no text there, and the second reading finds none.
    let bytes = page(
        "/MediaBox [0 0 612 792] \
         /Resources << /Font << /F1 3 0 R >> /XObject << /X1 6 0 R >> >>",
        "BT /F1 12 Tf 72 720 Td (Visible text of the page) Tj ET /X1 Do",
        &[stream(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 \
             /ColorSpace /DeviceGray",
            "BT /F1 12 Tf 72 600 Td (data of an image) Tj ET",
        )],
    );
    let (out, regions) = read(&bytes);
    assert!(out.text.contains("Visible text") && out.text.contains("data of an image"));
    assert!(regions.lines.is_empty());
    assert_eq!(reasons(&regions), [RegionMissing::ReadingsDiffer]);
    assert_eq!(regions.gaps[0].end as usize, out.text.len());
}

#[test]
fn uncertain_text_names_its_reason_and_the_rest_keeps_its_rectangles() {
    let type3 = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] /FontMatrix [1 0 0 1 0 0] \
                 /CharProcs << >> /Encoding << /Differences [97 /a] >> \
                 /FirstChar 97 /LastChar 97 /Widths [1] >>";
    let bytes = page(
        "/MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R /F2 6 0 R >> >>",
        "BT /F1 12 Tf 72 720 Td (Upright line of text) Tj ET \
         BT 0 1 -1 0 40 300 Tm (Margin) Tj ET \
         BT 72 900 Td (Above the page) Tj ET \
         BT /F2 12 Tf 72 600 Td (aaa) Tj ET",
        &[type3.into()],
    );
    let (out, regions) = read(&bytes);
    assert_eq!(regions.lines.len(), 1);
    assert_eq!(
        reasons(&regions),
        [
            RegionMissing::RotatedText,
            RegionMissing::TextOutsidePage,
            RegionMissing::FontMetricsMissing
        ]
    );
    let gap = |index: usize| {
        let gap = regions.gaps[index];
        &out.text[gap.start as usize..gap.end as usize]
    };
    assert_eq!(
        (gap(0), gap(1), gap(2)),
        ("Margin", "Above the page", "aaa")
    );
}

#[test]
fn text_across_the_edge_keeps_the_part_on_the_page() {
    // The baseline lies 5 points above the top edge, so only descenders show.
    let text = "gypsy type jumps";
    let bytes = page(
        PLAIN,
        &format!("BT /F1 36 Tf 72 797 Td ({text}) Tj 0 30 Td (Gone) Tj ET"),
        &[],
    );
    let (out, regions) = read(&bytes);
    let seen = lines(&out, &regions);
    assert_eq!(seen.len(), 1);
    near(seen[0].1, [72., 0., width(text, 36.), 36. * DESCENT - 5.]);
    assert_eq!(reasons(&regions), [RegionMissing::TextOutsidePage]);
}

#[test]
fn a_page_without_room_for_its_characters_keeps_its_text() {
    let many = "(abcdefghi ) Tj 0 -10 Td ".repeat(60);
    let bytes = page(PLAIN, &format!("BT /F1 9 Tf 72 720 Td {many} ET"), &[]);
    let measure = |output: usize| {
        let out = PdfTextExtractor
            .extract_measured(&bytes, &Cancellation::new(), output)
            .unwrap();
        assert_eq!(out.text.matches("abcdefghi").count(), 60);
        let Layout::Measured(regions) = out.layout else {
            unreachable!()
        };
        regions
    };
    assert_eq!(measure(1024 * 1024).lines.len(), 60);
    let regions = measure(4096);
    assert!(regions.lines.is_empty());
    assert_eq!(reasons(&regions), [RegionMissing::TooManyLines]);
}

#[test]
fn a_part_of_a_line_has_the_edges_of_its_words() {
    // The second word of the second line begins before the first one ends.
    let bytes = page(
        PLAIN,
        "BT /F1 12 Tf 72 720 Td (one two three) Tj ET \
         BT /F1 12 Tf 100 640 Td (after) Tj 15 0 Td ( back) Tj ET",
        &[],
    );
    let (out, regions) = read(&bytes);
    let part = regions.part(0, &out.text, &(2..9)).unwrap();
    assert_eq!(&out.text[part.start as usize..part.end as usize], "two");
    let left = 72. + width("one ", 12.);
    let seen = [part.left, part.right].map(|tenths| f64::from(tenths) / 10.);
    assert!((seen[0] - left).abs() <= 0.11, "{seen:?}");
    // The rectangle ends where the next word begins.
    assert!(
        (seen[1] - left - width("two ", 12.)).abs() <= 0.11,
        "{seen:?}"
    );
    // Words that overlap cannot be told apart, so only the whole line can
    // have a rectangle.
    let line = regions.lines[1];
    let (start, end) = (line.start as usize, line.end as usize);
    assert_eq!(&out.text[start..end], "after back");
    assert_eq!(regions.part(1, &out.text, &(start..start + 5)), None);
    assert!(regions.part(1, &out.text, &(start..end)).is_some());
}

/// A font with these widths for the letters from "a" on, and its descriptor.
fn simple_font(widths: &str, descriptor: &str) -> [String; 2] {
    let last = 96 + widths.split_whitespace().count();
    [
        format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /Test /Encoding /WinAnsiEncoding \
             /FirstChar 97 /LastChar {last} /Widths [{widths}] /FontDescriptor 7 0 R >>"
        ),
        format!(
            "<< /Type /FontDescriptor /FontName /Test /Ascent 800 /Descent -200 {descriptor} >>"
        ),
    ]
}

#[test]
fn text_after_a_restored_state_needs_a_new_position() {
    let after = |command: &str| {
        let bytes = page(
            PLAIN,
            &format!(
                "BT /F1 12 Tf 72 700 Td (First line of text) Tj q 0 -20 Td (Second) Tj Q \
                 {command} (After it) Tj ET"
            ),
            &[],
        );
        read(&bytes)
    };
    // Some programs draw it behind "First line", others behind "Second".
    let (_, regions) = after("");
    assert!(regions.lines.is_empty());
    assert_eq!(reasons(&regions), [RegionMissing::ReadingsDiffer]);
    let (out, regions) = after("0 -40 Td");
    let seen = lines(&out, &regions);
    // The second move starts at the line that the first one reached.
    near(seen[2].1, helvetica("After it", 12., 72., 640.));
}

#[test]
fn a_rectangle_ends_where_the_drawing_cuts_the_text() {
    let long = "Left text that runs on";
    let right = ("Beside column", helvetica("Beside column", 12., 190., 650.));
    let cut = [72., 792. - 650. - 12. * ASCENT, 100., 12. * 0.925];
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Matrix [1 0 0 1 72 600] \
         /Resources << /Font << /F1 3 0 R >> >>",
        &format!("BT /F1 12 Tf 0 50 Td ({long}) Tj 0 60 Td (Gone) Tj ET"),
    );
    let cell = format!("q 72 600 100 100 re W n BT /F1 12 Tf 72 650 Td ({long}) Tj ET Q");
    for (content, gaps) in [("/X1 Do", 2), (cell.as_str(), 1)] {
        let bytes = page(
            "/MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 3 0 R >> /XObject << /X1 6 0 R >> >>",
            &format!("{content} BT /F1 12 Tf 190 650 Td (Beside column) Tj ET"),
            std::slice::from_ref(&form),
        );
        let (out, regions) = read(&bytes);
        let seen = lines(&out, &regions);
        near(seen[0].1, cut);
        // The characters behind the edge are not visible at all.
        assert_eq!(seen[1].0, right.0);
        near(seen[1].1, right.1);
        assert_eq!(regions.gaps.len(), gaps);
        assert!(reasons(&regions)
            .iter()
            .all(|reason| *reason == RegionMissing::TextOutsidePage));
    }
}

#[test]
fn an_outline_hides_all_shows_all_or_leaves_the_text_uncertain() {
    let behind = |clip: &str| {
        let bytes = page(
            PLAIN,
            &format!(
                "q {clip} BT /F1 24 Tf 95 700 Td (W) Tj ET Q \
                 BT /F1 12 Tf 300 500 Td (Text beside the drawing) Tj ET"
            ),
            &[],
        );
        let (out, regions) = read(&bytes);
        let seen: Vec<_> = lines(&out, &regions)
            .into_iter()
            .map(|(text, _)| text.to_string())
            .collect();
        assert_eq!(seen.last().unwrap(), "Text beside the drawing");
        assert_eq!(seen.len() + regions.gaps.len(), 2);
        reasons(&regions).first().copied()
    };
    let outside = Some(RegionMissing::TextOutsidePage);
    let uncertain = Some(RegionMissing::ClippedText);
    for (clip, reason) in [
        // The same rectangle as one command and as lines.
        ("90 690 50 50 re W n", None),
        ("90 690 m 140 690 l 140 740 l 90 740 l h W n", None),
        ("90 690 m 90 740 l 140 740 l 140 690 l 90 690 l W* n", None),
        // A point that no line leaves does not make the rectangle larger.
        ("10 720 m 300 690 50 50 re W n", outside),
        // The letter touches both of two clips that share nothing.
        ("0 0 100 792 re W n 105 0 95 792 re W n", outside),
        ("100 0 0 792 re W n", outside),
        // The letter could stand between the two rectangles, or in a corner
        // that the outline leaves out.
        ("72 690 10 50 re 300 690 10 50 re W n", uncertain),
        ("90 690 m 140 690 l 90 740 l h W n", uncertain),
        ("90 690 m 90 740 140 740 140 690 c h W n", uncertain),
        // Programs differ: no clip, or nothing visible.
        ("W n", uncertain),
        // Outside is certain also for these outlines.
        ("300 690 10 50 re 400 690 10 50 re W n", outside),
    ] {
        assert_eq!(behind(clip), reason, "{clip}");
    }
}

#[test]
fn text_outside_the_crop_box_is_not_on_the_page() {
    let bytes = page(
        &format!("{PLAIN} /CropBox [50 50 562 742]"),
        "BT /F1 12 Tf 72 700 Td (Text that a reader sees) Tj 0 60 Td (Printer mark) Tj ET",
        &[],
    );
    let (out, regions) = read(&bytes);
    let seen = lines(&out, &regions);
    // The position still counts from the media box.
    near(
        seen[0].1,
        helvetica("Text that a reader sees", 12., 72., 700.),
    );
    assert_eq!(seen.len(), 1);
    assert_eq!(reasons(&regions), [RegionMissing::TextOutsidePage]);
}

#[test]
fn a_size_or_width_that_places_nothing_gives_no_rectangle() {
    let bytes = page(
        PLAIN,
        "BT /F1 0 Tf 72 700 Td (Text without any size) Tj ET",
        &[],
    );
    let (_, regions) = read(&bytes);
    assert!(regions.lines.is_empty());
    assert!(reasons(&regions)
        .iter()
        .all(|reason| *reason == RegionMissing::FontMetricsMissing));
    assert!(!regions.gaps.is_empty());

    // "z" has no width of its own, and "b" a negative one.
    let fonts = simple_font("600 -600 600", "/MissingWidth 0");
    for text in ["zzac", "bbac"] {
        let bytes = page(
            "/MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R /F2 6 0 R >> >>",
            &format!(
                "BT /F1 12 Tf 72 720 Td (Upright line of text) Tj ET \
                 BT /F2 12 Tf 72 700 Td ({text}) Tj ET"
            ),
            &fonts,
        );
        let (out, regions) = read(&bytes);
        assert_eq!(regions.lines.len(), 1);
        assert_eq!(reasons(&regions), [RegionMissing::FontMetricsMissing]);
        let gap = regions.gaps[0];
        assert_eq!(&out.text[gap.start as usize..gap.end as usize], text);
    }
}

#[test]
fn a_second_line_beside_a_tall_initial_has_its_own_rectangle() {
    let bytes = page(
        PLAIN,
        "BT /F1 48 Tf 72 680 Td (A) Tj ET BT /F1 12 Tf 108 705 Td (b) Tj ET \
         BT /F1 12 Tf 108 690 Td (def and more words) Tj ET",
        &[],
    );
    let (out, regions) = read(&bytes);
    let seen = lines(&out, &regions);
    assert_eq!(seen.len(), 2);
    near(seen[1].1, helvetica("def and more words", 12., 108., 690.));
}

#[test]
fn words_whose_edges_go_back_have_no_places_of_their_own() {
    // "b" has no width. The next word starts at its edge, or a little before.
    for (back, edges) in [(0, 2), (30, 0)] {
        let bytes = page(
            "/MediaBox [0 0 612 792] /Resources << /Font << /F1 6 0 R >> >>",
            &format!("BT /F1 20 Tf 72 700 Td [(aaaaaaaa ) -40 (b ) {back} (aaaaaaaa)] TJ ET"),
            &simple_font("500 0", "/MissingWidth 1"),
        );
        let (out, regions) = read(&bytes);
        assert_eq!(lines(&out, &regions)[0].0, "aaaaaaaa b aaaaaaaa");
        assert_eq!(regions.cuts.len(), edges);
        assert!(regions.fits(&out.text));
        assert_eq!(regions.part(0, &out.text, &(9..10)), None);
    }
}

#[test]
fn a_character_that_stands_for_two_lines_keeps_its_own_text() {
    let [font, descriptor] = simple_font(&"600 ".repeat(26), "");
    let font = font.replace(">>", "/ToUnicode 8 0 R >>");
    let map = stream(
        "",
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
         1 begincodespacerange <00> <FF> endcodespacerange \
         1 beginbfchar <61> <006100200020000A002000200062> endbfchar \
         1 beginbfrange <62> <7A> <0062> endbfrange \
         endcmap CMapName currentdict /CMap defineresource pop end end",
    );
    let bytes = page(
        "/MediaBox [0 0 612 792] /Resources << /Font << /F1 6 0 R >> >>",
        "BT /F1 12 Tf 72 700 Td (a) Tj 0 -100 Td (nextwordsonthisone) Tj ET",
        &[font, descriptor, map],
    );
    let (out, regions) = read(&bytes);
    let seen = lines(&out, &regions);
    let texts: Vec<_> = seen.iter().map(|line| line.0).collect();
    assert_eq!(texts, ["a b", "nextwordsonthisone"]);
}

#[test]
fn a_font_from_a_graphics_state_leaves_the_page_without_rectangles() {
    let bytes = page(
        "/MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> \
         /ExtGState << /G1 << /Font [3 0 R 24] >> >> >>",
        "BT /F1 12 Tf /G1 gs 72 700 Td (Larger than the reader says) Tj ET",
        &[],
    );
    let (_, regions) = read(&bytes);
    assert!(regions.lines.is_empty());
    assert_eq!(reasons(&regions), [RegionMissing::ReadingsDiffer]);
}

#[test]
fn a_skipped_text_command_leaves_the_page_without_rectangles() {
    let bytes = page(
        PLAIN,
        "BT /F1 12 Tf 14 TL 72 720 Td (Shown by the reader) Tj (skipped) ' ET",
        &[],
    );
    let (_, regions) = read(&bytes);
    assert_eq!(reasons(&regions), [RegionMissing::UnsupportedTextOperator]);
}

#[test]
fn both_forms_of_a_glyph_width_list_place_the_text() {
    // Two-byte text "abcd". The reader ignores the second form, so its own
    // positions are wrong after "a".
    let fonts = [
        "<< /Type /Font /Subtype /Type0 /BaseFont /Test /Encoding /Identity-H \
         /DescendantFonts [7 0 R] /ToUnicode 9 0 R >>"
            .to_string(),
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Test /FontDescriptor 8 0 R \
         /DW 1000 /W [97 [300] 98 100 700] >>"
            .into(),
        "<< /Type /FontDescriptor /FontName /Test /Ascent 900 /Descent 200 >>".into(),
        stream(
            "",
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
             1 begincodespacerange <0000> <FFFF> endcodespacerange \
             1 beginbfrange <0061> <007A> <0061> endbfrange \
             endcmap CMapName currentdict /CMap defineresource pop end end",
        ),
    ];
    let bytes = page(
        "/MediaBox [0 0 612 792] /Resources << /Font << /F1 6 0 R >> >>",
        "BT /F1 10 Tf 72 700 Td <00610062006300640061006200630064> Tj \
         0 -20 Td <00640063006200610064006300620061> Tj ET",
        &fonts,
    );
    let (out, regions) = read(&bytes);
    let seen = lines(&out, &regions);
    assert_eq!(seen[0].0, "abcdabcd");
    // A descent without its minus sign still lies below the line.
    near(seen[0].1, [72., 792. - 700. - 9., 2. * (3. + 21.), 11.]);
}

#[test]
fn the_same_font_name_can_mean_another_font_on_the_next_page() {
    // The text reader keeps the first font of a name for all pages.
    let descriptor = "<< /Type /FontDescriptor /FontName /Wide /Ascent 800 /Descent -200 >>";
    let wide = format!(
        "<< /Type /Font /Subtype /TrueType /BaseFont /Wide /Encoding /WinAnsiEncoding \
         /FirstChar 32 /LastChar 122 /Widths [{}] /FontDescriptor 8 0 R >>",
        "1000 ".repeat(91)
    );
    let text = "the same name on both";
    let content = stream("", &format!("BT /F1 10 Tf 72 700 Td ({text}) Tj ET"));
    let of = |font: u32| {
        format!(
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {font} 0 R >> >> >>"
        )
    };
    let bytes = pdf(
        "<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>",
        &[of(3), content, of(7), wide, descriptor.into()],
    );
    let (out, regions) = read(&bytes);
    let seen = lines(&out, &regions);
    near(seen[0].1, helvetica(text, 10., 72., 700.));
    near(
        seen[1].1,
        [72., 792. - 700. - 8., text.len() as f64 * 10., 10.],
    );
}

#[test]
fn positions_follow_the_text_through_joined_lines_and_later_pages() {
    let of =
        |content: u32| format!("<< /Type /Page /Parent 2 0 R /Contents {content} 0 R {PLAIN} >>");
    let bytes = pdf(
        "<< /Type /Pages /Kids [4 0 R 5 0 R 6 0 R] /Count 3 >>",
        &[
            of(7),
            of(8),
            of(9),
            stream(
                "",
                "BT /F1 12 Tf 72 720 Td (First page  ) Tj 0 -60 Td (  new part) Tj ET",
            ),
            stream("", ""),
            stream("", "BT /F1 12 Tf 72 720 Td (\\351re and more text) Tj ET"),
        ],
    );
    let (out, regions) = read(&bytes);
    let texts: Vec<_> = lines(&out, &regions).iter().map(|l| l.0).collect();
    assert_eq!(texts, ["First page", "new part", "\u{d8}re and more text"]);
    assert_eq!(out.pages.len(), 3);
}
