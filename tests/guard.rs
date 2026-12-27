//! What keeps the API from being used to automate abuse: operations removed from the API, free plans
//! and free hosting kept in the Dashboard, and per-account quotas.

mod common;

use std::sync::Arc;

use common::{MockStore, ProductMock, config, send, state};
use serde_json::{Value, json};

const USER_ID: &str = "11111111-1111-4111-8111-111111111111";
const SERVICE_ID: &str = "22222222-2222-4222-8222-222222222222";
const AUTH: (&str, &str) = ("Authorization", "Bearer kh_live_test");
const IP: (&str, &str) = ("X-Real-IP", "127.0.0.1");
const KEY: (&str, &str) = ("Idempotency-Key", "guard-key-0001");
const QUOTA: &str = "consume_api_operation_quota";

struct Options {
    scopes: Vec<&'static str>,
    /// The answer of `consume_api_operation_quota`.
    quota: Value,
    /// `current_plan_code` of the shared hosting service, when there is one.
    hosting_plan: Option<&'static str>,
    claim: &'static str,
}

impl Options {
    fn scopes(scopes: &[&'static str]) -> Self {
        Options {
            scopes: scopes.to_vec(),
            quota: json!(true),
            hosting_plan: None,
            claim: "created",
        }
    }
}

fn store(options: Options) -> Arc<MockStore> {
    let key = json!({
        "id": "api-key-id", "user_id": USER_ID, "scopes": options.scopes, "rate_limit_per_minute": 100,
        "expires_at": "2099-01-01T00:00:00.000Z", "revoked_at": null, "disabled_at": null, "allowed_ipv4": ["127.0.0.1"],
    });
    let plan = options.hosting_plan;
    let rest = Box::new(move |path: &str| -> Value {
        if path.starts_with("dashboard_api_keys?") {
            json!([key])
        } else if path.starts_with("dashboard_shared_hosting_services?") {
            plan.map(|p| json!([{ "current_plan_code": p }])).unwrap_or(json!([]))
        } else if path.starts_with("dashboard_services?") {
            json!([{ "id": SERVICE_ID }])
        } else {
            json!([])
        }
    });
    let quota = options.quota;
    let claim = options.claim;
    let rpc = Box::new(move |name: &str, _: &Value| -> Value {
        if name == QUOTA {
            quota.clone()
        } else if name.starts_with("consume_") {
            json!(true)
        } else if claim == "replay" {
            json!({ "state": "replay", "response_status": 200, "response_body": { "data": { "replayed": true }, "request_id": "r" } })
        } else {
            json!({ "state": claim })
        }
    });
    let mut store = MockStore::new(rest, rpc);
    store.identity = Some(format!("{USER_ID}-external"));
    Arc::new(store)
}

/// The application with the dashboard functions and the product services on one recording mock.
async fn setup(options: Options) -> (kmerhosting_api::AppState, ProductMock, Arc<MockStore>) {
    let mock = ProductMock::start(200, r#"{"ok":true}"#).await;
    let mut settings = config(&mock.base, false);
    settings.supabase_url = mock.base.clone();
    let db = store(options);
    (state(settings, db.clone()), mock, db)
}

fn rpc_names(db: &MockStore) -> Vec<String> {
    db.calls("rpc").into_iter().map(|(name, _)| name).collect()
}

#[tokio::test]
async fn operations_kept_in_the_dashboard_are_not_routes() {
    let all = [
        "account:write",
        "support:write",
        "billing:write",
        "orders:write",
        "affiliate:payouts:write",
    ];
    let (app, mock, _) = setup(Options::scopes(&all)).await;
    for path in [
        "/v1/referral/attach",
        "/v1/support/tickets/T-1/rating",
        "/v1/billing/refunds",
        "/v1/partner/activate",
        "/v1/affiliate/payouts",
    ] {
        let response = send(&app, "POST", path, &[AUTH, IP, KEY], Some(r#"{"methodId":"m","rating":5}"#)).await;
        assert_eq!((response.status, response.code()), (404, "not_found"), "{path}");
    }
    assert!(mock.received().is_empty());
}

#[tokio::test]
async fn free_plans_are_refused_before_any_call() {
    let (app, mock, db) = setup(Options::scopes(&["orders:write"])).await;
    let cases = [
        ("/v1/hosting/services", r#"{"planCode":"free-da","primaryDomain":"example.cm"}"#),
        ("/v1/hosting/services", r#"{"planCode":"FREE"}"#),
        ("/v1/email/services", r#"{"planCode":"starter","freeGrant":true}"#),
        (
            "/v1/lxc/instances/22222222-2222-4222-8222-222222222222/upgrade",
            r#"{"targetPlan":"free-vps"}"#,
        ),
    ];
    for (index, (path, body)) in cases.iter().enumerate() {
        let key = format!("free-plan-{index:04}");
        let response = send(&app, "POST", path, &[AUTH, IP, ("Idempotency-Key", &key)], Some(body)).await;
        assert_eq!(
            (response.status, response.code()),
            (403, "free_plan_dashboard_only"),
            "{path} {body}"
        );
        assert_eq!(
            response.json["error"]["message"],
            "Free plans are ordered in the KmerHosting Dashboard."
        );
    }
    assert!(mock.received().is_empty());
    // Refused like any other failure: answered, kept for the key and recorded, without using the quota.
    let rpcs = rpc_names(&db);
    assert!(!rpcs.iter().any(|n| n == QUOTA), "{rpcs:?}");
    let completed: Vec<_> = db
        .calls("rpc")
        .into_iter()
        .filter(|(n, _)| n == "complete_dashboard_api_idempotency_key")
        .collect();
    assert_eq!(completed.len(), cases.len());
    assert_eq!(completed[0].1["p_response_status"], 403);
    assert_eq!(completed[0].1["p_response_body"]["error"]["code"], "free_plan_dashboard_only");
    let usage = db.calls("insert");
    assert_eq!(usage.len(), cases.len());
    assert!(usage.iter().all(|(_, u)| u["status"] == "rejected" && u["http_status"] == 403));

    // A paid plan goes through, counted against the new-services quota.
    let paid = send(
        &app,
        "POST",
        "/v1/hosting/services",
        &[AUTH, IP, KEY],
        Some(r#"{"planCode":"starter","primaryDomain":"example.cm"}"#),
    )
    .await;
    assert_eq!(paid.status, 200, "{}", paid.text);
    assert_eq!(mock.received().len(), 1);
    let (_, args) = db.calls("rpc").into_iter().find(|(n, _)| n == QUOTA).unwrap();
    assert_eq!(
        args,
        json!({ "p_user_id": USER_ID, "p_bucket": "new_services", "p_limit": 10, "p_window_seconds": 86400 })
    );
}

#[tokio::test]
async fn free_hosting_cannot_open_its_panel_or_change_through_the_api() {
    let options = Options {
        hosting_plan: Some("free-da"),
        ..Options::scopes(&["hosting:panel:access", "hosting:credentials:write", "orders:write"])
    };
    let (app, mock, db) = setup(options).await;
    let panel = format!("/v1/hosting/services/{SERVICE_ID}/panel-access");
    let response = send(&app, "POST", &panel, &[AUTH, IP, KEY], Some(r#"{"target":"panel"}"#)).await;
    assert_eq!((response.status, response.code()), (403, "free_plan_dashboard_only"));
    assert_eq!(
        response.json["error"]["message"],
        "Manage free hosting from the KmerHosting Dashboard. The API can only read it."
    );
    assert!(
        db.calls("rest")
            .iter()
            .any(|(p, _)| p == &format!("dashboard_shared_hosting_services?select=current_plan_code&service_id=eq.{SERVICE_ID}&limit=1"))
    );
    let reset = format!("/v1/hosting/services/{SERVICE_ID}/credentials/reset");
    let response = send(&app, "POST", &reset, &[AUTH, IP, ("Idempotency-Key", "guard-key-0002")], Some("{}")).await;
    assert_eq!((response.status, response.code()), (403, "free_plan_dashboard_only"));
    assert!(mock.received().is_empty());
    assert!(!rpc_names(&db).iter().any(|n| n == QUOTA));

    // Moving to a paid plan stays available.
    let upgrade = format!("/v1/hosting/services/{SERVICE_ID}/upgrade");
    let response = send(
        &app,
        "POST",
        &upgrade,
        &[AUTH, IP, ("Idempotency-Key", "guard-key-0003")],
        Some(r#"{"targetPlanCode":"starter"}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(mock.received().len(), 1);
}

#[tokio::test]
async fn paid_hosting_opens_its_panel() {
    let options = Options {
        hosting_plan: Some("starter"),
        ..Options::scopes(&["hosting:panel:access"])
    };
    let (app, mock, _) = setup(options).await;
    let panel = format!("/v1/hosting/services/{SERVICE_ID}/panel-access");
    let response = send(&app, "POST", &panel, &[AUTH, IP, KEY], Some("{}")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(mock.received()[0].url, "/hosting/service/login");
}

#[tokio::test]
async fn a_spent_quota_answers_429_and_reaches_nothing() {
    let options = Options {
        quota: json!(false),
        ..Options::scopes(&["support:write", "billing:read"])
    };
    let (app, mock, db) = setup(options).await;
    let response = send(
        &app,
        "POST",
        "/v1/support/tickets",
        &[AUTH, IP, KEY],
        Some(r#"{"subject":"a","message":"b"}"#),
    )
    .await;
    assert_eq!((response.status, response.code()), (429, "operation_quota_exceeded"));
    assert_eq!(
        response.json["error"]["message"],
        "This account reached the API limit for this kind of operation (3 per day). Try again later or use the Dashboard."
    );
    assert_eq!(response.header("retry-after"), Some("86400"));
    let rpcs = db.calls("rpc");
    let (_, args) = rpcs.iter().find(|(n, _)| n == QUOTA).unwrap();
    assert_eq!(
        args,
        &json!({ "p_user_id": USER_ID, "p_bucket": "support_tickets", "p_limit": 3, "p_window_seconds": 86400 })
    );
    let complete = rpcs.last().unwrap();
    assert_eq!(complete.0, "complete_dashboard_api_idempotency_key");
    assert_eq!(complete.1["p_response_status"], 429);
    assert_eq!(db.calls("insert")[0].1["http_status"], 429);

    // A capped read: promo code checks.
    let promo = send(
        &app,
        "POST",
        "/v1/billing/promo-quote",
        &[AUTH, IP],
        Some(r#"{"code":"X","product":"hosting"}"#),
    )
    .await;
    assert_eq!((promo.status, promo.code()), (429, "operation_quota_exceeded"));
    assert!(promo.json["error"]["message"].as_str().unwrap().contains("(10 per hour)"));
    assert_eq!(promo.header("retry-after"), Some("3600"));
    assert!(mock.received().is_empty());
}

#[tokio::test]
async fn a_quota_answer_other_than_true_refuses() {
    let options = Options {
        quota: json!({ "allowed": true }),
        ..Options::scopes(&["account:read"])
    };
    let (app, mock, _) = setup(options).await;
    let response = send(&app, "GET", "/v1/account/data-export", &[AUTH, IP], None).await;
    assert_eq!((response.status, response.code()), (429, "operation_quota_exceeded"));
    assert!(response.json["error"]["message"].as_str().unwrap().contains("(1 per day)"));
    assert!(mock.received().is_empty());
}

#[tokio::test]
async fn a_replay_does_not_count_against_the_quota() {
    let options = Options {
        quota: json!(false),
        claim: "replay",
        ..Options::scopes(&["support:write"])
    };
    let (app, mock, db) = setup(options).await;
    let response = send(
        &app,
        "POST",
        "/v1/support/tickets",
        &[AUTH, IP, KEY],
        Some(r#"{"subject":"a","message":"b"}"#),
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json["data"], json!({ "replayed": true }));
    assert!(!rpc_names(&db).iter().any(|n| n == QUOTA));
    assert!(mock.received().is_empty());
}

#[tokio::test]
async fn uncapped_operations_do_not_touch_the_quota() {
    let (app, _, db) = setup(Options::scopes(&["support:write"])).await;
    let response = send(&app, "POST", "/v1/support/tickets/T-1/close", &[AUTH, IP, KEY], Some("{}")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(!rpc_names(&db).iter().any(|n| n == QUOTA));
}

#[tokio::test]
async fn merchant_charge_requests_are_capped_per_merchant() {
    let key = json!({
        "id": "merchant-key", "user_id": "merchant-owner", "scopes": ["charges:write"], "rate_limit_per_minute": 60,
        "expires_at": "2099-01-01T00:00:00Z", "revoked_at": null, "disabled_at": null, "allowed_ipv4": ["127.0.0.1"],
    });
    let db = Arc::new(MockStore::new(
        Box::new(move |path: &str| {
            if path.starts_with("dashboard_api_keys?") {
                json!([key])
            } else {
                json!([])
            }
        }),
        Box::new(|name: &str, _: &Value| if name == QUOTA { json!(false) } else { json!(true) }),
    ));
    let app = state(config("http://unused.test", false), db.clone());
    let response = send(
        &app,
        "POST",
        "/v1/charge-requests",
        &[AUTH, IP, KEY],
        Some(r#"{"customer_id":"11111111-1111-4111-8111-111111111111"}"#),
    )
    .await;
    assert_eq!((response.status, response.code()), (429, "operation_quota_exceeded"));
    let rpcs = db.calls("rpc");
    assert_eq!(rpcs.last().unwrap().0, QUOTA);
    assert_eq!(
        rpcs.last().unwrap().1,
        json!({ "p_user_id": "merchant-owner", "p_bucket": "charge_requests", "p_limit": 100, "p_window_seconds": 86400 })
    );
}

#[tokio::test]
async fn reads_the_last_saved_usage_of_every_vps() {
    let (app, mock, _) = setup(Options::scopes(&["lxc:read"])).await;
    let response = send(&app, "GET", "/v1/lxc/usage", &[AUTH, IP], None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["data"], json!({ "ok": true }));
    let received = &mock.received()[0];
    assert_eq!(
        received.url,
        "/functions/v1/dashboard-service-inventory-v2?path=%2Faccount%2Flxc-usage"
    );
    assert_eq!(received.method, "POST");
}
