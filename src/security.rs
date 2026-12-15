//! Credential parsing, hashing, scope and IPv4 checks: the port of `src/security.ts`.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::ApiError;
use crate::js;

static BEARER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^Bearer\s+(kh_(?:live|oauth)_[A-Za-z0-9_-]+)$").expect("bearer regex"));
static IPV4: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])(?:\.(?:25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])){3}$").expect("ipv4 regex")
});

/// Scopes whose operations also require the caller's IPv4 to be on the key's allowlist.
pub const DANGEROUS_SCOPES: [&str; 14] = [
    "lxc:power:write",
    "lxc:snapshots:write",
    "lxc:credentials:write",
    "lxc:reinstall",
    "lxc:terminal:access",
    "kvm:power:write",
    "kvm:snapshots:write",
    "kvm:credentials:write",
    "charges:write",
    "orders:write",
    "domains:transfer:write",
    "email:credentials:write",
    "hosting:credentials:write",
    "affiliate:payouts:write",
];

/// Every scope a credential can hold (the dashboard offers the same list).
pub const KNOWN_SCOPES: [&str; 38] = [
    "account:read",
    "account:usage:read",
    "account:write",
    "services:read",
    "support:read",
    "support:write",
    "billing:read",
    "billing:write",
    "orders:write",
    "domains:read",
    "domains:write",
    "domains:dns:write",
    "domains:transfer:write",
    "email:read",
    "email:write",
    "email:credentials:write",
    "hosting:read",
    "hosting:write",
    "hosting:panel:access",
    "hosting:credentials:write",
    "reseller:read",
    "reseller:write",
    "affiliate:read",
    "affiliate:write",
    "affiliate:payouts:write",
    "lxc:read",
    "lxc:power:write",
    "lxc:snapshots:write",
    "lxc:credentials:write",
    "lxc:reinstall",
    "lxc:terminal:access",
    "lxc:subscription:write",
    "kvm:read",
    "kvm:power:write",
    "kvm:snapshots:write",
    "kvm:credentials:write",
    "kvm:subscription:write",
    "charges:write",
];

/// The `kh_live_...` API key or `kh_oauth_...` token of an `Authorization: Bearer` header.
pub fn extract_bearer_credential(header: Option<&str>) -> Result<String, ApiError> {
    header.and_then(|h| BEARER.captures(h)).map(|c| c[1].to_string()).ok_or_else(|| {
        ApiError::new(
            401,
            "invalid_token",
            "Use Authorization: Bearer KMERHOSTING_API_KEY or an OAuth access token.",
        )
    })
}

/// Like [`extract_bearer_credential`], but only a `kh_live_` API key is accepted.
pub fn extract_bearer_key(header: Option<&str>) -> Result<String, ApiError> {
    let credential = extract_bearer_credential(header)?;
    if !credential.starts_with("kh_live_") {
        return Err(ApiError::new(401, "invalid_api_key", "Use a kh_live_ API key for this operation."));
    }
    Ok(credential)
}

/// Lower-case hexadecimal of a byte string.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of the UTF-8 bytes of `value`, as lower-case hex (KmerHosting stores key hashes this way).
pub fn sha256(value: &str) -> String {
    hex(&Sha256::digest(value.as_bytes()))
}

/// `scopes.includes(scope)`, else `403 insufficient_scope`.
pub fn require_scope(scopes: &[Value], scope: &str) -> Result<(), ApiError> {
    if scopes.iter().any(|s| s.as_str() == Some(scope)) {
        Ok(())
    } else {
        Err(ApiError::new(
            403,
            "insufficient_scope",
            format!("This credential requires the {scope} scope."),
        ))
    }
}

/// `Date.parse(text)` for the timestamp formats PostgREST returns, in milliseconds since the epoch.
/// An unparseable text gives `None` (JavaScript's `NaN`), which never counts as expired.
pub fn parse_date_ms(text: &str) -> Option<i64> {
    // An RFC 3339 / ISO 8601 instant with an offset ("2026-01-01T00:00:00Z", "2026-01-01 00:00:00+00").
    if let Ok(t) = text.parse::<jiff::Timestamp>() {
        return Some(t.as_millisecond());
    }
    // A date alone is UTC midnight; a date-time without an offset is local time (the server runs in UTC).
    if text.len() == 10
        && let Ok(d) = text.parse::<jiff::civil::Date>()
    {
        return jiff::tz::Offset::UTC
            .to_timestamp(d.to_datetime(jiff::civil::Time::midnight()))
            .ok()
            .map(|t| t.as_millisecond());
    }
    if let Ok(t) = text.parse::<jiff::civil::DateTime>() {
        return jiff::tz::Offset::UTC.to_timestamp(t).ok().map(|t| t.as_millisecond());
    }
    None
}

/// `Date.now()`.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `Date.parse(value) <= Date.now()` for a JSON value (a non-string is converted with `String()` first).
fn expired(value: &Value) -> bool {
    parse_date_ms(&js::string(value)).is_some_and(|t| t <= now_ms())
}

/// An API key row is usable only when it is not revoked, not disabled, has an expiry and is not expired.
pub fn assert_active_key(key: &serde_json::Map<String, Value>) -> Result<(), ApiError> {
    let expires = key.get("expires_at");
    if js::truthy(key.get("revoked_at")) || js::truthy(key.get("disabled_at")) || !js::truthy(expires) || expires.is_some_and(expired) {
        return Err(ApiError::new(
            401,
            "invalid_api_key",
            "This API key is inactive, revoked, or expired.",
        ));
    }
    Ok(())
}

/// An OAuth token row is usable when it is not revoked and, if it has an expiry, not expired.
pub fn assert_active_token(token: &serde_json::Map<String, Value>) -> Result<(), ApiError> {
    let expires = token.get("expires_at");
    if js::truthy(token.get("revoked_at")) || (js::truthy(expires) && expires.is_some_and(expired)) {
        return Err(ApiError::new(
            401,
            "invalid_token",
            "This OAuth access token is inactive, revoked, or expired.",
        ));
    }
    Ok(())
}

/// The caller's IPv4 from `X-Real-IP`, which nginx overwrites from the TCP peer. A client-provided
/// `X-Forwarded-For` chain is never consulted.
pub fn trusted_client_ipv4(x_real_ip: Option<&str>) -> Option<String> {
    let value = x_real_ip.unwrap_or("").trim();
    IPV4.is_match(value).then(|| value.to_string())
}

/// Dangerous scopes need the caller's IPv4 on the key's `allowed_ipv4` list.
pub fn require_allowed_ipv4(allowed_ipv4: Option<&Value>, scope: &str, client_ipv4: Option<&str>) -> Result<(), ApiError> {
    if !DANGEROUS_SCOPES.contains(&scope) {
        return Ok(());
    }
    let allowed: Vec<String> = allowed_ipv4
        .and_then(Value::as_array)
        .map(|a| a.iter().map(js::string).collect())
        .unwrap_or_default();
    match client_ipv4 {
        Some(ip) if allowed.iter().any(|a| a == ip) => Ok(()),
        _ => Err(ApiError::new(
            403,
            "source_ipv4_not_allowed",
            "This dangerous operation is not allowed from the current IPv4 address.",
        )),
    }
}

/// Headers of a rate-limit rejection. Limits use a fixed one-minute window, so the caller may retry at
/// the next minute boundary.
pub fn rate_limit_headers(limit: &str, now_ms: i64) -> Vec<(String, String)> {
    let retry_after = (60 - (now_ms.rem_euclid(60_000) / 1000)).max(1);
    vec![
        ("Retry-After".into(), retry_after.to_string()),
        ("X-RateLimit-Limit".into(), limit.to_string()),
        ("X-RateLimit-Remaining".into(), "0".into()),
    ]
}

/// [`rate_limit_headers`] at the current time.
pub fn rate_limit_headers_now(limit: &str) -> Vec<(String, String)> {
    rate_limit_headers(limit, now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn hashes_keys_with_kmerhosting_compatible_sha256() {
        assert_eq!(
            sha256("kh_live_example"),
            "40ed4b96dd543521d4b47f8b97adef641e6b164202fd83d0a356e34bc7fa663d"
        );
    }

    #[test]
    fn only_accepts_kmerhosting_bearer_keys() {
        assert_eq!(extract_bearer_key(Some("Bearer kh_live_abc_123")).unwrap(), "kh_live_abc_123");
        assert_eq!(extract_bearer_key(Some("bearer kh_live_abc_123")).unwrap(), "kh_live_abc_123");
        assert!(extract_bearer_key(Some("Bearer anything-else")).is_err());
        assert!(extract_bearer_key(None).is_err());
        assert_eq!(extract_bearer_credential(Some("Bearer kh_oauth_x")).unwrap(), "kh_oauth_x");
        assert_eq!(extract_bearer_key(Some("Bearer kh_oauth_x")).unwrap_err().code, "invalid_api_key");
    }

    #[test]
    fn rejects_missing_scopes_and_inactive_keys() {
        assert!(require_scope(&[json!("services:read")], "domains:read").is_err());
        assert!(require_scope(&[json!("domains:read")], "domains:read").is_ok());
        assert!(
            assert_active_key(&row(
                json!({ "revoked_at": null, "disabled_at": "2026-01-01T00:00:00Z", "expires_at": null })
            ))
            .is_err()
        );
        assert!(assert_active_key(&row(json!({ "revoked_at": null, "disabled_at": null, "expires_at": null }))).is_err());
        assert!(
            assert_active_key(&row(
                json!({ "revoked_at": null, "disabled_at": null, "expires_at": "2099-01-01T00:00:00Z" })
            ))
            .is_ok()
        );
        // Date.parse gives NaN for an unreadable date, and NaN is never <= now.
        assert!(assert_active_key(&row(json!({ "expires_at": "not a date" }))).is_ok());
    }

    #[test]
    fn rejects_revoked_and_expired_oauth_tokens() {
        assert!(
            assert_active_token(&row(
                json!({ "revoked_at": "2026-01-01T00:00:00Z", "expires_at": "2099-01-01T00:00:00Z" })
            ))
            .is_err()
        );
        assert!(assert_active_token(&row(json!({ "revoked_at": null, "expires_at": "2026-01-01T00:00:00Z" }))).is_err());
        assert!(assert_active_token(&row(json!({ "revoked_at": null, "expires_at": "2099-01-01T00:00:00.000+00:00" }))).is_ok());
    }

    #[test]
    fn reads_postgres_timestamps() {
        assert_eq!(parse_date_ms("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(parse_date_ms("1970-01-01 00:00:01+00"), Some(1000));
        assert_eq!(parse_date_ms("1970-01-01T00:00:01.5+00:00"), Some(1500));
        assert_eq!(parse_date_ms("1970-01-02"), Some(86_400_000));
        assert_eq!(parse_date_ms("soon"), None);
    }

    #[test]
    fn trusts_only_a_well_formed_x_real_ip() {
        assert_eq!(trusted_client_ipv4(Some(" 192.0.2.10 ")).as_deref(), Some("192.0.2.10"));
        assert_eq!(trusted_client_ipv4(Some("256.0.0.1")), None);
        assert_eq!(trusted_client_ipv4(Some("::1")), None);
        assert_eq!(trusted_client_ipv4(None), None);
    }

    #[test]
    fn requires_allowlisted_ipv4_for_dangerous_scopes_only() {
        let allowed = json!(["192.0.2.10"]);
        assert!(require_allowed_ipv4(Some(&allowed), "domains:read", None).is_ok());
        assert!(require_allowed_ipv4(Some(&allowed), "kvm:power:write", Some("192.0.2.10")).is_ok());
        assert!(require_allowed_ipv4(Some(&allowed), "kvm:power:write", Some("192.0.2.11")).is_err());
        assert!(require_allowed_ipv4(None, "charges:write", Some("192.0.2.10")).is_err());
    }

    #[test]
    fn retries_at_the_next_minute_boundary() {
        let headers = rate_limit_headers("100", 59_500);
        assert_eq!(headers[0], ("Retry-After".into(), "1".into()));
        assert_eq!(rate_limit_headers("100", 0)[0].1, "60");
        assert_eq!(headers[1].1, "100");
        assert_eq!(headers[2].1, "0");
    }
}
