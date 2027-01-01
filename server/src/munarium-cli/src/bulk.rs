// SPDX-License-Identifier: Apache-2.0
//! Resumable manifests. Sorting bounded runs makes the same directory
//! produce the same parts on another machine, independent of read_dir order.
use super::{check, die, media_type_for, pretty, Api};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Seek, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const SINGLE_REQUEST: usize = 100_000;
const RUN: usize = 8192;
const PART: usize = 4096;
// Allow ample room for the part number, separators and JSON envelope.
const PART_BYTES: usize = 7 * 1024 * 1024;

type LocalFile = (String, PathBuf);

/// Document dates by path below `--dir`, from the `--document-dates` file.
/// The server checks that each one is a calendar date.
#[derive(Default)]
pub(super) struct DocumentDates {
    prefix: String,
    dates: std::collections::HashMap<String, String>,
}

impl DocumentDates {
    pub(super) fn read(file: Option<&String>, root: &Path, prefix: &str) -> Self {
        let Some(file) = file else {
            return Self::default();
        };
        let text =
            std::fs::read_to_string(file).unwrap_or_else(|e| die(&format!("read {file}: {e}")));
        Self::parse(&text, root, prefix).unwrap_or_else(|e| die(&format!("{file}: {e}")))
    }

    fn parse(text: &str, root: &Path, prefix: &str) -> Result<Self, String> {
        let dates: std::collections::HashMap<String, String> = serde_json::from_str(text)
            .map_err(|e| format!("expected an object of \"path\": \"YYYY-MM-DD\": {e}"))?;
        // A date for a path that is not uploaded is most likely a wrong path.
        // Its document would silently stay without a date.
        if let Some(path) = dates.keys().filter(|p| !root.join(p).is_file()).min() {
            return Err(format!("'{path}' is not a file below {}", root.display()));
        }
        if let Some(path) = dates.keys().filter(|p| p.contains('\\')).min() {
            return Err(format!("write '{path}' with forward slashes"));
        }
        Ok(Self {
            prefix: prefix.to_owned(),
            dates,
        })
    }

    /// State the date in a manifest entry or chunk file, if there is one.
    pub(super) fn state(&self, mut file: Value) -> Value {
        let date = file["filename"]
            .as_str()
            .and_then(|name| name.strip_prefix(&self.prefix))
            .and_then(|path| self.dates.get(path));
        if let Some(date) = date {
            file["document_date"] = json!(date);
        }
        file
    }
}

fn walk(root: &Path, mut visit: impl FnMut(PathBuf)) {
    let read = |p: &Path| {
        std::fs::read_dir(p).unwrap_or_else(|e| die(&format!("read_dir {}: {e}", p.display())))
    };
    let mut stack = vec![read(root)];
    while let Some(dir) = stack.last_mut() {
        let Some(entry) = dir.next() else {
            stack.pop();
            continue;
        };
        let path = entry.unwrap_or_else(|e| die(&e.to_string())).path();
        if path.is_dir() {
            stack.push(read(&path));
        } else if path.is_file() {
            visit(path);
        }
    }
}

pub(super) fn needs_parts(root: &Path, resume: Option<&String>) -> bool {
    if let Some(id) = resume {
        return id.starts_with("blkp-");
    }
    let mut count = 0;
    walk(root, |_| count += 1);
    count > SINGLE_REQUEST
}

struct Sorted {
    total: usize,
    runs: Vec<BufReader<File>>,
    heads: BinaryHeap<Reverse<(LocalFile, usize)>>,
}

fn io<T>(result: std::io::Result<T>) -> T {
    result.unwrap_or_else(|e| die(&format!("sorting bulk paths: {e}")))
}

impl Sorted {
    fn new(root: &Path, prefix: &str) -> Self {
        let mut list = Self {
            total: 0,
            runs: Vec::new(),
            heads: BinaryHeap::new(),
        };
        let mut batch = Vec::with_capacity(RUN);
        walk(root, |path| {
            let rel = path
                .strip_prefix(root)
                .unwrap_or_else(|e| die(&e.to_string()))
                .to_str()
                .unwrap_or_else(|| die("bulk paths must be valid UTF-8"))
                .replace('\\', "/");
            batch.push((format!("{prefix}{rel}"), path));
            list.total += 1;
            if list.total > 1_000_000 {
                die("multipart bulk uploads support at most 1000000 files");
            }
            if batch.len() == RUN {
                list.spill(&mut batch);
            }
        });
        if !batch.is_empty() {
            list.spill(&mut batch);
        }
        list.rewind();
        list
    }

    fn spill(&mut self, batch: &mut Vec<LocalFile>) {
        batch.sort_unstable();
        let mut file = io(tempfile::tempfile());
        {
            let mut out = BufWriter::new(&mut file);
            for entry in batch.drain(..) {
                serde_json::to_writer(&mut out, &entry).unwrap_or_else(|e| die(&e.to_string()));
                io(out.write_all(b"\n"));
            }
            io(out.flush());
        }
        self.runs.push(BufReader::new(file));
    }

    fn advance(&mut self, i: usize) {
        let mut line = String::new();
        if io(self.runs[i].read_line(&mut line)) != 0 {
            let entry = serde_json::from_str(&line).unwrap_or_else(|e| die(&e.to_string()));
            self.heads.push(Reverse((entry, i)));
        }
    }

    fn rewind(&mut self) {
        self.heads.clear();
        for i in 0..self.runs.len() {
            io(self.runs[i].rewind());
            self.advance(i);
        }
    }
}

impl Iterator for Sorted {
    type Item = LocalFile;
    fn next(&mut self) -> Option<Self::Item> {
        let Reverse((entry, i)) = self.heads.pop()?;
        self.advance(i);
        Some(entry)
    }
}

fn entry((name, path): LocalFile) -> Value {
    let mut file = File::open(&path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let mut hash = Sha256::new();
    let size = std::io::copy(&mut file, &mut hash)
        .unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    json!({"filename":name,"sha256":hex::encode(hash.finalize()),"bytes_len":size,"media_type":media_type_for(&name)})
}

fn send(request: reqwest::blocking::RequestBuilder) -> Value {
    check(request.send().unwrap_or_else(|e| die(&e.to_string())))
}

fn differ(part: usize) -> ! {
    die(&format!("manifest part {part} differs from the accepted list. Start a new session with the current directory and prefix"))
}

fn submit(id: &str, part: usize, files: &[Value], replay: bool) {
    let response = Api::bulk_parts(id)
        .request()
        .json(&json!({"part":part,"files":files}))
        .send()
        .unwrap_or_else(|e| die(&format!("part {part}: {e}")));
    if replay && response.status() == reqwest::StatusCode::BAD_REQUEST {
        let reason = response.json::<Value>().unwrap_or_default();
        if reason["detail"]
            .as_str()
            .is_some_and(|s| s.contains(&format!("part {part} differs")))
        {
            differ(part);
        }
        die(&format!("part {part}: {reason}"));
    }
    check(response);
}

fn declare(id: &str, paths: &mut Sorted, dates: &DocumentDates, mut progress: Value) {
    let mut part = 1;
    let mut accepted = 0;
    loop {
        let sizes = progress["part_sizes"]
            .as_array()
            .unwrap_or_else(|| die("missing manifest part sizes"));
        for size in sizes {
            let n = size
                .as_u64()
                .filter(|&v| v > 0 && v <= SINGLE_REQUEST as u64)
                .unwrap_or_else(|| die("invalid manifest part size")) as usize;
            let mut entries = Vec::new();
            // One comma per entry below includes a final comma that the
            // actual array omits. Count the envelope exactly on replay.
            let mut bytes = json!({"part":part,"files":[]}).to_string().len() - 1;
            for _ in 0..n {
                let file = dates.state(entry(paths.next().unwrap_or_else(|| differ(part))));
                bytes += file.to_string().len() + 1;
                if bytes > 8 * 1024 * 1024 {
                    differ(part);
                }
                entries.push(file);
            }
            submit(id, part, &entries, true);
            accepted += n;
            part += 1;
        }
        let Some(after) = progress["next_parts_after"].as_u64() else {
            break;
        };
        if sizes.is_empty() || after != part as u64 - 1 {
            die("invalid receipt cursor");
        }
        progress = send(
            Api::bulk_status(id)
                .request()
                .query(&[("parts_after", after)]),
        );
    }
    if progress["next_part"] != part || progress["received"] != accepted {
        die("session changed while resuming. Retry --resume");
    }
    if progress["total"] != paths.total {
        die("directory count differs from the declared total. Start a new session");
    }
    send_parts(
        part,
        paths.map(|file| dates.state(entry(file))),
        |number, files| submit(id, number, files, false),
    );
    send(Api::bulk_seal(id).request());
}

fn send_parts(
    mut part: usize,
    files: impl Iterator<Item = Value>,
    mut post: impl FnMut(usize, &[Value]),
) {
    let mut entries = Vec::new();
    let mut bytes = 0;
    for file in files {
        let size = file.to_string().len() + 1;
        if !entries.is_empty() && (entries.len() == PART || bytes + size > PART_BYTES) {
            post(part, &entries);
            entries.clear();
            bytes = 0;
            part += 1;
        }
        entries.push(file);
        bytes += size;
    }
    if !entries.is_empty() {
        post(part, &entries);
    }
}

fn pages(id: &str, mut consume: impl FnMut(&str)) {
    let mut after: Option<String> = None;
    loop {
        let mut req = Api::bulk_needed(id).request();
        if let Some(cursor) = &after {
            req = req.query(&[("after", cursor)]);
        }
        let page = send(req);
        let names = page["needed"]
            .as_array()
            .unwrap_or_else(|| die("missing needed page"));
        for name in names {
            let name = name.as_str().unwrap_or_else(|| die("invalid filename"));
            if after.as_deref().is_some_and(|last| name <= last) {
                die("needed page is out of order");
            }
            consume(name);
            after = Some(name.to_owned());
        }
        let Some(next) = page["next_after"].as_str() else {
            break;
        };
        if names.is_empty() || Some(next) != after.as_deref() {
            die("invalid needed cursor");
        }
    }
}

pub(super) fn status(id: &str) {
    let mut progress = send(Api::bulk_status(id).request());
    if !matches!(progress["status"].as_str(), Some("open" | "completed")) {
        println!("{}", pretty(&progress));
        return;
    }
    // Emit a single JSON object incrementally, as for legacy --needed.
    let fields = progress
        .as_object_mut()
        .unwrap_or_else(|| die("invalid session status"));
    fields.remove("needed");
    print!("{{");
    for (key, value) in fields {
        print!("{}:{value},", json!(key));
    }
    print!("\"needed\":[");
    let mut sep = "";
    pages(id, |name| {
        print!("{sep}{}", json!(name));
        sep = ",";
    });
    println!("]}}");
}

pub(super) fn upload(
    root: &Path,
    prefix: &str,
    resume: Option<&String>,
    label: Option<&String>,
    dates: &DocumentDates,
    (chunk_files, chunk_bytes): (usize, u64),
) {
    use base64::Engine as _;
    let mut paths = Sorted::new(root, prefix);
    let id = if let Some(id) = resume {
        id.to_owned()
    } else {
        let body = send(
            Api::bulk_manifest()
                .request()
                .json(&json!({"total":paths.total,"label":label})),
        );
        body["bulk_id"]
            .as_str()
            .unwrap_or_else(|| die("missing bulk_id"))
            .to_owned()
    };
    eprintln!(
        "session {id}: {} local files. To continue, use --resume {id}",
        paths.total
    );
    let progress = send(Api::bulk_status(&id).request());
    let status = match progress["status"].as_str() {
        Some("collecting") => {
            declare(&id, &mut paths, dates, progress);
            paths.rewind();
            send(Api::bulk_status(&id).request())
        }
        Some("open") => progress,
        _ => die(&format!("session {id} is {}", progress["status"])),
    };
    let total =
        (status["pending"].as_u64().unwrap_or(0) + status["failed"].as_u64().unwrap_or(0)) as usize;
    let mut local = paths.peekable();
    let mut sent = 0;
    let mut chunk = Vec::new();
    let mut size = 0u64;
    // Both streams are sorted by UTF-8 bytes. A server filename can only
    // select a local path that was actually found under the supplied root.
    pages(&id, |name| {
        while local.peek().is_some_and(|(key, _)| key.as_str() < name) {
            local.next();
        }
        if !local.peek().is_some_and(|(key, _)| key == name) {
            die(&format!(
                "server needs '{name}' but it is not under --dir with this prefix"
            ));
        }
        let (_, path) = local.next().unwrap_or_else(|| die("missing local path"));
        let len = path
            .metadata()
            .unwrap_or_else(|e| die(&e.to_string()))
            .len();
        if chunk.len() >= chunk_files
            || (!chunk.is_empty() && size.saturating_add(len) > chunk_bytes)
        {
            flush(&id, &mut chunk, &mut sent, total);
            size = 0;
        }
        let bytes =
            std::fs::read(&path).unwrap_or_else(|e| die(&format!("read {}: {e}", path.display())));
        chunk.push(
            dates.state(json!({"filename":name,"media_type":media_type_for(name),
            "content_base64":base64::engine::general_purpose::STANDARD.encode(&bytes)})),
        );
        size += len;
    });
    flush(&id, &mut chunk, &mut sent, total);
    let body = send(Api::bulk_complete(&id).request());
    println!("{}", pretty(&body));
    if body["status"] != "completed" {
        die(&format!(
            "session {id} incomplete. Retry with --resume {id}"
        ));
    }
}

pub(super) fn flush(bulk_id: &str, chunk: &mut Vec<Value>, sent: &mut usize, total_needed: usize) {
    if chunk.is_empty() {
        return;
    }
    let files: Vec<serde_json::Value> = std::mem::take(chunk);
    let n = files.len();
    let mut attempt = 0;
    loop {
        attempt += 1;
        let resp = Api::bulk_chunk(bulk_id)
            .request()
            .json(&serde_json::json!({ "files": files }))
            .send();
        match resp {
            Ok(r) if r.status().is_success() => {
                let body: serde_json::Value = r.json().unwrap_or_default();
                *sent += n;
                eprintln!(
                    "chunk ok ({n} files; {sent}/{total_needed}): stored {} skipped {} pending {} failed {}",
                    body["stored"], body["skipped_existing"], body["pending"], body["failed"]
                );
                let removed = body["results"].as_array().map_or(0, |results| {
                    results
                        .iter()
                        .filter(|r| r["document_date_removed"] == true)
                        .count()
                });
                if removed > 0 {
                    eprintln!("  {removed} files had a document date and were sent without one. Their dates are removed. State dates with --document-dates.");
                }
                let errs: Vec<&serde_json::Value> = body["results"]
                    .as_array()
                    .map(|a| a.iter().filter(|x| !x["error"].is_null()).collect())
                    .unwrap_or_default();
                for e in errs.iter().take(5) {
                    eprintln!("  FAILED {}: {}", e["filename"], e["error"]);
                }
                if errs.len() > 5 {
                    eprintln!("  ... {} more per-file failures", errs.len() - 5);
                }
                break;
            }
            Ok(r) if attempt < 4 && r.status().is_server_error() => {
                eprintln!("chunk attempt {attempt} got {}; retrying...", r.status());
                std::thread::sleep(Duration::from_secs(5 * attempt));
            }
            Ok(r) => {
                let body: serde_json::Value = r.json().unwrap_or_default();
                die(&format!("chunk failed: {body}"));
            }
            Err(e) if attempt < 4 => {
                eprintln!("chunk attempt {attempt} error {e}; retrying...");
                std::thread::sleep(Duration::from_secs(5 * attempt));
            }
            Err(e) => die(&format!("chunk failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_dates_follow_the_path_below_the_directory() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("law")).unwrap();
        std::fs::write(root.path().join("law/a.txt"), "a").unwrap();
        let parse = |text: &str| DocumentDates::parse(text, root.path(), "corpus/");
        let dates = parse(r#"{"law/a.txt":"2026-03-04"}"#).unwrap();
        assert_eq!(
            dates.state(json!({"filename":"corpus/law/a.txt"}))["document_date"],
            "2026-03-04"
        );
        for other in ["corpus/law/b.txt", "law/a.txt"] {
            let file = json!({"filename":other});
            assert_eq!(dates.state(file.clone()), file);
        }
        // A date that no uploaded file would carry is an error, never ignored.
        for wrong in [r#"{"law/b.txt":"2026-03-04"}"#, r#"["law/a.txt"]"#] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn escaped_paths_split_on_json_bytes_before_the_entry_limit() {
        let files = (0..PART).map(|i| {
            json!({
                "filename":format!("{i}/{}", "\t".repeat(1010)), "sha256":"a".repeat(64),
                "media_type":"text/plain","bytes_len":1
            })
        });
        let mut received = 0;
        let mut next = 8;
        send_parts(next, files, |part, batch| {
            assert_eq!(part, next);
            assert!(!batch.is_empty());
            assert!(json!({"part":part,"files":batch}).to_string().len() < 8 * 1024 * 1024);
            received += batch.len();
            next += 1;
        });
        assert_eq!(received, PART);
        assert!(next > 9);
    }

    #[test]
    fn merge_runs_in_utf8_order_and_rewind() {
        let mut sorted = Sorted {
            total: 4,
            runs: Vec::new(),
            heads: BinaryHeap::new(),
        };
        for names in [["z", "a"], ["é", "c"]] {
            sorted.spill(
                &mut names
                    .into_iter()
                    .map(|s| (s.into(), PathBuf::from(s)))
                    .collect(),
            );
        }
        for _ in 0..2 {
            sorted.rewind();
            assert_eq!(
                sorted.by_ref().map(|(s, _)| s).collect::<Vec<_>>(),
                ["a", "c", "z", "é"]
            );
        }
    }
}
