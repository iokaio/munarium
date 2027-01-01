// SPDX-License-Identifier: Apache-2.0
//! Tables with many columns. Cells are read when a program asks for them, so
//! work and memory must follow the cells in use, and every way to read a cell
//! must give the value that is in the table.
use engine::{Column, Input, Profile};
use serde_json::{json, Value};
use std::fmt::Write;

const GROUP: &str = r#"rows => {
    const sums = [0,0];
    for (const r of rows) sums[+r.region] += +r.amount;
    return sums;
}"#;
const ANALYSIS: &str = r#"rows => {
    const groups = [0,0], ids = new Set(), amounts = [];
    for (const r of rows) {
        if (r.active !== "1") continue;
        groups[+r.region]++;
        ids.add(r.id);
        amounts.push(+r.amount);
    }
    amounts.sort((a,b) => a-b);
    return [groups,ids.size,amounts[Math.floor(amounts.length/2)]];
}"#;
// Keep every record, then read three cells of each from the last one back.
const KEEP: &str = r#"rows => {
    const kept = rows.filter(r => r.active !== null);
    let sum = 0;
    for (const r of kept) sum += +r.amount;
    for (let i = kept.length; i--;) sum += +kept[i].region + +kept[i].id;
    return [kept.length,sum];
}"#;
// The same after one record of which the program reads every cell.
const KEEP_AFTER: &str = r#"rows => {
    const names = Object.keys(rows.at(0)), first = rows.at(0);
    let sum = 0;
    for (const c of names) sum += first[c] === undefined;
    const kept = rows.filter(r => r.active !== null);
    for (const r of kept) sum += +r.amount + +r.region + +r.id;
    return [kept.length,sum];
}"#;
const SORT: &str = r#"rows => {
    const v = rows.map(r => +r.amount);
    v.sort((a,b) => a-b);
    return [v.length,v[0],v[v.length-1]];
}"#;
const NAMES: &str = r#"rows => {
    const names = Object.keys(rows.at(0));
    let n = 0;
    for (const r of rows) for (const c of names) if (r[c] === null) n++;
    return [n,names.length];
}"#;
const VALUES: &str = r#"rows => {
    let n = 0;
    for (const r of rows) for (const v of Object.values(r)) if (v !== null) n++;
    return n;
}"#;
const COUNT: &str = r#"rows => {
    let n = 0;
    for (const r of rows) n += Object.values(r).length;
    return n;
}"#;
// An index on the names costs more for each cell than a loop over them.
const INDEX: &str = r#"rows => {
    const names = Object.keys(rows.at(0));
    let n = 0;
    for (const r of rows) for (let i = 0; i < names.length; i++) if (r[names[i]] === null) n++;
    return [n,names.length];
}"#;
// Programs often ask for the names again in every row.
const EACH: &str = r#"(rows) => {
  const names = new Set();
  let n = 0;
  for (const r of rows) {
    n++;
    for (const k of Object.keys(r)) names.add(k);
  }
  return { rows: n, columns: [...names] };
}"#;
const KEYS: &str = r#"rows => {
    let n = 0;
    for (const r of rows) n += Object.keys(r).length;
    return n;
}"#;
const PRESENT: &str = r#"rows => {
    let n = 0;
    for (const r of rows) if ("c9" in r && !("missing" in r)) n++;
    return n;
}"#;
const RULES: &str = r#"rows => {
    const r = rows.at(0), s = rows.at(0), own = Object.getOwnPropertyDescriptor(r, 'a');
    const fails = f => { try { f(); return false } catch (e) { return e instanceof TypeError } };
    const { a, ...rest } = r, child = Object.create(r);
    return [
        Object.keys(r).join() === '2,10,b,a,__proto__,constructor,' && 'b' in r && !('c' in r),
        own.value === 'x' && own.enumerable && !own.writable && !own.configurable,
        Object.isFrozen(r) && Object.getPrototypeOf(r) === null && r.toString === undefined,
        fails(() => { r.a = 'y' }) && fails(() => { r.c = 'y' }) && fails(() => { delete r.a }),
        fails(() => { child.a = 'y' }) && child.a === 'x' && !Object.hasOwn(child, 'a'),
        fails(() => Object.defineProperty(r, 'a', { value: 'y' })) && r.a === 'x' && r.b === null,
        Object.defineProperty(r, 'a', { value: 'x' }) === r && JSON.stringify(r) === JSON.stringify(s),
        a === 'x' && !('a' in rest) && rest.b === null && rest[''] === 'say "é"',
        r !== s && r.__proto__ === '' && s['10'] === '1' && s[10] === '1',
    ].every(v => v);
}"#;
// Each way to read all cells of a row gives them in the order of the names.
const AGREE: &str = r#"rows => {
    const names = NAMES, n = names.length;
    let seed = 7;
    const next = k => (seed = Math.imul(seed, 1664525) + 1013904223 >>> 0) % k;
    const pick = pairs => { const m = new Map(pairs); return names.map(k => m.get(k)) };
    const ways = [
        r => names.map(k => r[k]),
        r => { const a = []; for (let i = n; i--;) a[i] = r[names[i]]; return a },
        r => { for (let i = 0; i < 9; i++) r[names[next(n)]]; return names.map(k => r[k]) },
        r => { const v = Object.values(r); return pick(Object.keys(r).map((k, i) => [k, v[i]])) },
        r => pick(Object.entries(r)),
        r => pick(Object.entries({...r})),
        r => { const a = []; for (const k in r) a.push([k, r[k]]); return pick(a) },
        r => pick(Object.entries(JSON.parse(JSON.stringify(r)))),
        r => { r[names[n - 1]]; rows.at(next(rows.length))[names[next(n)]]; return pick(Object.entries(r)) }
    ];
    const digest = (list, way) => {
        let h = 2166136261;
        const add = c => { h = Math.imul(h ^ c, 16777619) >>> 0 };
        for (const r of list) for (const v of way(r)) {
            add(v === null ? 1 : 2);
            if (v !== null) for (let i = 0; i < v.length; i++) add(v.charCodeAt(i));
        }
        return h;
    };
    const kept = [...rows];
    for (let i = 0; i < 200; i++) kept[next(kept.length)][names[next(n)]];
    const found = new Set();
    for (const way of ways) for (const list of [rows, kept, [...rows]]) found.add(digest(list, way));
    return [...found];
}"#;

const WIDTHS: [usize; 11] = [10, 40, 100, 132, 200, 300, 500, 1000, 2000, 5000, 65536];

pub fn extend(cases: &mut Vec<Value>) {
    let mut add = |name: String, program: &str| {
        cases.push(json!({"name":name, "program":program, "table":"", "columns":[]}));
    };
    // The analysis reads every column of a table with four. "full analysis" in
    // limits.rs is that case.
    add("columns group first 4".into(), GROUP);
    for width in WIDTHS {
        for place in ["first", "middle", "last"] {
            add(format!("columns group {place} {width}"), GROUP);
            add(format!("columns analysis {place} {width}"), ANALYSIS);
        }
    }
    for place in ["first", "last"] {
        add(format!("columns keep {place} 300"), KEEP);
        add(format!("columns keep-after {place} 300"), KEEP_AFTER);
        add(format!("columns sort {place} 300"), SORT);
    }
    for (cell, width) in [
        ("v", 168),
        ("v", 5000),
        ("vw", 84),
        ("vwx", 84),
        ("\"v\"", 84),
    ]
    .into_iter()
    .chain([
        ("é", 84),
        ("éa", 84),
        ("日", 84),
        ("😀", 84),
        ("\"\"\"\"", 84),
    ]) {
        add(format!("columns names {cell} {width}"), NAMES);
        add(format!("columns values {cell} {width}"), VALUES);
    }
    add("columns count empty 335".into(), COUNT);
    add("columns each \"abcdefghi\" 10".into(), EACH);
    for (cell, width) in [("\"abcdefghi\"", 10), ("empty", 300)] {
        add(format!("columns keys {cell} {width}"), KEYS);
        add(format!("columns present {cell} {width}"), PRESENT);
    }
    // More cells than the budget allows for these ways to read all of them.
    add("columns index v 168".into(), INDEX);
    add("columns names empty 335".into(), NAMES);
    add("columns rules small 7".into(), RULES);
    for (i, width) in [1, 2, 5, 31, 32, 33, 64, 65, 100, 300]
        .into_iter()
        .enumerate()
    {
        add(format!("columns agree {i} {width}"), AGREE);
    }
    for (task, program) in [
        ("cells", "for (const c in r) r[c]; kept.push(r)"),
        ("texts", "kept.push(Object.values(r))"),
        ("names", "kept.push(Object.keys(r))"),
        (
            "plain",
            "kept.push(Object.defineProperty(r, 'id', {writable: false}))",
        ),
    ] {
        let program = format!("rows => {{ const kept = []; for (const r of rows) {{ {program} }} return kept.length }}");
        add(format!("columns {task} memory 300"), &program);
    }
}

/// The least part of the budget that a program must leave, as a factor of
/// the work in percent.
pub fn reserve(name: &str) -> u64 {
    match name.split(' ').nth(1) {
        Some("group" | "analysis" | "keep" | "keep-after" | "sort" | "present") => 300,
        Some("keys") => 250,
        Some("each") => 150,
        _ => 100,
    }
}

pub fn setup(name: &str, profile: &Profile, input: &mut Input) -> Value {
    let mut parts = name.split(' ').skip(1);
    let task = parts.next().unwrap();
    let place = parts.next().unwrap();
    let width: usize = parts.next().unwrap().parse().unwrap();
    match task {
        "agree" => return agree(place.parse().unwrap(), width, input),
        "rules" => {
            let names = ["b", "a", "10", "__proto__", "constructor", "2", ""];
            set_columns(names.map(String::from).to_vec(), input);
            input.table =
                b"b,a,10,__proto__,constructor,2,\"\"\n,x,1,\"\",,2,\"say \"\"\xc3\xa9\"\"\"\n"
                    .to_vec();
            input.expected_rows = Some(1);
            return json!({"ok":"true"});
        }
        _ => {}
    }
    let mut names: Vec<_> = (0..width).map(|i| format!("c{i}")).collect();
    let max = profile.table_bytes as usize;
    let mut data = Vec::with_capacity(max);
    if !matches!(
        task,
        "group" | "analysis" | "keep" | "keep-after" | "sort" | "cells" | "plain"
    ) {
        let cell = match (task, place) {
            (_, "empty") | ("names", "memory") => "",
            (_, "memory") => "abcdef",
            _ => place,
        };
        data.extend(names.join(",").bytes());
        data.push(b'\n');
        let columns = json!(names);
        let mut row = [cell, ","].concat().repeat(width).into_bytes();
        *row.last_mut().unwrap() = b'\n';
        let n = ((max - data.len()) / row.len()).min(profile.rows as usize);
        // A second copy would not fit beside the memory of a large program.
        for _ in 0..n {
            data.extend_from_slice(&row);
        }
        set_columns(names, input);
        input.table = data;
        input.expected_rows = Some(n as u64);
        return match (task, place) {
            (_, "memory") => json!({"kind":"ProgramLimit","limit":"memory"}),
            ("index", _) | ("names", "empty") => json!({"kind":"ProgramLimit","limit":"work"}),
            ("names", _) => json!({"ok":format!("[0,{width}]")}),
            ("each", _) => json!({"ok":format!("{{\"columns\":{columns},\"rows\":{n}}}")}),
            ("present", _) => json!({"ok":n.to_string()}),
            _ => json!({"ok":(n * width).to_string()}),
        };
    }
    let start = match place {
        "middle" => (width - 4) / 2,
        "last" => width - 4,
        _ => 0,
    };
    for (i, key) in ["region", "active", "amount", "id"].into_iter().enumerate() {
        names[start + i] = key.to_owned();
    }
    data.extend(names.join(",").bytes());
    data.push(b'\n');
    set_columns(names, input);
    let size = width + 4;
    let n = ((max - data.len()) / size).min(profile.rows as usize);
    let (mut sums, mut groups, mut distinct) = ([0; 2], [0; 2], [false; 10]);
    let (mut values, mut others) = (Vec::new(), 0);
    for i in 0..n {
        let (region, active, amount, id) = (i / 2 % 2, i % 2, i % 10, i / 7 % 10);
        sums[region] += amount;
        others += region + id;
        if active == 1 {
            groups[region] += 1;
            distinct[id] = true;
            values.push(amount);
        }
        data.resize(data.len() + start, b',');
        for field in [region, active, amount, id] {
            data.extend([b'0' + field as u8, b',']);
        }
        data.resize(data.len() + width - start - 4, b',');
        *data.last_mut().unwrap() = b'\n';
    }
    // Fill the table to its limit in a cell of the last record that the
    // program does not read.
    let at = data.len() - size
        + if width == 4 {
            6
        } else if start == 0 {
            8
        } else {
            0
        };
    data.splice(at..at, std::iter::repeat_n(b'0', max - data.len()));
    input.table = data;
    input.expected_rows = Some(n as u64);
    values.sort_unstable();
    let ids = distinct.into_iter().filter(|&v| v).count();
    let sum = sums[0] + sums[1] + others;
    let expected = match task {
        "group" => json!(sums),
        "analysis" => json!([groups, ids, values[values.len() / 2]]),
        "sort" => json!([n, 0, 9]),
        "keep" | "keep-after" => json!([n, sum]),
        _ => return json!({"kind":"ProgramLimit","limit":"memory"}),
    };
    json!({"ok":expected.to_string()})
}

fn set_columns(names: Vec<String>, input: &mut Input) {
    input.columns = names
        .into_iter()
        .map(|name| Column {
            name,
            nullable: true,
        })
        .collect();
}

/// A repeatable table with every kind of cell and some unusual names.
fn agree(seed: u32, width: usize, input: &mut Input) -> Value {
    const TEXT: [&str; 20] = [
        "",
        "x",
        "-1",
        "abc",
        "a,b",
        "\"",
        "say \"x\"",
        "two\nlines",
        "\r\n",
        "é",
        "éa",
        "日本",
        "e\u{301}",
        "😀",
        "12345678",
        "ÿÿÿÿ",
        "123456789",
        "a longer text than eight bytes",
        "null",
        ",,,,,,,,,",
    ];
    const ODD: [&str; 8] = [
        "10",
        "2",
        "__proto__",
        "constructor",
        "",
        "a\"b",
        "日",
        "length",
    ];
    let mut state = seed.wrapping_mul(2654435761) + 1;
    let mut next = |n: usize| {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        ((u64::from(state) * n as u64) >> 32) as usize
    };
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let names: Vec<_> = (0..width)
        .map(|i| match ODD.get((i + seed as usize) % 16) {
            Some(name) if i < 16 => (*name).to_owned(),
            _ => format!("c{i}"),
        })
        .collect();
    let mut table = names.iter().map(|s| quote(s)).collect::<Vec<_>>().join(",") + "\n";
    let mut digest = 2166136261u32;
    let records = (1200 / width).clamp(4, 25);
    for _ in 0..records {
        for i in 0..width {
            if i > 0 {
                table.push(',');
            }
            // A single empty cell would be an empty record.
            if next(3) == 0 && width > 1 {
                digest = (digest ^ 1).wrapping_mul(16777619);
                continue;
            }
            let text = TEXT[next(TEXT.len())];
            let plain = !text.is_empty() && !text.contains(['"', ',', '\r', '\n']) && next(4) > 0;
            write!(table, "{}", if plain { text.into() } else { quote(text) }).unwrap();
            for unit in [2].into_iter().chain(text.encode_utf16()) {
                digest = (digest ^ u32::from(unit)).wrapping_mul(16777619);
            }
        }
        table.push_str(if next(2) == 0 { "\n" } else { "\r\n" });
    }
    input.program = input.program.replace("NAMES", &json!(names).to_string());
    set_columns(names, input);
    input.table = table.into_bytes();
    input.expected_rows = Some(records as u64);
    json!({"ok":format!("[{digest}]")})
}
