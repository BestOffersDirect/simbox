//! Record only sanitized HTTP messages. Replay owns no network destination.
use std::{collections::BTreeMap, io};

use http_body_util::Full;
use hyper::{HeaderMap, Method, Request, Response, StatusCode, body::Bytes, header};
use serde::{Deserialize, Serialize};

use crate::{
    fault_proxy::{BODY_LIMIT, HEADER_LIMIT, valid_head_length},
    invalid,
};

const LIMIT: usize = 16 * 1024 * 1024;
const RECORDS: usize = 1024;
const MASK: &str = "[redacted]";

type Headers = Vec<(String, String)>;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Cassette {
    exchanges: Vec<Exchange>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Exchange {
    request: Message,
    response: Reply,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Message {
    method: String,
    target: String,
    headers: Headers,
    // None means no safe comparison exists. Never use a printable
    // redaction marker as a wildcard or as a replay key.
    body: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Reply {
    status: u16,
    headers: Headers,
    body: String,
}

fn sensitive(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    [
        "auth",
        "cookie",
        "token",
        "secret",
        "password",
        "passwd",
        "apikey",
        "credential",
        "session",
        "signature",
        "privatekey",
        "bearer",
        "csrf",
    ]
    .iter()
    .any(|name| normalized.contains(name))
        || matches!(normalized.as_str(), "key" | "pwd" | "code" | "sig")
        || normalized.ends_with("key")
}

fn credential_route(segment: &str) -> bool {
    matches!(
        segment,
        "reset" | "verify" | "invite" | "activate" | "magic-link"
    )
}

fn embedded_secret(raw: &str) -> bool {
    let decoded = percent_encoding::percent_decode_str(raw).decode_utf8_lossy();
    let lower = decoded.to_ascii_lowercase();
    lower.contains("bearer ")
        || lower.contains("basic ")
        || lower.contains("eyj") && lower.matches('.').count() >= 2
        || (lower.contains("://") && lower.contains('@'))
        || lower.split_inclusive('/').any(|prefix| {
            prefix.strip_suffix('/').is_some_and(|segment| {
                segment
                    .rsplit(['?', '&', ';', '#', ' ', '='])
                    .next()
                    .is_some_and(credential_route)
            })
        })
        || (lower.contains(['=', '/', '?', ':']) && sensitive(&lower))
        || lower
            .split(['?', '&', ';', '#', ' ', '/'])
            .any(|part| part.split_once('=').is_some_and(|(key, _)| sensitive(key)))
}

/// Hide credentials in path parameters, signed URLs and common reset links.
/// The original path is still used for forwarding and fault matching.
pub(crate) fn safe_path(path: &str) -> String {
    let mut mask_next = false;
    let mut out = String::new();
    for (i, part) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        let decoded = percent_encoding::percent_decode_str(part).decode_utf8_lossy();
        let key = sensitive(&decoded) || credential_route(&decoded.to_ascii_lowercase());
        if mask_next
            || embedded_secret(part)
            || decoded.contains([';', '?', '=', '/'])
            || part.len() > 128
        {
            out.push_str(MASK);
        } else {
            out.push_str(part);
        }
        mask_next = key;
    }
    out
}

fn pairs(raw: &str) -> String {
    let mut out = form_urlencoded::Serializer::new(String::new());
    for (k, v) in form_urlencoded::parse(raw.as_bytes()) {
        out.append_pair(
            if embedded_secret(&k) { MASK } else { &k },
            if sensitive(&k) || embedded_secret(&v) {
                MASK
            } else {
                &v
            },
        );
    }
    out.finish()
}

fn clean_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            // A map can use signed URLs as keys. Renaming them all to MASK
            // would silently collide with each other or a real field.
            fields.retain(|key, _| !embedded_secret(key));
            for (key, value) in fields {
                if sensitive(key) {
                    *value = MASK.into();
                } else {
                    clean_json(value);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(clean_json),
        serde_json::Value::String(s) if embedded_secret(s) => {
            *s = MASK.to_owned();
        }
        _ => (),
    }
}

fn body(bytes: &[u8], headers: &HeaderMap) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    // An opaque payload may happen to be UTF-8 or even syntactically valid
    // JSON. Establish its media type before inspecting any data.
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let media = match types.next() {
        Some(value) => value
            .to_str()
            .ok()?
            .split(';')
            .next()?
            .trim()
            .to_ascii_lowercase(),
        None => String::new(),
    };
    let json =
        matches!(media.as_str(), "application/json" | "text/json") || media.ends_with("+json");
    let form = media == "application/x-www-form-urlencoded";
    if headers.contains_key(header::CONTENT_ENCODING)
        || types.next().is_some()
        || !(json || form || media == "text/plain" || media.is_empty())
    {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return None;
    }
    if form {
        return Some(pairs(text));
    }
    if let Ok(mut json) = serde_json::from_str(text) {
        clean_json(&mut json);
        return Some(json.to_string());
    }
    if json || sensitive(text) || embedded_secret(text) {
        return None;
    }
    Some(text.into())
}

fn safe_header(name: &str, value: &str, response: bool) -> bool {
    if sensitive(name) || embedded_secret(value) {
        return false;
    }
    if !name.eq_ignore_ascii_case("location") {
        return true;
    }
    // A replay client may follow redirects. Accept only relative references
    // with no scheme, authority, browser-style backslashes or masked path.
    let path = value.split(['?', '#']).next().unwrap_or_default();
    let decoded = percent_encoding::percent_decode_str(value).decode_utf8_lossy();
    response
        && !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_graphic())
        && !decoded.contains(['\\', '@', '%'])
        && !decoded.chars().any(char::is_control)
        && !decoded.starts_with("//")
        && !decoded
            .split(['/', '?', '#'])
            .next()
            .is_some_and(|s| s.contains(':'))
        && safe_path(path) == path
}

fn valid_headers(headers: &Headers, response: bool) -> bool {
    headers.len() <= 100
        && headers
            .iter()
            .map(|(k, v)| k.len() + v.len() + 4)
            .sum::<usize>()
            <= HEADER_LIMIT
        && headers.iter().all(|(name, value)| {
            header::HeaderName::from_bytes(name.as_bytes()).is_ok()
                && header::HeaderValue::from_bytes(value.as_bytes()).is_ok()
                && safe_header(name, value, response)
        })
}

fn headers(input: &HeaderMap, response: bool, head_length: bool) -> Headers {
    input
        .iter()
        .filter_map(|(name, value)| {
            if (name == header::CONTENT_LENGTH && !head_length)
                || matches!(
                    name.as_str(),
                    "host"
                        | "content-encoding"
                        | "referer"
                        | "date"
                        | "x-simbox-virtual-time-ms"
                        | "forwarded"
                        | "x-forwarded-for"
                )
            {
                return None;
            }
            let value = value.to_str().ok()?;
            if !safe_header(name.as_str(), value, response) {
                return None;
            }
            Some((name.to_string(), value.to_owned()))
        })
        .collect()
}

impl Message {
    fn capture(request: &Request<Bytes>) -> Self {
        let uri = request.uri();
        let mut target = safe_path(uri.path());
        if let Some(query) = uri.query() {
            target.push('?');
            target.push_str(&pairs(query));
        }
        Self {
            method: request.method().to_string(),
            target,
            headers: headers(request.headers(), false, false),
            body: body(request.body(), request.headers()),
        }
    }
}

impl Exchange {
    fn size(&self) -> usize {
        let headers = self
            .request
            .headers
            .iter()
            .chain(&self.response.headers)
            .map(|(k, v)| k.len() + v.len() + 64)
            .sum::<usize>();
        self.request.method.len()
            + self.request.target.len()
            + headers
            + self.response.body.len()
            + self.request.body.as_ref().map_or(0, String::len)
    }
}

impl Cassette {
    pub fn len(&self) -> usize {
        self.exchanges.len()
    }
    pub fn is_empty(&self) -> bool {
        self.exchanges.is_empty()
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.len() > RECORDS || self.exchanges.iter().map(Exchange::size).sum::<usize>() > LIMIT
        {
            return Err(invalid("cassette too large"));
        }
        for x in &self.exchanges {
            if !(200..=599).contains(&x.response.status)
                || !valid_headers(&x.request.headers, false)
                || !valid_headers(&x.response.headers, true)
                || x.request
                    .body
                    .as_ref()
                    .is_some_and(|body| body.len() > BODY_LIMIT)
                || x.response.body.len() > BODY_LIMIT
            {
                return Err(invalid("invalid or oversized cassette message"));
            }
        }
        Ok(())
    }

    pub(crate) fn replay(
        &self,
        index: usize,
        request: &Request<Bytes>,
    ) -> io::Result<Response<Full<Bytes>>> {
        let x = self
            .exchanges
            .get(index)
            .ok_or_else(|| invalid("cassette exhausted"))?;
        let key = Message::capture(request);
        if x.request.body.is_none() || key.body.is_none() {
            return Err(invalid("cannot replay an opaque request body"));
        }
        if x.request.method != key.method
            || x.request.target != key.target
            || x.request.body != key.body
        {
            return Err(invalid("cassette request mismatch"));
        }
        let mut res = Response::builder().status(x.response.status);
        for (key, value) in &x.response.headers {
            res = res.header(key, value);
        }
        let mut res = res
            .body(Full::new(Bytes::copy_from_slice(
                x.response.body.as_bytes(),
            )))
            .map_err(io::Error::other)?;
        let head = request.method() == Method::HEAD && res.status() != StatusCode::NO_CONTENT;
        crate::fault_proxy::strip_transport_headers(res.headers_mut(), head)?;
        Ok(res)
    }
}

#[derive(Default)]
pub(crate) struct Recorder {
    used: usize,
    overflow: bool,
    entries: BTreeMap<u64, Exchange>,
}

impl Recorder {
    pub fn record(
        &mut self,
        id: u64,
        request: &Request<Bytes>,
        response: &Response<Bytes>,
    ) -> bool {
        if self.overflow || self.entries.len() >= RECORDS {
            self.overflow = true;
            return false;
        }
        let head_length = request.method() == Method::HEAD
            && response.status() != StatusCode::NO_CONTENT
            && valid_head_length(response.headers());
        let exchange = Exchange {
            request: Message::capture(request),
            response: Reply {
                status: response.status().as_u16(),
                headers: headers(response.headers(), true, head_length),
                body: body(response.body(), response.headers()).unwrap_or_else(|| MASK.into()),
            },
        };
        self.used = self.used.saturating_add(exchange.size());
        if self.used > LIMIT
            || exchange.response.body.len() > BODY_LIMIT
            || exchange
                .request
                .body
                .as_ref()
                .is_some_and(|body| body.len() > BODY_LIMIT)
        {
            self.overflow = true;
            return false;
        }
        self.entries.insert(id, exchange);
        true
    }

    pub fn finish(&self) -> io::Result<Cassette> {
        if self.overflow {
            return Err(invalid("recording exceeded cassette limits"));
        }
        Ok(Cassette {
            exchanges: self.entries.values().cloned().collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_never_exports_a_partial_recording() {
        let req = Request::get("/").body(Bytes::new()).unwrap();
        let empty = Response::new(Bytes::new());
        let mut recorder = Recorder::default();
        for i in 0..RECORDS {
            assert!(recorder.record(i as u64, &req, &empty));
        }
        assert_eq!(recorder.finish().unwrap().len(), RECORDS);
        assert!(!recorder.record(RECORDS as u64, &req, &empty));
        assert!(recorder.finish().is_err());

        let mut recorder = Recorder::default();
        let large = Response::builder()
            .header("content-type", "text/plain")
            .body(Bytes::from(vec![b'a'; BODY_LIMIT]))
            .unwrap();
        for i in 0..(LIMIT / BODY_LIMIT) - 1 {
            assert!(recorder.record(i as u64, &req, &large));
        }
        assert!(!recorder.record(100, &req, &large));
        assert!(!recorder.record(101, &req, &empty));
        assert!(recorder.finish().is_err());
    }

    #[test]
    fn nested_redirects_and_short_secret_names_are_redacted() {
        let req = Request::post("/reset/hidden?next=https%3A%2F%2Ftest%2F%3Fsig%3Dhidden")
            .header("Link", "<https://example.test/a?code=hidden>")
            .header("X-Client-Token", "hidden")
            .body(Bytes::from_static(
                br#"{"urls":["https://example.test/?key=hidden"],"id":7}"#,
            ))
            .unwrap();
        let encoded = serde_json::to_string(&Message::capture(&req)).unwrap();
        assert!(!encoded.contains("hidden"), "{encoded}");
        assert!(encoded.contains("id"));
    }

    #[test]
    fn embedded_reset_links_are_masked_in_form_values_and_json_keys_and_values() {
        let request = Request::post("/login?next=%2Freset%2Fhidden")
            .body(Bytes::from_static(
                br#"{"https://example.test/magic-link/hidden":1,"next":"%2Finvite%2Fhidden","safe":7}"#,
            )).unwrap();
        let captured = Message::capture(&request);
        assert_eq!(captured.target, "/login?next=%5Bredacted%5D");
        assert_eq!(captured.body.unwrap(), r#"{"next":"[redacted]","safe":7}"#);
        let form = Request::post("/")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Bytes::from_static(b"next=/activate/hidden&step=2"))
            .unwrap();
        assert_eq!(
            Message::capture(&form).body.unwrap(),
            "next=%5Bredacted%5D&step=2"
        );
    }

    #[test]
    fn opaque_and_malformed_messages_are_never_exported_as_text() {
        for (media, bytes) in [
            ("application/octet-stream", &b"\x01\x02PRIVATE"[..]),
            ("Application/Octet-Stream; version=1", br#"{"a":"PRIVATE"}"#),
            ("image/png", b"PRIVATE"),
            ("application/problem+json", b"{PRIVATE"),
            ("text/plain", b"\x01PRIVATE"),
            ("text/plain", b"\xffPRIVATE"),
        ] {
            let request = Request::post("/upload")
                .header(header::CONTENT_TYPE, media)
                .body(Bytes::from_static(bytes))
                .unwrap();
            let response = Response::builder()
                .header(header::CONTENT_TYPE, media)
                .body(Bytes::from_static(bytes))
                .unwrap();
            let mut recorder = Recorder::default();
            assert!(recorder.record(1, &request, &response));
            let tape = recorder.finish().unwrap();
            assert!(!serde_json::to_string(&tape).unwrap().contains("PRIVATE"));
            assert!(tape.exchanges[0].request.body.is_none());
            assert_eq!(tape.exchanges[0].response.body, MASK);
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "text/plain; charset=utf-8".parse().unwrap(),
        );
        assert_eq!(
            body(b"line one\nline two", &headers).unwrap(),
            "line one\nline two"
        );
    }

    #[test]
    fn opaque_posts_cannot_match_each_other_or_the_literal_marker() {
        let compressed = |bytes| {
            Request::post("/upload")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Bytes::from_static(bytes))
                .unwrap()
        };
        let first = compressed(b"hidden-first");
        let second = compressed(b"hidden-second");
        let literal = Request::post("/upload")
            .body(Bytes::from_static(b"[redacted]"))
            .unwrap();
        let mut recorder = Recorder::default();
        for (id, request) in [(1, &first), (2, &literal)] {
            assert!(recorder.record(id, request, &Response::new(Bytes::new())));
        }
        let bytes = serde_json::to_string(&recorder.finish().unwrap()).unwrap();
        assert!(!bytes.contains("hidden"));
        let tape: Cassette = serde_json::from_str(&bytes).unwrap();
        for request in [&first, &second, &literal] {
            assert!(tape.replay(0, request).is_err());
        }
        assert!(tape.replay(1, &second).is_err());
        assert!(tape.replay(1, &literal).is_ok());
    }

    #[test]
    fn signed_json_keys_are_omitted_without_overwriting_ordinary_fields() {
        let bytes = br#"{"links":[{"https://example.test/?sig=hidden":1,"/a?token=hidden":2,"id":7,"[redacted]":3}]}"#;
        let cleaned = body(bytes, &HeaderMap::new()).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&cleaned).unwrap(),
            serde_json::json!({"links":[{"id":7,"[redacted]":3}]})
        );
    }

    #[test]
    fn unsafe_locations_are_omitted_from_recording_and_rejected_on_import() {
        let req = Request::get("/").body(Bytes::new()).unwrap();
        for value in [
            "https://example.test/login",
            "//example.test/login",
            "/\\example.test/login",
            "/%5Cexample.test/login",
            "%2F%2Fexample.test/login",
            "javascript:alert(1)",
            "/reset/hidden",
            "/login?sig=hidden",
            "/login#access_token=hidden",
            "/login?next=%2Freset%3Fcode%3Dhidden",
            "/login?next=%2FresET%2Fhidden",
            "/login?next=https%3A%2F%2Ftest%2Fverify%2Fhidden",
        ] {
            let res = Response::builder()
                .status(302)
                .header(header::LOCATION, value)
                .body(Bytes::new())
                .unwrap();
            let mut recorder = Recorder::default();
            assert!(recorder.record(1, &req, &res));
            let mut tape = recorder.finish().unwrap();
            assert!(tape.exchanges[0].response.headers.is_empty(), "{value}");
            tape.exchanges[0]
                .response
                .headers
                .push(("Location".into(), value.into()));
            assert!(tape.validate().is_err(), "{value}");
        }
    }

    #[test]
    fn reject_invalid_imported_headers_on_both_sides_before_binding() {
        let req = Request::get("/").body(Bytes::new()).unwrap();
        let mut recorder = Recorder::default();
        assert!(recorder.record(1, &req, &Response::new(Bytes::new())));
        let clean = recorder.finish().unwrap();
        clean.validate().unwrap();
        for (key, value) in [
            ("Authorization", "secret"),
            ("X-Foo", "ok\r\nInjected: value"),
            ("space in name", "ok"),
            ("X-Foo", "https://example.test/a?sig=hidden"),
        ] {
            let mut tape = clean.clone();
            tape.exchanges[0]
                .request
                .headers
                .push((key.into(), value.into()));
            assert!(tape.validate().is_err(), "request {key}");
            let mut tape = clean.clone();
            tape.exchanges[0]
                .response
                .headers
                .push((key.into(), value.into()));
            assert!(tape.validate().is_err(), "response {key}");
        }
    }
}
