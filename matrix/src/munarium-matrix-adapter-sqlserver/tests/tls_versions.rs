// SPDX-License-Identifier: Apache-2.0
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_util::compat::TokioAsyncWriteCompatExt;
use tokio_util::io::{InspectReader, InspectWriter};

const TLS12: u16 = 0x0303;
const TLS13: u16 = 0x0304;
const SUPPORTED_VERSIONS: u16 = 43;

#[tokio::test]
#[ignore = "requires the encrypted SQL Server fixture via MUNARIUM_MATRIX_TEST_SQLSERVER"]
async fn offers_tls_13_and_negotiates_tls_12_with_the_fixture() {
    let ado = std::env::var("MUNARIUM_MATRIX_TEST_SQLSERVER").expect("fixture connection string");
    let mut config = tiberius::Config::from_ado_string(&ado)
        .unwrap_or_else(|_| panic!("invalid SQL Server fixture connection string"));
    config.readonly(true);
    munarium_matrix_adapter::install_crypto_provider();

    let mut sent = Vec::new();
    let mut received = Vec::new();
    timeout(Duration::from_secs(30), async {
        let tcp = TcpStream::connect(config.get_addr())
            .await
            .expect("connect to the SQL Server fixture socket");
        let socket = InspectReader::new(tcp, |bytes| receive_prefix(&mut received, bytes));
        let socket = InspectWriter::new(socket, |bytes| receive_prefix(&mut sent, bytes));
        tiberius::Client::connect(config, socket.compat_write())
            .await
            .unwrap_or_else(|_| panic!("SQL Server fixture login failed"));
    })
    .await
    .expect("SQL Server fixture login timed out");

    let client_record = tls_payload_after_prelogin(&sent);
    let client = hello_body(&client_record, 1);
    let cipher_suites = &client[35 + usize::from(client[34])..];
    let compression = &cipher_suites[2 + usize::from(u16_at(cipher_suites))..];
    let client_extensions = &compression[1 + usize::from(compression[0])..];
    let offered = extension(client_extensions, SUPPORTED_VERSIONS).expect("ClientHello versions");
    assert_eq!(offered.len(), 5, "two offered versions");
    assert_eq!(offered[0], 4, "offered versions length");
    let mut versions = [u16_at(&offered[1..]), u16_at(&offered[3..])];
    versions.sort_unstable();
    assert_eq!(versions, [TLS12, TLS13]);

    let server_record = tls_payload_after_prelogin(&received);
    let server = hello_body(&server_record, 2);
    let server_extensions = &server[38 + usize::from(server[34])..];
    // A TLS 1.3 ServerHello uses 1.2 in the legacy version field, so the
    // supported_versions extension takes precedence when present.
    let negotiated =
        extension(server_extensions, SUPPORTED_VERSIONS).map_or_else(|| u16_at(server), u16_at);
    assert_eq!(
        negotiated, TLS12,
        "SQL Server fixture TLS version {negotiated:#06x}"
    );
    println!("ClientHello offered TLS 1.2 and 1.3. SQL Server negotiated TLS 1.2.");
}

fn receive_prefix(capture: &mut Vec<u8>, bytes: &[u8]) {
    let remaining = 16 * 1024 - capture.len();
    capture.extend_from_slice(&bytes[..remaining.min(bytes.len())]);
}

fn u16_at(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

fn tls_payload_after_prelogin(mut stream: &[u8]) -> Vec<u8> {
    // TDS wraps both the prelogin and the first TLS flight in TDS messages.
    fn read_tds_message(stream: &mut &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        loop {
            let (header, rest) = stream.split_at(8);
            let payload_len = usize::from(u16_at(&header[2..]))
                .checked_sub(8)
                .expect("TDS packet length");
            let (packet, next) = rest.split_at(payload_len);
            payload.extend_from_slice(packet);
            *stream = next;
            if header[1] & 1 != 0 {
                return payload;
            }
        }
    }

    read_tds_message(&mut stream);
    read_tds_message(&mut stream)
}

fn hello_body(record: &[u8], handshake_type: u8) -> &[u8] {
    assert_eq!(record[0], 22, "TLS handshake record");
    let handshake = &record[5..5 + usize::from(u16_at(&record[3..]))];
    assert_eq!(handshake[0], handshake_type, "TLS Hello message type");
    let length = u32::from_be_bytes([0, handshake[1], handshake[2], handshake[3]]) as usize;
    &handshake[4..4 + length]
}

fn extension(tail: &[u8], kind: u16) -> Option<&[u8]> {
    if tail.is_empty() {
        return None;
    }
    let mut extensions = &tail[2..2 + usize::from(u16_at(tail))];
    while !extensions.is_empty() {
        let size = usize::from(u16_at(&extensions[2..]));
        let (body, rest) = extensions[4..].split_at(size);
        if u16_at(extensions) == kind {
            return Some(body);
        }
        extensions = rest;
    }
    None
}
