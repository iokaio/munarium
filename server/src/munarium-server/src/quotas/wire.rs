// SPDX-License-Identifier: Apache-2.0
//! Count content as the checked gRPC frames arrive. The parser retains only
//! lengths and the current varint. Prost remains responsible for decoding.
use super::bytes::{received, Upload};
use crate::state::AppState;
use http_body_util::{BodyStream, StreamBody};
use std::sync::Arc;
use tokio_stream::StreamExt;
use tonic::{body::BoxBody, Status};

#[derive(Clone, Copy)]
pub(crate) enum Payload {
    Bridge,
    Files,
    Source,
}

pub(crate) async fn wrap(
    state: &Arc<AppState>,
    req: axum::http::Request<BoxBody>,
    mode: Payload,
) -> Result<(axum::http::Request<BoxBody>, Upload), Status> {
    let upload = match Upload::open(state, req.headers(), None).await {
        Ok(upload) => upload,
        Err(e) => return Err(e.status().await),
    };
    let mut scanner = Scanner::default();
    let req = req.map(|body| {
        let stream = BodyStream::new(body).then(move |frame| {
            let checked = frame.and_then(|frame| {
                if let Some(data) = frame.data_ref() {
                    scanner.advance(data, mode)?;
                }
                Ok((frame, scanner.total))
            });
            async move {
                let (frame, n) = checked?;
                if let Err(e) = received(n).await {
                    return Err(e.status().await);
                }
                Ok(frame)
            }
        });
        BoxBody::new(StreamBody::new(stream))
    });
    Ok((req, upload))
}

#[derive(Default)]
enum Step {
    #[default]
    Key,
    Size(u64),
    Scalar,
    Data {
        left: usize,
        count: bool,
    },
}
#[derive(Default)]
struct Scanner {
    header: [u8; 5],
    used: usize,
    message: usize,
    file: Option<usize>,
    step: Step,
    varint: u64,
    shift: u32,
    total: usize,
}

fn invalid() -> Status {
    Status::invalid_argument("invalid upload framing")
}

impl Scanner {
    fn consume(&mut self, n: usize) -> Result<(), Status> {
        self.message = self.message.checked_sub(n).ok_or_else(invalid)?;
        if let Some(file) = &mut self.file {
            *file = file.checked_sub(n).ok_or_else(invalid)?;
        }
        Ok(())
    }
    fn advance(&mut self, mut data: &[u8], mode: Payload) -> Result<(), Status> {
        while !data.is_empty() {
            if self.file == Some(0) || self.message == 0 {
                if !matches!(self.step, Step::Key) || self.shift != 0 {
                    return Err(invalid());
                }
                self.file = None;
            }
            if self.message == 0 {
                let take = data.len().min(5 - self.used);
                self.header[self.used..self.used + take].copy_from_slice(&data[..take]);
                self.used += take;
                data = &data[take..];
                if self.used == 5 {
                    if self.header[0] != 0 {
                        return Err(invalid());
                    }
                    self.used = 0;
                    self.message =
                        u32::from_be_bytes(self.header[1..].try_into().map_err(|_| invalid())?)
                            as usize;
                }
                continue;
            }
            if let Step::Data { left, count } = self.step {
                let take = data.len().min(left);
                self.consume(take)?;
                if count {
                    self.total = self.total.checked_add(take).ok_or_else(invalid)?;
                }
                data = &data[take..];
                self.step = if left == take {
                    Step::Key
                } else {
                    Step::Data {
                        left: left - take,
                        count,
                    }
                };
                continue;
            }
            let byte = data[0];
            data = &data[1..];
            self.consume(1)?;
            if self.shift == 63 && byte > 1 {
                return Err(invalid());
            }
            self.varint |= u64::from(byte & 127) << self.shift;
            if byte >= 128 {
                self.shift += 7;
                continue;
            }
            self.shift = 0;
            let value = std::mem::take(&mut self.varint);
            self.step = match self.step {
                Step::Key => match value & 7 {
                    0 => Step::Scalar,
                    1 => Step::Data {
                        left: 8,
                        count: false,
                    },
                    2 => Step::Size(value >> 3),
                    5 => Step::Data {
                        left: 4,
                        count: false,
                    },
                    _ => return Err(invalid()),
                },
                Step::Scalar => Step::Key,
                Step::Size(tag) => {
                    let left = usize::try_from(value).map_err(|_| invalid())?;
                    if left > self.file.unwrap_or(self.message) {
                        return Err(invalid());
                    }
                    if left == 0 {
                        Step::Key
                    } else if matches!(mode, Payload::Files) && tag == 1 && self.file.is_none() {
                        self.file = Some(left);
                        Step::Key
                    } else {
                        let count = match mode {
                            Payload::Bridge => tag == 3,
                            Payload::Files => self.file.is_some() && tag == 3,
                            Payload::Source => tag == 2,
                        };
                        Step::Data { left, count }
                    }
                }
                Step::Data { .. } => return Err(invalid()),
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quota_wire_counts_only_payload_at_every_fragment_size() {
        use munarium_proto::mmp::v1 as pb;
        use prost::Message;
        let content = vec![17; 299];
        let bridge = pb::ServerApiRequest {
            body: content.clone(),
            content_type: "text/plain".into(),
            ..Default::default()
        }
        .encode_to_vec();
        let files = pb::IngestFilesRequest {
            files: vec![
                pb::IngestFile {
                    filename: "name".into(),
                    content: content.clone(),
                    ..Default::default()
                };
                2
            ],
        }
        .encode_to_vec();
        let chunk = pb::PutSourceRequest {
            msg: Some(pb::put_source_request::Msg::Chunk(content)),
        }
        .encode_to_vec();
        for (mode, data, n) in [
            (Payload::Bridge, bridge, 299),
            (Payload::Files, files, 598),
            (Payload::Source, chunk, 299),
        ] {
            let mut frame = vec![0];
            frame.extend((data.len() as u32).to_be_bytes());
            frame.extend(data);
            for split in 1..=frame.len() {
                let mut scanner = Scanner::default();
                for part in frame.chunks(split) {
                    scanner.advance(part, mode).unwrap();
                }
                assert_eq!(scanner.total, n);
            }
        }
    }
}
