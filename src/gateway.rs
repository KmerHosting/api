//! Signed calls to the product services (domains, email, shared hosting, LXC, KVM): the port of
//! `src/gateway.ts`.
//!
//! Every call carries the Supabase service-role key and an HMAC-SHA256 signature over
//! `timestamp.requestId.METHOD.path.sha256(body).productUserId` with `KMERHOSTING_GATEWAY_SECRET`.
//! A customer's API key or OAuth token is never forwarded.

use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use sha2::Sha256;

use crate::config::Config;
use crate::error::{ApiError, Error, Result};
use crate::js;
use crate::security::{hex, sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    Domain,
    Email,
    Hosting,
    Lxc,
    Kvm,
}

/// One call to a product service.
#[derive(Debug, Clone)]
pub struct GatewayCall<'a> {
    pub product: Product,
    pub product_user_id: &'a str,
    pub method: &'a str,
    pub path: &'a str,
    /// `None` sends no body (TypeScript `undefined`).
    pub body: Option<Value>,
}

/// A product answer: its status and its body, parsed as JSON when it is JSON, else the text itself.
#[derive(Debug, Clone, PartialEq)]
pub struct ProductResponse {
    pub status: u16,
    pub payload: Value,
}

fn base_url(config: &Config, product: Product) -> &str {
    match product {
        Product::Domain => &config.domain_api_url,
        Product::Email => &config.email_api_url,
        Product::Hosting => &config.hosting_api_url,
        Product::Lxc => &config.lxc_api_url,
        Product::Kvm => &config.kvm_api_url,
    }
}

/// The characters `encodeURIComponent` leaves alone: `A-Z a-z 0-9 - _ . ! ~ * ' ( )`.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// `encodeURIComponent(value)`.
pub fn encode_uri_component(value: &str) -> String {
    utf8_percent_encode(value, URI_COMPONENT).to_string()
}

/// HMAC-SHA256 of `value` with `secret`, as lower-case hex.
pub fn hmac_hex(secret: &str, value: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(value.as_bytes());
    hex(&mac.finalize().into_bytes())
}

/// The canonical string the product services verify.
pub fn canonical(timestamp: &str, request_id: &str, method: &str, path: &str, body_hash: &str, product_user_id: &str) -> String {
    [timestamp, request_id, &method.to_uppercase(), path, body_hash, product_user_id].join(".")
}

/// The URL of a call: LXC and KVM take the path as a `path` query parameter, the others append it.
pub fn target_url(config: &Config, product: Product, path: &str) -> String {
    match product {
        Product::Lxc | Product::Kvm => format!("{}?path={}", base_url(config, product), encode_uri_component(path)),
        _ => format!("{}{path}", base_url(config, product)),
    }
}

/// Sends a signed request to a product service.
pub async fn call_product(http: &reqwest::Client, config: &Config, call: GatewayCall<'_>) -> Result<ProductResponse> {
    let timestamp = (chrono::Utc::now().timestamp_millis().div_euclid(1000)).to_string();
    let request_id = uuid::Uuid::new_v4().to_string();
    let raw_body = call.body.as_ref().map(js::stringify).unwrap_or_default();
    let body_hash = sha256(&raw_body);
    let method = call.method.to_uppercase();
    let signature = hmac_hex(
        &config.gateway_secret,
        &canonical(&timestamp, &request_id, &method, call.path, &body_hash, call.product_user_id),
    );
    let target = target_url(config, call.product, call.path);
    let method = reqwest::Method::from_bytes(call.method.as_bytes()).map_err(|e| Error::internal(format!("Invalid method: {e}")))?;
    let mut request = http
        .request(method, target.as_str())
        .header("apikey", &config.service_role_key)
        .header("Authorization", format!("Bearer {}", config.service_role_key))
        .header("Content-Type", "application/json")
        .header("X-KmerHosting-Gateway-Timestamp", &timestamp)
        .header("X-KmerHosting-Gateway-Request-Id", &request_id)
        .header("X-KmerHosting-Gateway-User-Id", call.product_user_id)
        .header("X-KmerHosting-Gateway-Method", call.method.to_uppercase())
        .header("X-KmerHosting-Gateway-Signature", signature)
        .header("X-KmerHosting-Gateway-Body-Hash", &body_hash)
        .header("X-KmerHosting-Gateway-Path", call.path);
    if !raw_body.is_empty() {
        request = request.body(raw_body);
    }
    let response = request
        .send()
        .await
        .map_err(|e| Error::internal(format!("Product request failed: {e}")))?;
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| Error::internal(format!("Product response failed: {e}")))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    // Upstream text that is not JSON is deliberately preserved as a string.
    let payload = if text.is_empty() {
        Value::String(text)
    } else {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    };
    Ok(ProductResponse { status, payload })
}

/// The API error for a failed product answer: its own `error.code` and `error.message` when present,
/// its status when it is 4xx or 5xx (else 502), and a safe fallback otherwise.
pub fn product_error(response: &ProductResponse) -> ApiError {
    let error = response.payload.get("error");
    let field = |name: &str| error.and_then(|e| e.get(name)).filter(|v| js::truthy(Some(v))).map(js::string);
    ApiError::new(
        if (400..600).contains(&response.status) {
            response.status
        } else {
            502
        },
        field("code").unwrap_or_else(|| "product_request_failed".into()),
        field("message").unwrap_or_else(|| "The product service could not complete this request.".into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_like_encode_uri_component() {
        assert_eq!(
            encode_uri_component("/instances/a b/é?x=1&y"),
            "%2Finstances%2Fa%20b%2F%C3%A9%3Fx%3D1%26y"
        );
        assert_eq!(encode_uri_component("-_.!~*'()"), "-_.!~*'()");
    }

    #[test]
    fn signs_with_hmac_sha256() {
        // RFC 4231 test case 2.
        assert_eq!(
            hmac_hex("Jefe", "what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(canonical("1", "r", "post", "/p", "h", "u"), "1.r.POST./p.h.u");
    }

    #[test]
    fn maps_upstream_error_payloads_to_api_errors_without_losing_their_message() {
        let error = product_error(&ProductResponse {
            status: 422,
            payload: json!({ "error": { "code": "invalid_record", "message": "The DNS record is invalid." } }),
        });
        assert_eq!(error, ApiError::new(422, "invalid_record", "The DNS record is invalid."));
    }

    #[test]
    fn uses_a_safe_gateway_fallback_for_malformed_upstream_errors() {
        let error = product_error(&ProductResponse {
            status: 200,
            payload: json!("upstream text"),
        });
        assert_eq!(
            error,
            ApiError::new(
                502,
                "product_request_failed",
                "The product service could not complete this request."
            )
        );
        let empty = product_error(&ProductResponse {
            status: 503,
            payload: json!({ "error": { "code": "", "message": null } }),
        });
        assert_eq!((empty.status, empty.code.as_str()), (503, "product_request_failed"));
    }
}
