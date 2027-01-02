//! Authenticated loopback HTTP boundary for the browser Workspace.
//!
//! Routes are deliberately typed and finite. The OAuth callback is the only
//! route that does not require the Workspace session token; it is still bound
//! to the exact loopback Host and a single-use state transaction.

#![forbid(unsafe_code)]

use crate::git_host::GitProviderHost;
use base64::Engine;
use danai_core::git::PageRequest;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;
use url::Url;

const MAX_HEADER_BYTES: usize = 8 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_TOKEN_BYTES: usize = 256;
const OAUTH_CALLBACK_PATH: &str = "/v1/git/oauth/callback";

pub fn serve(bind: &str, allowed_origin: &str, token: &str) -> anyhow::Result<()> {
    let address: SocketAddr = bind.parse()?;
    if !address.ip().is_loopback() || !address.ip().is_ipv4() || address.port() == 0 {
        anyhow::bail!("DANAI host must bind to an IPv4 loopback IP address");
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

    let mut git_host = GitProviderHost::from_env(address)?;
    let listener = TcpListener::bind(address)?;
    println!("DANAI browser host listening on http://{address}");
    println!("Allowed Workspace origin: {allowed_origin}");
    println!("Health endpoint: http://{address}/v1/health");
    println!(
        "Git provider host configured providers: {}",
        git_host.configured_providers().join(",")
    );
    println!("Session token is configured; its value is not logged.");

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                if let Err(error) = handle_connection(
                    stream,
                    &address.to_string(),
                    allowed_origin,
                    token,
                    &mut git_host,
                ) {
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
    git_host: &mut GitProviderHost,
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
            return write_response(&mut stream, 400, "Bad Request", "{}", None);
        }
        request_bytes.extend_from_slice(&line);
        if request_bytes.len() > MAX_HEADER_BYTES {
            return write_response(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                "{}",
                None,
            );
        }
        if line == b"\r\n" {
            break;
        }
    }

    let request_text = match std::str::from_utf8(&request_bytes) {
        Ok(value) => value,
        Err(_) => return write_response(&mut stream, 400, "Bad Request", "{}", None),
    };
    let mut lines = request_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut request_parts = request_line.split_ascii_whitespace();
    let method = request_parts.next().unwrap_or_default();
    let target = request_parts.next().unwrap_or_default();
    let version = request_parts.next().unwrap_or_default();
    if request_parts.next().is_some()
        || version != "HTTP/1.1"
        || !target.starts_with('/')
        || target.starts_with("//")
    {
        return write_response(&mut stream, 400, "Bad Request", "{}", None);
    }

    let mut headers = BTreeMap::new();
    for line in lines.filter(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            return write_response(&mut stream, 400, "Bad Request", "{}", None);
        };
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() || headers.insert(name, value.trim().to_owned()).is_some() {
            return write_response(&mut stream, 400, "Bad Request", "{}", None);
        }
    }

    if headers.get("host").map(String::as_str) != Some(expected_host) {
        return write_response(&mut stream, 403, "Forbidden", "{}", None);
    }
    if headers.contains_key("transfer-encoding")
        || headers
            .get("content-length")
            .is_some_and(|length| length != "0")
    {
        return write_response(&mut stream, 400, "Bad Request", "{}", None);
    }

    let request_url = match Url::parse(&format!("http://{expected_host}{target}")) {
        Ok(url) => url,
        Err(_) => return write_response(&mut stream, 400, "Bad Request", "{}", None),
    };
    let path = request_url.path();
    let query = match parse_query(&request_url) {
        Ok(query) => query,
        Err(()) => return write_response(&mut stream, 400, "Bad Request", "{}", None),
    };

    // Provider redirects arrive as top-level browser navigations and normally
    // have no Origin header. The exact Host plus a single-use state is required.
    if path == OAUTH_CALLBACK_PATH {
        if method != "GET" {
            return write_response(&mut stream, 403, "Forbidden", "{}", None);
        }
        let redirect = match (query.get("state"), query.get("code")) {
            (Some(state), Some(code)) if !query.contains_key("error") => {
                match git_host.complete_callback(state, code) {
                    Ok(provider) => callback_redirect(allowed_origin, "connected", Some(&provider)),
                    Err(_) => callback_redirect(allowed_origin, "failed", None),
                }
            }
            (Some(state), _) => {
                let _ = git_host.cancel_callback(state);
                callback_redirect(allowed_origin, "failed", None)
            }
            _ => callback_redirect(allowed_origin, "failed", None),
        };
        return match redirect {
            Ok(url) => write_redirect(&mut stream, &url),
            Err(_) => write_response(&mut stream, 500, "Internal Server Error", "{}", None),
        };
    }

    if headers.get("origin").map(String::as_str) != Some(allowed_origin) {
        return write_response(&mut stream, 403, "Forbidden", "{}", None);
    }

    if method == "OPTIONS" {
        if !is_cors_route(path)
            || !headers
                .get("access-control-request-method")
                .is_some_and(|value| matches!(value.as_str(), "GET" | "POST"))
            || !headers
                .get("access-control-request-headers")
                .is_some_and(|value| {
                    value
                        .split(',')
                        .any(|header| header.trim().eq_ignore_ascii_case("x-danai-session-token"))
                })
        {
            return write_response(&mut stream, 403, "Forbidden", "{}", Some(allowed_origin));
        }
        return write_preflight(&mut stream, allowed_origin);
    }

    if !constant_time_equal(
        headers
            .get("x-danai-session-token")
            .map_or("", String::as_str)
            .as_bytes(),
        token.as_bytes(),
    ) {
        return write_response(&mut stream, 401, "Unauthorized", "{}", Some(allowed_origin));
    }

    match (method, path) {
        ("GET", "/v1/health") => write_response(
            &mut stream,
            200,
            "OK",
            r#"{"api_version":1,"name":"DANAI","status":"ready","capabilities":["health","git_oauth","git_accounts","git_repositories","git_repository_file"]}"#,
            Some(allowed_origin),
        ),
        ("GET", "/v1/git/providers") => {
            let providers = git_host.configured_providers();
            write_json(
                &mut stream,
                200,
                "OK",
                &json!({ "providers": providers }),
                allowed_origin,
            )
        }
        ("GET", "/v1/git/oauth/start") => {
            let Some(provider) = query.get("provider") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "provider_required" }),
                    allowed_origin,
                );
            };
            match git_host.begin_authorization(provider) {
                Ok(request) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({
                        "provider": provider,
                        "authorization_url": request.authorization_url,
                        "expires_at_unix_seconds": request.expires_at_unix_seconds,
                    }),
                    allowed_origin,
                ),
                Err(_) => write_json(
                    &mut stream,
                    503,
                    "Service Unavailable",
                    &json!({ "error": "provider_unavailable" }),
                    allowed_origin,
                ),
            }
        }
        ("GET", "/v1/git/accounts") => {
            let accounts = git_host.accounts();
            write_json(
                &mut stream,
                200,
                "OK",
                &json!({ "accounts": accounts }),
                allowed_origin,
            )
        }
        ("GET", "/v1/git/repositories") => {
            let Some(provider) = query.get("provider") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "provider_required" }),
                    allowed_origin,
                );
            };
            let page_size = match query.get("page_size") {
                Some(value) => match value.parse::<usize>() {
                    Ok(size) if (1..=PageRequest::MAX_PAGE_SIZE).contains(&size) => size,
                    _ => {
                        return write_json(
                            &mut stream,
                            400,
                            "Bad Request",
                            &json!({ "error": "invalid_page_size" }),
                            allowed_origin,
                        );
                    }
                },
                None => PageRequest::DEFAULT_PAGE_SIZE,
            };
            let cursor = query.get("cursor").cloned();
            match git_host.list_repositories(provider, page_size, cursor) {
                Ok(page) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({
                        "items": page.items,
                        "next_cursor": page.next_cursor,
                    }),
                    allowed_origin,
                ),
                Err(_) => write_json(
                    &mut stream,
                    502,
                    "Bad Gateway",
                    &json!({ "error": "provider_request_failed" }),
                    allowed_origin,
                ),
            }
        }
        ("GET", "/v1/git/repository/file") => {
            let Some(provider) = query.get("provider") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "provider_required" }),
                    allowed_origin,
                );
            };
            let Some(repository_id) = query.get("repository_id") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "repository_required" }),
                    allowed_origin,
                );
            };
            let Some(path) = query.get("path") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "path_required" }),
                    allowed_origin,
                );
            };
            let Some(revision) = query.get("revision") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "revision_required" }),
                    allowed_origin,
                );
            };
            let max_bytes = match query
                .get("max_bytes")
                .map(String::as_str)
                .unwrap_or("1048576")
                .parse::<usize>()
            {
                Ok(value) if (1..=1_048_576).contains(&value) => value,
                _ => {
                    return write_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "error": "invalid_max_bytes" }),
                        allowed_origin,
                    );
                }
            };
            match git_host.read_file(provider, repository_id, path, revision, max_bytes) {
                Ok(file) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({
                        "path": file.path,
                        "revision": file.revision,
                        "encoding": "base64",
                        "contents": base64::engine::general_purpose::STANDARD.encode(file.contents),
                    }),
                    allowed_origin,
                ),
                Err(_) => write_json(
                    &mut stream,
                    502,
                    "Bad Gateway",
                    &json!({ "error": "repository_read_failed" }),
                    allowed_origin,
                ),
            }
        }
        ("POST", "/v1/git/accounts/disconnect") => {
            let Some(provider) = query.get("provider") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "provider_required" }),
                    allowed_origin,
                );
            };
            match git_host.disconnect(provider) {
                Ok(()) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({ "provider": provider, "connected": false }),
                    allowed_origin,
                ),
                Err(_) => write_json(
                    &mut stream,
                    503,
                    "Service Unavailable",
                    &json!({ "error": "credential_store_unavailable" }),
                    allowed_origin,
                ),
            }
        }
        ("POST", "/v1/git/accounts/refresh") => {
            let Some(provider) = query.get("provider") else {
                return write_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "provider_required" }),
                    allowed_origin,
                );
            };
            match git_host.refresh(provider) {
                Ok(account) => write_json(
                    &mut stream,
                    200,
                    "OK",
                    &json!({ "account": account }),
                    allowed_origin,
                ),
                Err(_) => write_json(
                    &mut stream,
                    401,
                    "Unauthorized",
                    &json!({ "error": "reconnect_required" }),
                    allowed_origin,
                ),
            }
        }
        _ => write_response(&mut stream, 404, "Not Found", "{}", Some(allowed_origin)),
    }
}

fn parse_query(url: &Url) -> Result<HashMap<String, String>, ()> {
    let mut query = HashMap::new();
    for (key, value) in url.query_pairs() {
        if key.len() > 128
            || value.len() > 4096
            || query.insert(key.into_owned(), value.into_owned()).is_some()
        {
            return Err(());
        }
    }
    Ok(query)
}

fn is_cors_route(path: &str) -> bool {
    matches!(
        path,
        "/v1/health"
            | "/v1/git/providers"
            | "/v1/git/oauth/start"
            | "/v1/git/accounts"
            | "/v1/git/accounts/disconnect"
            | "/v1/git/accounts/refresh"
            | "/v1/git/repositories"
            | "/v1/git/repository/file"
    )
}

fn callback_redirect(
    allowed_origin: &str,
    status: &str,
    provider: Option<&str>,
) -> Result<String, url::ParseError> {
    let mut redirect = Url::parse(allowed_origin)?;
    {
        let mut pairs = redirect.query_pairs_mut();
        pairs.append_pair("git_status", status);
        if let Some(provider) = provider {
            pairs.append_pair("git_provider", provider);
        }
    }
    Ok(redirect.to_string())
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
        "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: x-danai-session-token\r\nVary: Origin\r\nCache-Control: no-store\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn write_redirect(stream: &mut TcpStream, location: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn write_json(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    payload: &Value,
    origin: &str,
) -> io::Result<()> {
    let body = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
    write_response(stream, status, reason, &body, Some(origin))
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
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n{cors}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

    #[test]
    fn request_query_rejects_duplicate_and_oversized_values() {
        let duplicate =
            Url::parse("http://127.0.0.1:8765/v1/git/accounts?provider=github&provider=gitlab")
                .expect("valid URL");
        assert!(parse_query(&duplicate).is_err());
        let valid =
            Url::parse("http://127.0.0.1:8765/v1/git/accounts?provider=github").expect("valid URL");
        assert_eq!(
            parse_query(&valid)
                .expect("query")
                .get("provider")
                .map(String::as_str),
            Some("github")
        );
    }

    #[test]
    fn callback_redirect_is_bound_to_configured_workspace_origin() {
        let url = Url::parse(
            &callback_redirect("http://127.0.0.1:8080", "connected", Some("github"))
                .expect("redirect"),
        )
        .expect("URL");
        assert_eq!(url.origin().ascii_serialization(), "http://127.0.0.1:8080");
        assert_eq!(
            url.query_pairs()
                .find(|(key, _)| key == "git_provider")
                .unwrap()
                .1,
            "github"
        );
    }
}
