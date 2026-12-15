//! The port of `tests/gateway.test.ts`, plus the PostgREST wire format of `SupabaseRest`.

mod common;

use std::sync::Arc;

use common::{ProductMock, config};
use kmerhosting_api::gateway::{GatewayCall, Product, call_product, canonical, hmac_hex};
use kmerhosting_api::security::sha256;
use kmerhosting_api::{Store, SupabaseRest};
use serde_json::json;

#[tokio::test]
async fn signs_product_requests_with_the_gateway_contract_and_never_sends_a_user_api_key() {
    let products = ProductMock::start(200, r#"{"ok":true}"#).await;
    let cfg = config(&products.base, true);
    let http = kmerhosting_api::routes::http_client();
    let call = GatewayCall {
        product: Product::Lxc,
        product_user_id: "external-user-1",
        method: "POST",
        path: "/action",
        body: Some(json!({ "serviceId": "service-1", "action": "restart" })),
    };
    let result = call_product(&http, &cfg, call).await.unwrap();
    assert_eq!(result.status, 200);
    assert_eq!(result.payload, json!({ "ok": true }));
    let captured = products.received().pop().unwrap();
    assert_eq!(captured.url, "/lxc?path=%2Faction");
    let h = |name: &str| captured.headers[name].to_str().unwrap().to_string();
    assert_eq!(h("authorization"), "Bearer service-role-test");
    assert_eq!(h("apikey"), "service-role-test");
    assert_eq!(h("content-type"), "application/json");
    assert_eq!(h("x-kmerhosting-gateway-user-id"), "external-user-1");
    assert_eq!(h("x-kmerhosting-gateway-method"), "POST");
    assert_eq!(h("x-kmerhosting-gateway-path"), "/action");
    let signature = h("x-kmerhosting-gateway-signature");
    assert!(signature.len() == 64 && signature.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    let timestamp = h("x-kmerhosting-gateway-timestamp");
    assert!(timestamp.chars().all(|c| c.is_ascii_digit()));
    let request_id = h("x-kmerhosting-gateway-request-id");
    assert!(request_id.len() == 36 && request_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
    assert!(captured.body.contains("restart"));
    assert_eq!(captured.body, r#"{"serviceId":"service-1","action":"restart"}"#);
    // The signature is the product services' canonical string, signed with the gateway secret.
    let body_hash = sha256(&captured.body);
    assert_eq!(h("x-kmerhosting-gateway-body-hash"), body_hash);
    let expected = hmac_hex(
        "gateway-secret-test",
        &canonical(&timestamp, &request_id, "POST", "/action", &body_hash, "external-user-1"),
    );
    assert_eq!(signature, expected);
}

#[tokio::test]
async fn sends_no_body_without_one_and_keeps_upstream_text() {
    let products = ProductMock::start(200, "plain text").await;
    let cfg = config(&products.base, true);
    let http = kmerhosting_api::routes::http_client();
    let call = GatewayCall {
        product: Product::Domain,
        product_user_id: "u",
        method: "GET",
        path: "/domains",
        body: None,
    };
    let result = call_product(&http, &cfg, call).await.unwrap();
    assert_eq!(result.payload, json!("plain text"));
    let captured = products.received().pop().unwrap();
    assert_eq!((captured.url.as_str(), captured.body.as_str()), ("/domain/domains", ""));
    assert_eq!(captured.headers["x-kmerhosting-gateway-body-hash"], sha256(""));
}

#[tokio::test]
async fn talks_to_postgrest_with_the_service_role_key() {
    let supabase = ProductMock::start(200, "[]").await;
    let mut cfg = config("http://unused.test", true);
    cfg.supabase_url = supabase.base.clone();
    let db: Arc<dyn Store> = Arc::new(SupabaseRest::new(&cfg, kmerhosting_api::routes::http_client()));
    assert_eq!(db.rest("dashboard_users?select=id&id=eq.u1&limit=1").await.unwrap(), json!([]));
    db.rpc(
        "consume_dashboard_api_key_rate_limit",
        json!({ "p_api_key_id": "k", "p_limit": 60.0 }),
    )
    .await
    .unwrap();
    db.update("dashboard_api_keys?id=eq.k", json!({ "last_used_at": "now" }))
        .await
        .unwrap();
    db.insert("dashboard_oauth_usage", json!({ "status": "succeeded" })).await.unwrap();
    let received = supabase.received();
    let summary: Vec<(String, String, String, Option<String>)> = received
        .iter()
        .map(|r| {
            (
                r.method.clone(),
                r.url.clone(),
                r.body.clone(),
                r.headers.get("prefer").map(|v| v.to_str().unwrap().to_string()),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "GET".into(),
                "/rest/v1/dashboard_users?select=id&id=eq.u1&limit=1".into(),
                String::new(),
                None
            ),
            (
                "POST".into(),
                "/rest/v1/rpc/consume_dashboard_api_key_rate_limit".into(),
                r#"{"p_api_key_id":"k","p_limit":60}"#.into(),
                None
            ),
            (
                "PATCH".into(),
                "/rest/v1/dashboard_api_keys?id=eq.k".into(),
                r#"{"last_used_at":"now"}"#.into(),
                Some("return=minimal".into())
            ),
            (
                "POST".into(),
                "/rest/v1/dashboard_oauth_usage".into(),
                r#"{"status":"succeeded"}"#.into(),
                Some("return=minimal".into())
            ),
        ]
    );
    for r in &received {
        assert_eq!(r.headers["apikey"], "service-role-test");
        assert_eq!(r.headers["authorization"], "Bearer service-role-test");
        assert_eq!(r.headers["content-type"], "application/json");
    }
}

#[tokio::test]
async fn reports_postgrest_failures_and_reads_void_functions_as_null() {
    let failing = ProductMock::start(500, "{}").await;
    let mut cfg = config("http://unused.test", true);
    cfg.supabase_url = failing.base.clone();
    let db = SupabaseRest::new(&cfg, kmerhosting_api::routes::http_client());
    assert_eq!(db.rest("x").await.unwrap_err().to_string(), "Supabase REST request failed (500).");
    assert_eq!(
        db.rpc("f", json!({})).await.unwrap_err().to_string(),
        "Supabase RPC request failed (500)."
    );
    assert_eq!(
        db.update("x", json!({})).await.unwrap_err().to_string(),
        "Supabase update failed (500)."
    );
    assert_eq!(
        db.insert("x", json!({})).await.unwrap_err().to_string(),
        "Supabase insert failed (500)."
    );

    let void = ProductMock::start(204, "").await;
    cfg.supabase_url = void.base.clone();
    let db = SupabaseRest::new(&cfg, kmerhosting_api::routes::http_client());
    assert_eq!(
        db.rpc("complete_dashboard_api_idempotency_key", json!({})).await.unwrap(),
        json!(null)
    );

    let identities = ProductMock::start(200, r#"[{"external_user_id":"  ext-1 "}]"#).await;
    cfg.supabase_url = identities.base.clone();
    let db = SupabaseRest::new(&cfg, kmerhosting_api::routes::http_client());
    assert_eq!(db.product_identity("u1", "domain").await.unwrap(), "ext-1");
    assert_eq!(
        identities.received()[0].url,
        "/rest/v1/dashboard_product_identities?select=external_user_id&user_id=eq.u1&product=eq.domain&limit=1"
    );
    let unlinked = ProductMock::start(200, r#"[{"external_user_id":null}]"#).await;
    cfg.supabase_url = unlinked.base.clone();
    let db = SupabaseRest::new(&cfg, kmerhosting_api::routes::http_client());
    assert!(matches!(
        db.product_identity("u1", "emails").await,
        Err(kmerhosting_api::error::Error::ProductNotLinked("emails"))
    ));
}
