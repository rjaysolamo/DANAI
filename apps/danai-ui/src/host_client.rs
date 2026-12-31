//! Browser-side client for the authenticated local DANAI host.
//!
//! Session tokens remain in this page's memory. OAuth opens a separate
//! top-level window so navigating to the provider does not discard the token
//! held by the Workspace page.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsCast;

pub fn connect(
    endpoint: String,
    token: String,
    on_result: impl FnOnce(Result<(), String>) + 'static,
) {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        on_result(check_host(&endpoint, &token).await);
    });

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (endpoint, token);
        on_result(Err(
            "The browser host connection is available only in the WebAssembly build.".to_owned(),
        ));
    }
}

pub fn fetch_accounts(
    endpoint: String,
    token: String,
    on_result: impl FnOnce(Result<String, String>) + 'static,
) {
    api_request(
        endpoint,
        token,
        "/v1/git/accounts".to_owned(),
        "GET".to_owned(),
        on_result,
    );
}

pub fn fetch_repositories(
    endpoint: String,
    token: String,
    provider: String,
    on_result: impl FnOnce(Result<String, String>) + 'static,
) {
    let provider = match provider.as_str() {
        "github" | "gitlab" => provider,
        _ => {
            on_result(Err("Unsupported Git provider.".to_owned()));
            return;
        }
    };
    let path = format!("/v1/git/repositories?provider={provider}&page_size=50");
    api_request(endpoint, token, path, "GET".to_owned(), on_result);
}

pub fn disconnect_provider(
    endpoint: String,
    token: String,
    provider: String,
    on_result: impl FnOnce(Result<(), String>) + 'static,
) {
    let provider = match provider.as_str() {
        "github" | "gitlab" => provider,
        _ => {
            on_result(Err("Unsupported Git provider.".to_owned()));
            return;
        }
    };
    api_request(
        endpoint,
        token,
        format!("/v1/git/accounts/disconnect?provider={provider}"),
        "POST".to_owned(),
        move |result| on_result(result.map(|_| ())),
    );
}

pub fn refresh_provider(
    endpoint: String,
    token: String,
    provider: String,
    on_result: impl FnOnce(Result<String, String>) + 'static,
) {
    let provider = match provider.as_str() {
        "github" | "gitlab" => provider,
        _ => {
            on_result(Err("Unsupported Git provider.".to_owned()));
            return;
        }
    };
    api_request(
        endpoint,
        token,
        format!("/v1/git/accounts/refresh?provider={provider}"),
        "POST".to_owned(),
        on_result,
    );
}

pub fn start_oauth(
    endpoint: String,
    token: String,
    provider: String,
    on_result: impl FnOnce(Result<(), String>) + 'static,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let provider = match provider.as_str() {
            "github" | "gitlab" => provider,
            _ => {
                on_result(Err("Unsupported Git provider.".to_owned()));
                return;
            }
        };

        let window = match web_sys::window() {
            Some(window) => window,
            None => {
                on_result(Err("Browser window is unavailable.".to_owned()));
                return;
            }
        };
        let popup = match window.open_with_url("about:blank") {
            Ok(Some(popup)) => popup,
            Ok(None) => {
                on_result(Err("The browser blocked the OAuth popup.".to_owned()));
                return;
            }
            Err(error) => {
                on_result(Err(js_error(error)));
                return;
            }
        };

        let path = format!("/v1/git/oauth/start?provider={provider}");
        api_request(endpoint, token, path, "GET".to_owned(), move |result| {
            let response = match result {
                Ok(response) => response,
                Err(error) => {
                    let _ = popup.close();
                    on_result(Err(error));
                    return;
                }
            };
            let authorization = match serde_json::from_str::<OAuthStartResponse>(&response) {
                Ok(authorization) => authorization,
                Err(_) => {
                    let _ = popup.close();
                    on_result(Err(
                        "The local host returned an invalid OAuth response.".to_owned()
                    ));
                    return;
                }
            };
            if !valid_authorization_url(&authorization.authorization_url, &provider) {
                let _ = popup.close();
                on_result(Err(
                    "The OAuth authorization URL failed validation.".to_owned()
                ));
                return;
            }
            match popup.location().set_href(&authorization.authorization_url) {
                Ok(()) => on_result(Ok(())),
                Err(error) => {
                    let _ = popup.close();
                    on_result(Err(js_error(error)));
                }
            }
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (endpoint, token, provider);
        on_result(Err(
            "OAuth account connections are available only in the WebAssembly build.".to_owned(),
        ));
    }
}

#[cfg(target_arch = "wasm32")]
#[derive(serde::Deserialize)]
struct OAuthStartResponse {
    authorization_url: String,
}

#[cfg(target_arch = "wasm32")]
async fn check_host(endpoint: &str, token: &str) -> Result<(), String> {
    let endpoint = validate_endpoint(endpoint)?;
    validate_token(token)?;

    let response = fetch_response(&endpoint, token, "/v1/health", "GET").await?;
    if !response.ok() {
        return Err(match response.status() {
            401 => "The DANAI host rejected the session token.".to_owned(),
            403 => "The DANAI host rejected this browser origin or host.".to_owned(),
            status => format!("The DANAI host returned HTTP {status}."),
        });
    }
    Ok(())
}

fn api_request(
    endpoint: String,
    token: String,
    path: String,
    method: String,
    on_result: impl FnOnce(Result<String, String>) + 'static,
) {
    #[cfg(target_arch = "wasm32")]
    wasm_bindgen_futures::spawn_local(async move {
        let result = async {
            let endpoint = validate_endpoint(&endpoint)?;
            validate_token(&token)?;
            let response = fetch_response(&endpoint, &token, &path, &method).await?;
            let status = response.status();
            let body = wasm_bindgen_futures::JsFuture::from(
                response.text().map_err(js_error)?,
            )
            .await
            .map_err(|_| "Could not read the local DANAI host response.".to_owned())?
            .as_string()
            .unwrap_or_default();
            if !response.ok() {
                return Err(match status {
                    401 => "The local DANAI host requires reconnection or reauthorization.".to_owned(),
                    403 => "The local DANAI host rejected this browser origin.".to_owned(),
                    404 => "The requested Git provider resource was not found.".to_owned(),
                    502 => "The Git provider request failed. Check account access and try again.".to_owned(),
                    503 => "The Git provider is not configured or the host credential store is unavailable.".to_owned(),
                    _ => format!("The local DANAI host returned HTTP {status}."),
                });
            }
            Ok(body)
        }
        .await;
        on_result(result);
    });

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (endpoint, token, path, method);
        on_result(Err(
            "The local DANAI host API is available only in the WebAssembly build.".to_owned(),
        ));
    }
}

#[cfg(target_arch = "wasm32")]
async fn fetch_response(
    endpoint: &str,
    token: &str,
    path: &str,
    method: &str,
) -> Result<web_sys::Response, String> {
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestInit, RequestMode, Response};

    let window = web_sys::window().ok_or_else(|| "Browser window is unavailable.".to_owned())?;
    let request_init = RequestInit::new();
    request_init.set_method(method);
    request_init.set_mode(RequestMode::Cors);

    let request = Request::new_with_str_and_init(&format!("{endpoint}{path}"), &request_init)
        .map_err(js_error)?;
    request
        .headers()
        .set("x-danai-session-token", token)
        .map_err(js_error)?;

    JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| "Could not reach the local DANAI host. Check that it is running and that the browser origin matches the host configuration.".to_owned())?
        .dyn_into::<Response>()
        .map_err(js_error)
}

#[cfg(target_arch = "wasm32")]
fn validate_token(token: &str) -> Result<(), String> {
    if token.len() < 32 || token.len() > 256 || token.chars().any(char::is_control) {
        return Err(
            "Enter the 32–256 byte session token configured for the DANAI host.".to_owned(),
        );
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn validate_endpoint(endpoint: &str) -> Result<String, String> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    let authority = endpoint.strip_prefix("http://").ok_or_else(|| {
        "Use a local http://127.0.0.1:PORT or http://localhost:PORT endpoint.".to_owned()
    })?;
    if authority.contains(['/', '?', '#', '@']) {
        return Err(
            "The host endpoint must not contain a path, query, fragment, or credentials."
                .to_owned(),
        );
    }
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| "The local host endpoint must include a port.".to_owned())?;
    if !matches!(host, "127.0.0.1" | "localhost")
        || port.parse::<u16>().map_or(true, |value| value == 0)
    {
        return Err("Only localhost or 127.0.0.1 with a valid port is allowed.".to_owned());
    }
    Ok(endpoint.to_owned())
}

#[cfg(target_arch = "wasm32")]
fn valid_authorization_url(value: &str, provider: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    match provider {
        "github" => url.host_str() == Some("github.com") && url.path() == "/login/oauth/authorize",
        "gitlab" => url.path().ends_with("/oauth/authorize"),
        _ => false,
    }
}

#[cfg(target_arch = "wasm32")]
fn js_error(error: wasm_bindgen::JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| "Browser request setup failed.".to_owned())
}
