//! Framing and client-core conformance from specification Sections 16.1,
//! 16.2, and 16.3, plus the fake-server behaviors from Sections 23.1 and
//! 23.4 that do not require a real process. Every malformed case must end in
//! the exact typed outcome without panic, unbounded allocation, or
//! miscorrelation.
//!
//! Concurrency note: `#[tokio::test]` runs a current-thread scheduler, so any
//! peer that writes more than the duplex buffer size must run as a spawned
//! task; otherwise the blocked writer starves the reader.

use flint_symbols::client::{ClientHooks, LspClient, OperationKind};
use flint_symbols::error::SymbolErrorCode;
use flint_symbols::framing::{decode_message, FramedReader, MAX_BODY_BYTES};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, DuplexStream};

#[tokio::test]
async fn failed_transport_write_is_a_server_crash() {
    let (mut writer, reader) = tokio::io::duplex(64);
    drop(reader);
    let error = flint_symbols::framing::write_message(&mut writer, &json!({"jsonrpc":"2.0","method":"ping"}))
        .await
        .expect_err("the closed peer cannot accept a request");
    assert_eq!(error.code, SymbolErrorCode::ServerCrashed);
}

/// Drives the server side of a duplex from scripted bytes.
struct ScriptedPeer {
    writer: tokio::io::WriteHalf<DuplexStream>,
    reader: FramedReader<tokio::io::ReadHalf<DuplexStream>>,
}

impl ScriptedPeer {
    fn new(io: DuplexStream) -> Self {
        let (reader, writer) = tokio::io::split(io);
        Self {
            writer,
            reader: FramedReader::new(reader),
        }
    }

    async fn send_raw(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn send_frame(&mut self, message: &Value) {
        let body = serde_json::to_vec(message).unwrap();
        self.send_raw(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
            .await;
        self.send_raw(&body).await;
    }

    /// Sends one frame fragmented into arbitrary byte chunks.
    async fn send_frame_fragmented(&mut self, message: &Value, chunk_sizes: &[usize]) {
        let body = serde_json::to_vec(message).unwrap();
        let mut bytes = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        bytes.extend_from_slice(&body);
        let mut cursor = 0;
        for size in chunk_sizes {
            let end = (cursor + size).min(bytes.len());
            if cursor >= end {
                break;
            }
            self.send_raw(&bytes[cursor..end]).await;
            cursor = end;
        }
        if cursor < bytes.len() {
            self.send_raw(&bytes[cursor..]).await;
        }
    }

    /// Reads one framed request written by the client under test.
    async fn recv_frame(&mut self) -> Value {
        let frame = self
            .reader
            .read_frame()
            .await
            .expect("a well-formed framed request")
            .expect("a present request");
        decode_message(&frame).expect("valid JSON")
    }
}

fn client_pair(buffer: usize) -> (DuplexStream, DuplexStream) {
    tokio::io::duplex(buffer)
}

#[tokio::test]
async fn frames_survive_fragmentation_and_multiple_frames_per_read() {
    // The sender runs as its own task: on the current-thread scheduler a
    // write into a full duplex would otherwise deadlock against the reader.
    let (stream, peer_io) = client_pair(16);
    let mut peer = ScriptedPeer::new(peer_io);

    let first = json!({"jsonrpc": "2.0", "id": 1, "result": "one"});
    let second = json!({"jsonrpc": "2.0", "id": 2, "result": "two"});
    let sender_first = first.clone();
    let sender_second = second.clone();
    let sender = tokio::spawn(async move {
        // First frame heavily fragmented, then a whole second frame, issued
        // back to back so one read can contain pieces of both.
        peer.send_frame_fragmented(&sender_first, &[3, 7, 1, 40]).await;
        peer.send_frame(&sender_second).await;
        peer
    });

    let mut stream_reader = FramedReader::new(stream);
    let frame = stream_reader.read_frame().await.unwrap().unwrap();
    assert_eq!(decode_message(&frame).unwrap(), first);
    // The second frame arrives inside buffered bytes from an earlier read.
    let frame = stream_reader.read_frame().await.unwrap().unwrap();
    assert_eq!(decode_message(&frame).unwrap(), second);
    drop(sender.await.unwrap());
}

#[tokio::test]
async fn clean_eof_between_frames_is_none_and_inside_a_frame_is_a_violation() {
    let (writer, reader_end) = tokio::io::duplex(64);
    drop(writer); // clean EOF with nothing buffered
    let mut reader = FramedReader::new(reader_end);
    assert!(reader.read_frame().await.unwrap().is_none());
    drop(reader);

    let (mut writer, reader_end) = tokio::io::duplex(64);
    writer
        .write_all(b"Content-Length: 10\r\n\r\nshort")
        .await
        .unwrap();
    drop(writer); // EOF lands inside the declared body
    let error = FramedReader::new(reader_end)
        .read_frame()
        .await
        .unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ProtocolViolation);
}

#[tokio::test]
async fn duplicate_missing_and_oversized_frames_are_fatal_violations() {
    // Duplicate Content-Length.
    let (mut writer, reader_end) = tokio::io::duplex(64);
    writer
        .write_all(b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}")
        .await
        .unwrap();
    drop(writer);
    assert_eq!(
        FramedReader::new(reader_end)
            .read_frame()
            .await
            .unwrap_err()
            .code,
        SymbolErrorCode::ProtocolViolation
    );

    // Missing Content-Length.
    let (mut writer, reader_end) = tokio::io::duplex(64);
    writer
        .write_all(b"Content-Type: application/json\r\n\r\n{}")
        .await
        .unwrap();
    drop(writer);
    assert_eq!(
        FramedReader::new(reader_end)
            .read_frame()
            .await
            .unwrap_err()
            .code,
        SymbolErrorCode::ProtocolViolation
    );

    // Oversized declared body: rejected without allocating the buffer.
    let (mut writer, reader_end) = tokio::io::duplex(64);
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", MAX_BODY_BYTES + 1).as_bytes())
        .await
        .unwrap();
    drop(writer);
    assert_eq!(
        FramedReader::new(reader_end)
            .read_frame()
            .await
            .unwrap_err()
            .code,
        SymbolErrorCode::ProtocolViolation
    );

    // Oversized header block. The payload exceeds the duplex buffer, so the
    // writer must run concurrently with the reader.
    let (writer, reader_end) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let mut writer = writer;
        let _ = writer
            .write_all("X-Pad: aaaa\r\n".repeat(1024).as_bytes())
            .await;
    });
    assert_eq!(
        FramedReader::new(reader_end)
            .read_frame()
            .await
            .unwrap_err()
            .code,
        SymbolErrorCode::ProtocolViolation
    );
}

#[tokio::test]
async fn non_utf8_malformed_json_and_deep_nesting_are_violations() {
    assert_eq!(
        decode_message(&[0xff, 0xfe, 0x00]).unwrap_err().code,
        SymbolErrorCode::ProtocolViolation
    );
    assert_eq!(
        decode_message(b"{not json}").unwrap_err().code,
        SymbolErrorCode::ProtocolViolation
    );

    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    assert_eq!(
        decode_message(deep.as_bytes()).unwrap_err().code,
        SymbolErrorCode::ProtocolViolation
    );

    // Well within the limit still parses.
    let shallow = format!("{}{}", "[".repeat(64), "]".repeat(64));
    assert!(decode_message(shallow.as_bytes()).is_ok());
}

#[tokio::test]
async fn requests_correlate_out_of_order_responses_to_the_right_callers() {
    let (client_io, peer_io) = client_pair(4096);
    let mut peer = ScriptedPeer::new(peer_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let client = LspClient::start(client_read, client_write, ClientHooks::default());

    let first = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .request(OperationKind::Custom, "a/first", json!({}))
                .await
                .unwrap()
        })
    };
    let second = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .request(OperationKind::Custom, "b/second", json!({}))
                .await
                .unwrap()
        })
    };

    let request_a = peer.recv_frame().await;
    let request_b = peer.recv_frame().await;
    assert_eq!(request_a["method"], "a/first");
    assert_eq!(request_b["method"], "b/second");

    // Deliberately reply out of order.
    peer.send_frame(&json!({"jsonrpc": "2.0", "id": request_b["id"], "result": {"who": "second"}}))
        .await;
    peer.send_frame(&json!({"jsonrpc": "2.0", "id": request_a["id"], "result": {"who": "first"}}))
        .await;

    assert_eq!(first.await.unwrap()["who"], "first");
    assert_eq!(second.await.unwrap()["who"], "second");
}

#[tokio::test]
async fn late_unknown_cancelled_responses_become_diagnostics_never_results() {
    let (client_io, peer_io) = client_pair(4096);
    let mut peer = ScriptedPeer::new(peer_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let client = LspClient::start(client_read, client_write, ClientHooks::default());

    // A response for an id nobody ever sent.
    peer.send_frame(&json!({"jsonrpc": "2.0", "id": 9999, "result": null}))
        .await;

    // One request that we abandon via the timeout path (100 ms).
    let timed_out = client
        .request_with_timeout(Duration::from_millis(100), "slow/method", json!({}))
        .await
        .expect_err("the short timeout fires");
    assert_eq!(timed_out.code, SymbolErrorCode::RequestTimedOut);

    let abandoned_id = {
        let request = peer.recv_frame().await;
        assert_eq!(request["method"], "slow/method");
        // The cancelRequest notification follows the timeout.
        let notification = peer.recv_frame().await;
        assert_eq!(notification["method"], "$/cancelRequest");
        notification["params"]["id"].as_u64().unwrap()
    };

    // The server ignores cancellation and answers late.
    peer.send_frame(&json!({"jsonrpc": "2.0", "id": abandoned_id, "result": "late"}))
        .await;

    wait_for_diagnostic(&client, &abandoned_id.to_string()).await;
    wait_for_diagnostic(&client, "9999").await;
}

#[tokio::test]
async fn generation_restart_discards_stale_responses_and_fails_pending_calls() {
    let (client_io, peer_io) = client_pair(4096);
    let mut peer = ScriptedPeer::new(peer_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let client = LspClient::start(client_read, client_write, ClientHooks::default());

    let pending = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .request(OperationKind::References, "textDocument/references", json!({}))
                .await
        })
    };
    let request = peer.recv_frame().await;
    let stale_id = request["id"].as_u64().unwrap();

    // A crash restart fails the pending call and starts a new generation.
    client.restart_generation().await;
    let error = pending.await.unwrap().unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ServerCrashed);

    // The stale response from the old generation is diagnosed, never applied.
    peer.send_frame(&json!({"jsonrpc": "2.0", "id": stale_id, "result": "stale"}))
        .await;
    wait_for_diagnostic(&client, &stale_id.to_string()).await;
}

#[tokio::test]
async fn queue_overflow_is_server_busy_without_evicting_existing_work() {
    let (client_io, peer_io) = client_pair(4096);
    let mut peer = ScriptedPeer::new(peer_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let client = LspClient::start(client_read, client_write, ClientHooks::default());

    for index in 0..flint_symbols::limits::MAX_QUEUED_REQUESTS
        + flint_symbols::limits::MAX_CONCURRENT_READS
    {
        let client = client.clone();
        tokio::spawn(async move {
            let _ = client
                .request(OperationKind::Custom, "never/answered", json!(index))
                .await;
        });
        peer.recv_frame().await;
    }
    let overflow = client
        .request(OperationKind::Custom, "overflowing/call", json!({}))
        .await
        .unwrap_err();
    assert_eq!(overflow.code, SymbolErrorCode::ServerBusy);
}

#[tokio::test]
async fn transport_death_fails_every_caller_with_a_typed_error() {
    let (client_io, peer_io) = client_pair(4096);
    let (_, mut peer_writer) = tokio::io::split(peer_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let client = LspClient::start(client_read, client_write, ClientHooks::default());

    let pending = {
        let client = client.clone();
        tokio::spawn(async move {
            client.request(OperationKind::Custom, "any/method", json!({})).await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Cut the transport while the request is in flight.
    peer_writer.shutdown().await.unwrap();
    drop(peer_writer);

    let error = pending.await.unwrap().unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ServerCrashed);
    // The session refuses new work after death.
    let after_death = client
        .request(OperationKind::Custom, "any/method", json!({}))
        .await
        .unwrap_err();
    assert_eq!(after_death.code, SymbolErrorCode::ServerCrashed);
}

#[tokio::test]
async fn server_request_allowlist_answers_per_contract() {
    let (client_io, peer_io) = client_pair(4096);
    let mut peer = ScriptedPeer::new(peer_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let hooks = ClientHooks::new(
        std::sync::Arc::new(|| json!([{"section": "flint"}])),
        std::sync::Arc::new(|| json!([{"uri": "file:///project"}])),
    );
    let client = LspClient::start(client_read, client_write, hooks);

    // workspace/configuration returns adapter-owned configuration only.
    peer.send_frame(&json!({
        "jsonrpc": "2.0",
        "id": "cfg",
        "method": "workspace/configuration",
        "params": {}
    }))
    .await;
    let answer = peer.recv_frame().await;
    assert_eq!(answer["id"], "cfg");
    assert_eq!(answer["result"][0]["section"], "flint");

    // workspace/workspaceFolders returns approved folders only.
    peer.send_frame(&json!({
        "jsonrpc": "2.0",
        "id": "folders",
        "method": "workspace/workspaceFolders",
        "params": {}
    }))
    .await;
    let answer = peer.recv_frame().await;
    assert_eq!(answer["result"][0]["uri"], "file:///project");

    // workspace/applyEdit is always denied and never reaches a mutator.
    peer.send_frame(&json!({
        "jsonrpc": "2.0",
        "id": "edit",
        "method": "workspace/applyEdit",
        "params": {}
    }))
    .await;
    let answer = peer.recv_frame().await;
    assert!(answer["error"]["message"].as_str().unwrap().contains("denied"));

    // Unknown methods are method-not-found plus a diagnostic.
    peer.send_frame(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "totally/unknown",
        "params": {}
    }))
    .await;
    let answer = peer.recv_frame().await;
    assert_eq!(answer["id"], 7);
    assert_eq!(answer["error"]["code"], -32601);
    wait_for_diagnostic(&client, "totally/unknown").await;

    // window/showMessageRequest answers noninteractively with a diagnostic.
    peer.send_frame(&json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "window/showMessageRequest",
        "params": {}
    }))
    .await;
    let answer = peer.recv_frame().await;
    assert_eq!(answer["id"], 8);
    assert!(answer.get("result").is_some());
    wait_for_diagnostic(&client, "showMessageRequest").await;
}

async fn wait_for_diagnostic(
    client: &LspClient<impl tokio::io::AsyncRead + Unpin + Send + 'static, impl tokio::io::AsyncWrite + Unpin + Send + 'static>,
    needle: &str,
) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if client
                .diagnostics_snapshot()
                .await
                .iter()
                .any(|line| line.contains(needle))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("diagnostic should arrive");
}

#[tokio::test]
async fn completed_progress_tokens_release_registry_capacity() {
    let (client_io, peer_io) = client_pair(4096);
    let mut peer = ScriptedPeer::new(peer_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let _client = LspClient::start(client_read, client_write, ClientHooks::default());
    for index in 0..flint_symbols::limits::MAX_PROGRESS_TOKENS * 2 {
        peer.send_frame(&json!({
            "jsonrpc":"2.0","id":index,"method":"window/workDoneProgress/create","params":{"token":index}
        })).await;
        let reply = peer.recv_frame().await;
        assert!(reply.get("result").is_some(), "token {index}: {reply}");
        peer.send_frame(&json!({
            "jsonrpc":"2.0","method":"$/progress","params":{"token":index,"value":{"kind":"end"}}
        })).await;
    }
}

#[tokio::test]
async fn dropping_last_client_releases_reader_and_notification_handler() {
    let (client_io, _peer_io) = client_pair(4096);
    let (client_read, client_write) = tokio::io::split(client_io);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
    let client = LspClient::start(client_read, client_write, ClientHooks::default()
        .with_notification_handler(std::sync::Arc::new(move |_, _| { let _ = tx.try_send(()); })));
    let clone = client.clone();
    drop(client);
    assert!(tokio::time::timeout(Duration::from_millis(20), rx.recv()).await.is_err());
    drop(clone);
    assert_eq!(tokio::time::timeout(Duration::from_secs(1), rx.recv()).await.unwrap(), None);
}
