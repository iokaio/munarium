// SPDX-License-Identifier: Apache-2.0
//! Reads a small `multipart/form-data` body that the console has already
//! collected within its limit. Every refusal is the same `None`: nothing from
//! the body, which can hold answer keys, goes into a message.
use std::collections::BTreeMap;

/// More fields than any form of the console has.
const PARTS: usize = 32;

fn find(text: &[u8], wanted: &[u8]) -> Option<usize> {
    text.windows(wanted.len()).position(|w| w == wanted)
}

/// A parameter of a header value, such as `boundary` or `name`.
fn parameter<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    value.split(';').skip(1).find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        key.eq_ignore_ascii_case(name).then_some(value)
    })
}

/// The fields by name. A name that comes twice refuses the whole form.
pub(super) fn fields<'a>(content_type: &str, body: &'a [u8]) -> Option<BTreeMap<String, &'a [u8]>> {
    let kind = content_type.split(';').next()?.trim();
    if !kind.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    let boundary = parameter(content_type, "boundary")
        .filter(|b| (1..=70).contains(&b.len()) && b.bytes().all(|c| c.is_ascii_graphic()))?;
    let end = format!("\r\n--{boundary}");
    let mut rest = body.strip_prefix(&end.as_bytes()[2..])?;
    let mut fields = BTreeMap::new();
    while !rest.starts_with(b"--") {
        let part = rest.strip_prefix(b"\r\n")?;
        let head = find(part, b"\r\n\r\n")?;
        let headers = std::str::from_utf8(&part[..head]).ok()?;
        let name = headers.split("\r\n").find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case("content-disposition")
                .then(|| parameter(value, "name"))?
        })?;
        let content = &part[head + 4..];
        let length = find(content, end.as_bytes())?;
        if fields.len() == PARTS || fields.insert(name.to_owned(), &content[..length]).is_some() {
            return None;
        }
        rest = &content[length + end.len()..];
    }
    matches!(rest, b"--" | b"--\r\n").then_some(fields)
}

#[cfg(test)]
pub(crate) fn encode(fields: &[(&str, &str)]) -> (String, String) {
    let mut body = String::new();
    for (name, value) in fields {
        let file = if *name == "file" {
            "; filename=\"set.json\"\r\nContent-Type: application/json"
        } else {
            ""
        };
        body.push_str(&format!(
            "--Line7731\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str("--Line7731--\r\n");
    ("multipart/form-data; boundary=Line7731".into(), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_form_gives_its_fields_unchanged() {
        let text = "{\"a\":\"--Line\r\n\r\n\"}";
        let (kind, body) = encode(&[("_csrf", "c"), ("file", text), ("uid", "")]);
        let fields = fields(&kind, body.as_bytes()).unwrap();
        assert_eq!(fields["file"], text.as_bytes());
        assert_eq!(fields["_csrf"], b"c");
        assert_eq!(fields["uid"], b"");
        assert_eq!(fields.len(), 3);
    }

    #[test]
    fn an_incomplete_or_ambiguous_form_is_refused() {
        let (kind, body) = encode(&[("uid", "a"), ("file", "{}")]);
        let longer = format!("{body}more");
        let (_, twice) = encode(&[("uid", "a"), ("uid", "b")]);
        for (kind, body) in [
            ("application/x-www-form-urlencoded", body.as_str()),
            ("multipart/form-data", body.as_str()),
            ("multipart/form-data; boundary=other", body.as_str()),
            (kind.as_str(), &body[..body.len() - 6]),
            (kind.as_str(), &body[2..]),
            (kind.as_str(), twice.as_str()),
            (kind.as_str(), longer.as_str()),
            (kind.as_str(), ""),
            (kind.as_str(), "--Line7731\r\nX: y\r\n\r\nz\r\n--Line7731--"),
        ] {
            assert!(fields(kind, body.as_bytes()).is_none(), "{kind} {body}");
        }
    }
}
