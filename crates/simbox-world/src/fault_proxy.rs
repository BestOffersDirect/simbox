//! Bounded HTTP/1.1 and TCP fixtures. Listeners and upstreams are loopback-only.
//! HTTP origin-form and absolute-form requests share one pinned upstream.
//! There is no CONNECT tunneling, TLS interception or destination discovery.
use std::{io, net::SocketAddr, time::Duration};

use http_body_util::{BodyExt, Full};
use hyper::{
    HeaderMap, Method, Request, Response, Uri,
    body::{Bytes, Incoming},
    client::conn::http1 as client,
    header::{self, HeaderName, HeaderValue},
    server::conn::http1 as server,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use socket2::SockRef;
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

use crate::{
    VirtualClock,
    faults::{Action, Mode},
    invalid,
};
pub use crate::{
    cassette::Cassette,
    faults::{Event, Fault, FaultControl, Fired, TimelineEvent},
};

pub const BODY_LIMIT: usize = 1024 * 1024;
pub const HEADER_LIMIT: usize = 16 * 1024;
pub const MAX_CONNECTIONS: usize = 32;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const SOCKET_LIFETIME: Duration = Duration::from_secs(60);

pub struct FaultProxy {
    address: SocketAddr,
    control: FaultControl,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl FaultProxy {
    pub async fn http(upstream: SocketAddr, seed: u64, clock: VirtualClock) -> io::Result<Self> {
        Self::bind(Some(upstream), seed, clock, Mode::Http).await
    }

    pub async fn tcp(upstream: SocketAddr, seed: u64, clock: VirtualClock) -> io::Result<Self> {
        Self::bind(Some(upstream), seed, clock, Mode::Tcp).await
    }

    pub async fn replay(cassette: Cassette, seed: u64, clock: VirtualClock) -> io::Result<Self> {
        cassette.validate()?;
        Self::bind(None, seed, clock, Mode::Replay(cassette, 0)).await
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    pub fn control(&self) -> FaultControl {
        self.control.clone()
    }

    /// Cancel all active sessions and wait for their sockets to be released.
    pub async fn shutdown(mut self) {
        self.stop.take();
        let _ = (&mut self.task).await;
    }

    async fn bind(
        upstream: Option<SocketAddr>,
        seed: u64,
        clock: VirtualClock,
        mode: Mode,
    ) -> io::Result<Self> {
        if upstream.is_some_and(|addr| !addr.ip().is_loopback() || addr.port() == 0) {
            return Err(invalid("expected a loopback upstream with a non-zero port"));
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let address = listener.local_addr()?;
        let tcp = matches!(mode, Mode::Tcp);
        let control = FaultControl::new(seed, clock.clone(), mode);
        let driver = control.clone();
        let (stop, mut stopping) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut sessions = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stopping => break,
                    Some(_) = sessions.join_next(), if !sessions.is_empty() => (),
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else {
                            sleep(Duration::from_millis(20)).await;
                            continue;
                        };
                        if sessions.len() >= MAX_CONNECTIONS {
                            reset(&stream);
                            continue;
                        }
                        let control = driver.clone();
                        let clock = clock.clone();
                        let mut partition = control.partition.subscribe();
                        sessions.spawn(async move {
                            let result = tokio::select! {
                                biased;
                                _ = partition.changed() => false,
                                result = timeout(SOCKET_LIFETIME, async {
                                    if let (true, Some(addr)) = (tcp, upstream) {
                                        raw(&mut stream, addr, &control).await
                                    } else {
                                        http(&mut stream, upstream, &control, &clock).await
                                    }
                                }) => matches!(result, Ok(Ok(()))),
                            };
                            if !result { reset(&stream); }
                        });
                    }
                }
            }
            sessions.shutdown().await;
        });
        Ok(Self {
            address,
            control,
            stop: Some(stop),
            task,
        })
    }
}

// Dropping the oneshot sender also stops the listener if a caller is cancelled.
fn reset(stream: &TcpStream) {
    let _ = SockRef::from(stream).set_linger(Some(Duration::ZERO));
}

async fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await?
}

async fn raw(stream: &mut TcpStream, addr: SocketAddr, control: &FaultControl) -> io::Result<()> {
    let decision = control.begin("TCP", "/");
    if matches!(decision.action, Action::Close) {
        return Err(io::ErrorKind::ConnectionReset.into());
    }
    if decision.delay > 0 {
        sleep(Duration::from_millis(decision.delay)).await;
    }
    let result = async {
        let mut peer = connect(addr).await?;
        timeout(IO_TIMEOUT, copy_bidirectional(stream, &mut peer)).await?
    }
    .await;
    match result {
        Ok((sent, received)) => {
            control.log(decision.id, Event::TcpClosed { sent, received });
            Ok(())
        }
        Err(e) => {
            control.log(decision.id, Event::Failed);
            Err(e)
        }
    }
}

async fn http(
    stream: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
    addr: Option<SocketAddr>,
    control: &FaultControl,
    clock: &VirtualClock,
) -> io::Result<()> {
    server::Builder::new()
        .auto_date_header(false)
        .max_buf_size(HEADER_LIMIT)
        .max_headers(100)
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(IO_TIMEOUT)
        .serve_connection(
            TokioIo::new(stream),
            service_fn(|request| exchange(request, addr, control, clock)),
        )
        .await
        .map_err(io::Error::other)
}

async fn collect(mut body: Incoming) -> io::Result<Bytes> {
    // A byte limit alone still allows a million retained one-byte frames.
    // Coalesce incrementally and release each backing buffer before polling again.
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.map_err(io::Error::other)?.into_data() {
            if data.len() > BODY_LIMIT - bytes.len() {
                return Err(invalid("body exceeds 1 MiB"));
            }
            bytes.extend_from_slice(&data);
        }
    }
    Ok(bytes.into())
}

pub(crate) fn valid_head_length(headers: &HeaderMap) -> bool {
    // Hyper skips framing validation for bodyless HEAD responses. Only a
    // single decimal length can describe the corresponding GET safely.
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    !headers.contains_key(header::TRANSFER_ENCODING)
        && lengths.next().is_some_and(|v| {
            v.as_bytes().iter().all(u8::is_ascii_digit)
                && v.to_str().is_ok_and(|s| s.parse::<u64>().is_ok())
        })
        && lengths.next().is_none()
}

pub(crate) fn strip_transport_headers(
    headers: &mut HeaderMap,
    head_response: bool,
) -> io::Result<()> {
    if !head_response || !valid_head_length(headers) {
        headers.remove(header::CONTENT_LENGTH);
    }
    let listed: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|&byte| byte == b','))
        .filter_map(|name| HeaderName::from_bytes(name.trim_ascii()).ok())
        .collect();
    for name in listed {
        // Stripping a representation header would allow an opaque payload
        // to be misclassified as plaintext during recording or replay.
        if matches!(name, header::CONTENT_TYPE | header::CONTENT_ENCODING)
            && headers.contains_key(&name)
        {
            return Err(invalid("connection nominates a representation header"));
        }
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "expect",
    ] {
        headers.remove(name);
    }
    Ok(())
}

async fn exchange(
    request: Request<Incoming>,
    addr: Option<SocketAddr>,
    control: &FaultControl,
    clock: &VirtualClock,
) -> io::Result<Response<Full<Bytes>>> {
    let decision = control.begin(request.method().as_str(), request.uri().path());
    let id = decision.id;
    if matches!(decision.action, Action::Close) {
        return Err(io::ErrorKind::ConnectionReset.into());
    }
    let result = async {
        if request.method() == Method::CONNECT || request.headers().contains_key(header::UPGRADE) {
            return Err(invalid("unsupported tunnel or upgrade"));
        }
        // Polling a body with Expect can make Hyper write 100 Continue before
        // we decide whether to drop the response. Refuse before any upstream
        // effect, including when a rule could be armed during an upload.
        if request.headers().contains_key(header::EXPECT) {
            return Err(invalid("unsupported Expect handshake"));
        }
        let (mut parts, body) = request.into_parts();
        // Read independently of earlier uploads. Only matching needs to wait.
        let bytes = timeout(IO_TIMEOUT, collect(body)).await??;
        strip_transport_headers(&mut parts.headers, false)?;
        let mut request = Request::from_parts(parts, bytes);
        let delay = async {
            if decision.delay > 0 {
                sleep(Duration::from_millis(decision.delay)).await;
            }
        };
        match decision.action {
            Action::Override(status, body) => {
                delay.await;
                let response = Response::builder()
                    .status(status)
                    .body(Bytes::from(body))
                    .map_err(io::Error::other)?;
                control.received(id, &request, &response, false);
                Ok(Some(response.map(Full::new)))
            }
            Action::Replay(turn) => {
                turn.wait().await?;
                let res = control.replay(&request)?;
                drop(turn);
                delay.await;
                use hyper::body::Body;
                control.log(
                    id,
                    Event::Response {
                        status: res.status().as_u16(),
                        bytes: res.body().size_hint().lower() as usize,
                        replay: true,
                    },
                );
                Ok(Some(res))
            }
            Action::Forward => {
                delay.await;
                clock.inject(request.headers_mut());
                let addr = addr.ok_or_else(|| invalid("missing upstream"))?;
                let response = timeout(IO_TIMEOUT, forward(addr, &request)).await??;
                // No response headers or body are handed to Hyper before this decision.
                if control.received(id, &request, &response, true) {
                    Ok(None)
                } else {
                    Ok(Some(response.map(Full::new)))
                }
            }
            Action::Close => Ok(None),
        }
    }
    .await;
    match result {
        Ok(Some(response)) => Ok(response),
        Ok(None) => Err(io::ErrorKind::ConnectionReset.into()),
        Err(e) => {
            control.log(id, Event::Failed);
            Err(e)
        }
    }
}

async fn forward(addr: SocketAddr, request: &Request<Bytes>) -> io::Result<Response<Bytes>> {
    let peer = connect(addr).await?;
    let (mut sender, connection) = client::Builder::new()
        .max_buf_size(HEADER_LIMIT)
        .max_headers(100)
        .handshake(TokioIo::new(peer))
        .await
        .map_err(io::Error::other)?;
    let mut req = request.clone().map(Full::new);
    *req.uri_mut() = request
        .uri()
        .path_and_query()
        .map(|p| Uri::from(p.clone()))
        .unwrap_or_else(|| Uri::from_static("/"));
    req.headers_mut().insert(
        header::HOST,
        HeaderValue::from_str(&addr.to_string()).map_err(io::Error::other)?,
    );
    req.headers_mut().insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    req.headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    let exchange = async {
        let res = sender.send_request(req).await.map_err(io::Error::other)?;
        if res.status().is_informational() {
            return Err(invalid("unexpected upgrade"));
        }
        let (mut parts, body) = res.into_parts();
        let bytes = collect(body).await?;
        strip_transport_headers(
            &mut parts.headers,
            request.method() == Method::HEAD && parts.status != hyper::StatusCode::NO_CONTENT,
        )?;
        Ok(Response::from_parts(parts, bytes))
    };
    // Drive HTTP and body collection together. Cancellation drops both futures,
    // including any client transport blocked on an incomplete response.
    tokio::pin!(exchange);
    tokio::select! {
        result = &mut exchange => result,
        _ = connection => exchange.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use turmoil::{
        Builder,
        net::{TcpListener, TcpStream},
    };

    fn simulate(seed: u64) -> String {
        let clock = VirtualClock::new(42);
        let control = FaultControl::new(seed, clock.clone(), Mode::Http);
        control
            .arm(Fault::Delay {
                min_ms: 3,
                max_ms: 100,
            })
            .unwrap();
        control
            .arm(Fault::StatusOverride {
                path_prefix: "/sync".into(),
                status: 429,
                body: "retry".into(),
            })
            .unwrap();
        let shared = control.clone();
        let mut sim = Builder::new().rng_seed(seed).build();
        sim.host("proxy", move || {
            let control = shared.clone();
            let clock = clock.clone();
            async move {
                let listener = TcpListener::bind("0.0.0.0:8000").await?;
                let (mut stream, _) = listener.accept().await?;
                http(&mut stream, None, &control, &clock).await?;
                Ok(())
            }
        });
        sim.client("app", async {
            let mut stream = TcpStream::connect(("proxy", 8000)).await?;
            stream
                .write_all(b"GET /sync HTTP/1.1\r\nHost: proxy\r\nConnection: close\r\n\r\n")
                .await?;
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await?;
            assert!(reply.starts_with("HTTP/1.1 429"));
            assert!(reply.ends_with("retry"));
            Ok(())
        });
        sim.run().unwrap();
        control.timeline_digest().unwrap()
    }

    #[test]
    fn seeded_turmoil_runs_real_http_handler() {
        for seed in [0, 25, u64::MAX] {
            assert_eq!(simulate(seed), simulate(seed));
        }
    }
}
