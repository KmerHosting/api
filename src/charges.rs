//! Charge requests: a merchant application asks a KmerHosting customer to pay from their account
//! credit. The port of `src/charges.ts`.
//!
//! The customer approves each request on the dashboard; this API can only ask and read. The rules
//! (which merchant a key speaks for, amounts, return addresses, idempotency) are enforced by the
//! database functions, so they hold for every key of a merchant.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::error::{ApiError, Error, Result};
use crate::js;
use crate::store::Store;

pub const CHARGE_SCOPE: &str = "charges:write";

static UUID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").expect("uuid regex"));

/// The database refusals this API reports, with their status and message.
const ERRORS: &[(&str, u16, &str)] = &[
    (
        "merchant_key_not_authorized",
        403,
        "This API key is not registered as a merchant key.",
    ),
    ("merchant_inactive", 403, "This merchant cannot create charge requests."),
    (
        "idempotency_key_required",
        400,
        "Provide an Idempotency-Key containing 8 to 128 letters, numbers, dots, underscores, colons, or dashes.",
    ),
    (
        "idempotency_key_conflict",
        409,
        "This Idempotency-Key was used with a different request.",
    ),
    ("unsupported_currency", 400, "Only USD is supported."),
    (
        "invalid_amount",
        400,
        "amount_micros must be a whole number of cents (1 USD is 1000000) within the merchant limit.",
    ),
    ("invalid_customer_id", 400, "customer_id must be a KmerHosting account id."),
    (
        "invalid_reference",
        400,
        "reference must be 1 to 128 letters, numbers, dots, underscores, colons, or dashes.",
    ),
    ("invalid_description", 400, "description must be 1 to 200 printable characters."),
    (
        "return_url_not_allowed",
        400,
        "return_url is not one of the merchant's registered addresses.",
    ),
    ("customer_not_found", 404, "The customer account was not found."),
    (
        "reference_already_used",
        409,
        "A pending or paid charge request already uses this reference.",
    ),
    (
        "too_many_pending_charge_requests",
        429,
        "This customer already has too many unpaid charge requests.",
    ),
    ("charge_request_not_found", 404, "The charge request was not found."),
];

/// The API error for a refusal code; an unknown code is `500 internal_error`.
pub fn fail(code: &str) -> ApiError {
    match ERRORS.iter().find(|(c, ..)| *c == code) {
        Some((c, status, message)) => ApiError::new(*status, *c, *message),
        None => ApiError::new(500, "internal_error", "An unexpected error occurred."),
    }
}

/// The database answer as the API returns it: the charge plus its dashboard `approval_url`.
fn answer(result: &Value, dashboard_url: &str) -> Result<Value> {
    if let Some(error) = result.get("error").filter(|e| js::truthy(Some(e))) {
        return Err(fail(&js::string(error)).into());
    }
    let charge = result
        .get("charge")
        .filter(|c| js::truthy(Some(c)))
        .ok_or_else(|| Error::Api(fail("internal_error")))?;
    let mut data = charge.as_object().cloned().unwrap_or_default();
    let id = js::template(charge.get("id"));
    data.insert("approval_url".into(), Value::String(format!("{dashboard_url}/pay/?request={id}")));
    Ok(Value::Object(data))
}

/// A string field; PostgreSQL cannot store a NUL character, so it is refused here instead of failing there.
fn text(body: &Map<String, Value>, field: &str, code: &str) -> Result<String> {
    match body.get(field) {
        Some(Value::String(s)) if !s.contains('\0') => Ok(s.clone()),
        _ => Err(fail(code).into()),
    }
}

/// `typeof amount === "number" && Number.isSafeInteger(amount) && amount > 0`.
fn safe_positive_integer(value: Option<&Value>) -> Option<i64> {
    let f = value?.as_f64()?;
    (f.fract() == 0.0 && f > 0.0 && f <= 9_007_199_254_740_991.0).then_some(f as i64)
}

/// `POST /v1/charge-requests`: 201 for a new request, 200 for a replay of the same one.
pub async fn create_charge_request(
    db: &dyn Store,
    dashboard_url: &str,
    api_key_id: &Value,
    idempotency_key: &str,
    body: &Map<String, Value>,
) -> Result<(Value, u16)> {
    let customer = text(body, "customer_id", "invalid_customer_id")?;
    if !UUID.is_match(&customer) {
        return Err(fail("invalid_customer_id").into());
    }
    let amount = safe_positive_integer(body.get("amount_micros")).ok_or_else(|| Error::Api(fail("invalid_amount")))?;
    let args = json!({
        "p_api_key_id": api_key_id,
        "p_customer_id": customer.to_lowercase(),
        "p_amount_micros": amount,
        "p_currency": text(body, "currency", "unsupported_currency")?,
        "p_reference": text(body, "reference", "invalid_reference")?,
        "p_description": text(body, "description", "invalid_description")?,
        "p_return_url": text(body, "return_url", "return_url_not_allowed")?,
        "p_idempotency_key": idempotency_key,
    });
    let result = db.rpc("dashboard_charge_request_create", args).await?;
    let data = answer(&result, dashboard_url)?;
    let status = if js::truthy(result.get("created")) { 201 } else { 200 };
    Ok((data, status))
}

/// `GET /v1/charge-requests/{id}`.
pub async fn read_charge_request(db: &dyn Store, dashboard_url: &str, api_key_id: &Value, request_id: &str) -> Result<Value> {
    if !UUID.is_match(request_id) {
        return Err(fail("charge_request_not_found").into());
    }
    let result = db
        .rpc(
            "dashboard_charge_request_get",
            json!({ "p_api_key_id": api_key_id, "p_request_id": request_id }),
        )
        .await?;
    answer(&result, dashboard_url)
}
