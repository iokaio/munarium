// SPDX-License-Identifier: Apache-2.0
use super::{array, fields, read, required, Result};
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};

pub(super) fn digest(v: &Value) -> String {
    format!("sha256:{}", crate::sha256_hex(v.to_string().as_bytes()))
}

pub(super) fn seal(mut v: Value) -> Value {
    v["id"] = json!(digest(&v));
    v
}

pub(super) fn verified(path: impl AsRef<Path>, kind: &str) -> Result<Value> {
    let mut record = read(path)?;
    let id = record
        .as_object_mut()
        .and_then(|o| o.remove("id"))
        .ok_or("missing record digest")?;
    if record["kind"] != kind || record["schema_version"] != 1 || id != digest(&record) {
        return Err("record changed or invalid".into());
    }
    record["id"] = id;
    Ok(record)
}

// Publish a complete, synced file without replacing an existing name.
// A failed write cannot masquerade as a saved result after a restart.
pub(super) fn save(path: impl AsRef<Path>, v: &Value) -> Result<()> {
    super::input::check_credential(v)?;
    let path = path.as_ref();
    let tmp = path.with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp).map_err(|_| "cannot create output")?;
    let result = (|| -> std::io::Result<()> {
        serde_json::to_writer(&mut f, v)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        drop(f);
        fs::hard_link(&tmp, path)?;
        Ok(())
    })();
    fs::remove_file(&tmp).map_err(|_| "cannot remove temporary output")?;
    result.map_err(|_| "cannot save output exclusively".to_owned())?;
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::File::open(parent)
            .and_then(|d| d.sync_all())
            .map_err(|_| "cannot sync output directory")?;
    }
    Ok(())
}

fn sheet(result: &Value) -> Result<Value> {
    let mut rows = vec![];
    for row in array(&result["rows"])? {
        let mut sources = row["turn"]["hits"].as_array().cloned().unwrap_or_default();
        for hit in &mut sources {
            if let Some(o) = hit.as_object_mut() {
                o.remove("text");
            }
        }
        rows.push(
            json!({"id":row["id"],"question":row["ask"],"answer":row["turn"]["completion"]["text"],
                         "status":row["status"],"sources":sources,"correct":null,"note":""}),
        );
    }
    Ok(json!({"schema_version":1,"run":result["id"],"name":"","rows":rows}))
}

pub(super) fn expert(path: &str, form: &str, out: Option<&str>) -> Result<Value> {
    let result = verified(path, "result")?;
    let mut template = sheet(&result)?;
    let Some(out) = out else {
        save(form, &template)?;
        return Ok(json!({"run":result["id"],"exported":true}));
    };
    let input = read(form)?;
    fields(&input, &["schema_version", "run", "name", "rows"])?;
    let name = required(&input["name"])?;
    template["name"] = json!(name);
    let mut grades = vec![];
    let mut correct = 0;
    for (i, row) in array(&input["rows"])?.iter().enumerate() {
        if template["rows"].get(i).is_none() || !row["note"].is_string() {
            return Err("invalid grading sheet".into());
        }
        if !row["correct"].is_null() {
            let ok = row["correct"].as_bool().ok_or("expected boolean grade")?;
            if !matches!(
                template["rows"][i]["status"].as_str(),
                Some("completed" | "abstained")
            ) {
                return Err("cannot grade unexecuted work".into());
            }
            correct += usize::from(ok);
            grades.push(json!({"id":row["id"],"correct":ok,"note":row["note"]}));
        }
        template["rows"][i]["correct"] = row["correct"].clone();
        template["rows"][i]["note"] = row["note"].clone();
    }
    if grades.is_empty() || template != input {
        return Err("empty grades or changed run, question, answer or source".into());
    }
    let receipt = seal(
        json!({"schema_version":1,"kind":"grades","run":result["id"],"name":name,
        "identity":"asserted","correct":correct,"graded":grades.len(),"grades":grades}),
    );
    save(out, &receipt)?;
    Ok(receipt)
}
