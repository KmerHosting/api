//! Signed calls to the dashboard Edge Functions, made for the owner of an API key or OAuth token.
//!
//! The dashboard functions accept these calls only when they come with a valid "API delegation"
//! signature, and only for the routes they allow through the API. The signature is an HMAC-SHA256
//! with `KMERHOSTING_GATEWAY_SECRET` over
//! `timestamp.requestId.POST./function/route.sha256(body).userId`, where `route` is the URL suffix,
//! or the `?path=` value for the functions that route on it. The request id can be used once.
//!
//! No Supabase key is sent: the function knows the caller from the signature alone. The internal
//! bypass header of the dashboard functions is never sent either.

use axum::body::Bytes;
use serde_json::Value;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::gateway::{encode_uri_component, hmac_hex};
use crate::js;
use crate::security::sha256;

/// How a function reads its route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routing {
    /// The route is the URL suffix after the function name (`/functions/v1/dashboard-auth/account/summary`).
    Suffix,
    /// The route is the `?path=` query parameter (`dashboard-spaceship-provider`, `dashboard-service-inventory-v2`).
    Query,
}

/// One call to a dashboard function.
#[derive(Debug, Clone)]
pub struct FunctionCall {
    pub function: &'static str,
    /// `/account/summary`, or `/` for functions routed by a body field.
    pub route: String,
    pub routing: Routing,
    pub body: Value,
}

/// A function's answer: its status, its body (JSON when it is JSON), and the raw bytes and content type.
#[derive(Debug, Clone)]
pub struct FunctionResponse {
    pub status: u16,
    pub payload: Value,
    pub bytes: Bytes,
    pub content_type: Option<String>,
}

/// The route the function verifies: `/function` followed by the route, without a trailing slash
/// for suffix-routed functions (`/` alone stays).
pub fn canonical_route(function: &str, route: &str, routing: Routing) -> String {
    match routing {
        Routing::Query => format!("/{function}{route}"),
        Routing::Suffix => {
            let trimmed = route.trim_end_matches('/');
            format!("/{function}{}", if trimmed.is_empty() { "/" } else { trimmed })
        }
    }
}

/// The function URL of a call.
pub fn function_url(config: &Config, call: &FunctionCall) -> String {
    let base = format!("{}/functions/v1/{}", config.supabase_url, call.function);
    match call.routing {
        Routing::Query => format!("{base}?path={}", encode_uri_component(&call.route)),
        Routing::Suffix if call.route == "/" => base,
        Routing::Suffix => format!("{base}{}", call.route),
    }
}

/// `timestamp.requestId.METHOD.route.bodyHash.userId`.
pub fn canonical(timestamp: &str, request_id: &str, route: &str, body_hash: &str, user_id: &str) -> String {
    [timestamp, request_id, "POST", route, body_hash, user_id].join(".")
}

/// Sends a signed call for `user_id`. `api_request_id` is the API's own request id, kept in the audit trail.
pub async fn call_function(
    http: &reqwest::Client,
    config: &Config,
    user_id: &str,
    api_request_id: &str,
    call: &FunctionCall,
) -> Result<FunctionResponse> {
    let timestamp = crate::security::now_ms().div_euclid(1000).to_string();
    let request_id = uuid::Uuid::new_v4().to_string();
    let raw_body = js::stringify(&call.body);
    let body_hash = sha256(&raw_body);
    let route = canonical_route(call.function, &call.route, call.routing);
    let signature = hmac_hex(
        &config.gateway_secret,
        &canonical(&timestamp, &request_id, &route, &body_hash, user_id),
    );
    let response = http
        .post(function_url(config, call))
        .header("Content-Type", "application/json")
        .header("X-KmerHosting-Api-Delegation", "1")
        .header("X-KmerHosting-Gateway-Timestamp", &timestamp)
        .header("X-KmerHosting-Gateway-Request-Id", &request_id)
        .header("X-KmerHosting-Gateway-User-Id", user_id)
        .header("X-KmerHosting-Gateway-Body-Hash", &body_hash)
        .header("X-KmerHosting-Gateway-Signature", signature)
        .header("X-KmerHosting-Api-Request-Id", api_request_id)
        .body(raw_body)
        .send()
        .await
        .map_err(|e| Error::internal(format!("Dashboard function request failed: {e}")))?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let bytes = response
        .bytes()
        .await
        .map_err(|e| Error::internal(format!("Dashboard function response failed: {e}")))?;
    let text = String::from_utf8_lossy(&bytes);
    let payload = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.into_owned()))
    };
    Ok(FunctionResponse {
        status,
        payload,
        bytes,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_the_route_the_function_reads() {
        assert_eq!(
            canonical_route("dashboard-auth", "/account/summary/", Routing::Suffix),
            "/dashboard-auth/account/summary"
        );
        assert_eq!(canonical_route("partner-program", "/", Routing::Suffix), "/partner-program/");
        assert_eq!(
            canonical_route("dashboard-product-gateway", "", Routing::Suffix),
            "/dashboard-product-gateway/"
        );
        assert_eq!(
            canonical_route("dashboard-spaceship-provider", "/dns/list", Routing::Query),
            "/dashboard-spaceship-provider/dns/list"
        );
        assert_eq!(canonical("1", "r", "/f/", "h", "u"), "1.r.POST./f/.h.u");
    }
}
