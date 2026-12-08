// SPDX-License-Identifier: Apache-2.0
//! Inline-SVG chart primitives for the /admin dashboard. Pure functions
//! returning SVG/HTML strings;
//! zero JavaScript, zero external assets (the report surface must work over
//! a bare port-forward with a strict CSP).
//!
//! Design method: the dataviz procedure (form → color-by-job → validated
//! palette → mark specs → hover → accessibility). Palette: the reference
//! instance, categorical slots 1–3 only (validated all-pairs in both modes;
//! the light-mode aqua slot is sub-3:1 on the surface, so the RELIEF RULE
//! applies — every chart page ships direct labels and a table view, which
//! `data_table` provides). Status colors are reserved for states (runbook
//! step states, error classes) and always ride with a text label. Hover:
//! native SVG `<title>` tooltips (the zero-JS equivalent of the tooltip
//! layer). Text wears ink tokens, never series colors.
//!
//! All user-derived strings pass through `esc()` — uids, model names, and
//! runbook refs are hostile input on an HTML surface.

/// HTML/attribute escape for every user-derived string.
///
/// Also renders invisible and direction-changing characters as a visible
/// `<U+XXXX>` marker (ClearView U9), so a value on an operator's screen
/// reads the same as its bytes: a right-to-left override cannot make
/// `invoice<U+202E>gpj.exe` look like an image, and two token uids that
/// differ by a zero-width space look different. The marker is plain text,
/// so the result stays safe in both element and attribute context.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if is_hidden(c) => out.push_str(&format!("&lt;U+{:04X}&gt;", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

/// Characters that are invisible or change the display order of their
/// neighbors. Tab, line feed and carriage return keep their v1.4 output.
/// Zero-width joiner and non-joiner (U+200C, U+200D) are left alone: they
/// are required by several scripts and by emoji sequences.
fn is_hidden(c: char) -> bool {
    matches!(c as u32,
        // C0 controls except tab, line feed and carriage return; DEL; C1.
        0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F..=0x9F
        // Soft hyphen, combining grapheme joiner, Arabic letter mark,
        // Mongolian vowel separator.
        | 0xAD | 0x34F | 0x61C | 0x180E
        // Zero-width space; left-to-right and right-to-left marks.
        | 0x200B | 0x200E | 0x200F
        // Line and paragraph separators; bidi embeddings and overrides.
        | 0x2028..=0x202E
        // Word joiner and invisible operators; bidi isolates.
        | 0x2060..=0x2064 | 0x2066..=0x2069
        // Byte order mark / zero-width no-break space.
        | 0xFEFF
        // Tag characters.
        | 0xE0000..=0xE007F)
}

/// The design tokens, declared once per page. Light values on `:root`, dark
/// under `prefers-color-scheme` — both from the validated reference palette.
pub const STYLE: &str = r#"<style>
:root {
  color-scheme: light;
  --page: #f9f9f7; --surface: #fcfcfb;
  --ink: #0b0b0b; --ink-2: #52514e; --muted: #898781;
  --grid: #e1e0d9; --baseline: #c3c2b7; --ring: rgba(11,11,11,0.10);
  --s1: #2a78d6; --s2: #eb6834; --s3: #1baf7a;
  --good: #0ca30c; --warning: #fab219; --serious: #ec835a; --critical: #d03b3b;
  --good-ink: #0a7a0a; --warning-ink: #8a5a00; --critical-ink: #b42323;
  --mono: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}
@media (prefers-color-scheme: dark) {
  :root {
    color-scheme: dark;
    --page: #0d0d0d; --surface: #1a1a19;
    --ink: #ffffff; --ink-2: #c3c2b7; --muted: #898781;
    --grid: #2c2c2a; --baseline: #383835; --ring: rgba(255,255,255,0.10);
    --s1: #3987e5; --s2: #d95926; --s3: #199e70;
    --good-ink: #4cc94c; --warning-ink: #f5c04a; --critical-ink: #ff7b7b;
  }
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--page); color: var(--ink);
       font: 14px/1.45 system-ui, -apple-system, "Segoe UI", sans-serif; }
a { color: var(--s1); text-decoration: none; }
a:hover { text-decoration: underline; }
nav { display: flex; gap: 14px; flex-wrap: wrap; align-items: baseline;
      padding: 12px 20px; border-bottom: 1px solid var(--grid); background: var(--surface); }
nav .brand { font-weight: 600; color: var(--ink); margin-right: 8px; }
nav a.active { color: var(--ink); font-weight: 600; }
nav.subnav { padding: 6px 20px 6px 36px; gap: 12px; font-size: 13px; }
nav a[aria-current=page] { text-decoration: underline; text-underline-offset: 4px; }
main { max-width: 1080px; margin: 0 auto; padding: 20px; }
h1 { font-size: 19px; margin: 6px 0 14px; }
header.pagehead { margin: 0 0 14px; }
header.pagehead .headrow { display: flex; flex-wrap: wrap; gap: 12px; align-items: baseline;
                           justify-content: space-between; }
header.pagehead h1 { margin: 6px 0 4px; }
header.pagehead .purpose { margin: 0 0 4px; color: var(--ink-2); }
header.pagehead .actions { display: flex; gap: 8px; align-items: baseline; }
section.attention { background: var(--surface); border: 1px solid var(--ring);
                    border-left: 3px solid var(--s1); border-radius: 6px;
                    padding: 4px 14px 8px; margin: 0 0 12px; }
section.attention h2 { margin: 8px 0 4px; }
section.attention ul { margin: 4px 0; padding-left: 18px; }
section.attention li { margin: 3px 0; }
header.pagehead .docs { margin: 0 0 4px; font-size: 12px; color: var(--ink-2); }
header.pagehead .context { margin: 0; font-size: 12px; color: var(--muted); }
a.button { display: inline-block; padding: 5px 12px; border-radius: 5px;
           background: var(--s1); color: #fff; }
a.button:hover { text-decoration: none; }
h2 { font-size: 15px; margin: 22px 0 8px; color: var(--ink-2); }
.tiles { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 12px; }
@media (max-width: 600px) { .product-tiles { grid-template-columns: 1fr; } }
.tile { background: var(--surface); border: 1px solid var(--ring); border-radius: 8px; padding: 12px 14px; }
.tile .label { color: var(--muted); font-size: 12px; }
.tile .value { font-size: 26px; font-weight: 600; margin-top: 2px; }
.tile .sub { color: var(--ink-2); font-size: 12px; margin-top: 2px; }
.card { background: var(--surface); border: 1px solid var(--ring); border-radius: 8px;
        padding: 14px; margin: 12px 0; overflow-x: auto; }
.legend { display: flex; gap: 16px; font-size: 12px; color: var(--ink-2); margin: 4px 0 8px; }
.swatch { display: inline-block; width: 10px; height: 10px; border-radius: 2px;
          margin-right: 5px; vertical-align: baseline; }
table.data { border-collapse: collapse; width: 100%; font-size: 13px; }
table.data th { text-align: left; color: var(--muted); font-weight: 500;
                border-bottom: 1px solid var(--baseline); padding: 4px 10px 4px 0; }
table.data td { border-bottom: 1px solid var(--grid); padding: 4px 10px 4px 0;
                font-variant-numeric: tabular-nums; }
details.table { margin-top: 8px; }
details.table summary { color: var(--muted); font-size: 12px; cursor: pointer; }
.empty { color: var(--muted); padding: 18px 0; }
.notice { background: var(--surface); border: 1px solid var(--ring); border-left: 3px solid var(--warning);
          border-radius: 6px; padding: 12px 14px; margin: 12px 0; }
.card.refused { border-color: var(--critical); }
.card.error { border-color: var(--critical); border-left: 3px solid var(--critical); }
form.login { max-width: 340px; margin: 60px auto; background: var(--surface);
             border: 1px solid var(--ring); border-radius: 8px; padding: 20px; }
form.login input[type=password] { width: 100%; padding: 8px; margin: 8px 0 12px;
             border: 1px solid var(--baseline); border-radius: 6px;
             background: var(--page); color: var(--ink); }
form.login button { padding: 8px 16px; border: 0; border-radius: 6px;
             background: var(--s1); color: #fff; cursor: pointer; }
pre { background: var(--page); border: 1px solid var(--grid); border-radius: 6px;
      padding: 10px 12px; overflow-x: auto; font-size: 12px; line-height: 1.4; }
code, .id { font-family: var(--mono); font-size: 12px; }
table.kv { border-collapse: collapse; font-size: 13px; }
table.kv td { padding: 3px 14px 3px 0; vertical-align: top; border-bottom: 1px solid var(--grid); }
table.kv td:first-child { color: var(--muted); white-space: nowrap; width: 200px; }
.badge { display: inline-block; padding: 1px 8px; border-radius: 10px; font-size: 11px;
         background: var(--grid); color: var(--ink-2); margin-left: 6px; vertical-align: middle; }
.badge.warn { background: var(--warning); color: #0b0b0b; }
.badge.good { background: var(--good); color: #0b0b0b; }
.badge.bad { background: var(--critical); color: #fff; }
.ok { color: var(--good-ink); }
.warn { color: var(--warning-ink); }
.bad { color: var(--critical-ink); }
form.action { display: inline-block; margin: 4px 10px 4px 0; vertical-align: middle; }
form.action label { margin-right: 8px; font-size: 13px; color: var(--ink-2); }
form.action input[type=text], form.action input[type=password], form.action input[type=number],
form.action select { padding: 5px 7px; border: 1px solid var(--baseline); border-radius: 5px;
         background: var(--page); color: var(--ink); margin: 2px 4px 2px 0; }
form.action button { padding: 5px 12px; border: 0; border-radius: 5px;
         background: var(--s1); color: #fff; cursor: pointer; }
form.action button.danger { background: var(--critical); }
form.action button.secondary, a.button.secondary { background: transparent; color: var(--s1);
         border: 1px solid var(--baseline); }
form.action button:disabled { opacity: 0.5; cursor: not-allowed; }
.small { font-size: 12px; padding: 2px 8px; }
form.action.stack { display: block; max-width: 520px; }
form.action.stack label { display: block; margin: 0 0 10px; }
form.action.stack label > input[type=text], form.action.stack label > input[type=number],
form.action.stack label > input[type=password] { display: block; width: 100%; margin-top: 3px; }
form.action.stack label.check { display: inline-block; margin-right: 14px; }
form.action fieldset { border: 0; padding: 0; margin: 0 0 10px; }
form.action fieldset legend { padding: 0; margin: 0 0 3px; font-size: 13px; color: var(--ink-2); }
form.action input[aria-invalid=true] { border-color: var(--critical); }
a:focus-visible, button:focus-visible, input:focus-visible, select:focus-visible,
summary:focus-visible { outline: 2px solid var(--s1); outline-offset: 2px; }
.skip { position: absolute; left: -9999px; top: 8px; }
.skip:focus { left: 12px; background: var(--surface); color: var(--ink); padding: 6px 10px;
              border: 1px solid var(--ring); border-radius: 5px; z-index: 10; }
.viewonly { color: var(--muted); font-size: 12px; }
.muted { color: var(--muted); }
section.equiv { margin: 22px 0 0; }
section.equiv dl { display: grid; grid-template-columns: max-content 1fr; gap: 4px 12px;
                   margin: 0 0 8px; font-size: 13px; }
section.equiv dt { color: var(--muted); }
section.equiv dd { margin: 0; }
code.cmd { user-select: all; -webkit-user-select: all; word-break: break-all;
           background: var(--page); border: 1px solid var(--grid); border-radius: 4px;
           padding: 1px 5px; }
details.complete summary { color: var(--ink-2); cursor: pointer; }
form.action.confirm { display: block; margin: 12px 0; }
.pager { margin: 8px 0 0; }
a.tilelink { color: inherit; display: block; }
a.tilelink:hover { text-decoration: none; }
a.tilelink:hover .tile { border-color: var(--s1); }
h3 { font-size: 14px; margin: 16px 0 6px; }
h4 { font-size: 13px; margin: 12px 0 4px; color: var(--ink-2); }
.secret { font-family: var(--mono); word-break: break-all; }
pre { font-family: var(--mono); }
svg.chart { display: block; width: 100%; height: 230px; padding: 10px 12px 26px 52px;
            overflow: visible; }
/* Phone width (pages.md "Phone width"): axis text is already a fixed 11 px
   because the chart's text layer is unscaled; intermediate x labels drop.
   Tables whose cells carry data-label become one labelled block per row.
   Forms are one column and controls are at least 44 px high. */
@media (max-width: 640px) {
  main { padding: 16px; }
  svg.chart .minor { display: none; }
  table.data:has(td[data-label]), table.data:has(td[data-label]) tbody,
  table.data:has(td[data-label]) tr, table.data td[data-label] { display: block; width: 100%; }
  table.data:has(td[data-label]) thead, table.data:has(td[data-label]) tr:has(> th) { display: none; }
  table.data:has(td[data-label]) tr { border-bottom: 1px solid var(--baseline); padding: 6px 0; }
  table.data td[data-label] { display: grid; grid-template-columns: minmax(96px, 38%) 1fr; gap: 8px;
                              border-bottom: 0; padding: 2px 0; overflow-wrap: anywhere; }
  table.data td[data-label]::before { content: attr(data-label); color: var(--muted); font-weight: 500; }
  table.kv td:first-child { width: auto; white-space: normal; }
  pre { max-width: 100%; }
  form.action, form.action.stack { display: block; max-width: none; margin: 8px 0; }
  form.action label { display: block; margin: 0 0 8px; }
  form.action input[type=text], form.action input[type=password], form.action input[type=number],
  form.action select, form.login input[type=password] { display: block; width: 100%; min-height: 44px;
                              margin: 3px 0 0; font-size: 16px; }
  form.action button, form.login button, a.button { min-height: 44px; padding: 10px 16px; }
  form.action button { width: 100%; }
  a.button { display: inline-flex; align-items: center; }
  form.login { margin: 24px auto; }
}
</style>"#;

// Chart geometry. The outer `<svg class="chart">` is sized by CSS (see
// `svg.chart` in `STYLE`): 230 px tall with the padding below, so its content
// box is the plot area. Coordinates inside it are real CSS pixels vertically
// and percentages of the plot width horizontally, and there is no `viewBox`
// on the text layer, so axis text stays at 11 px at every screen width
// (F10). The padding holds the axis labels; the svg paints into it with
// `overflow: visible`.
const H: f64 = 230.0;
const PAD_L: f64 = 52.0;
const PAD_R: f64 = 12.0;
const PAD_T: f64 = 10.0;
const PAD_B: f64 = 26.0;
/// Plot height in CSS pixels, the content box of `svg.chart`.
const PLOT_H: f64 = H - PAD_T - PAD_B;
/// Nominal plot width for the stretched mark layer of `stacked_bars`: the
/// desktop column (1080 px `main`, less page and card padding and the
/// chart's own side padding). Only the bar-width cap depends on it.
const PLOT_W: f64 = 1000.0 - PAD_L - PAD_R;
/// Radius of the visible marker drawn for a point with no neighbor (F1).
const POINT_R: f64 = 3.5;
/// At most this many x labels survive at phone width; the rest carry the
/// `minor` class and are hidden under 640 px.
const MAJOR_X_LABELS: usize = 3;

fn fmt_num(v: f64) -> String {
    if v >= 1_000_000.0 {
        format!("{:.1}M", v / 1_000_000.0)
    } else if v >= 10_000.0 {
        format!("{:.0}k", v / 1_000.0)
    } else if v >= 1_000.0 {
        format!("{:.1}k", v / 1_000.0)
    } else if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// Short display form of an RFC 3339 bucket label: HH:MM for sub-day
/// buckets, MM-DD elsewise.
fn short_bucket(label: &str, bucket_seconds: i64) -> String {
    if bucket_seconds < 86_400 && label.len() >= 16 {
        if bucket_seconds >= 3_600 && label.len() >= 16 {
            label[5..16].replace('T', " ")
        } else {
            label[11..16].to_string()
        }
    } else if label.len() >= 10 {
        label[5..10].to_string()
    } else {
        label.to_string()
    }
}

/// The opening tag of every chart.
fn chart_open() -> String {
    format!(
        r#"<svg class="chart" width="100%" height="{H}" role="img" xmlns="http://www.w3.org/2000/svg">"#
    )
}

/// Hairline grid with four y labels in the left padding, and the baseline.
fn grid_and_y_labels(svg: &mut String, y_max: f64) {
    for g in 1..=4 {
        let v = y_max * g as f64 / 4.0;
        let y = PLOT_H * (1.0 - v / y_max);
        svg.push_str(&format!(
            r#"<line x1="0" y1="{y:.1}" x2="100%" y2="{y:.1}" stroke="var(--grid)" stroke-width="1"/><text x="-6" y="{:.1}" text-anchor="end" font-size="11" fill="var(--muted)">{}</text>"#,
            y + 4.0,
            fmt_num(v)
        ));
    }
    svg.push_str(&format!(
        r#"<line x1="0" y1="{PLOT_H:.1}" x2="100%" y2="{PLOT_H:.1}" stroke="var(--baseline)" stroke-width="1"/>"#
    ));
}

/// About six evenly thinned x labels. At most `MAJOR_X_LABELS` of them stay
/// at phone width; the others are `minor`. `x_pct` places label `i`.
fn x_labels_svg(
    svg: &mut String,
    x_labels: &[String],
    bucket_seconds: i64,
    x_pct: impl Fn(usize) -> f64,
) {
    let n = x_labels.len();
    let step = (n / 6).max(1);
    let shown: Vec<usize> = (0..n).step_by(step).collect();
    let every = shown.len().div_ceil(MAJOR_X_LABELS).max(1);
    for (j, &i) in shown.iter().enumerate() {
        let x = x_pct(i);
        // A label near the right edge ends at its point instead of
        // overflowing the card.
        let anchor = if n > 1 && x > 92.0 { "end" } else { "middle" };
        let class = if j % every == 0 {
            String::new()
        } else {
            r#" class="minor""#.to_string()
        };
        svg.push_str(&format!(
            r#"<text{class} x="{x:.2}%" y="{:.1}" text-anchor="{anchor}" font-size="11" fill="var(--muted)">{}</text>"#,
            PLOT_H + 16.0,
            esc(&short_bucket(&x_labels[i], bucket_seconds))
        ));
    }
}

/// One named series for `line_chart`.
pub struct Series<'a> {
    pub name: &'a str,
    /// CSS color token, e.g. "var(--s1)".
    pub color: &'a str,
    pub points: Vec<Option<f64>>,
}

/// Multi-series line chart over shared x buckets. 2px lines, hairline grid,
/// muted axis ink, legend for >= 2 series, native <title> hover targets.
/// A point with no present neighbor (a single bucket, or a value between
/// two gaps) has no segment to draw, so it gets a filled marker instead.
pub fn line_chart(x_labels: &[String], bucket_seconds: i64, series: &[Series]) -> String {
    let n = x_labels.len();
    if n == 0 || series.iter().all(|s| s.points.iter().all(|p| p.is_none())) {
        return r#"<div class="empty">no data in this window</div>"#.into();
    }
    let y_max = series
        .iter()
        .flat_map(|s| s.points.iter().flatten())
        .fold(0.0_f64, |a, &b| a.max(b))
        .max(1.0)
        * 1.08;
    // Percent of the plot width.
    let px = |i: usize| -> f64 {
        if n <= 1 {
            50.0
        } else {
            100.0 * i as f64 / (n - 1) as f64
        }
    };
    let py = |v: f64| -> f64 { PLOT_H * (1.0 - v / y_max) };

    let mut svg = chart_open();
    grid_and_y_labels(&mut svg, y_max);
    x_labels_svg(&mut svg, x_labels, bucket_seconds, px);
    // The lines live in a nested svg stretched over the plot (a path cannot
    // take percentages); `non-scaling-stroke` keeps them 2 px wide. Its
    // x unit is 1/1000 of the plot width; y is pixels.
    let mut lines = String::new();
    for s in series {
        // One subpath per run of two or more present points. A lone point
        // would be a move with nothing to stroke; it gets a marker below.
        let mut d = String::new();
        let mut run: Vec<(usize, f64)> = Vec::new();
        let mut flush = |run: &mut Vec<(usize, f64)>| {
            if run.len() >= 2 {
                for (k, (i, v)) in run.iter().enumerate() {
                    let cmd = if k == 0 { 'M' } else { 'L' };
                    d.push_str(&format!("{cmd}{:.1} {:.1} ", px(*i) * 10.0, py(*v)));
                }
            }
            run.clear();
        };
        for (i, p) in s.points.iter().enumerate() {
            match p {
                Some(v) => run.push((i, *v)),
                None => flush(&mut run),
            }
        }
        flush(&mut run);
        if !d.is_empty() {
            lines.push_str(&format!(
                r#"<path d="{}" fill="none" stroke="{}" stroke-width="2" stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke"/>"#,
                d.trim_end(),
                s.color
            ));
        }
    }
    if !lines.is_empty() {
        svg.push_str(&format!(
            r#"<svg x="0" y="0" width="100%" height="{PLOT_H:.0}" viewBox="0 0 1000 {PLOT_H:.0}" preserveAspectRatio="none" overflow="visible">{lines}</svg>"#
        ));
    }
    for s in series {
        let present =
            |i: Option<usize>| i.and_then(|i| s.points.get(i)).is_some_and(|p| p.is_some());
        for (i, p) in s.points.iter().enumerate() {
            let Some(v) = p else { continue };
            let (cx, cy) = (px(i), py(*v));
            if !present(i.checked_sub(1)) && !present(Some(i + 1)) {
                svg.push_str(&format!(
                    r#"<circle cx="{cx:.2}%" cy="{cy:.1}" r="{POINT_R}" fill="{}" stroke="var(--surface)" stroke-width="1"/>"#,
                    s.color
                ));
            }
            svg.push_str(&format!(
                r#"<circle cx="{cx:.2}%" cy="{cy:.1}" r="9" fill="transparent"><title>{} — {}: {}</title></circle>"#,
                esc(&x_labels[i]),
                esc(s.name),
                fmt_num(*v)
            ));
        }
    }
    svg.push_str("</svg>");

    let legend = if series.len() >= 2 {
        let items: String = series
            .iter()
            .map(|s| {
                format!(
                    r#"<span><span class="swatch" style="background:{}"></span>{}</span>"#,
                    s.color,
                    esc(s.name)
                )
            })
            .collect();
        format!(r#"<div class="legend">{items}</div>"#)
    } else {
        String::new()
    };
    format!("{legend}{svg}")
}

/// Stacked vertical bars over shared x buckets: 2px surface gaps between
/// segments, per-segment <title> hover, legend, status/series colors by
/// caller. Segment order = series order (bottom-up).
pub fn stacked_bars(x_labels: &[String], bucket_seconds: i64, series: &[Series]) -> String {
    let n = x_labels.len();
    let totals: Vec<f64> = (0..n)
        .map(|i| series.iter().filter_map(|s| s.points[i]).sum())
        .collect();
    let y_max = totals.iter().fold(0.0_f64, |a, &b| a.max(b)).max(1.0) * 1.08;
    if n == 0 || y_max <= 1.081 && totals.iter().all(|t| *t == 0.0) {
        return r#"<div class="empty">no data in this window</div>"#.into();
    }
    // Bars are drawn in a nested svg stretched over the plot, in units of
    // the nominal desktop plot width, so they keep their 48 px cap there
    // and scale with the column elsewhere. Rectangles stretch cleanly.
    let bw = (PLOT_W / n as f64 * 0.72).min(48.0);
    let bx = |i: usize| PLOT_W * (i as f64 + 0.5) / n as f64 - bw / 2.0;
    let scale = |v: f64| PLOT_H * (v / y_max);

    let mut svg = chart_open();
    grid_and_y_labels(&mut svg, y_max);
    x_labels_svg(&mut svg, x_labels, bucket_seconds, |i| {
        100.0 * (i as f64 + 0.5) / n as f64
    });
    svg.push_str(&format!(
        r#"<svg x="0" y="0" width="100%" height="{PLOT_H:.0}" viewBox="0 0 {PLOT_W:.0} {PLOT_H:.0}" preserveAspectRatio="none" overflow="visible">"#
    ));
    for (i, label) in x_labels.iter().enumerate() {
        let mut y_cursor = PLOT_H;
        for s in series {
            let Some(v) = s.points[i] else { continue };
            if v <= 0.0 {
                continue;
            }
            let h = scale(v).max(1.0);
            let y = y_cursor - h;
            svg.push_str(&format!(
                r#"<rect x="{:.1}" y="{y:.1}" width="{bw:.1}" height="{:.1}" fill="{}"><title>{} — {}: {}</title></rect>"#,
                bx(i),
                (h - 2.0).max(1.0), // 2px surface gap to the segment below
                s.color,
                esc(label),
                esc(s.name),
                fmt_num(v)
            ));
            y_cursor = y;
        }
    }
    svg.push_str("</svg></svg>");

    let items: String = series
        .iter()
        .map(|s| {
            format!(
                r#"<span><span class="swatch" style="background:{}"></span>{}</span>"#,
                s.color,
                esc(s.name)
            )
        })
        .collect();
    format!(r#"<div class="legend">{items}</div>{svg}"#)
}

/// Horizontal bar rows with direct labels (the relief rule made visible):
/// label left, thin bar, value right.
pub fn hbar_rows(rows: &[(String, f64, String)]) -> String {
    if rows.is_empty() {
        return r#"<div class="empty">no data in this window</div>"#.into();
    }
    let max = rows.iter().fold(0.0_f64, |a, r| a.max(r.1)).max(1.0);
    let mut out = String::from(r#"<table class="data" role="presentation">"#);
    for (label, value, sub) in rows {
        let pct = (value / max * 100.0).clamp(0.5, 100.0);
        out.push_str(&format!(
            r#"<tr><td style="width:38%;max-width:380px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">{}</td><td><div style="background:var(--s1);height:10px;border-radius:0 4px 4px 0;width:{pct:.1}%"><span style="display:none">{}</span></div></td><td style="width:120px;text-align:right">{} <span style="color:var(--muted)">{}</span></td></tr>"#,
            esc(label),
            fmt_num(*value),
            fmt_num(*value),
            esc(sub)
        ));
    }
    out.push_str("</table>");
    out
}

/// Tables with more columns than this stack at phone width.
pub const STACK_ABOVE_COLUMNS: usize = 4;

/// The table view every chart card carries (accessibility + relief rule),
/// collapsed by default. A table with more than four columns labels each
/// cell with its column name (`data-label`), so it becomes stacked records
/// at phone width.
pub fn data_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let stack = headers.len() > STACK_ABOVE_COLUMNS;
    let mut out = String::from(
        r#"<details class="table"><summary>table view</summary><table class="data"><tr>"#,
    );
    for h in headers {
        out.push_str(&format!("<th>{}</th>", esc(h)));
    }
    out.push_str("</tr>");
    for row in rows {
        out.push_str("<tr>");
        for (i, cell) in row.iter().enumerate() {
            match headers.get(i).filter(|_| stack) {
                Some(h) => out.push_str(&format!(
                    r#"<td data-label="{}">{}</td>"#,
                    esc(h),
                    esc(cell)
                )),
                None => out.push_str(&format!("<td>{}</td>", esc(cell))),
            }
        }
        out.push_str("</tr>");
    }
    out.push_str("</table></details>");
    out
}

/// A stat tile (hero number). `value` is pre-formatted by the caller.
pub fn tile(label: &str, value: &str, sub: &str) -> String {
    format!(
        r#"<div class="tile"><div class="label">{}</div><div class="value">{}</div><div class="sub">{}</div></div>"#,
        esc(label),
        esc(value),
        esc(sub)
    )
}

/// Map a runbook/step state to its status token (reserved colors, always
/// rendered beside the state's text label — never color alone).
pub fn state_color(state: &str) -> &'static str {
    match state {
        "done" => "var(--good)",
        "failed" => "var(--critical)",
        "awaiting_approval" | "pending" => "var(--warning)",
        _ => "var(--s1)", // running / in-flight
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ClearView U9 against the Phase 1 fixture: every `visible` case now
    /// renders its hidden characters as markers, every `unchanged` negative
    /// control keeps its exact v1.4 output, and no output contains a raw
    /// hidden character.
    #[test]
    fn console_fixture_esc_output_matches_u9() {
        const FIXTURE: &str = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/clearview-phase1/v14-console.json"
        ));
        let fixture: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        let cases = fixture["untrusted_text"]["cases"].as_array().unwrap();
        assert!(cases.len() >= 12, "fixture lost cases");
        for c in cases {
            let input = c["input"].as_str().unwrap();
            let got = esc(input);
            assert_eq!(
                got,
                c["expected_v15_esc"].as_str().unwrap(),
                "case {}",
                c["case"]
            );
            match c["v15"].as_str().unwrap() {
                "unchanged" => assert_eq!(got, c["expected_v14_esc"].as_str().unwrap()),
                "visible" => assert_ne!(got, c["expected_v14_esc"].as_str().unwrap()),
                other => panic!("unknown v15 expectation {other}"),
            }
            assert!(!got.chars().any(is_hidden), "case {}: {got:?}", c["case"]);
        }
    }

    #[test]
    fn esc_keeps_layout_whitespace_and_joiners() {
        // Tab, newline and carriage return, plus ZWJ/ZWNJ used by scripts
        // and emoji sequences, pass through unchanged.
        for s in ["a\tb\nc\rd", "\u{200C}\u{200D}"] {
            assert_eq!(esc(s), s);
        }
        // The marker is plain text, so the result is still attribute-safe.
        assert_eq!(esc("\u{202E}\""), "&lt;U+202E&gt;&quot;");
    }

    #[test]
    fn esc_neutralizes_hostile_strings() {
        assert_eq!(
            esc(r#"<script>alert("x")</script>"#),
            "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;"
        );
        assert_eq!(esc("a&b'c"), "a&amp;b&#39;c");
    }

    #[test]
    fn line_chart_escapes_series_names_and_renders_svg() {
        let out = line_chart(
            &["2026-08-17T10:00:00Z".into(), "2026-08-17T10:01:00Z".into()],
            60,
            &[Series {
                name: "<evil>",
                color: "var(--s1)",
                points: vec![Some(1.0), Some(2.0)],
            }],
        );
        assert!(out.contains("<svg"), "{out}");
        assert!(out.contains("&lt;evil&gt;"));
        assert!(!out.contains("<evil>"));
    }

    #[test]
    fn empty_series_says_so_instead_of_rendering_junk() {
        let out = line_chart(&[], 60, &[]);
        assert!(out.contains("no data"));
    }

    #[test]
    fn stacked_bars_gap_and_titles() {
        let out = stacked_bars(
            &["b1".into()],
            3600,
            &[
                Series {
                    name: "input",
                    color: "var(--s1)",
                    points: vec![Some(10.0)],
                },
                Series {
                    name: "output",
                    color: "var(--s2)",
                    points: vec![Some(5.0)],
                },
            ],
        );
        assert!(out.contains("<title>b1 — input: 10</title>"));
        assert!(out.contains("legend"));
    }

    fn labels(n: usize) -> Vec<String> {
        (0..n)
            .map(|i| format!("2026-08-17T{:02}:00:00Z", i % 24))
            .collect()
    }

    /// The visible point markers in a chart: filled circles, not the
    /// transparent hover targets.
    fn markers(svg: &str) -> Vec<&str> {
        svg.match_indices("<circle ")
            .map(|(i, _)| &svg[i..i + svg[i..].find('>').unwrap()])
            .filter(|c| !c.contains(r#"fill="transparent""#))
            .collect()
    }

    /// The `[start, end)` byte ranges of the nested, stretched svgs.
    fn stretched_layers(svg: &str) -> Vec<(usize, usize)> {
        svg.match_indices(r#"<svg x="0""#)
            .map(|(i, _)| (i, i + svg[i..].find("</svg>").unwrap()))
            .collect()
    }

    /// F1: a series with one bucket has no segment to stroke. It must still
    /// draw a filled mark in its series color.
    #[test]
    fn line_chart_marks_a_single_bucket() {
        let out = line_chart(
            &labels(1),
            3600,
            &[Series {
                name: "turns",
                color: "var(--s1)",
                points: vec![Some(4.0)],
            }],
        );
        let m = markers(&out);
        assert_eq!(m.len(), 1, "{out}");
        assert!(m[0].contains(r#"fill="var(--s1)""#), "{}", m[0]);
        assert!(m[0].contains(r#"cx="50.00%""#), "{}", m[0]);
        let r: f64 = m[0]
            .split(r#"r=""#)
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(r >= 3.0, "marker radius {r}");
        // No zero-length path is emitted for it.
        assert!(!out.contains("<path"), "{out}");
    }

    /// F1: a value between two gaps is marked; values joined by a segment
    /// are not, and the segments are still drawn.
    #[test]
    fn line_chart_marks_a_point_between_gaps_only() {
        let out = line_chart(
            &labels(7),
            3600,
            &[
                Series {
                    name: "a",
                    color: "var(--s1)",
                    points: vec![
                        Some(2.0),
                        Some(3.0),
                        None,
                        Some(5.0),
                        None,
                        Some(1.0),
                        Some(1.0),
                    ],
                },
                Series {
                    name: "b",
                    color: "var(--s2)",
                    points: vec![None, None, None, None, None, None, Some(6.0)],
                },
            ],
        );
        let m = markers(&out);
        assert_eq!(m.len(), 2, "{m:?}");
        // Index 3 of 7 buckets is at 50% of the plot; index 6 at 100%.
        assert!(
            m[0].contains(r#"cx="50.00%""#) && m[0].contains("var(--s1)"),
            "{}",
            m[0]
        );
        assert!(
            m[1].contains(r#"cx="100.00%""#) && m[1].contains("var(--s2)"),
            "{}",
            m[1]
        );
        // Series a keeps its two segments, as two subpaths, and the isolated
        // point is not a dangling move in the path.
        let path = &out[out.find("<path").unwrap()..];
        let d = path
            .split(r#"d=""#)
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        assert_eq!(d.matches('M').count(), 2, "{d}");
        assert_eq!(d.matches('L').count(), 2, "{d}");
        assert!(!d.contains("M500.0"), "{d}");
        // Series b has no segment at all, so no path.
        assert_eq!(out.matches("<path").count(), 1, "{out}");
        // Every point keeps its hover target.
        assert_eq!(out.matches(r#"fill="transparent""#).count(), 6);
    }

    /// F10: axis text lives in the unscaled layer, so it renders at a fixed
    /// 11 px however wide the chart is; only marks are stretched.
    #[test]
    fn chart_text_is_never_inside_a_scaled_layer() {
        let points = vec![Some(1.0), Some(5.0), None, Some(2.0)];
        for out in [
            line_chart(
                &labels(4),
                3600,
                &[Series {
                    name: "a",
                    color: "var(--s1)",
                    points: points.clone(),
                }],
            ),
            stacked_bars(
                &labels(4),
                3600,
                &[Series {
                    name: "a",
                    color: "var(--s1)",
                    points,
                }],
            ),
        ] {
            let open = &out[out.find("<svg").unwrap()..];
            let open = &open[..open.find('>').unwrap()];
            assert!(open.contains(r#"class="chart""#), "{open}");
            assert!(!open.contains("viewBox"), "{open}");
            let layers = stretched_layers(&out);
            assert_eq!(layers.len(), 1, "{out}");
            let texts: Vec<usize> = out.match_indices("<text").map(|(i, _)| i).collect();
            assert!(texts.len() >= 5, "{out}");
            for t in texts {
                assert!(
                    layers.iter().all(|(a, b)| t < *a || t > *b),
                    "text at {t} is inside a scaled layer: {out}"
                );
            }
            for (a, b) in layers {
                assert!(!out[a..b].contains("<circle"), "a marker would stretch");
                for path in out[a..b].match_indices("<path").map(|(i, _)| &out[a + i..]) {
                    let tag = &path[..path.find('>').unwrap()];
                    assert!(
                        tag.contains(r#"vector-effect="non-scaling-stroke""#),
                        "{tag}"
                    );
                }
            }
            assert_eq!(
                out.matches(r#"font-size="11""#).count(),
                out.matches("<text").count()
            );
        }
    }

    /// F10: at most three x labels survive at phone width; the others are
    /// `minor`, which the stylesheet hides under 640 px.
    #[test]
    fn intermediate_x_labels_are_minor() {
        let series = |n| {
            [Series {
                name: "a",
                color: "var(--s1)",
                points: vec![Some(1.0); n],
            }]
        };
        for (n, shown) in [(24, 6), (2, 2), (60, 6)] {
            for out in [
                line_chart(&labels(n), 3600, &series(n)),
                stacked_bars(&labels(n), 3600, &series(n)),
            ] {
                let x_labels = out.matches(r#"y="210.0""#).count();
                let minor = out.matches(r#"<text class="minor""#).count();
                assert_eq!(x_labels, shown, "{n} buckets: {out}");
                assert!(x_labels - minor <= MAJOR_X_LABELS, "{n} buckets: {out}");
                assert!(x_labels - minor >= 1);
                if n <= MAJOR_X_LABELS {
                    assert_eq!(minor, 0);
                }
            }
        }
    }

    #[test]
    fn the_stylesheet_has_phone_rules_for_charts_tables_and_forms() {
        let css = STYLE;
        assert_eq!(css.matches('{').count(), css.matches('}').count());
        let phone = &css[css.find("@media (max-width: 640px)").expect("phone rules")..];
        assert!(css.contains("svg.chart {") && css.contains("overflow: visible"));
        assert!(phone.contains("svg.chart .minor { display: none; }"));
        assert!(phone.contains("td[data-label]::before { content: attr(data-label)"));
        assert!(phone.contains("min-height: 44px"));
        // The dark palette is untouched by the new rules.
        let dark = &css[css.find("prefers-color-scheme: dark").unwrap()..];
        assert!(dark.find("--s1:").unwrap() < dark.find("svg.chart").unwrap());
    }

    #[test]
    fn wide_table_views_carry_data_labels_and_narrow_ones_do_not() {
        let wide = data_table(
            &["bucket", "a", "b", "c", "<d>"],
            &[vec![
                "t".into(),
                "1".into(),
                "2".into(),
                "3".into(),
                "4".into(),
            ]],
        );
        assert!(wide.contains(r#"<td data-label="bucket">t</td>"#), "{wide}");
        assert!(
            wide.contains(r#"<td data-label="&lt;d&gt;">4</td>"#),
            "{wide}"
        );
        let narrow = data_table(&["a", "b", "c", "d"], &[vec!["1".into(); 4]]);
        assert!(!narrow.contains("data-label"), "{narrow}");
    }

    #[test]
    fn table_view_is_present_and_escaped() {
        let out = data_table(&["uid"], &[vec!["<u>".into()]]);
        assert!(out.contains("table view"));
        assert!(out.contains("&lt;u&gt;"));
    }
}
