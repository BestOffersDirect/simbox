#![cfg(test)]

mod common;
use std::{fs, io, net::SocketAddr, path::Path, time::Duration};

use rusqlite::Connection;
use simbox_world::{Cassette, Event, Fault, FaultProxy, Fired, VirtualClock, WorldStore};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const BODY: &str = r#"{"id":7,"credentials":{"password":"hidden-value"}}"#;

fn post(path: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer hidden-value\r\nCookie: sid=hidden-value\r\nX-Api-Key: hidden-value\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{BODY}",
        BODY.len()
    )
}

async fn request(addr: SocketAddr, data: &str) -> Vec<u8> {
    timeout(Duration::from_secs(4), async {
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(data.as_bytes()).await.unwrap();
        let mut reply = vec![];
        if let Err(error) = client.read_to_end(&mut reply).await {
            assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
        }
        reply
    })
    .await
    .unwrap()
}

async fn read_post(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(BODY.as_bytes()) {
        assert!(bytes.len() < 4096);
        assert_ne!(stream.read_buf(&mut bytes).await.unwrap(), 0);
    }
    String::from_utf8(bytes).unwrap()
}

async fn wait_for_event(proxy: &FaultProxy, id: u64, event: impl Fn(&Event) -> bool) {
    let control = proxy.control();
    timeout(Duration::from_secs(2), async {
        while !control
            .events_after(0)
            .iter()
            .any(|entry| entry.request_id == id && event(&entry.event))
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn start_upload(proxy: &FaultProxy, id: u64, headers: &str) -> TcpStream {
    let mut client = TcpStream::connect(proxy.local_addr()).await.unwrap();
    client.write_all(headers.as_bytes()).await.unwrap();
    wait_for_event(proxy, id, |e| matches!(e, Event::Request { .. })).await;
    client
}

fn commit_drop() -> Fault {
    Fault::DropAfterCommit {
        path_prefix: "/sync".into(),
        method: "POST".into(),
        count: 1,
    }
}

#[tokio::test]
async fn relative_redirects_survive_offline_replay_and_head_preserves_representation_length() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let clock = VirtualClock::new(0);
    let proxy = FaultProxy::http(upstream.local_addr().unwrap(), 7, clock.clone())
        .await
        .unwrap();
    let task = tokio::spawn(async move {
        for headers in [
            "302 Found\r\nLocation: /login?step=2\r\nContent-Length: 0",
            "200 OK\r\nContent-Length: 123",
            "200 OK\r\nConnection: Content-Length\r\nContent-Length: 123",
            "200 OK\r\nContent-Length: +123",
            "200 OK\r\nContent-Length: 123\r\nContent-Length: 456",
            "200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 123",
        ] {
            let (mut peer, _) = upstream.accept().await.unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                assert!(buf.len() < 4096);
                assert_ne!(peer.read_buf(&mut buf).await.unwrap(), 0);
            }
            peer.write_all(format!("HTTP/1.1 {headers}\r\n\r\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let get = "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    let head = "HEAD /login HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    proxy.control().start_recording().unwrap();
    let live = request(proxy.local_addr(), get).await;
    assert!(live.starts_with(b"HTTP/1.1 302"));
    let mut live_heads = Vec::new();
    for should_keep in [true, false, false, false, false] {
        let reply = String::from_utf8(request(proxy.local_addr(), head).await).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.ends_with("\r\n\r\n"));
        assert_eq!(reply.contains("content-length:"), should_keep, "{reply}");
        if should_keep {
            assert!(reply.contains("content-length: 123\r\n"), "{reply}");
        }
        live_heads.push(reply);
    }
    task.await.unwrap();
    let tape = proxy.control().cassette().unwrap();
    proxy.shutdown().await;
    let offline = FaultProxy::replay(tape, 7, clock).await.unwrap();
    let replay = String::from_utf8(request(offline.local_addr(), get).await).unwrap();
    assert!(replay.starts_with("HTTP/1.1 302"));
    assert!(replay.contains("location: /login?step=2\r\n"), "{replay}");
    for expected in live_heads {
        assert_eq!(
            request(offline.local_addr(), head).await,
            expected.as_bytes()
        );
    }
    offline.shutdown().await;
}

fn tree_bytes(dir: &Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn commit_once_drop_before_first_byte_and_replay_offline() {
    let tmp = common::Fixture::new();
    let app = tmp.path().join("app");
    fs::create_dir(&app).unwrap();
    let db_path = app.join("sync.db");
    common::wal_batch(
        &db_path,
        "PRAGMA journal_mode=WAL; CREATE TABLE ledger(id INTEGER PRIMARY KEY);",
    );
    assert!(app.join("sync.db-wal").exists());
    let store = WorldStore::open(tmp.path().join("store")).unwrap();
    let snap = store.snap_dir(&app, 17).unwrap();
    let fork = store.fork_world(&snap.digest, "active").unwrap();
    let sibling = store.fork_world(&snap.digest, "sibling").unwrap();
    let parent = tmp
        .path()
        .join(format!("store/snapshots/{}.simworld/data", snap.digest));
    let initial = tree_bytes(&parent);
    assert_eq!(initial, tree_bytes(sibling.path()));
    assert_eq!(initial, tree_bytes(&app));
    let path = fork.path().join("sync.db");
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = backend.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = backend.accept().await.unwrap();
        let req = read_post(&mut socket).await;
        assert!(req.starts_with("POST /sync?token=hidden-value HTTP/1.1"));
        assert!(req.contains("x-simbox-virtual-time-ms: 2592000017"));
        assert!(req.contains("authorization: Bearer hidden-value"));
        Connection::open(path)
            .unwrap()
            .execute("INSERT INTO ledger VALUES (7)", [])
            .unwrap();
        socket.write_all(b"HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nSet-Cookie: sid=hidden-value\r\nX-Client-Secret: hidden-value\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        let body = r#"{"committed":true,"access_token":"hidden-value"}"#;
        socket
            .write_all(format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).as_bytes())
            .await
            .unwrap();
    });
    let clock = VirtualClock::new(snap.manifest.epoch_ms);
    let proxy = FaultProxy::http(upstream, 84, clock.clone()).await.unwrap();
    let handle = proxy.control();
    handle.start_recording().unwrap();
    handle.arm(commit_drop()).unwrap();
    clock.advance(Duration::from_secs(30 * 86400));
    let input = post("/sync?token=hidden-value");
    assert!(request(proxy.local_addr(), &input).await.is_empty());
    server.await.unwrap();
    let db = Connection::open(fork.path().join("sync.db")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM ledger", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let events = handle.events_after(0);
    assert!(matches!(
        events[1].event,
        Event::Response { status: 201, .. }
    ));
    assert_eq!(events[2].event, Event::Fault(Fired::DropAfterCommit));
    assert_eq!(handle.events_after(2), &events[2..]);
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("hidden-value")
    );
    let encoded = serde_json::to_string(&handle.cassette().unwrap()).unwrap();
    assert!(!encoded.contains("hidden-value"), "{encoded}");
    assert!(!encoded.contains("authorization"));
    let tape: Cassette = serde_json::from_str(&encoded).unwrap();
    assert_eq!(tape.len(), 1);
    proxy.shutdown().await;
    assert!(TcpStream::connect(upstream).await.is_err());
    let offline = FaultProxy::replay(tape, 84, clock).await.unwrap();
    assert!(
        request(offline.local_addr(), &post("/wrong"))
            .await
            .is_empty()
    );
    let replay = String::from_utf8(request(offline.local_addr(), &input).await).unwrap();
    assert!(replay.starts_with("HTTP/1.1 201"), "{replay}");
    assert!(replay.contains(r#""committed":true"#));
    assert!(!replay.contains("hidden-value"));
    assert!(request(offline.local_addr(), &input).await.is_empty());
    offline.shutdown().await;
    assert_eq!(tree_bytes(&parent), initial);
    assert_eq!(tree_bytes(sibling.path()), initial);
    assert_eq!(store.inspect(&snap.digest).unwrap(), snap.manifest);
    drop(db);
    fork.cleanup().unwrap();
    sibling.cleanup().unwrap();
}

#[tokio::test]
async fn truncated_response_does_not_consume_drop_and_override_bypasses_server() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = FaultProxy::http(server.local_addr().unwrap(), 9, VirtualClock::new(0))
        .await
        .unwrap();
    let h = proxy.control();
    h.arm(Fault::StatusOverride {
        path_prefix: "/bad".into(),
        status: 429,
        body: "slow".into(),
    })
    .unwrap();
    h.arm(commit_drop()).unwrap();
    let task = tokio::spawn(async move {
        for response in ["x", "ok", "ok"] {
            let (mut stream, _) = server.accept().await.unwrap();
            assert!(read_post(&mut stream).await.starts_with("POST /sync "));
            stream
                .write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{response}").as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let addr = proxy.local_addr();
    assert!(request(addr, &post("/bad")).await.ends_with(b"slow"));
    assert!(request(addr, &post("/sync")).await.is_empty());
    assert!(request(addr, &post("/sync")).await.is_empty());
    assert!(request(addr, &post("/sync")).await.ends_with(b"ok"));
    assert_eq!(
        h.events_after(0)
            .iter()
            .filter(|e| e.event == Event::Fault(Fired::DropAfterCommit))
            .count(),
        1
    );
    task.await.unwrap();
    proxy.shutdown().await;
}

#[tokio::test]
async fn binary_messages_are_forwarded_but_cannot_disclose_data_or_consume_a_replay() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = FaultProxy::http(upstream.local_addr().unwrap(), 1, VirtualClock::new(0))
        .await
        .unwrap();
    let control = proxy.control();
    control.start_recording().unwrap();
    let input = "POST /upload HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/octet-stream\r\nContent-Length: 9\r\n\r\n\x01\x02PRIVATE";
    let hidden_type = input.replace("Connection: close", "Connection: close, Content-Type");
    assert!(request(proxy.local_addr(), &hidden_type).await.is_empty());
    let server = async {
        let (mut peer, _) = upstream.accept().await.unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\x01\x02PRIVATE") {
            assert!(bytes.len() < 4096);
            assert_ne!(peer.read_buf(&mut bytes).await.unwrap(), 0);
        }
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 7\r\n\r\nPRIVATE").await.unwrap();
    };
    let ((), live) = timeout(Duration::from_secs(5), async {
        tokio::join!(server, request(proxy.local_addr(), input))
    })
    .await
    .unwrap();
    assert!(live.ends_with(b"PRIVATE"));
    proxy.shutdown().await;
    let tape = control.cassette().unwrap();
    assert_eq!(tape.len(), 1);
    assert!(!serde_json::to_string(&tape).unwrap().contains("PRIVATE"));
    let offline = FaultProxy::replay(tape, 1, VirtualClock::new(0))
        .await
        .unwrap();
    let changed = input.replace("PRIVATE", "CHANGED");
    for upload in [changed.as_str(), input] {
        assert!(request(offline.local_addr(), upload).await.is_empty());
    }
    offline.shutdown().await;
}

#[tokio::test]
async fn expect_is_refused_before_continue_or_upstream_effects() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = FaultProxy::http(server.local_addr().unwrap(), 2, VirtualClock::new(0))
        .await
        .unwrap();
    let control = proxy.control();
    control.arm(commit_drop()).unwrap();
    let input = post("/sync");
    let headers = input
        .strip_suffix(BODY)
        .unwrap()
        .replace("Host: localhost", "Host: localhost\r\nExpect: 100-continue");
    // An actual Expect client waits for the interim reply before sending a body.
    assert!(request(proxy.local_addr(), &headers).await.is_empty());
    assert!(matches!(
        control.events_after(0).last().unwrap().event,
        Event::Failed
    ));
    let upstream = async {
        let (mut stream, _) = server.accept().await.unwrap();
        assert!(read_post(&mut stream).await.starts_with("POST /sync "));
        stream
            .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    };
    let ((), reply) = timeout(Duration::from_secs(5), async {
        tokio::join!(upstream, request(proxy.local_addr(), &input))
    })
    .await
    .unwrap();
    assert!(reply.is_empty());
    assert_eq!(
        control.events_after(0).last().unwrap().event,
        Event::Fault(Fired::DropAfterCommit)
    );
    proxy.shutdown().await;
}

#[tokio::test]
async fn partition_cancels_existing_tcp_sessions_and_reconnect_is_live() {
    timeout(Duration::from_secs(8), partition_and_reconnect())
        .await
        .unwrap();
}

async fn partition_and_reconnect() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = FaultProxy::tcp(upstream.local_addr().unwrap(), 4, VirtualClock::new(1))
        .await
        .unwrap();
    let h = proxy.control();
    assert!(h.arm(commit_drop()).is_err());
    let mut socket = TcpStream::connect(proxy.local_addr()).await.unwrap();
    let (mut peer, _) = upstream.accept().await.unwrap();
    socket.write_all(b"hi").await.unwrap();
    let mut buf = [0; 2];
    peer.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hi");
    h.arm(Fault::Offline).unwrap();
    assert!(
        timeout(Duration::from_secs(2), socket.read_exact(&mut buf))
            .await
            .unwrap()
            .is_err()
    );
    assert!(request(proxy.local_addr(), "abc").await.is_empty());
    h.arm(Fault::Reconnect).unwrap();
    let mut client = TcpStream::connect(proxy.local_addr()).await.unwrap();
    let (mut peer, _) = upstream.accept().await.unwrap();
    peer.write_all(b"ok").await.unwrap();
    client.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ok");
    proxy.shutdown().await;
}

#[tokio::test]
async fn overrides_record_in_request_order_and_remove_embedded_credentials() {
    timeout(Duration::from_secs(10), record_and_replay_overrides())
        .await
        .unwrap();
}

async fn record_and_replay_overrides() {
    let clock = VirtualClock::new(0);
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = FaultProxy::http(upstream.local_addr().unwrap(), 5, clock.clone())
        .await
        .unwrap();
    let handle = proxy.control();
    handle.start_recording().unwrap();
    handle.arm(commit_drop()).unwrap();
    for (path, status) in [("/sync", 409), ("/second", 202)] {
        handle
            .arm(Fault::StatusOverride {
                path_prefix: path.into(),
                status,
                body: r#"{"link":"https://example.test/?token=hidden-value","safe":42}"#.into(),
            })
            .unwrap();
    }
    let first =
        post("/sync/reset/hidden-value?next=https%3A%2F%2Fexample.test%2F%3Ftoken%3Dhidden-value")
            .replace(
                "Host: localhost",
                "Host: localhost\r\nLink: <https://x/?key=hidden-value&token=hidden-value>",
            );
    let second = post("http://localhost/second");
    let headers = first.strip_suffix(BODY).unwrap();
    let mut slow = start_upload(&proxy, 1, headers).await;
    assert!(
        request(proxy.local_addr(), &second)
            .await
            .starts_with(b"HTTP/1.1 202")
    );
    // The second response has completed while the first body is still pending.
    slow.write_all(BODY.as_bytes()).await.unwrap();
    let mut first_reply = String::new();
    slow.read_to_string(&mut first_reply).await.unwrap();
    assert!(first_reply.starts_with("HTTP/1.1 409"));
    assert!(
        !handle
            .events_after(0)
            .iter()
            .any(|e| e.event == Event::Fault(Fired::DropAfterCommit))
    );
    let tape = handle.cassette().unwrap();
    assert_eq!(tape.len(), 2);
    let export = serde_json::to_string(&(handle.events_after(0), &tape)).unwrap();
    assert!(!export.contains("hidden-value"), "{export}");
    proxy.shutdown().await;
    let offline = FaultProxy::replay(tape, 5, clock).await.unwrap();
    let addr = offline.local_addr();
    let mut slow = start_upload(&offline, 1, headers).await;
    let mut interrupted = start_upload(&offline, 2, headers).await;
    let fast = tokio::spawn(async move { request(addr, &second).await });
    wait_for_event(&offline, 3, |e| matches!(e, Event::Request { .. })).await;
    // An incomplete body must fail before the earlier upload is released.
    // Its cancellation must neither consume a record nor let the third pass.
    interrupted.shutdown().await.unwrap();
    wait_for_event(&offline, 2, |e| matches!(e, Event::Failed)).await;
    assert!(!fast.is_finished());
    slow.write_all(BODY.as_bytes()).await.unwrap();
    let mut reply = String::new();
    slow.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 409"));
    assert!(reply.contains(r#""safe":42"#));
    assert!(fast.await.unwrap().starts_with(b"HTTP/1.1 202"));
    offline.shutdown().await;
}

#[tokio::test]
async fn limits_reject_large_and_nonlocal_inputs_and_release_the_listener() {
    use simbox_world::fault_proxy::{BODY_LIMIT, HEADER_LIMIT};
    let clock = VirtualClock::new(0);
    assert!(
        FaultProxy::http("192.0.2.1:80".parse().unwrap(), 0, clock.clone())
            .await
            .is_err()
    );
    let proxy = FaultProxy::replay(Cassette::default(), 0, clock)
        .await
        .unwrap();
    let h = proxy.control();
    let addr = proxy.local_addr();
    h.arm(Fault::StatusOverride {
        path_prefix: "/".into(),
        status: 200,
        body: "accepted".into(),
    })
    .unwrap();
    let oversized = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        BODY_LIMIT + 1,
        "x".repeat(BODY_LIMIT + 1)
    );
    assert!(request(addr, &oversized).await.is_empty());
    let header = post("/").replace("localhost", &"x".repeat(HEADER_LIMIT + 1));
    assert!(!request(addr, &header).await.ends_with(b"accepted"));
    let chunked = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{}0\r\n\r\n",
        "1\r\nz\r\n".repeat(4096)
    );
    assert!(request(addr, &chunked).await.ends_with(b"accepted"));
    proxy.shutdown().await;
    assert!(TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn oversized_reply_does_not_consume_commit_drop_or_poison_next_request() {
    use simbox_world::fault_proxy::BODY_LIMIT;

    timeout(Duration::from_secs(15), async {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = FaultProxy::http(upstream.local_addr().unwrap(), 91, VirtualClock::new(0))
            .await
            .unwrap();
        let control = proxy.control();
        control.arm(commit_drop()).unwrap();
        control.start_recording().unwrap();
        let server = tokio::spawn(async move {
            for size in [BODY_LIMIT + 1, 2, BODY_LIMIT] {
                let (mut peer, _) = upstream.accept().await.unwrap();
                read_post(&mut peer).await;
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
                );
                peer.write_all(headers.as_bytes()).await.unwrap();
                peer.write_all(&vec![b'a'; size]).await.unwrap();
            }
        });
        let input = post("/sync");
        let send = || request(proxy.local_addr(), &input);
        assert!(send().await.is_empty());
        wait_for_event(&proxy, 1, |e| matches!(e, Event::Failed)).await;
        assert_eq!(control.cassette().unwrap().len(), 0);
        assert!(send().await.is_empty());
        wait_for_event(&proxy, 2, |e| {
            matches!(e, Event::Fault(Fired::DropAfterCommit))
        })
        .await;
        let response = send().await;
        assert!(response.ends_with(&vec![b'a'; BODY_LIMIT]));
        assert_eq!(control.cassette().unwrap().len(), 2);
        server.await.unwrap();
        proxy.shutdown().await;
    })
    .await
    .unwrap();
}
