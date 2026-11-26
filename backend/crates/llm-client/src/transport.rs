//! Native trust roots adapted from nefor-provider-http; Bearer authentication
//! adapted from the nefor OpenAI provider. See LICENSE-nefor-MIT and README.

use std::time::Duration;

use reqwest::{Certificate, Client, RequestBuilder, Url, header};

use crate::ThinkError;

const MAX_BODY: usize = 2 * 1024 * 1024;

pub(crate) fn client() -> Result<Client, ThinkError> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(90));
    // Native roots are additive; reqwest's bundled WebPKI roots stay enabled.
    for root in rustls_native_certs::load_native_certs().certs {
        let certificate =
            Certificate::from_der(root.as_ref()).map_err(|_| ThinkError::ClientBuild)?;
        builder = builder.add_root_certificate(certificate);
    }
    builder.build().map_err(|_| ThinkError::ClientBuild)
}

pub(crate) fn endpoint(base: &str) -> Result<Url, ThinkError> {
    let invalid = ThinkError::Configuration("CYNOSURE_LLM_BASE_URL");
    let mut url =
        Url::parse(base).map_err(|_| ThinkError::Configuration("CYNOSURE_LLM_BASE_URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid);
    }
    url.path_segments_mut()
        .map_err(|_| invalid)?
        .pop_if_empty()
        .extend(["chat", "completions"]);
    Ok(url)
}

pub(crate) fn bearer(key: &str) -> Result<header::HeaderValue, ThinkError> {
    // Store a sensitive header, not an unsanitized error from RequestBuilder.
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(ThinkError::Configuration("CYNOSURE_LLM_API_KEY"));
    }
    let mut value = header::HeaderValue::from_str(&format!("Bearer {key}"))
        .map_err(|_| ThinkError::Configuration("CYNOSURE_LLM_API_KEY"))?;
    value.set_sensitive(true);
    Ok(value)
}

pub(crate) async fn read(post: RequestBuilder) -> Result<(bool, Vec<u8>), ThinkError> {
    fn transport_error(error: reqwest::Error) -> ThinkError {
        if error.is_timeout() {
            ThinkError::Timeout
        } else {
            ThinkError::Transport
        }
    }

    let mut response = post.send().await.map_err(transport_error)?;
    if !response.status().is_success() {
        return Err(ThinkError::HttpStatus(response.status().as_u16()));
    }
    let sse = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if chunk.len() > MAX_BODY - body.len() {
            return Err(ThinkError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok((sse, body))
}
