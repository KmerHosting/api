//! The port of `tests/contract.test.ts`, plus the parts of the HTTP contract the TypeScript tests
//! did not pin down (OpenAPI bytes, health, OPTIONS/CORS, 404 and 410 bodies, usage records).

mod common;

use std::sync::Arc;

use common::{MockStore, ProductMock, config, send, state};
use serde_json::{Value, json};

const USER_ID: &str = "11111111-1111-4111-8111-111111111111";
const SERVICE_ID: &str = "22222222-2222-4222-8222-222222222222";
const RECORD_ID: &str = "33333333-3333-4333-8333-333333333333";

#[derive(Default, Clone)]
struct Options {
    scopes: Option<Vec<&'static str>>,
    owner: Option<&'static str>,
    oauth: bool,
    rate_limit_denied: bool,
    idempotency_state: Option<&'static str>,
}

fn store_for(options: Options) -> Arc<MockStore> {
    let scopes: Vec<&str> = options.scopes.clone().unwrap_or(vec![
        "account:read",
        "services:read",
        "domains:read",
        "domains:write",
        "domains:dns:write",
        "email:read",
        "email:write",
        "hosting:read",
        "hosting:panel:access",
        "kvm:read",
        "kvm:power:write",
        "kvm:snapshots:write",
        "kvm:subscription:write",
    ]);
    let owner = options.owner.unwrap_or(USER_ID).to_string();
    let key = json!({
        "id": "api-key-id", "user_id": owner, "scopes": scopes, "rate_limit_per_minute": 100,
        "expires_at": "2099-01-01T00:00:00.000Z", "revoked_at": null, "disabled_at": null, "allowed_ipv4": ["127.0.0.1"],
    });
    let token = json!({
        "id": "oauth-token-id", "user_id": owner, "scopes": scopes, "rate_limit_per_minute": 100,
        "expires_at": "2099-01-01T00:00:00.000Z", "revoked_at": null,
    });
    let oauth = options.oauth;
    let rest_owner = owner.clone();
    let rest = Box::new(move |path: &str| -> Value {
        if path.starts_with("dashboard_api_keys?") {
            return if oauth { json!([]) } else { json!([key]) };
        }
        if path.starts_with("dashboard_oauth_access_tokens?") {
            return if oauth { json!([token]) } else { json!([]) };
        }
        if path.starts_with("dashboard_product_identities?") {
            return json!([{ "external_user_id": format!("{rest_owner}-external") }]);
        }
        if path.starts_with("dashboard_users?") {
            return json!([{ "id": rest_owner, "email": "test@example.com" }]);
        }
        if ["dashboard_services?", "eh_services?", "yts_instances?"]
            .iter()
            .any(|p| path.starts_with(p))
        {
            return json!([{ "id": SERVICE_ID, "user_id": rest_owner }]);
        }
        json!([])
    });
    let allowed = !options.rate_limit_denied;
    let state_name = options.idempotency_state.unwrap_or("created");
    let rpc = Box::new(move |name: &str, _: &Value| -> Value {
        if name.starts_with("consume_") {
            return json!(allowed);
        }
        if state_name == "replay" {
            return json!({ "state": "replay", "response_status": 202, "response_body": { "data": { "replayed": true }, "request_id": "replay-request" } });
        }
        json!({ "state": state_name })
    });
    let mut store = MockStore::new(rest, rpc);
    store.identity = Some(format!("{owner}-external"));
    Arc::new(store)
}

fn with_scopes(scopes: &[&'static str]) -> Options {
    Options {
        scopes: Some(scopes.to_vec()),
        ..Options::default()
    }
}

const AUTH: (&str, &str) = ("Authorization", "Bearer kh_live_test");
const IP: (&str, &str) = ("X-Real-IP", "127.0.0.1");

#[tokio::test]
async fn serves_the_interactive_api_documentation_and_openapi_contract() {
    let app = state(config("https://products.example.test", false), store_for(Options::default()));
    let docs = send(&app, "GET", "/docs", &[], None).await;
    assert_eq!(docs.status, 200);
    assert!(docs.header("content-type").unwrap().contains("text/html"));
    assert!(docs.text.contains("KmerHosting API"));
    assert!(docs.text.contains("/docs/rapidoc-min.js"));
    assert!(docs.text.contains(r#"<rapi-doc spec-url="/openapi.json""#));
    assert!(!docs.text.to_lowercase().contains("swagger"));

    let schema = send(&app, "GET", "/openapi.json", &[], None).await;
    assert_eq!(schema.status, 200);
    assert!(schema.header("content-type").unwrap().contains("application/json"));
    let document = &schema.json;
    assert_eq!(document["openapi"], "3.1.0");
    assert_eq!(document["info"]["title"], "KmerHosting API");
    assert_eq!(
        document["paths"]["/api/domain-search"]["get"]["servers"][0]["url"],
        "https://api.kmerhosting.com"
    );
    assert_eq!(document["paths"]["/api/domain-search"]["get"]["security"], json!([]));
    assert!(document["paths"]["/api/domain-search"]["post"]["requestBody"]["content"]["application/json"].is_object());
    assert!(document["paths"]["/api/domain/domain-search-fast"]["get"].is_object());
}

#[tokio::test]
async fn serves_the_openapi_document_and_keeps_every_typescript_operation_unchanged() {
    let app = state(config("https://products.example.test", false), store_for(Options::default()));
    let schema = send(&app, "GET", "/openapi.json", &[], None).await;
    // KH_UPDATE_OPENAPI=1 cargo test rewrites the snapshot after a deliberate change.
    if std::env::var("KH_UPDATE_OPENAPI").is_ok() {
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/openapi.json"), &schema.text).unwrap();
    }
    assert_eq!(schema.text, include_str!("fixtures/openapi.json"));
    let typescript: Value = serde_json::from_str(include_str!("fixtures/openapi.ts.json")).unwrap();
    for (path, item) in typescript["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            // The only addition is the operation's name, read by the SDK, the CLI and the MCP server.
            let mut served = schema.json["paths"][path][method].clone();
            if let Some(served) = served.as_object_mut() {
                assert!(served.remove("x-kmerhosting-operation").is_some(), "{method} {path} has no name");
            }
            assert_eq!(&served, operation, "{method} {path} changed");
        }
    }
    assert_eq!(schema.json["components"], typescript["components"]);
    assert_eq!(schema.header("content-type"), Some("application/json; charset=utf-8"));
    assert_eq!(schema.header("cache-control"), Some("no-store"));
    assert_eq!(schema.header("x-request-id").map(str::len), Some(36));
    // Every authenticated operation documents the rate limit and has an operation id and a unique name.
    let mut names = std::collections::HashSet::new();
    for (path, item) in schema.json["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            assert!(op["operationId"].is_string(), "{method} {path}");
            let name = op["x-kmerhosting-operation"].as_str().unwrap_or_default();
            assert!(!name.is_empty() && names.insert(name.to_string()), "{method} {path}: {name}");
            if op.get("security").is_none() {
                assert_eq!(
                    op["responses"]["429"]["$ref"], "#/components/responses/RateLimited",
                    "{method} {path}"
                );
            }
        }
    }
}

#[tokio::test]
async fn serves_the_rapidoc_asset_and_no_swagger_ui() {
    let app = state(config("https://products.example.test", false), store_for(Options::default()));
    let js = send(&app, "GET", "/docs/rapidoc-min.js/", &[], None).await;
    assert_eq!((js.status, js.header("cache-control")), (200, Some("public, max-age=86400")));
    assert!(js.header("content-type").unwrap().starts_with("text/javascript"));
    assert!(js.text.contains("rapi-doc"));
    for gone in ["/docs/swagger-ui.css", "/docs/swagger-ui-bundle.js", "/docs/rapidoc-min.js.map"] {
        let response = send(&app, "GET", gone, &[], None).await;
        assert_eq!((response.status, response.code()), (404, "not_found"), "{gone}");
    }
}

#[tokio::test]
async fn answers_health_options_and_unknown_routes() {
    let mut cfg = config("https://products.example.test", false);
    cfg.cors_origins.insert("https://dash.example.test".into());
    let app = state(cfg, store_for(Options::default()));
    let health = send(&app, "GET", "/health/", &[], None).await;
    assert_eq!(health.status, 200);
    assert_eq!(health.json["status"], "ok");
    assert_eq!(health.json["version"], "v1");
    assert_eq!(health.json["request_id"].as_str(), health.header("x-request-id"));
    assert_eq!(health.header("vary"), Some("Origin"));
    assert_eq!(health.header("access-control-allow-origin"), None);
    let keys: Vec<&String> = health.json.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["status", "version", "request_id"]);

    let preflight = send(&app, "OPTIONS", "/v1/anything", &[("Origin", "https://dash.example.test")], None).await;
    assert_eq!(preflight.status, 204);
    assert_eq!(preflight.text, "");
    assert_eq!(preflight.header("access-control-allow-origin"), Some("https://dash.example.test"));
    assert_eq!(
        preflight.header("access-control-allow-methods"),
        Some("GET, POST, PUT, PATCH, DELETE, OPTIONS")
    );
    assert_eq!(preflight.header("access-control-max-age"), Some("600"));
    let stranger = send(&app, "OPTIONS", "/v1/anything", &[("Origin", "https://evil.example.test")], None).await;
    assert_eq!((stranger.status, stranger.header("access-control-allow-origin")), (204, None));

    let missing = send(&app, "GET", "/v2/nothing", &[], None).await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json["error"]["code"], "not_found");
    assert_eq!(missing.json["error"]["message"], "The requested endpoint does not exist.");
    assert_eq!(missing.json["error"]["request_id"].as_str(), missing.header("x-request-id"));
    let wrong_method = send(&app, "DELETE", "/health", &[], None).await;
    assert_eq!((wrong_method.status, wrong_method.code()), (404, "not_found"));

    let retired = send(&app, "GET", "/v1/vps/anything", &[], None).await;
    assert_eq!((retired.status, retired.code()), (410, "vps_resource_retired"));
}

#[tokio::test]
async fn returns_stable_structured_errors_for_authentication_scopes_json_and_idempotency() {
    let products = ProductMock::start(202, r#"{"queued":true}"#).await;
    let cfg = config(&products.base, false);
    let missing = send(&state(cfg.clone(), store_for(Options::default())), "GET", "/v1/account", &[], None).await;
    assert_eq!(missing.status, 401);
    assert_eq!(missing.code(), "invalid_token");

    let no_scope = send(
        &state(cfg.clone(), store_for(with_scopes(&["account:read"]))),
        "GET",
        "/v1/domains",
        &[AUTH, IP],
        None,
    )
    .await;
    assert_eq!(no_scope.status, 403);
    assert_eq!(no_scope.json["error"]["code"], "insufficient_scope");
    assert_eq!(
        no_scope.json["error"]["message"],
        "This credential requires the domains:read scope."
    );

    let actions = format!("/v1/kvm/instances/{SERVICE_ID}/actions");
    let app = state(cfg.clone(), store_for(Options::default()));
    let invalid_json = send(
        &app,
        "POST",
        &actions,
        &[AUTH, IP, ("Idempotency-Key", "invalid-json-key")],
        Some("not-json"),
    )
    .await;
    assert_eq!((invalid_json.status, invalid_json.code()), (400, "invalid_json"));
    let array = send(
        &app,
        "POST",
        &actions,
        &[AUTH, IP, ("Idempotency-Key", "invalid-json-key")],
        Some("[1]"),
    )
    .await;
    assert_eq!((array.status, array.code()), (400, "invalid_json"));

    let no_idempotency = send(&app, "POST", &actions, &[AUTH, IP], Some(r#"{"action":"restart"}"#)).await;
    assert_eq!((no_idempotency.status, no_idempotency.code()), (400, "idempotency_key_required"));

    let limited_store = store_for(Options {
        scopes: Some(vec!["account:read"]),
        rate_limit_denied: true,
        ..Options::default()
    });
    let limited = send(&state(cfg.clone(), limited_store), "GET", "/v1/account", &[AUTH, IP], None).await;
    assert_eq!((limited.status, limited.code()), (429, "rate_limit_exceeded"));
    let retry: u32 = limited.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=60).contains(&retry));
    assert_eq!(limited.header("x-ratelimit-limit"), Some("100"));
    assert_eq!(limited.header("x-ratelimit-remaining"), Some("0"));

    let conflict_store = store_for(Options {
        scopes: Some(vec!["kvm:power:write"]),
        idempotency_state: Some("conflict"),
        ..Options::default()
    });
    let conflict = send(
        &state(cfg.clone(), conflict_store),
        "POST",
        &actions,
        &[AUTH, IP, ("Idempotency-Key", "conflict-key")],
        Some(r#"{"action":"restart"}"#),
    )
    .await;
    assert_eq!((conflict.status, conflict.code()), (409, "idempotency_key_conflict"));

    let pending_store = store_for(Options {
        scopes: Some(vec!["kvm:power:write"]),
        idempotency_state: Some("pending"),
        ..Options::default()
    });
    let pending = send(
        &state(cfg.clone(), pending_store),
        "POST",
        &actions,
        &[AUTH, IP, ("Idempotency-Key", "pending-key")],
        Some(r#"{"action":"restart"}"#),
    )
    .await;
    assert_eq!((pending.status, pending.code()), (409, "request_in_progress"));

    let replay_store = store_for(Options {
        scopes: Some(vec!["kvm:power:write"]),
        idempotency_state: Some("replay"),
        ..Options::default()
    });
    let replay = send(
        &state(cfg.clone(), replay_store),
        "POST",
        &actions,
        &[AUTH, IP, ("Idempotency-Key", "replay-key")],
        Some(r#"{"action":"restart"}"#),
    )
    .await;
    assert_eq!(replay.status, 202);
    assert_eq!(replay.json["data"], json!({ "replayed": true }));
    // A replay never reaches the product service.
    assert!(products.received().is_empty());
}

#[tokio::test]
async fn refuses_dangerous_operations_from_unlisted_addresses_and_inactive_credentials() {
    let products = ProductMock::start(202, r#"{"queued":true}"#).await;
    let cfg = config(&products.base, false);
    let actions = format!("/v1/kvm/instances/{SERVICE_ID}/actions");
    let store = store_for(with_scopes(&["kvm:power:write"]));
    let elsewhere = send(
        &state(cfg.clone(), store.clone()),
        "POST",
        &actions,
        &[AUTH, ("X-Real-IP", "192.0.2.1"), ("Idempotency-Key", "ipv4-check-1")],
        Some("{}"),
    )
    .await;
    assert_eq!((elsewhere.status, elsewhere.code()), (403, "source_ipv4_not_allowed"));
    // The rejection is recorded as an operation with its status.
    let usage = store.calls("insert");
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].1["request_kind"], "operation");
    assert_eq!(usage[0].1["http_status"], 403);
    assert_eq!(usage[0].1["client_ipv4"], "192.0.2.1");
    // X-Forwarded-For is never trusted.
    let forwarded = send(
        &state(cfg.clone(), store),
        "POST",
        &actions,
        &[AUTH, ("X-Forwarded-For", "127.0.0.1"), ("Idempotency-Key", "ipv4-check-2")],
        Some("{}"),
    )
    .await;
    assert_eq!(forwarded.code(), "source_ipv4_not_allowed");

    let revoked = Arc::new(MockStore::new(
        Box::new(|path: &str| {
            if path.starts_with("dashboard_api_keys?") {
                json!([{ "id": "k", "user_id": USER_ID, "scopes": [], "expires_at": "2099-01-01T00:00:00Z", "revoked_at": "2026-01-01T00:00:00Z", "disabled_at": null }])
            } else {
                json!([])
            }
        }),
        Box::new(|_: &str, _: &Value| json!(true)),
    ));
    let answer = send(&state(cfg.clone(), revoked), "GET", "/v1/account", &[AUTH, IP], None).await;
    assert_eq!((answer.status, answer.code()), (401, "invalid_api_key"));
    let unknown = Arc::new(MockStore::new(
        Box::new(|_: &str| json!([])),
        Box::new(|_: &str, _: &Value| json!(true)),
    ));
    let answer = send(&state(cfg.clone(), unknown.clone()), "GET", "/v1/account", &[AUTH, IP], None).await;
    assert_eq!((answer.status, answer.code()), (401, "invalid_api_key"));
    let answer = send(
        &state(cfg, unknown),
        "GET",
        "/v1/account",
        &[("Authorization", "Bearer kh_oauth_x"), IP],
        None,
    )
    .await;
    assert_eq!((answer.status, answer.code()), (401, "invalid_token"));
    assert_eq!(answer.json["error"]["message"], "The OAuth access token is invalid.");
}

#[tokio::test]
async fn serves_every_read_route_and_keeps_direct_records_tenant_scoped() {
    let products = ProductMock::start(200, r#"{"product":"ok"}"#).await;
    let cfg = config(&products.base, false);
    let routes: Vec<(String, &'static str)> = vec![
        ("/v1/account".into(), "account:read"),
        ("/v1/account/api-usage".into(), "account:usage:read"),
        ("/v1/services".into(), "services:read"),
        (format!("/v1/services/{SERVICE_ID}"), "services:read"),
        ("/v1/domains".into(), "domains:read"),
        (format!("/v1/domains/{SERVICE_ID}"), "domains:read"),
        (format!("/v1/domains/{SERVICE_ID}/dns"), "domains:read"),
        ("/v1/lxc/instances".into(), "lxc:read"),
        (format!("/v1/lxc/instances/{SERVICE_ID}"), "lxc:read"),
        (format!("/v1/lxc/instances/{SERVICE_ID}/metrics"), "lxc:read"),
        (format!("/v1/lxc/instances/{SERVICE_ID}/snapshots"), "lxc:read"),
        ("/v1/email/services".into(), "email:read"),
        ("/v1/hosting/services".into(), "hosting:read"),
        (format!("/v1/hosting/services/{SERVICE_ID}/stats"), "hosting:read"),
        ("/v1/kvm/instances".into(), "kvm:read"),
        (format!("/v1/kvm/instances/{SERVICE_ID}"), "kvm:read"),
        (format!("/v1/kvm/instances/{SERVICE_ID}/snapshots"), "kvm:read"),
    ];
    for (path, scope) in &routes {
        let store = store_for(with_scopes(&[scope]));
        let response = send(&state(cfg.clone(), store.clone()), "GET", path, &[AUTH, IP], None).await;
        assert_eq!(response.status, 200, "{path}");
        assert!(response.json.get("data").is_some(), "{path}");
        // Every database read is filtered by the authenticated owner.
        for (rest, _) in store.calls("rest") {
            if !rest.starts_with("dashboard_api_keys?") {
                assert!(
                    rest.contains(USER_ID) || rest.contains(&format!("{USER_ID}-external")),
                    "{path}: {rest}"
                );
            }
        }
        let usage = store.calls("insert");
        assert_eq!(usage.len(), 1, "{path}");
        assert_eq!(usage[0].1["status"], "succeeded");
        assert_eq!(usage[0].1["request_kind"], "read");
    }
    let urls: Vec<String> = products.received().iter().map(|r| r.url.clone()).collect();
    assert!(urls.iter().any(|u| u == "/domain/domains"), "{urls:?}");
    assert!(urls.iter().any(|u| u == "/lxc?path=%2Fdetails"), "{urls:?}");
    assert!(
        urls.iter()
            .any(|u| u == "/lxc?path=%2Finstances%2F22222222-2222-4222-8222-222222222222%2Fmetrics"),
        "{urls:?}"
    );
    assert!(urls.iter().any(|u| u == "/hosting/service/stats"), "{urls:?}");
}

#[tokio::test]
async fn summarises_api_usage() {
    let rest = Box::new(|path: &str| {
        if path.starts_with("dashboard_api_keys?") {
            return json!([{ "id": "k", "user_id": USER_ID, "scopes": ["account:usage:read"], "rate_limit_per_minute": 60, "expires_at": "2099-01-01T00:00:00Z", "revoked_at": null, "disabled_at": null }]);
        }
        json!([
            { "status": "succeeded", "client_ipv4": "192.0.2.1" },
            { "status": "rejected", "client_ipv4": "192.0.2.1" },
            { "status": "succeeded", "client_ipv4": null },
            { "status": "succeeded", "client_ipv4": "192.0.2.2" },
        ])
    });
    let store = Arc::new(MockStore::new(rest, Box::new(|_: &str, _: &Value| json!(true))));
    let answer = send(
        &state(config("http://unused.test", false), store.clone()),
        "GET",
        "/v1/account/api-usage",
        &[AUTH, IP],
        None,
    )
    .await;
    assert_eq!(
        answer.json["data"]["summary"],
        json!({ "total": 4, "successful": 3, "rejected": 1, "distinctIpv4": 2 })
    );
    assert!(store.calls("rest")[1].0.ends_with("&order=occurred_at.desc&limit=500"));
}

#[tokio::test]
async fn serves_every_mutation_route_with_the_documented_method_and_idempotency_contract() {
    let products = ProductMock::start(202, r#"{"queued":true}"#).await;
    let cfg = config(&products.base, false);
    let s = SERVICE_ID;
    let r = RECORD_ID;
    let cases: Vec<(String, &str, &'static str, Option<Value>)> = vec![
        (
            format!("/v1/domains/{s}/auto-renew"),
            "PUT",
            "domains:write",
            Some(json!({ "enabled": true })),
        ),
        (
            format!("/v1/domains/{s}/nameservers"),
            "PUT",
            "domains:write",
            Some(json!({ "nameServers": ["ns1.example.test", "ns2.example.test"] })),
        ),
        (
            format!("/v1/domains/{s}/dns"),
            "POST",
            "domains:dns:write",
            Some(json!({ "type": "A", "name": "@", "content": "192.0.2.1" })),
        ),
        (
            format!("/v1/domains/{s}/dns/{r}"),
            "PUT",
            "domains:dns:write",
            Some(json!({ "content": "192.0.2.2" })),
        ),
        (format!("/v1/domains/{s}/dns/{r}"), "DELETE", "domains:dns:write", None),
        (format!("/v1/email/services/{s}/provision"), "POST", "email:write", Some(json!({}))),
        (format!("/v1/email/services/{s}/dns/sync"), "POST", "email:write", Some(json!({}))),
        (
            format!("/v1/hosting/services/{s}/panel-access"),
            "POST",
            "hosting:panel:access",
            Some(json!({ "target": "panel" })),
        ),
        (
            format!("/v1/kvm/instances/{s}/actions"),
            "POST",
            "kvm:power:write",
            Some(json!({ "action": "restart" })),
        ),
        (
            format!("/v1/lxc/instances/{s}/actions"),
            "POST",
            "lxc:power:write",
            Some(json!({ "action": "restart" })),
        ),
        (
            format!("/v1/lxc/instances/{s}/snapshots"),
            "POST",
            "lxc:snapshots:write",
            Some(json!({ "action": "create", "name": "before-upgrade" })),
        ),
        (
            format!("/v1/lxc/instances/{s}/password"),
            "POST",
            "lxc:credentials:write",
            Some(json!({ "password": "Safe-password-123" })),
        ),
        (
            format!("/v1/lxc/instances/{s}/reinstall"),
            "POST",
            "lxc:reinstall",
            Some(json!({ "distribution": "ubuntu-24.04" })),
        ),
        (
            format!("/v1/lxc/instances/{s}/terminal-ticket"),
            "POST",
            "lxc:terminal:access",
            Some(json!({})),
        ),
        (
            format!("/v1/lxc/instances/{s}/auto-renew"),
            "PUT",
            "lxc:subscription:write",
            Some(json!({ "enabled": true })),
        ),
        (
            format!("/v1/lxc/instances/{s}/billing-period"),
            "PUT",
            "lxc:subscription:write",
            Some(json!({ "billingMonths": 3 })),
        ),
        (
            format!("/v1/kvm/instances/{s}/auto-renew"),
            "PUT",
            "kvm:subscription:write",
            Some(json!({ "enabled": true })),
        ),
        (
            format!("/v1/kvm/instances/{s}/snapshots"),
            "POST",
            "kvm:snapshots:write",
            Some(json!({ "name": "test" })),
        ),
        (
            format!("/v1/kvm/instances/{s}/snapshots/{r}"),
            "PATCH",
            "kvm:snapshots:write",
            Some(json!({ "name": "renamed" })),
        ),
        (
            format!("/v1/kvm/instances/{s}/snapshots/{r}"),
            "DELETE",
            "kvm:snapshots:write",
            None,
        ),
    ];
    for (index, (path, method, scope, body)) in cases.iter().enumerate() {
        let key = format!("contract-key-{index}");
        let store = store_for(with_scopes(&[scope]));
        let text = body.as_ref().map(|b| b.to_string());
        let response = send(
            &state(cfg.clone(), store.clone()),
            method,
            path,
            &[AUTH, IP, ("Idempotency-Key", &key)],
            text.as_deref(),
        )
        .await;
        assert_eq!(response.status, 202, "{method} {path}: {}", response.text);
        assert_eq!(response.json["data"], json!({ "queued": true }));
        let rpcs: Vec<String> = store.calls("rpc").into_iter().map(|(name, _)| name).collect();
        // DNS and name server changes, passwords and reinstalls are also counted against the account's quota.
        let capped = (path.starts_with("/v1/domains/") && path.contains("/dns"))
            || ["/nameservers", "/password", "/reinstall"].iter().any(|end| path.ends_with(end));
        let mut expected = vec!["consume_dashboard_api_key_rate_limit", "claim_dashboard_api_idempotency_key"];
        if capped {
            expected.push("consume_api_operation_quota");
        }
        expected.push("complete_dashboard_api_idempotency_key");
        assert_eq!(rpcs, expected, "{method} {path}");
        let calls = store.calls("rpc");
        let complete = &calls.last().unwrap().1;
        assert_eq!(complete["p_response_status"], 202);
        assert_eq!(complete["p_idempotency_key"], key.as_str());
        assert_eq!(complete["p_response_body"]["request_id"], response.json["request_id"]);
        assert_eq!(store.calls("insert")[0].1["request_kind"], "operation");
    }
    let received = products.received();
    assert_eq!(received.len(), cases.len());
    assert!(
        received
            .iter()
            .all(|c| ["POST", "PUT", "PATCH", "DELETE"].contains(&c.method.as_str()))
    );
}

#[tokio::test]
async fn forwards_the_documented_product_requests() {
    let products = ProductMock::start(200, r#"{"ok":true}"#).await;
    let cfg = config(&products.base, false);
    let s = SERVICE_ID;
    let r = RECORD_ID;
    struct Case {
        path: String,
        method: &'static str,
        scope: &'static str,
        body: &'static str,
        upstream: (&'static str, String, String),
    }
    let case = |path: String, method, scope, body, up_method, up_url: String, up_body: String| Case {
        path,
        method,
        scope,
        body,
        upstream: (up_method, up_url, up_body),
    };
    let cases = [
        case(
            format!("/v1/domains/{s}/dns/{r}"),
            "DELETE",
            "domains:dns:write",
            "",
            "DELETE",
            format!("/domain/domains/{s}/dns/{r}"),
            "{}".into(),
        ),
        case(
            format!("/v1/email/services/{s}/provision"),
            "POST",
            "email:write",
            r#"{"extra":1}"#,
            "POST",
            "/email/".into(),
            format!(r#"{{"action":"provision_service","serviceId":"{s}"}}"#),
        ),
        case(
            format!("/v1/hosting/services/{s}/panel-access"),
            "POST",
            "hosting:panel:access",
            "{}",
            "POST",
            "/hosting/service/login".into(),
            format!(r#"{{"serviceId":"{s}"}}"#),
        ),
        case(
            format!("/v1/lxc/instances/{s}/billing-period"),
            "PUT",
            "lxc:subscription:write",
            r#"{"billingMonths":3.0}"#,
            "POST",
            format!("/lxc?path=%2Finstances%2F{s}%2Fsubscription"),
            r#"{"action":"set_billing_period","billingMonths":3}"#.into(),
        ),
        case(
            format!("/v1/kvm/instances/{s}/snapshots/rollback"),
            "POST",
            "kvm:snapshots:write",
            r#"{"snapshotId":"snap-1"}"#,
            "POST",
            "/lxc?path=%2Fsnapshots%2Frollback".into(),
            format!(r#"{{"serviceId":"{s}","snapshotId":"snap-1"}}"#),
        ),
        case(
            format!("/v1/kvm/instances/{s}/snapshots/snap-1"),
            "PATCH",
            "kvm:snapshots:write",
            r#"{"description":"d"}"#,
            "POST",
            "/lxc?path=%2Fsnapshots%2Fupdate".into(),
            format!(r#"{{"serviceId":"{s}","snapshotId":"snap-1","description":"d"}}"#),
        ),
        case(
            format!("/v1/kvm/instances/{s}/cancel"),
            "POST",
            "kvm:subscription:write",
            "",
            "POST",
            "/lxc?path=%2Fcancel".into(),
            format!(r#"{{"serviceId":"{s}"}}"#),
        ),
    ];
    for (
        index,
        Case {
            path,
            method,
            scope,
            body,
            upstream,
        },
    ) in cases.iter().enumerate()
    {
        let key = format!("forward-key-{index}");
        let body = (!body.is_empty()).then_some(*body);
        let response = send(
            &state(cfg.clone(), store_for(with_scopes(&[scope]))),
            method,
            path,
            &[AUTH, IP, ("Idempotency-Key", &key)],
            body,
        )
        .await;
        assert_eq!(response.status, 200, "{method} {path}: {}", response.text);
        let call = products.received().pop().unwrap();
        assert_eq!(
            (call.method.as_str(), call.url.clone(), call.body.clone()),
            (upstream.0, upstream.1.clone(), upstream.2.clone()),
            "{method} {path}"
        );
        assert_eq!(
            call.headers["x-kmerhosting-gateway-user-id"],
            if path.contains("/domains/") || path.contains("/email/") {
                format!("{USER_ID}-external")
            } else {
                USER_ID.to_string()
            }
        );
    }
}

#[tokio::test]
async fn preserves_upstream_api_error_code_and_message() {
    let products = ProductMock::start(
        409,
        r#"{"error":{"code":"domain_busy","message":"Domain operation is already running."}}"#,
    )
    .await;
    let response = send(
        &state(config(&products.base, false), store_for(with_scopes(&["domains:read"]))),
        "GET",
        "/v1/domains",
        &[AUTH, IP],
        None,
    )
    .await;
    assert_eq!(response.status, 409);
    assert_eq!(response.json["error"]["code"], "domain_busy");
    assert_eq!(response.json["error"]["message"], "Domain operation is already running.");
}

#[tokio::test]
async fn records_and_replays_failed_mutations_with_their_error() {
    let products = ProductMock::start(422, r#"{"error":{"code":"invalid_record","message":"Bad record."}}"#).await;
    let store = store_for(with_scopes(&["domains:dns:write"]));
    let path = format!("/v1/domains/{SERVICE_ID}/dns");
    let response = send(
        &state(config(&products.base, false), store.clone()),
        "POST",
        &path,
        &[AUTH, IP, ("Idempotency-Key", "failing-key")],
        Some("{}"),
    )
    .await;
    assert_eq!((response.status, response.code()), (422, "invalid_record"));
    let rpcs = store.calls("rpc");
    assert_eq!(rpcs[2].0, "consume_api_operation_quota");
    assert_eq!(
        rpcs[2].1,
        json!({ "p_user_id": USER_ID, "p_bucket": "dns_changes", "p_limit": 300, "p_window_seconds": 3600 })
    );
    let complete = &rpcs[3];
    assert_eq!(complete.0, "complete_dashboard_api_idempotency_key");
    assert_eq!(complete.1["p_response_status"], 422);
    assert_eq!(complete.1["p_response_body"], response.json);
    let usage = &store.calls("insert")[0].1;
    assert_eq!(
        (
            usage["status"].as_str(),
            usage["request_kind"].as_str(),
            usage["http_status"].as_u64()
        ),
        (Some("rejected"), Some("mutation"), Some(422))
    );
    assert_eq!(usage["route"], "/v1/domains/:id/dns");
}

#[tokio::test]
async fn authenticates_user_scoped_oauth_tokens_without_changing_tenant_ownership() {
    let store = store_for(Options {
        oauth: true,
        owner: Some(USER_ID),
        scopes: Some(vec!["services:read"]),
        ..Options::default()
    });
    let response = send(
        &state(config("http://unused.test", false), store.clone()),
        "GET",
        "/v1/services",
        &[("Authorization", "Bearer kh_oauth_test"), IP],
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json["data"][0]["user_id"], USER_ID);
    let rpcs = store.calls("rpc");
    assert_eq!(rpcs[0].0, "consume_dashboard_oauth_rate_limit");
    assert_eq!(rpcs[0].1, json!({ "p_token_id": "oauth-token-id", "p_limit": 100 }));
    assert!(store.calls("update")[0].0 == "dashboard_oauth_access_tokens?id=eq.oauth-token-id");
    let usage = store.calls("insert");
    assert_eq!(usage[0].0, "dashboard_oauth_usage");
    let keys: Vec<&String> = usage[0].1.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["oauth_token_id", "user_id", "request_id", "operation", "status", "metadata"]);
}

#[tokio::test]
async fn looks_up_api_keys_by_hash_and_marks_them_used() {
    let store = store_for(with_scopes(&["account:read"]));
    let response = send(
        &state(config("http://unused.test", false), store.clone()),
        "GET",
        "/v1/account",
        &[("Authorization", "Bearer kh_live_example"), IP, ("User-Agent", "sdk/1")],
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json["data"], json!({ "id": USER_ID, "email": "test@example.com" }));
    let rest = store.calls("rest");
    assert_eq!(
        rest[0].0,
        "dashboard_api_keys?select=id,user_id,scopes,rate_limit_per_minute,expires_at,revoked_at,disabled_at,allowed_ipv4&secret_hash=eq.40ed4b96dd543521d4b47f8b97adef641e6b164202fd83d0a356e34bc7fa663d&limit=1"
    );
    let update = &store.calls("update")[0];
    assert_eq!(update.0, "dashboard_api_keys?id=eq.api-key-id");
    let used = update.1["last_used_at"].as_str().unwrap();
    assert!(used.len() == 24 && used.ends_with('Z'), "{used}");
    let usage = &store.calls("insert")[0];
    assert_eq!(usage.0, "dashboard_api_key_usage");
    let keys: Vec<&String> = usage.1.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "api_key_id",
            "user_id",
            "request_id",
            "product",
            "service",
            "operation",
            "status",
            "billable",
            "cost_usd_micros",
            "client_ipv4",
            "user_agent",
            "http_method",
            "route",
            "http_status",
            "request_kind",
            "metadata"
        ]
    );
    assert_eq!(usage.1["user_agent"], "sdk/1");
    assert_eq!(usage.1["operation"], "account.read");
    assert_eq!(usage.1["request_id"], response.json["request_id"]);
}

#[tokio::test]
async fn a_read_only_copy_refuses_every_change_before_authentication() {
    let mut cfg = config("https://products.example.test", true);
    cfg.read_only = true;
    let app = state(cfg, store_for(Options::default()));
    for (method, path) in [
        ("POST", "/v1/domains/register"),
        ("PUT", "/v1/anything"),
        ("PATCH", "/v1/anything"),
        ("DELETE", "/v1/anything"),
        ("POST", "/v1/charge-requests"),
    ] {
        let answer = send(&app, method, path, &[], Some(r#"{}"#)).await;
        assert_eq!((answer.status, answer.code()), (403, "read_only"), "{method} {path}");
    }
    let health = send(&app, "GET", "/health", &[], None).await;
    assert_eq!(health.status, 200);
    let read = send(&app, "GET", "/v1/account", &[], None).await;
    assert_ne!(read.code(), "read_only");
    let preflight = send(&app, "OPTIONS", "/v1/anything", &[], None).await;
    assert_eq!(preflight.status, 204);
}
