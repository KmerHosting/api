//! The port of `tests/charges.test.ts`: merchant charge requests.

mod common;

use std::sync::Arc;

use common::{Answer, MockStore, config, send, state};
use serde_json::{Map, Value, json};

const CUSTOMER: &str = "11111111-1111-4111-8111-111111111111";
const CHARGE_ID: &str = "44444444-4444-4444-8444-444444444444";

fn good() -> Map<String, Value> {
    json!({
        "customer_id": CUSTOMER, "amount_micros": 6_000_000, "currency": "USD", "reference": "order-1",
        "description": "Runverse: 4000 Compute Fuel", "return_url": "https://app.example.test/api/fuel",
    })
    .as_object()
    .cloned()
    .unwrap()
}

fn stored() -> Value {
    let mut charge = Map::new();
    charge.insert("id".into(), json!(CHARGE_ID));
    charge.insert("status".into(), json!("pending"));
    charge.extend(good());
    Value::Object(charge)
}

#[derive(Default)]
struct Options {
    scopes: Option<Vec<&'static str>>,
    oauth: bool,
    ips: Option<Vec<&'static str>>,
    result: Option<Value>,
}

/// The store: the credential, and every non rate-limit RPC recorded and answered with `result`.
fn store(options: Options) -> Arc<MockStore> {
    let credential = json!({
        "id": "key-id", "user_id": "owner", "scopes": options.scopes.unwrap_or(vec!["charges:write"]), "rate_limit_per_minute": 60,
        "expires_at": "2099-01-01T00:00:00Z", "revoked_at": null, "disabled_at": null, "allowed_ipv4": options.ips.unwrap_or(vec!["192.0.2.10"]),
    });
    let oauth = options.oauth;
    let result = options.result.unwrap_or_else(|| json!({ "created": true, "charge": stored() }));
    let rest = Box::new(move |path: &str| {
        let keys = path.starts_with("dashboard_api_keys?");
        if keys != oauth { json!([credential]) } else { json!([]) }
    });
    let rpc = Box::new(move |name: &str, _: &Value| {
        if name.starts_with("consume_") {
            json!(true)
        } else {
            result.clone()
        }
    });
    Arc::new(MockStore::new(rest, rpc))
}

/// The charge RPCs a store received (rate-limit checks left out).
fn charge_calls(store: &MockStore) -> Vec<(String, Value)> {
    store
        .calls("rpc")
        .into_iter()
        .filter(|(name, _)| !name.starts_with("consume_"))
        .collect()
}

struct Send<'a> {
    method: &'a str,
    path: String,
    body: Option<Value>,
    ip: &'a str,
    token: &'a str,
    idempotency: Option<&'a str>,
}

impl Default for Send<'_> {
    fn default() -> Self {
        Send {
            method: "POST",
            path: "/v1/charge-requests".into(),
            body: None,
            ip: "192.0.2.10",
            token: "kh_live_merchant",
            idempotency: Some("rv-fuel-order-1"),
        }
    }
}

async fn send_to(db: &Arc<MockStore>, init: Send<'_>) -> Answer {
    let app = state(config("http://unused.test", true), db.clone());
    let auth = format!("Bearer {}", init.token);
    let mut headers = vec![("Authorization", auth.as_str()), ("X-Real-IP", init.ip)];
    if let Some(key) = init.idempotency {
        headers.push(("Idempotency-Key", key));
    }
    let body = (init.method == "POST").then(|| init.body.unwrap_or_else(|| Value::Object(good())).to_string());
    send(&app, init.method, &init.path, &headers, body.as_deref()).await
}

fn read_route() -> Send<'static> {
    Send {
        method: "GET",
        path: format!("/v1/charge-requests/{CHARGE_ID}"),
        idempotency: None,
        ..Send::default()
    }
}

#[tokio::test]
async fn creates_a_request_for_the_authenticated_key_and_returns_the_dashboard_approval_page() {
    let db = store(Options::default());
    let mut body = good();
    body.insert("p_api_key_id".into(), json!("other"));
    body.insert("status".into(), json!("paid"));
    let response = send_to(
        &db,
        Send {
            body: Some(Value::Object(body)),
            ..Send::default()
        },
    )
    .await;
    assert_eq!(response.status, 201);
    let mut expected = stored().as_object().cloned().unwrap();
    expected.insert(
        "approval_url".into(),
        json!(format!("https://dash.example.test/pay/?request={CHARGE_ID}")),
    );
    assert_eq!(response.json["data"], Value::Object(expected));
    assert_eq!(
        charge_calls(&db),
        vec![(
            "dashboard_charge_request_create".to_string(),
            json!({
                "p_api_key_id": "key-id", "p_customer_id": CUSTOMER, "p_amount_micros": 6_000_000, "p_currency": "USD", "p_reference": "order-1",
                "p_description": "Runverse: 4000 Compute Fuel", "p_return_url": "https://app.example.test/api/fuel", "p_idempotency_key": "rv-fuel-order-1",
            })
        )]
    );
    let usage = &db.calls("insert")[0].1;
    assert_eq!(
        (
            usage["operation"].as_str(),
            usage["request_kind"].as_str(),
            usage["http_status"].as_u64()
        ),
        (Some("charge_requests.create"), Some("mutation"), Some(201))
    );
}

#[tokio::test]
async fn a_replay_answers_200_and_a_read_uses_the_same_shape() {
    let replay = send_to(
        &store(Options {
            result: Some(json!({ "created": false, "charge": stored() })),
            ..Options::default()
        }),
        Send::default(),
    )
    .await;
    assert_eq!(replay.status, 200);
    let db = store(Options {
        result: Some(json!({ "charge": stored() })),
        ..Options::default()
    });
    let response = send_to(&db, read_route()).await;
    assert_eq!(response.status, 200);
    assert_eq!(
        response.json["data"]["approval_url"],
        format!("https://dash.example.test/pay/?request={CHARGE_ID}")
    );
    assert_eq!(
        charge_calls(&db),
        vec![(
            "dashboard_charge_request_get".to_string(),
            json!({ "p_api_key_id": "key-id", "p_request_id": CHARGE_ID })
        )]
    );
}

#[tokio::test]
async fn only_a_merchant_api_key_from_a_registered_address_gets_through() {
    type Case = (fn() -> Arc<MockStore>, &'static str, &'static str, &'static str);
    let cases: [Case; 4] = [
        (
            || {
                store(Options {
                    scopes: Some(vec!["account:read"]),
                    ..Options::default()
                })
            },
            "kh_live_merchant",
            "192.0.2.10",
            "insufficient_scope",
        ),
        (
            || {
                store(Options {
                    oauth: true,
                    ..Options::default()
                })
            },
            "kh_oauth_customer",
            "192.0.2.10",
            "api_key_required",
        ),
        (
            || store(Options::default()),
            "kh_live_merchant",
            "192.0.2.99",
            "source_ipv4_not_allowed",
        ),
        (
            || {
                store(Options {
                    ips: Some(vec![]),
                    ..Options::default()
                })
            },
            "kh_live_merchant",
            "192.0.2.10",
            "source_ipv4_not_allowed",
        ),
    ];
    for (make, token, ip, code) in cases {
        let db = make();
        for route in [Send::default(), read_route()] {
            let response = send_to(&db, Send { token, ip, ..route }).await;
            assert_eq!((response.status, response.code()), (403, code));
        }
        assert!(charge_calls(&db).is_empty());
    }
}

#[tokio::test]
async fn refuses_tampered_or_incomplete_input_before_the_database() {
    let cases: Vec<(&str, Option<Value>, &str)> = vec![
        ("amount_micros", Some(json!("6000000")), "invalid_amount"),
        ("amount_micros", Some(json!(6_000_000.5)), "invalid_amount"),
        ("amount_micros", Some(json!(-6_000_000)), "invalid_amount"),
        ("amount_micros", Some(json!(1e300)), "invalid_amount"),
        ("amount_micros", Some(json!(9_007_199_254_740_992_u64)), "invalid_amount"),
        ("customer_id", Some(json!("someone")), "invalid_customer_id"),
        ("currency", None, "unsupported_currency"),
        ("reference", Some(json!(1)), "invalid_reference"),
        ("description", Some(json!("a\u{0000}b")), "invalid_description"),
        ("return_url", None, "return_url_not_allowed"),
    ];
    let db = store(Options::default());
    for (field, value, code) in cases {
        let mut body = good();
        match value {
            Some(v) => body.insert(field.into(), v),
            None => body.remove(field),
        };
        let response = send_to(
            &db,
            Send {
                body: Some(Value::Object(body)),
                ..Send::default()
            },
        )
        .await;
        assert_eq!((response.status, response.code()), (400, code), "{field}");
    }
    let response = send_to(
        &db,
        Send {
            idempotency: None,
            ..Send::default()
        },
    )
    .await;
    assert_eq!((response.status, response.code()), (400, "idempotency_key_required"));
    assert!(charge_calls(&db).is_empty());
}

#[tokio::test]
async fn accepts_whole_amounts_written_as_decimals_and_upper_case_ids() {
    let db = store(Options::default());
    let mut body = good();
    body.insert("amount_micros".into(), json!(6_000_000.0));
    body.insert("customer_id".into(), json!(CUSTOMER.to_uppercase()));
    let response = send_to(
        &db,
        Send {
            body: Some(Value::Object(body)),
            ..Send::default()
        },
    )
    .await;
    assert_eq!(response.status, 201);
    let args = &charge_calls(&db)[0].1;
    assert_eq!(args["p_customer_id"], CUSTOMER);
    assert_eq!(kmerhosting_api::js::stringify(&args["p_amount_micros"]), "6000000");
}

#[tokio::test]
async fn maps_database_refusals_to_stable_statuses() {
    let cases = [
        ("merchant_key_not_authorized", 403),
        ("idempotency_key_conflict", 409),
        ("reference_already_used", 409),
        ("too_many_pending_charge_requests", 429),
        ("return_url_not_allowed", 400),
        ("customer_not_found", 404),
        ("something_new", 500),
    ];
    for (code, status) in cases {
        let response = send_to(
            &store(Options {
                result: Some(json!({ "error": code })),
                ..Options::default()
            }),
            Send::default(),
        )
        .await;
        assert_eq!(
            (response.status, response.code()),
            (status, if status == 500 { "internal_error" } else { code })
        );
    }
    let not_found = send_to(
        &store(Options::default()),
        Send {
            path: "/v1/charge-requests/zzzzzzzz-zzzz-zzzz-zzzz-zzzzzzzzzzzz".into(),
            ..read_route()
        },
    )
    .await;
    assert_eq!((not_found.status, not_found.code()), (404, "not_found"));
    let malformed = send_to(
        &store(Options::default()),
        Send {
            path: "/v1/charge-requests/------------------------------------".into(),
            ..read_route()
        },
    )
    .await;
    assert_eq!((malformed.status, malformed.code()), (404, "charge_request_not_found"));
}
