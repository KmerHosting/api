//! The account operations of the catalogue: signed calls to the dashboard functions for the
//! credential's owner, scopes, purchases paid from credit and recharges.

mod common;

use std::sync::Arc;

use common::{MockStore, ProductMock, config, send, state};
use kmerhosting_api::catalog::derived_key;
use kmerhosting_api::gateway::hmac_hex;
use kmerhosting_api::security::sha256;
use serde_json::{Value, json};

const USER_ID: &str = "11111111-1111-4111-8111-111111111111";
const AUTH: (&str, &str) = ("Authorization", "Bearer kh_live_test");
const IP: (&str, &str) = ("X-Real-IP", "127.0.0.1");
const KEY: (&str, &str) = ("Idempotency-Key", "order-0001");

fn store(scopes: &[&str], allowed_ipv4: &[&str]) -> Arc<MockStore> {
    let key = json!({
        "id": "api-key-id", "user_id": USER_ID, "scopes": scopes, "rate_limit_per_minute": 100,
        "expires_at": "2099-01-01T00:00:00.000Z", "revoked_at": null, "disabled_at": null, "allowed_ipv4": allowed_ipv4,
    });
    let rest = Box::new(move |path: &str| -> Value {
        if path.starts_with("dashboard_api_keys?") {
            json!([key])
        } else {
            json!([])
        }
    });
    let rpc = Box::new(|name: &str, _: &Value| -> Value {
        if name.starts_with("consume_") {
            json!(true)
        } else {
            json!({ "state": "created" })
        }
    });
    Arc::new(MockStore::new(rest, rpc))
}

async fn setup(status: u16, body: &str, scopes: &[&str]) -> (kmerhosting_api::AppState, ProductMock, Arc<MockStore>) {
    let functions = ProductMock::start(status, body).await;
    let mut settings = config("https://products.example.test", false);
    settings.supabase_url = functions.base.clone();
    let db = store(scopes, &["127.0.0.1"]);
    (state(settings, db.clone()), functions, db)
}

fn header<'a>(received: &'a common::Received, name: &str) -> &'a str {
    received.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// The signature the dashboard functions verify.
fn assert_signed(received: &common::Received, route: &str) {
    let canonical = [
        header(received, "x-kmerhosting-gateway-timestamp"),
        header(received, "x-kmerhosting-gateway-request-id"),
        "POST",
        route,
        &sha256(&received.body),
        header(received, "x-kmerhosting-gateway-user-id"),
    ]
    .join(".");
    assert_eq!(header(received, "x-kmerhosting-api-delegation"), "1");
    assert_eq!(header(received, "x-kmerhosting-gateway-user-id"), USER_ID);
    assert_eq!(header(received, "x-kmerhosting-gateway-body-hash"), sha256(&received.body));
    assert_eq!(
        header(received, "x-kmerhosting-gateway-signature"),
        hmac_hex("gateway-secret-test", &canonical)
    );
    assert_eq!(received.method, "POST");
    // No Supabase key and never the internal bypass header.
    for absent in ["apikey", "authorization", "x-kmerhosting-internal-key"] {
        assert!(received.headers.get(absent).is_none(), "{absent} was sent");
    }
}

#[tokio::test]
async fn reads_call_the_dashboard_function_signed_for_the_key_owner() {
    let (app, functions, _) = setup(200, r#"{"ticket":{"id":"T-1"}}"#, &["support:read"]).await;
    let response = send(&app, "GET", "/v1/support/tickets/T-1?limit=5&all=true", &[AUTH], None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["data"], json!({ "ticket": { "id": "T-1" } }));
    let received = &functions.received()[0];
    assert_eq!(received.url, "/functions/v1/dashboard-auth/account/support/view");
    assert_eq!(
        serde_json::from_str::<Value>(&received.body).unwrap(),
        json!({ "limit": 5, "all": true, "ticketId": "T-1" })
    );
    assert_eq!(
        header(received, "x-kmerhosting-api-request-id"),
        response.json["request_id"].as_str().unwrap()
    );
    assert_signed(received, "/dashboard-auth/account/support/view");
}

#[tokio::test]
async fn signs_query_routed_functions_on_their_path_parameter() {
    let (app, functions, _) = setup(200, r#"{"items":[]}"#, &["domains:read"]).await;
    let response = send(&app, "GET", "/v1/domains/legacy/legacy-7/dns?take=100", &[AUTH], None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let received = &functions.received()[0];
    assert_eq!(received.url, "/functions/v1/dashboard-spaceship-provider?path=%2Fdns%2Flist");
    assert_eq!(
        serde_json::from_str::<Value>(&received.body).unwrap(),
        json!({ "take": 100, "domainId": "legacy-7" })
    );
    assert_signed(received, "/dashboard-spaceship-provider/dns/list");
}

#[tokio::test]
async fn refuses_a_missing_scope_before_calling_anything() {
    let (app, functions, _) = setup(200, "{}", &["account:read"]).await;
    let response = send(&app, "GET", "/v1/billing/documents", &[AUTH], None).await;
    assert_eq!((response.status, response.code()), (403, "insufficient_scope"));
    assert!(functions.received().is_empty());
}

#[tokio::test]
async fn purchases_need_the_dangerous_scope_from_an_allowed_address_and_an_idempotency_key() {
    let (app, functions, _) = setup(201, r#"{"order":{"id":"o-1"}}"#, &["orders:write"]).await;
    let body = r#"{"planCode":"starter","primaryDomain":"example.cm","billingMonths":12}"#;

    let outside = send(
        &app,
        "POST",
        "/v1/hosting/services",
        &[AUTH, KEY, ("X-Real-IP", "10.0.0.9")],
        Some(body),
    )
    .await;
    assert_eq!((outside.status, outside.code()), (403, "source_ipv4_not_allowed"));
    let unkeyed = send(&app, "POST", "/v1/hosting/services", &[AUTH, IP], Some(body)).await;
    assert_eq!((unkeyed.status, unkeyed.code()), (400, "idempotency_key_required"));
    assert!(functions.received().is_empty());

    let response = send(&app, "POST", "/v1/hosting/services", &[AUTH, KEY, IP], Some(body)).await;
    assert_eq!(response.status, 201, "{}", response.text);
    let received = &functions.received()[0];
    assert_eq!(received.url, "/functions/v1/dashboard-product-gateway");
    let sent: Value = serde_json::from_str(&received.body).unwrap();
    assert_eq!(
        sent,
        json!({
            "product": "hosting", "service": "management", "method": "POST", "path": "/purchase",
            "payload": {
                "planCode": "starter", "primaryDomain": "example.cm", "billingMonths": 12,
                "idempotencyKey": derived_key("api-key-id", "hosting.services.purchase", "order-0001"),
            },
            "query": {},
        })
    );
    assert_signed(received, "/dashboard-product-gateway/");
}

#[tokio::test]
async fn recharges_start_only_camerpay_or_notchpay_payments() {
    let (app, functions, _) = setup(
        200,
        r#"{"payUrl":"https://pay.example.test/x","invoiceId":"KH-1"}"#,
        &["billing:write", "billing:read"],
    )
    .await;
    let card = send(
        &app,
        "POST",
        "/v1/billing/recharges",
        &[AUTH, KEY, IP],
        Some(r#"{"amountUsd":10,"gateway":"stripe"}"#),
    )
    .await;
    assert_eq!((card.status, card.code()), (400, "invalid_gateway"));
    assert!(functions.received().is_empty());

    let momo = send(
        &app,
        "POST",
        "/v1/billing/recharges",
        &[AUTH, ("Idempotency-Key", "recharge-0002"), IP],
        Some(r#"{"amountUsd":10,"gateway":"notchpay"}"#),
    )
    .await;
    assert_eq!(momo.status, 200, "{}", momo.text);
    assert_eq!(momo.json["data"]["payUrl"], "https://pay.example.test/x");
    let received = &functions.received()[0];
    assert_eq!(received.url, "/functions/v1/dashboard-camerpay/initiate");
    let sent: Value = serde_json::from_str(&received.body).unwrap();
    assert_eq!(sent["gateway"], "notchpay");
    assert_eq!(
        (sent["paymentCountry"].as_str(), sent["paymentCurrency"].as_str()),
        (Some("CM"), Some("XAF"))
    );
    assert_eq!(
        sent["requestKey"],
        derived_key("api-key-id", "billing.recharges.create", "recharge-0002")
    );

    let card_status = send(&app, "GET", "/v1/billing/recharges/KH-CARD-123", &[AUTH], None).await;
    assert_eq!((card_status.status, card_status.code()), (404, "recharge_not_found"));
    assert_eq!(functions.received().len(), 1);
}

#[tokio::test]
async fn keeps_the_function_error_code_and_message() {
    let (app, _, _) = setup(
        409,
        r#"{"error":{"code":"insufficient_credit","message":"Add credit to continue."}}"#,
        &["orders:write"],
    )
    .await;
    let response = send(&app, "POST", "/v1/domains/renewals", &[AUTH, KEY, IP], Some(r#"{"domainId":"d"}"#)).await;
    assert_eq!((response.status, response.code()), (409, "insufficient_credit"));
    assert_eq!(response.json["error"]["message"], "Add credit to continue.");
}

#[tokio::test]
async fn passes_billing_documents_through_as_files() {
    let (app, functions, _) = setup(200, "%PDF-1.7 test", &["billing:read"]).await;
    let response = send(&app, "GET", "/v1/billing/documents/doc-1/pdf", &[AUTH], None).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-type"), Some("application/pdf"));
    assert_eq!(response.text, "%PDF-1.7 test");
    assert_eq!(
        serde_json::from_str::<Value>(&functions.received()[0].body).unwrap(),
        json!({ "documentId": "doc-1" })
    );
}

#[tokio::test]
async fn action_routed_functions_get_their_action_and_path_ids() {
    let (app, functions, _) = setup(200, r#"{"ok":true}"#, &["lxc:power:write"]).await;
    let response = send(
        &app,
        "POST",
        "/v1/reseller/vps/inst-1/actions",
        &[AUTH, KEY, IP],
        Some(r#"{"vpsAction":"restart","action":"account_reseller_pool_vps_delete"}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let received = &functions.received()[0];
    assert_eq!(received.url, "/functions/v1/partner-program");
    // The route decides the action: a caller cannot pick another one through the body.
    assert_eq!(
        serde_json::from_str::<Value>(&received.body).unwrap(),
        json!({ "vpsAction": "restart", "action": "account_reseller_pool_vps_action", "instanceId": "inst-1" })
    );
    assert_signed(received, "/partner-program/");
}

#[tokio::test]
async fn path_ids_override_body_members_and_product_paths_carry_them() {
    let (app, functions, _) = setup(200, "{}", &["domains:write"]).await;
    let response = send(
        &app,
        "PUT",
        "/v1/domains/contacts/c-1",
        &[AUTH, KEY],
        Some(r#"{"firstName":"Ada","path":"/contacts/other"}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let sent: Value = serde_json::from_str(&functions.received()[0].body).unwrap();
    assert_eq!(sent["path"], "/contacts/c-1");
    assert_eq!(sent["payload"], json!({ "firstName": "Ada", "path": "/contacts/other" }));
}

#[tokio::test]
async fn a_read_only_copy_refuses_catalogue_changes() {
    let functions = ProductMock::start(200, "{}").await;
    let mut settings = config("https://products.example.test", false);
    settings.supabase_url = functions.base.clone();
    settings.read_only = true;
    let app = state(settings, store(&["support:write"], &[]));
    let response = send(
        &app,
        "POST",
        "/v1/support/tickets",
        &[AUTH, KEY],
        Some(r#"{"subject":"a","message":"b"}"#),
    )
    .await;
    assert_eq!((response.status, response.code()), (403, "read_only"));
    assert!(functions.received().is_empty());
}

#[tokio::test]
async fn documents_every_catalogue_operation() {
    let (app, _, _) = setup(200, "{}", &[]).await;
    let schema = send(&app, "GET", "/openapi.json", &[], None).await;
    for op in kmerhosting_api::catalog::CATALOG.iter() {
        let documented = &schema.json["paths"][op.path][op.method.to_lowercase()];
        assert!(documented["operationId"].is_string(), "{} {}", op.method, op.path);
        assert!(documented["description"].as_str().unwrap().contains(op.scope));
    }
}

/// LXC features go to the LXC service through the product gateway, signed like the other `/v1/lxc` routes.
async fn lxc_setup(status: u16, body: &str, scopes: &[&str]) -> (kmerhosting_api::AppState, ProductMock) {
    let products = ProductMock::start(status, body).await;
    let settings = config(&products.base, false);
    (state(settings, store(scopes, &["127.0.0.1"])), products)
}

#[tokio::test]
async fn sends_lxc_features_to_the_instance_with_their_action() {
    let instance = "22222222-2222-4222-8222-222222222222";
    let (app, products) = lxc_setup(202, r#"{"ok":true,"status":"applying"}"#, &["orders:write"]).await;
    let path = format!("/v1/lxc/instances/{instance}/upgrade");
    let response = send(&app, "POST", &path, &[AUTH, KEY, IP], Some(r#"{"targetPlan":"t2g"}"#)).await;
    assert_eq!(response.status, 202, "{}", response.text);
    let received = &products.received()[0];
    assert_eq!(received.url, format!("/lxc?path=%2Finstances%2F{instance}%2Fupgrade"));
    let sent: Value = serde_json::from_str(&received.body).unwrap();
    assert_eq!(sent, json!({ "targetPlan": "t2g", "action": "purchase" }));

    let read = send(&app, "GET", &format!("/v1/lxc/instances/{instance}/ssh-keys"), &[AUTH], None).await;
    assert_eq!((read.status, read.code()), (403, "insufficient_scope"));
}

#[tokio::test]
async fn keeps_the_lxc_message_when_credit_is_short() {
    let (app, _) = lxc_setup(
        409,
        r#"{"error":"Not enough credit. Add credit to continue.","needsTopup":true}"#,
        &["orders:write"],
    )
    .await;
    let path = "/v1/lxc/instances/22222222-2222-4222-8222-222222222222/storage";
    let response = send(&app, "POST", path, &[AUTH, KEY, IP], Some(r#"{"blocks":2}"#)).await;
    assert_eq!((response.status, response.code()), (409, "insufficient_credit"));
    assert_eq!(response.json["error"]["message"], "Not enough credit. Add credit to continue.");
}
