// SPDX-License-Identifier: Apache-2.0

use serde_json::value::RawValue;
use std::fmt;

pub const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalError {
    Invalid,
    DuplicateKey,
    NonFinite,
    Depth,
}
impl fmt::Display for CanonicalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid JSON",
            Self::DuplicateKey => "duplicate JSON property",
            Self::NonFinite => "number outside the finite binary64 range",
            Self::Depth => "JSON depth exceeds 64",
        })
    }
}
impl std::error::Error for CanonicalError {}
impl From<serde_json::Error> for CanonicalError {
    fn from(_: serde_json::Error) -> Self {
        Self::Invalid
    }
}

/// RFC 8785 for Code Mode. Parse structure separately so that object names
/// stay literal, even serde_json's private RawValue and Number markers.
/// Use serde_json for scalar syntax and escapes, and Rust's correctly rounded
/// binary64 conversion for *all* numbers, including integers.
pub fn canonicalize(input: &[u8]) -> Result<Vec<u8>, CanonicalError> {
    let mut parser = Parser(input);
    let mut out = Vec::with_capacity(input.len());
    parser.value(0, &mut out)?;
    parser.space();
    if !parser.0.is_empty() {
        return Err(CanonicalError::Invalid);
    }
    Ok(out)
}

struct Parser<'a>(&'a [u8]);
impl<'a> Parser<'a> {
    fn space(&mut self) {
        while let [b' ' | b'\t' | b'\n' | b'\r', rest @ ..] = self.0 {
            self.0 = rest;
        }
    }

    fn consume(&mut self, byte: u8) -> bool {
        self.space();
        if let Some(rest) = self.0.strip_prefix(&[byte]) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn scalar<T: serde::Deserialize<'a>>(&mut self) -> Result<T, CanonicalError> {
        let mut iter = serde_json::Deserializer::from_slice(self.0).into_iter::<T>();
        let value = iter.next().ok_or(CanonicalError::Invalid)??;
        self.0 = &self.0[iter.byte_offset()..];
        Ok(value)
    }

    fn value(&mut self, depth: usize, out: &mut Vec<u8>) -> Result<(), CanonicalError> {
        self.space();
        let first = self.0.first().ok_or(CanonicalError::Invalid)?;
        if depth >= MAX_DEPTH && matches!(first, b'[' | b'{') {
            return Err(CanonicalError::Depth);
        }
        match first {
            b'{' => self.object(depth, out)?,
            b'[' => {
                self.0 = &self.0[1..];
                out.push(b'[');
                if !self.consume(b']') {
                    loop {
                        self.value(depth + 1, out)?;
                        if self.consume(b']') {
                            break;
                        }
                        if !self.consume(b',') {
                            return Err(CanonicalError::Invalid);
                        }
                        out.push(b',');
                    }
                }
                out.push(b']');
            }
            b'"' => serde_json::to_writer(out, &self.scalar::<String>()?)?,
            _ => {
                let s = self.scalar::<&RawValue>()?.get();
                if matches!(s, "null" | "true" | "false") {
                    out.extend_from_slice(s.as_bytes());
                } else {
                    let n = s.parse::<f64>().map_err(|_| CanonicalError::Invalid)?;
                    if !n.is_finite() {
                        return Err(CanonicalError::NonFinite);
                    }
                    out.extend_from_slice(ryu_js::Buffer::new().format_finite(n).as_bytes());
                }
            }
        }
        Ok(())
    }

    fn object(&mut self, depth: usize, out: &mut Vec<u8>) -> Result<(), CanonicalError> {
        self.0 = &self.0[1..];
        let mut fields = Vec::new();
        if !self.consume(b'}') {
            loop {
                let key = self.scalar::<String>()?;
                if !self.consume(b':') {
                    return Err(CanonicalError::Invalid);
                }
                let mut value = Vec::new();
                self.value(depth + 1, &mut value)?;
                fields.push((key, value));
                if self.consume(b'}') {
                    break;
                }
                if !self.consume(b',') {
                    return Err(CanonicalError::Invalid);
                }
            }
        }
        fields.sort_unstable_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        if fields.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(CanonicalError::DuplicateKey);
        }
        out.push(b'{');
        for (i, (name, value)) in fields.into_iter().enumerate() {
            if i > 0 {
                out.push(b',')
            }
            serde_json::to_writer(&mut *out, &name)?;
            out.push(b':');
            out.extend_from_slice(&value);
        }
        out.push(b'}');
        Ok(())
    }
}
