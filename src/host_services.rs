//! Services the embedding application provides to the MCP server and hooks.
//!
//! The server and hook logic in this crate are shared by every front end (the
//! `tokensave` CLI, the agent plugins). A few behaviours belong to
//! the application rather than to the shared layer: anything that reaches the
//! network (savings telemetry, release checks, online advisory lookups) and
//! integrations with application features (the `tokensave monitor` feed, the
//! Caveman skill detection). They are reached through [`HostServices`].
//!
//! The host registers its implementation once, at startup, with [`install`],
//! before it constructs a server or runs a hook. A process that installs
//! nothing gets [`NoHostServices`]: every network-backed behaviour is off and
//! every integration is absent, so the shared layer never reaches the network
//! on its own.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;

use crate::user_config::UserConfig;

/// HTTP method of a [`HttpJsonRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

/// A bounded JSON request issued on behalf of the shared layer.
///
/// The host must not follow redirects, must stop reading after
/// `max_response_bytes`, and must give up after `timeout`.
#[derive(Debug, Clone, Copy)]
pub struct HttpJsonRequest<'a> {
    pub method: HttpMethod,
    pub url: &'a str,
    /// Request body, sent as JSON. Only used with [`HttpMethod::Post`].
    pub body: Option<&'a Value>,
    pub timeout: Duration,
    pub max_response_bytes: u64,
}

/// Why a [`HttpJsonRequest`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpJsonError {
    /// The request could not be sent or returned an error status.
    Request,
    /// The response body was not JSON or exceeded `max_response_bytes`.
    Body,
}

/// Application services used by the shared MCP server and hooks.
///
/// Every method has a default that disables the behaviour, so a host only
/// implements what it supports.
pub trait HostServices: Send + Sync {
    /// Whether anonymous token-savings telemetry may be uploaded.
    fn telemetry_enabled(&self) -> bool {
        false
    }

    /// Whether the pending savings in `config` are due for upload at `now`.
    fn upload_is_due(&self, _config: &UserConfig, _now: i64) -> bool {
        false
    }

    /// Uploads `amount` pending tokens. Returns `Some` on success.
    fn flush_pending(&self, _amount: u64) -> Option<u64> {
        None
    }

    /// Whether the server may check for a newer release of the host.
    fn update_check_enabled(&self) -> bool {
        false
    }

    /// Fetches the latest released version of the host. Blocking.
    fn fetch_latest_version(&self) -> Option<String> {
        None
    }

    /// The agent-facing notice for `latest`, or `None` when the running host
    /// is current or the notice does not apply.
    fn update_notice(&self, _latest: &str) -> Option<String> {
        None
    }

    /// Whether the server's instructions should include the Caveman
    /// cooperation paragraph for `project`.
    fn caveman_cooperation_enabled(&self, _project: Option<&Path>) -> bool {
        false
    }

    /// Records a tool call for a live activity feed. Best-effort.
    fn record_tool_call(
        &self,
        _project_root: &Path,
        _prefix: &str,
        _tool_name: &str,
        _delta: u64,
        _before: u64,
    ) {
    }

    /// Performs a bounded JSON HTTP request. Blocking.
    ///
    /// Returns `None` when the host offers no network access, which callers
    /// report as an unavailable online lookup rather than as a failure.
    fn http_json(&self, _request: HttpJsonRequest<'_>) -> Option<Result<Value, HttpJsonError>> {
        None
    }

    /// Estimates the US dollars that `saved_tokens` input tokens are worth,
    /// for `tokensave_gain`. `None` leaves the estimate out: pricing data is
    /// the host's, and may need the network to stay current.
    fn estimate_usd_saved(&self, _saved_tokens: u64) -> Option<f64> {
        None
    }
}

/// The services of a host that installed none: offline, no integrations.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoHostServices;

impl HostServices for NoHostServices {}

static HOST_SERVICES: OnceLock<Box<dyn HostServices>> = OnceLock::new();

/// Registers the host's services. Only the first call takes effect; returns
/// whether this call registered them.
pub fn install(services: Box<dyn HostServices>) -> bool {
    HOST_SERVICES.set(services).is_ok()
}

/// The registered services, or [`NoHostServices`] when none were installed.
pub fn get() -> &'static dyn HostServices {
    static NONE: NoHostServices = NoHostServices;
    HOST_SERVICES.get().map_or(&NONE, Box::as_ref)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_services_are_offline_and_inert() {
        let services = NoHostServices;
        assert!(!services.telemetry_enabled());
        assert!(!services.update_check_enabled());
        assert!(services.fetch_latest_version().is_none());
        assert!(services.flush_pending(1).is_none());
        assert!(!services.caveman_cooperation_enabled(None));
        let request = HttpJsonRequest {
            method: HttpMethod::Get,
            url: "https://example.invalid",
            body: None,
            timeout: Duration::from_secs(1),
            max_response_bytes: 1,
        };
        assert!(services.http_json(request).is_none());
        assert!(services.estimate_usd_saved(1_000).is_none());
    }
}
