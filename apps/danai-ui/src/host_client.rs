//! Browser-side client for the authenticated local DANAI host.

#![forbid(unsafe_code)]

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

#[cfg(target_arch = "wasm32")]
async fn check_host(endpoint: &str, token: &str) -> Result<(), String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestInit, RequestMode, Response};

    let endpoint = validate_endpoint(endpoint)?;
    if token.len() < 32 || token.len() > 256 || token.chars().any(char::is_control) {
        return Err(
            "Enter the 32–256 byte session token printed/configured for the DANAI host.".to_owned(),
        );
    }

    let window = web_sys::window().ok_or_else(|| "Browser window is unavailable.".to_owned())?;
    let request_init = RequestInit::new();
    request_init.set_method("GET");
    request_init.set_mode(RequestMode::Cors);

    let request = Request::new_with_str_and_init(&format!("{endpoint}/v1/health"), &request_init)
        .map_err(js_error)?;
    request
        .headers()
        .set("x-danai-session-token", token)
        .map_err(js_error)?;

    let response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| "Could not reach the local DANAI host. Check that it is running and that the browser origin matches the host configuration.".to_owned())?
        .dyn_into::<Response>()
        .map_err(js_error)?;

    if !response.ok() {
        return Err(match response.status() {
            401 => "The DANAI host rejected the session token.".to_owned(),
            403 => "The DANAI host rejected this browser origin or host.".to_owned(),
            status => format!("The DANAI host returned HTTP {status}."),
        });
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
fn js_error(error: wasm_bindgen::JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| "Browser request setup failed.".to_owned())
}

#[cfg(all(test, target_arch = "wasm32"))]
mod tests {
    use super::*;

    #[test]
    fn endpoint_validation_rejects_non_loopback_and_ambiguous_urls() {
        assert_eq!(
            validate_endpoint("http://127.0.0.1:8765/").as_deref(),
            Ok("http://127.0.0.1:8765")
        );
        assert!(validate_endpoint("http://localhost:8765").is_ok());
        assert!(validate_endpoint("https://localhost:8765").is_err());
        assert!(validate_endpoint("http://example.com:8765").is_err());
        assert!(validate_endpoint("http://localhost:8765/path").is_err());
        assert!(validate_endpoint("http://user@localhost:8765").is_err());
    }
}
