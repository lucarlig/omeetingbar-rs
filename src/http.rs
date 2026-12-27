//! HTTPS with hard limits. No error text here carries a URL: a feed's URL is a
//! secret and a Google one holds a calendar id.

use std::time::Duration;

use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Error};

use crate::msg;

pub const MAX_BODY: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum Failure {
    Status(u16),
    Timeout,
    Network(String),
}

impl Failure {
    pub fn describe(&self) -> String {
        match self {
            Failure::Status(code) => format!("HTTP {code}"),
            Failure::Timeout => msg!("networkError", "timeout"),
            Failure::Network(detail) => msg!("networkError", detail),
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let detail = match error {
            Error::Timeout(_) => return Failure::Timeout,
            Error::Io(error) => {
                let kind = error.kind().to_string();
                // How a failed name lookup reads.
                let known = kind != "uncategorized error" && kind != "other error";
                return Failure::Network(if known { kind } else { "connection failed".into() });
            }
            Error::HostNotFound => "host not found",
            Error::RequireHttpsOnly(_) => "redirect to a page without https",
            Error::TooManyRedirects | Error::RedirectFailed => "bad redirect",
            Error::BodyExceedsLimit(_) => "answer too large",
            Error::Tls(_) | Error::Rustls(_) => "TLS",
            Error::BadUri(_) | Error::Http(_) => "invalid address",
            _ => "connection failed",
        };
        Failure::Network(detail.to_string())
    }
}

pub fn agent() -> Agent {
    Agent::config_builder()
        .https_only(true)
        .http_status_as_error(false)
        .user_agent("omeetingbar/2")
        .timeout_connect(Some(Duration::from_secs(10)))
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .new_agent()
}

type Answer = ureq::http::Response<ureq::Body>;

fn body(mut answer: Answer) -> Result<String, Failure> {
    let status = answer.status().as_u16();
    if status != 200 {
        return Err(Failure::Status(status));
    }
    Ok(answer.body_mut().with_config().limit(MAX_BODY).lossy_utf8(true).read_to_string()?)
}

pub fn get(agent: &Agent, url: &str, timeout: Duration) -> Result<String, Failure> {
    body(agent.get(url).config().timeout_global(Some(timeout)).build().call()?)
}

pub fn get_json(
    agent: &Agent,
    url: &str,
    query: &[(&str, &str)],
    token: &str,
    timeout: Duration,
) -> Result<Value, Failure> {
    let request =
        agent.get(url).query_pairs(query.iter().copied()).header("Authorization", format!("Bearer {token}"));
    let text = body(request.config().timeout_global(Some(timeout)).build().call()?)?;
    parse(&text)
}

/// Posts a form. The status comes back beside the answer: Google explains a
/// refused login in the body of a 400.
pub fn post_form(agent: &Agent, url: &str, form: &[(&str, &str)]) -> Result<(u16, Value), Failure> {
    let request = agent.post(url).config().timeout_global(Some(Duration::from_secs(15))).build();
    let mut answer = request.send_form(form.iter().copied())?;
    let text = answer.body_mut().with_config().limit(64 * 1024).read_to_string()?;
    Ok((answer.status().as_u16(), serde_json::from_str(&text).unwrap_or_default()))
}

fn parse(text: &str) -> Result<Value, Failure> {
    serde_json::from_str(text).map_err(|_| Failure::Network("invalid JSON".into()))
}
