//! Authenticated loopback HTTP boundary for the browser Workspace.
//!
//! This first host slice exposes health only. It does not expose model, repository,
//! filesystem, worker, or execution operations.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

const MAX_HEADER_BYTES: usize = 8 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_TOKEN_BYTES: usize = 256;

pub fn serve(bind: &str, allowed_origin: &str, token: &str) -> anyhow::Result<()> {
    let address: SocketAddr = bind.parse()?;
    if !address.ip().is_loopback() || address.port() == 0 {
        anyhow::bail!("DANAI host must bind to a loopback IP address");
    }
    validate_origin(allowed_origin)?;
    if token.len() < 32
        || token.len() > MAX_TOKEN_BYTES
        || token
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        anyhow::bail!("DANAI_HOST_TOKEN must be 32–256 non-whitespace bytes");
    }

    let listener = TcpListener::bind(address)?;
    println!("DANAI browser host listening on http://{address}");
    println!("Allowed Workspace origin: {allowed_origin}");
    println!("Health endpoint: http://{address}/v1/health");
    println!("Session token is configured; its value is not logged.");

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                if let Err(error) =
                    handle_connection(stream, &address.to_string(), allowed_origin, token)
                {
                    eprintln!("DANAI host rejected a request: {error}");
                }
            }
            Err(error) => eprintln!("DANAI host accept failed: {error}"),
        }
    }
    Ok(())
}

fn validate_origin(origin: &str) -> anyhow::Result<()> {
    let authority = origin
        .strip_prefix("http://")
        .ok_or_else(|| anyhow::anyhow!("Workspace origin must use http:// on loopback"))?;
    if authority.is_empty() || authority.contains(['/', '?', '#', '@']) {
        anyhow::bail!("Workspace origin must be an exact loopback origin without a path");
    }
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| anyhow::anyhow!("Workspace origin must include an explicit port"))?;
    if !matches!(host, "127.0.0.1" | "localhost")
        || port.parse::<u16>().map_or(true, |value| value == 0)
    {
        anyhow::bail!("Workspace origin must use localhost or 127.0.0.1 with a valid port");
    }
    Ok(())
}

fn handle_connection(
    mut stream: TcpStream,
    expected_host: &str,
    allowed_origin: &str,
    token: &str,
) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    let reader_stream = stream.try_clone()?;
    let mut reader = BufReader::new(reader_stream).take((MAX_HEADER_BYTES + 1) as u64);
    let mut request_bytes = Vec::new();
    loop {
        let mut line = Vec::new();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            return write_response(&mut stream, 400, "Bad Request", "", None);
        }
        request_bytes.extend_from_slice(&line);
        if request_bytes.len() > MAX_HEADER_BYTES {
            return write_response(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                "",
                None,
            );
        }
        if line == b"\r\n" {
            break;
        }
    }

    let request_text = match std::str::from_utf8(&request_bytes) {
        Ok(value) => value,
        Err(_) => return write_response(&mut stream, 400, "Bad Request", "", None),
    };
    let mut lines = request_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut request_parts = request_line.split_ascii_whitespace();
    let method = request_parts.next().unwrap_or_default();
    let path = request_parts.next().unwrap_or_default();
    let version = request_parts.next().unwrap_or_default();
    if request_parts.next().is_some() || version != "HTTP/1.1" {
        return write_response(&mut stream, 400, "Bad Request", "", None);
    }

    let mut headers = BTreeMap::new();
    for line in lines.filter(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            return write_response(&mut stream, 400, "Bad Request", "", None);
        };
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() || headers.insert(name, value.trim().to_owned()).is_some() {
            return write_response(&mut stream, 400, "Bad Request", "", None);
        }
    }

    if headers.get("host").map(String::as_str) != Some(expected_host) {
        return write_response(&mut stream, 403, "Forbidden", "", None);
    }
    if headers.get("origin").map(String::as_str) != Some(allowed_origin) {
        return write_response(&mut stream, 403, "Forbidden", "", None);
    }
    if headers.contains_key("transfer-encoding")
        || headers
            .get("content-length")
            .is_some_and(|length| length != "0")
    {
        return write_response(&mut stream, 400, "Bad Request", "", Some(allowed_origin));
    }

    if method == "OPTIONS" {
        if path != "/v1/health"
            || headers
                .get("access-control-request-method")
                .map(String::as_str)
                != Some("GET")
            || !headers
                .get("access-control-request-headers")
                .is_some_and(|value| {
                    value
                        .split(',')
                        .any(|header| header.trim().eq_ignore_ascii_case("x-danai-session-token"))
                })
        {
            return write_response(&mut stream, 403, "Forbidden", "", Some(allowed_origin));
        }
        return write_preflight(&mut stream, allowed_origin);
    }

    if method != "GET" || path != "/v1/health" {
        return write_response(&mut stream, 404, "Not Found", "", Some(allowed_origin));
    }
    if !constant_time_equal(
        headers
            .get("x-danai-session-token")
            .map_or("", String::as_str)
            .as_bytes(),
        token.as_bytes(),
    ) {
        return write_response(&mut stream, 401, "Unauthorized", "", Some(allowed_origin));
    }

    write_response(
        &mut stream,
        200,
        "OK",
        r#"{"api_version":1,"name":"DANAI","status":"ready","capabilities":["health"]}"#,
        Some(allowed_origin),
    )
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    let max_len = left.len().max(right.len());
    for index in 0..max_len {
        difference |= usize::from(
            left.get(index).copied().unwrap_or_default()
                ^ right.get(index).copied().unwrap_or_default(),
        );
    }
    difference == 0
}

fn write_preflight(stream: &mut TcpStream, origin: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Methods: GET, OPTIONS\r\nAccess-Control-Allow-Headers: x-danai-session-token\r\nVary: Origin\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
    origin: Option<&str>,
) -> io::Result<()> {
    let cors = origin.map_or_else(String::new, |value| {
        format!("Access-Control-Allow-Origin: {value}\r\nVary: Origin\r\n")
    });
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{cors}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_loopback_origins_with_ports_are_accepted() {
        assert!(validate_origin("http://127.0.0.1:8080").is_ok());
        assert!(validate_origin("http://localhost:8080").is_ok());
        assert!(validate_origin("https://localhost:8080").is_err());
        assert!(validate_origin("http://0.0.0.0:8080").is_err());
        assert!(validate_origin("http://localhost:8080/path").is_err());
        assert!(validate_origin("http://localhost").is_err());
    }

    #[test]
    fn token_comparison_requires_equal_bytes() {
        assert!(constant_time_equal(b"session-secret", b"session-secret"));
        assert!(!constant_time_equal(b"session-secret", b"session-secret-x"));
        assert!(!constant_time_equal(b"session-secret", b"other-secret"));
    }
}
