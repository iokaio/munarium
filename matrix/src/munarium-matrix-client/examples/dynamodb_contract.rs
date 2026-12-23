// SPDX-License-Identifier: Apache-2.0
//! Apply the fictional DynamoDB source and reviewed contract, then verify.
//! Run from the repository root with Matrix and the local fixture running.

use munarium_matrix_client::MatrixClient;
use std::{error::Error, path::Path};

async fn apply_and_verify(client: &MatrixClient, root: &Path) -> Result<i32, Box<dyn Error>> {
    let source =
        std::fs::read_to_string(root.join("fixtures/dynamodb-query-document/source.yaml"))?;
    let contract = std::fs::read_to_string(
        root.join("fixtures/assets/valid/contract.dynamodb-customer-balance.yaml"),
    )?;
    client.apply(&source).await?;
    client.apply(&contract).await?;
    let result = client.verify("customer-balances").await?;
    for question in &result.questions {
        println!(
            "{}: {}",
            question.question,
            if question.ok { "passed" } else { "failed" }
        );
    }
    Ok(
        if result.failed != 0 || result.questions.iter().any(|q| !q.ok) {
            3
        } else {
            0
        },
    )
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let url = std::env::var("MUNARIUM_MATRIX_URL")?;
    let token = std::env::var("MUNARIUM_MATRIX_TOKEN")?;
    let code = apply_and_verify(&MatrixClient::new(&url, Some(&token)), Path::new(".")).await?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[tokio::test]
    async fn sends_the_fixture_and_checks_each_question() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for index in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .unwrap();
                let mut request = Vec::new();
                let (header_end, length) = loop {
                    let mut buffer = [0; 4096];
                    let read = stream.read(&mut buffer).unwrap();
                    assert!(read > 0);
                    request.extend_from_slice(&buffer[..read]);
                    if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&request[..end]);
                        let length = header
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        break (end + 4, length);
                    }
                };
                while request.len() - header_end < length {
                    let mut buffer = [0; 4096];
                    let read = stream.read(&mut buffer).unwrap();
                    assert!(read > 0);
                    request.extend_from_slice(&buffer[..read]);
                }
                let header = String::from_utf8_lossy(&request[..header_end]);
                if index < 2 {
                    assert!(header.starts_with("POST /v1/assets "));
                    bodies.push(request[header_end..header_end + length].to_vec());
                } else {
                    assert!(header.starts_with("POST /v1/contracts/customer-balances/verify "));
                }
                let body = if index < 2 {
                    r#"{"asset_ref":"fixture@1","kind":"QueryContract","unchanged":false,"findings":[]}"#
                } else {
                    r#"{"contract":"customer-balances@1","passed":0,"failed":0,"questions":[{"question":"balance","ok":false}]}"#
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            }
            bodies
        });
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let client = MatrixClient::new(&format!("http://{address}"), None);
        assert_eq!(apply_and_verify(&client, &root).await.unwrap(), 3);
        let bodies = server.join().unwrap();
        assert_eq!(
            bodies[0],
            std::fs::read(root.join("fixtures/dynamodb-query-document/source.yaml")).unwrap()
        );
        assert_eq!(
            bodies[1],
            std::fs::read(
                root.join("fixtures/assets/valid/contract.dynamodb-customer-balance.yaml")
            )
            .unwrap()
        );
    }
}
