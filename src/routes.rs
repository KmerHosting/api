//! The HTTP surface of the gateway: the port of `handle` and its helpers in `src/index.ts`.
//!
//! Dispatch is done by hand, in the same order and with the same regular expressions as the
//! TypeScript `handle`, instead of with axum's router: an unknown path or a known path with the wrong
//! method falls through to the same `404 not_found` body, a trailing slash is ignored, and the
//! matching rules (case-insensitive ids, the KVM snapshot id pattern) stay exactly as they were.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value, json};

use crate::catalog::{self, Call, Op, Special};
use crate::charges::{CHARGE_SCOPE, create_charge_request, read_charge_request};
use crate::config::Config;
use crate::delegated::{FunctionCall, FunctionResponse, call_function};
use crate::error::{ApiError, Error, Result};
use crate::gateway::{GatewayCall, Product, ProductResponse, call_product, product_error};
use crate::guard;
use crate::js;
use crate::openapi;
use crate::security::{
    assert_active_key, assert_active_token, extract_bearer_credential, rate_limit_headers_now, require_allowed_ipv4, require_scope, sha256,
    trusted_client_ipv4,
};
use crate::store::{Store, SupabaseRest};

/// Largest request body read. nginx already refuses more than 64 KiB in production.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// RapiDoc 9.3.8 (MIT, Lit web components): the interactive documentation at /docs.
const RAPIDOC_JS: &[u8] = include_bytes!("../assets/rapidoc/rapidoc-min.js");

const DOCS_HTML: &str = r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>KmerHosting API</title><script type="module" src="/docs/rapidoc-min.js"></script><style>html,body{margin:0;height:100%}</style></head><body><rapi-doc spec-url="/openapi.json" theme="light" render-style="read" show-header="false" allow-try="true" allow-authentication="true" persist-auth="true" schema-style="table" heading-text="KmerHosting API"></rapi-doc></body></html>"#;

const SERVICE_COLUMNS: &str = "id,service_type,source_system,source_record_id,display_name,status,management_mode,plan_name,renewal_price,renewal_currency,billing_months,activated_at,renews_at,auto_renew,grace_ends_at,cancellation_requested_at,cancel_at,created_at,updated_at";

/// Shared state of the server.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub store: Arc<dyn Store>,
    pub http: reqwest::Client,
    openapi: Arc<String>,
}

impl AppState {
    pub fn new(config: Config, store: Arc<dyn Store>, http: reqwest::Client) -> Self {
        AppState {
            config: Arc::new(config),
            store,
            http,
            openapi: Arc::new(openapi::served()),
        }
    }

    /// The production state: Supabase over PostgREST with the service-role key.
    pub fn production(config: Config) -> Self {
        let http = http_client();
        let store = Arc::new(SupabaseRest::new(&config, http.clone()));
        Self::new(config, store, http)
    }
}

/// The outgoing HTTP client (Supabase and product services). Like `fetch`, it follows up to 20
/// redirects; unlike `fetch`, a call gives up after 60 seconds, nginx's own proxy timeout.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(20))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("HTTP client")
}

/// The axum application: every request goes to [`handle`].
pub fn app(state: AppState) -> Router {
    Router::new().fallback(entry).with_state(state)
}

async fn entry(State(state): State<AppState>, request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
        return plain(StatusCode::PAYLOAD_TOO_LARGE, Body::empty());
    };
    let raw = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or_else(|| parts.uri.path());
    let request = ApiRequest::new(parts.method.as_str(), raw, parts.headers, body);
    handle(&state, &request).await
}

/// A request as the routes see it.
#[derive(Debug, Clone)]
pub struct ApiRequest {
    pub method: String,
    /// `new URL(request.url).pathname`: the normalised path, trailing slash kept.
    pub pathname: String,
    /// The query string, without `?` (empty when there is none).
    pub query: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl ApiRequest {
    /// `raw_path` may carry a query string (`/v1/notifications?limit=20`).
    pub fn new(method: &str, raw_path: &str, headers: HeaderMap, body: Bytes) -> Self {
        let (path, query) = raw_path.split_once('?').unwrap_or((raw_path, ""));
        ApiRequest {
            method: method.to_string(),
            pathname: normalize_pathname(path),
            query: query.to_string(),
            headers,
            body,
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// `await request.text()`.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn client_ipv4(&self) -> Option<String> {
        trusted_client_ipv4(self.header("x-real-ip"))
    }
}

/// The WHATWG URL parser's view of a request path (dot segments resolved, unsafe characters encoded).
fn normalize_pathname(raw: &str) -> String {
    if !raw.starts_with('/') {
        return raw.to_string();
    }
    url::Url::parse(&format!("http://localhost{raw}"))
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| raw.to_string())
}

fn request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// `new Date().toISOString()`.
fn iso_now() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// A JSON object without the members whose value is `undefined` (`None`), as `JSON.stringify` drops them.
fn object(members: Vec<(&str, Option<Value>)>) -> Value {
    Value::Object(members.into_iter().filter_map(|(k, v)| v.map(|v| (k.to_string(), v))).collect())
}

fn set(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::from_str(value)) {
        headers.insert(name, value);
    }
}

fn plain(status: StatusCode, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
}

fn cors_headers(request: &ApiRequest, origins: &HashSet<String>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    set(&mut headers, "Vary", "Origin");
    if let Some(origin) = request.header("origin")
        && origins.contains(origin)
    {
        set(&mut headers, "Access-Control-Allow-Origin", origin);
        set(
            &mut headers,
            "Access-Control-Allow-Headers",
            "Authorization, Content-Type, Idempotency-Key, X-Request-Id",
        );
        set(
            &mut headers,
            "Access-Control-Expose-Headers",
            "Retry-After, X-RateLimit-Limit, X-RateLimit-Remaining, X-Request-Id",
        );
        set(
            &mut headers,
            "Access-Control-Allow-Methods",
            "GET, POST, PUT, PATCH, DELETE, OPTIONS",
        );
        set(&mut headers, "Access-Control-Max-Age", "600");
    }
    headers
}

/// `responseJson`: CORS headers, extra headers, JSON content type, `X-Request-Id`, `Cache-Control: no-store`.
/// A missing body (`JSON.stringify(undefined)`) sends no body.
fn json_response(
    state: &AppState,
    request: &ApiRequest,
    body: Option<&Value>,
    status: u16,
    id: &str,
    extra: &[(String, String)],
) -> Response {
    let mut headers = cors_headers(request, &state.config.cors_origins);
    for (name, value) in extra {
        set(&mut headers, name, value);
    }
    set(&mut headers, "Content-Type", "application/json; charset=utf-8");
    set(&mut headers, "X-Request-Id", id);
    set(&mut headers, "Cache-Control", "no-store");
    let mut response = plain(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        body.map(|b| Body::from(js::stringify(b))).unwrap_or_else(Body::empty),
    );
    *response.headers_mut() = headers;
    response
}

fn api_error_body(error: &ApiError, id: &str) -> Value {
    json!({ "error": { "code": error.code, "message": error.message, "request_id": id } })
}

fn error_response(state: &AppState, request: &ApiRequest, error: Error, id: &str) -> Response {
    if let Error::Api(e) = &error {
        return json_response(state, request, Some(&api_error_body(e, id)), e.status, id, &e.headers);
    }
    tracing::error!("{}", json!({ "request_id": id, "message": error.to_string() }));
    let internal = ApiError::new(500, "internal_error", "An unexpected error occurred.");
    json_response(state, request, Some(&api_error_body(&internal, id)), 500, id, &[])
}

/// Answers one request.
pub async fn handle(state: &AppState, request: &ApiRequest) -> Response {
    let id = request_id();
    match route(state, request, &id).await {
        Ok(response) => response,
        Err(error) => error_response(state, request, error, &id),
    }
}

// ---------------------------------------------------------------------------------------------
// Authentication and usage records

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    ApiKey,
    OAuth,
}

/// The authenticated caller: an API key or an OAuth token row, and the KmerHosting account it acts for.
#[derive(Debug, Clone)]
struct Principal {
    kind: Kind,
    row: Map<String, Value>,
}

impl Principal {
    fn id(&self) -> Option<Value> {
        self.row.get("id").cloned()
    }

    fn user_value(&self) -> Option<Value> {
        self.row.get("user_id").cloned()
    }

    /// `principal.userId` in a template literal.
    fn user(&self) -> String {
        js::template(self.row.get("user_id"))
    }

    fn scopes(&self) -> &[Value] {
        self.row.get("scopes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
    }
}

async fn authenticate(db: &dyn Store, request: &ApiRequest) -> Result<Principal> {
    let credential = extract_bearer_credential(request.header("authorization"))?;
    let hash = sha256(&credential);
    if credential.starts_with("kh_live_") {
        let keys = db
            .rest(&format!(
                "dashboard_api_keys?select=id,user_id,scopes,rate_limit_per_minute,expires_at,revoked_at,disabled_at,allowed_ipv4&secret_hash=eq.{hash}&limit=1"
            ))
            .await?;
        let key = js::first(&keys)
            .filter(|k| js::truthy(Some(k)))
            .ok_or_else(|| ApiError::new(401, "invalid_api_key", "The API key is invalid."))?;
        let row = key.as_object().cloned().unwrap_or_default();
        assert_active_key(&row)?;
        if !row.get("scopes").is_some_and(Value::is_array) {
            return Err(ApiError::new(503, "api_key_schema_not_ready", "The API-key scope migration has not been applied.").into());
        }
        let limit = row.get("rate_limit_per_minute").cloned();
        let allowed = db
            .rpc(
                "consume_dashboard_api_key_rate_limit",
                object(vec![("p_api_key_id", row.get("id").cloned()), ("p_limit", limit.clone())]),
            )
            .await?;
        if !js::truthy(Some(&allowed)) {
            return Err(
                ApiError::new(429, "rate_limit_exceeded", "Too many requests. Try again in one minute.")
                    .with_headers(rate_limit_headers_now(&js::template(limit.as_ref())))
                    .into(),
            );
        }
        db.update(
            &format!("dashboard_api_keys?id=eq.{}", js::template(row.get("id"))),
            json!({ "last_used_at": iso_now() }),
        )
        .await?;
        return Ok(Principal { kind: Kind::ApiKey, row });
    }

    let tokens = db
        .rest(&format!("dashboard_oauth_access_tokens?select=id,user_id,scopes,rate_limit_per_minute,expires_at,revoked_at&token_hash=eq.{hash}&limit=1"))
        .await?;
    let token = js::first(&tokens)
        .filter(|t| js::truthy(Some(t)))
        .ok_or_else(|| ApiError::new(401, "invalid_token", "The OAuth access token is invalid."))?;
    let row = token.as_object().cloned().unwrap_or_default();
    assert_active_token(&row)?;
    if !row.get("scopes").is_some_and(Value::is_array) {
        return Err(ApiError::new(503, "oauth_schema_not_ready", "The OAuth migration has not been applied.").into());
    }
    let limit = row.get("rate_limit_per_minute").cloned();
    let allowed = db
        .rpc(
            "consume_dashboard_oauth_rate_limit",
            object(vec![("p_token_id", row.get("id").cloned()), ("p_limit", limit.clone())]),
        )
        .await?;
    if !js::truthy(Some(&allowed)) {
        return Err(
            ApiError::new(429, "rate_limit_exceeded", "Too many requests. Try again in one minute.")
                .with_headers(rate_limit_headers_now(&js::template(limit.as_ref())))
                .into(),
        );
    }
    db.update(
        &format!("dashboard_oauth_access_tokens?id=eq.{}", js::template(row.get("id"))),
        json!({ "last_used_at": iso_now() }),
    )
    .await?;
    Ok(Principal { kind: Kind::OAuth, row })
}

/// Scope check, plus the IPv4 allowlist for an API key.
fn check_access(principal: &Principal, scope: &str, request: &ApiRequest) -> Result<()> {
    require_scope(principal.scopes(), scope)?;
    if principal.kind == Kind::ApiKey {
        require_allowed_ipv4(principal.row.get("allowed_ipv4"), scope, request.client_ipv4().as_deref())?;
    }
    Ok(())
}

static UUID_LIKE: LazyLock<Regex> = LazyLock::new(|| path_regex(r"[0-9a-f]{8}-[0-9a-f-]{27,}"));

/// The route with ids replaced by `:id`, for usage records.
fn route_template(pathname: &str) -> String {
    UUID_LIKE.replace_all(pathname, ":id").into_owned()
}

#[allow(clippy::too_many_arguments)]
async fn record_usage(
    db: &dyn Store,
    principal: &Principal,
    id: &str,
    operation: &str,
    status: &str,
    request: &ApiRequest,
    kind: &str,
    http_status: u16,
) -> Result<()> {
    match principal.kind {
        Kind::ApiKey => {
            let body = object(vec![
                ("api_key_id", principal.id()),
                ("user_id", principal.user_value()),
                ("request_id", Some(json!(id))),
                ("product", Some(json!("developer_api"))),
                ("service", Some(json!("public-api"))),
                ("operation", Some(json!(operation))),
                ("status", Some(json!(status))),
                ("billable", Some(json!(false))),
                ("cost_usd_micros", Some(json!(0))),
                ("client_ipv4", Some(request.client_ipv4().map(Value::String).unwrap_or(Value::Null))),
                (
                    "user_agent",
                    Some(json!(js::slice_utf16(request.header("user-agent").unwrap_or(""), 500))),
                ),
                ("http_method", Some(json!(request.method))),
                ("route", Some(json!(route_template(&request.pathname)))),
                ("http_status", Some(json!(http_status))),
                ("request_kind", Some(json!(kind))),
                ("metadata", Some(json!({}))),
            ]);
            db.insert("dashboard_api_key_usage", body).await
        }
        Kind::OAuth => {
            let body = object(vec![
                ("oauth_token_id", principal.id()),
                ("user_id", principal.user_value()),
                ("request_id", Some(json!(id))),
                ("operation", Some(json!(operation))),
                ("status", Some(json!(status))),
                ("metadata", Some(json!({}))),
            ]);
            db.insert("dashboard_oauth_usage", body).await
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Product identities, ownership and forwarding

fn identity_product(product: Product) -> Option<&'static str> {
    match product {
        Product::Domain => Some("domain"),
        Product::Email => Some("emails"),
        _ => None,
    }
}

async fn product_user_id(db: &dyn Store, principal: &Principal, product: Product) -> Result<String> {
    match identity_product(product) {
        Some(name) => db.product_identity(&principal.user(), name).await.map_err(|e| match e {
            Error::ProductNotLinked(_) => {
                ApiError::new(404, "product_not_linked", "This product is not linked to the KmerHosting account.").into()
            }
            other => other,
        }),
        None => Ok(principal.user()),
    }
}

async fn optional_product_user_id(db: &dyn Store, principal: &Principal, product: Product) -> Result<Option<String>> {
    let name = identity_product(product).expect("domain or email");
    match db.product_identity(&principal.user(), name).await {
        Ok(id) => Ok(Some(id)),
        Err(Error::ProductNotLinked(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Debug, Clone, Copy)]
enum Owned {
    Hosting,
    Kvm,
}

async fn require_owned_service(db: &dyn Store, principal: &Principal, service_id: &str, product: Owned) -> Result<()> {
    let filter = match product {
        Owned::Hosting => "&source_system=eq.shared-hosting",
        Owned::Kvm => "&service_type=eq.kvm_vps",
    };
    let rows = db
        .rest(&format!(
            "dashboard_services?select=id&id=eq.{service_id}&user_id=eq.{}{filter}&limit=1",
            principal.user()
        ))
        .await?;
    if !js::truthy(js::first(&rows)) {
        return Err(ApiError::new(404, "service_not_found", "The service was not found.").into());
    }
    Ok(())
}

async fn forward_call(
    state: &AppState,
    principal: &Principal,
    product: Product,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<(Value, u16)> {
    let user = product_user_id(state.store.as_ref(), principal, product).await?;
    let response = call_product(
        &state.http,
        &state.config,
        GatewayCall {
            product,
            product_user_id: &user,
            method,
            path,
            body,
        },
    )
    .await?;
    if response.status >= 400 {
        return Err(product_error(&response).into());
    }
    Ok((response.payload, response.status))
}

/// What a read route does once the caller is authorised.
enum Read {
    Account,
    ApiUsage,
    Services,
    Service(String),
    Domains,
    EmailServices,
    HostingServices,
    KvmList,
    /// A product call, after an optional ownership check.
    Forward {
        product: Product,
        path: String,
        body: Option<Value>,
        owned: Option<(String, Owned)>,
    },
    /// A catalogue operation: the caller's query (or JSON body) and the path parameters.
    Catalog {
        op: &'static Op,
        params: Vec<(&'static str, String)>,
        input: Result<Map<String, Value>>,
    },
}

/// What a read answers: JSON data, or a file passed through as it is.
enum Output {
    Json(Value),
    File { bytes: Bytes, content_type: String },
}

/// A signed call to a dashboard function for the credential's owner. A 4xx or 5xx answer becomes
/// the API error with the function's own code and message.
async fn delegate(state: &AppState, principal: &Principal, id: &str, call: &FunctionCall) -> Result<FunctionResponse> {
    let response = call_function(&state.http, &state.config, &principal.user(), id, call).await?;
    if response.status >= 400 {
        let failed = ProductResponse {
            status: response.status,
            payload: response.payload,
        };
        return Err(product_error(&failed).into());
    }
    Ok(response)
}

/// A catalogue call: a dashboard function, or a product service. A product's plain-text error
/// (`{"error": "..."}`) keeps its message.
async fn run_call(state: &AppState, principal: &Principal, id: &str, call: Call) -> Result<FunctionResponse> {
    match call {
        Call::Function(call) => delegate(state, principal, id, &call).await,
        Call::Product { product, path, body } => {
            let user = product_user_id(state.store.as_ref(), principal, product).await?;
            let response = call_product(
                &state.http,
                &state.config,
                GatewayCall {
                    product,
                    product_user_id: &user,
                    method: "POST",
                    path: &path,
                    body: Some(body),
                },
            )
            .await?;
            if response.status >= 400 {
                if let Some(message) = response.payload.get("error").and_then(Value::as_str) {
                    let code = if response.payload.get("needsTopup") == Some(&Value::Bool(true)) {
                        "insufficient_credit"
                    } else {
                        "product_request_failed"
                    };
                    let status = if (400..600).contains(&response.status) {
                        response.status
                    } else {
                        502
                    };
                    return Err(ApiError::new(status, code, message).into());
                }
                return Err(product_error(&response).into());
            }
            Ok(FunctionResponse {
                status: response.status,
                payload: response.payload,
                bytes: Bytes::new(),
                content_type: Some("application/json".into()),
            })
        }
    }
}

async fn perform_read(state: &AppState, principal: &Principal, id: &str, read: Read) -> Result<Output> {
    if let Read::Catalog { op, params, input } = read {
        let call = catalog::prepare(op, input?, &params, None)?;
        let response = run_call(state, principal, id, call).await?;
        let content_type = response.content_type.unwrap_or_default();
        if op.special == Special::File && !content_type.starts_with("application/json") {
            return Ok(Output::File {
                bytes: response.bytes,
                content_type: if content_type.is_empty() {
                    "application/pdf".into()
                } else {
                    content_type
                },
            });
        }
        return Ok(Output::Json(response.payload));
    }
    read_data(state, principal, read).await.map(Output::Json)
}

async fn read_data(state: &AppState, principal: &Principal, read: Read) -> Result<Value> {
    let db = state.store.as_ref();
    let user = principal.user();
    match read {
        Read::Account => {
            let rows = db
                .rest(&format!(
                    "dashboard_users?select=id,email,full_name,first_name,last_name,company_name,country,preferred_language,timezone,status,created_at&id=eq.{user}&limit=1"
                ))
                .await?;
            js::first(&rows)
                .filter(|r| js::truthy(Some(r)))
                .cloned()
                .ok_or_else(|| ApiError::new(404, "account_not_found", "The account was not found.").into())
        }
        Read::ApiUsage => {
            let rows = db
                .rest(&format!(
                    "dashboard_api_key_usage?select=id,request_id,product,service,operation,status,billable,cost_usd_micros,balance_after_usd_micros,client_ipv4,user_agent,http_method,route,http_status,request_kind,operation_id,occurred_at&user_id=eq.{user}&order=occurred_at.desc&limit=500"
                ))
                .await?;
            let entries = rows.as_array().ok_or_else(|| Error::internal("rows.filter is not a function"))?;
            let succeeded = |e: &Value| e.get("status").and_then(Value::as_str) == Some("succeeded");
            let successful = entries.iter().filter(|e| succeeded(e)).count();
            let distinct: HashSet<String> = entries
                .iter()
                .map(|e| e.get("client_ipv4").filter(|v| js::truthy(Some(v))).map(js::string).unwrap_or_default())
                .filter(|ip| !ip.is_empty())
                .collect();
            Ok(json!({
                "entries": rows,
                "summary": { "total": entries.len(), "successful": successful, "rejected": entries.len() - successful, "distinctIpv4": distinct.len() },
            }))
        }
        Read::Services => db.rest(&format!("dashboard_services?select={SERVICE_COLUMNS}&user_id=eq.{user}&order=created_at.desc")).await,
        Read::Service(service_id) => {
            let rows = db.rest(&format!("dashboard_services?select={SERVICE_COLUMNS}&id=eq.{service_id}&user_id=eq.{user}&limit=1")).await?;
            js::first(&rows)
                .filter(|r| js::truthy(Some(r)))
                .cloned()
                .ok_or_else(|| ApiError::new(404, "service_not_found", "The service was not found.").into())
        }
        Read::Domains => match optional_product_user_id(db, principal, Product::Domain).await? {
            Some(_) => Ok(forward_call(state, principal, Product::Domain, "GET", "/domains", None).await?.0),
            None => Ok(json!([])),
        },
        Read::EmailServices => match optional_product_user_id(db, principal, Product::Email).await? {
            Some(email_user) => db
                .rest(&format!(
                    "eh_services?select=id,plan_id,term_months,domain_name,status,mailbox_limit,storage_bytes_per_mailbox,domain_limit,auto_renew,starts_at,renews_at,grace_ends_at,suspended_at,cancelled_at,created_at,updated_at&user_id=eq.{email_user}&order=created_at.desc"
                ))
                .await,
            None => Ok(json!([])),
        },
        Read::HostingServices => {
            db.rest(&format!(
                "dashboard_services?select=id,display_name,status,plan_name,management_mode,renewal_price,renewal_currency,renews_at,auto_renew,created_at&user_id=eq.{user}&source_system=eq.shared-hosting&order=created_at.desc"
            ))
            .await
        }
        Read::KvmList => {
            db.rest(&format!(
                "dashboard_services?select=id,display_name,status,plan_name,renews_at,auto_renew,created_at&user_id=eq.{user}&service_type=eq.kvm_vps&order=created_at.desc"
            ))
            .await
        }
        Read::Forward { product, path, body, owned } => {
            if let Some((service_id, kind)) = owned {
                require_owned_service(db, principal, &service_id, kind).await?;
            }
            Ok(forward_call(state, principal, product, if product == Product::Domain { "GET" } else { "POST" }, &path, body).await?.0)
        }
        Read::Catalog { .. } => unreachable!("catalogue reads are answered by perform_read"),
    }
}

/// The request body sent to a product, built from the caller's JSON body.
type BodyFn = Box<dyn FnOnce(&Map<String, Value>) -> Value + Send>;

/// What a write route does once the caller is authorised and the idempotency key is claimed.
struct Write {
    product: Product,
    method: String,
    path: String,
    owned: Option<(String, Owned)>,
    body: BodyFn,
}

impl Write {
    fn new(
        product: Product,
        method: &str,
        path: impl Into<String>,
        body: impl FnOnce(&Map<String, Value>) -> Value + Send + 'static,
    ) -> Self {
        Write {
            product,
            method: method.into(),
            path: path.into(),
            owned: None,
            body: Box::new(body),
        }
    }

    fn owned(mut self, service_id: &str, kind: Owned) -> Self {
        self.owned = Some((service_id.to_string(), kind));
        self
    }
}

/// What a write route does: a product call, or a catalogue operation.
enum Work {
    Product(Write),
    Catalog {
        op: &'static Op,
        params: Vec<(&'static str, String)>,
    },
}

impl From<Write> for Work {
    fn from(write: Write) -> Self {
        Work::Product(write)
    }
}

async fn perform_work(
    state: &AppState,
    principal: &Principal,
    id: &str,
    key: &str,
    body: &Map<String, Value>,
    work: Work,
) -> Result<(Value, u16)> {
    match work {
        Work::Product(write) => perform_write(state, principal, body, write).await,
        Work::Catalog { op, params } => {
            let credential = js::template(principal.id().as_ref());
            let derived = op.inject.map(|_| catalog::derived_key(&credential, op.operation, key));
            let call = catalog::prepare(op, body.clone(), &params, derived)?;
            let response = run_call(state, principal, id, call).await?;
            Ok((response.payload, response.status))
        }
    }
}

async fn perform_write(state: &AppState, principal: &Principal, body: &Map<String, Value>, write: Write) -> Result<(Value, u16)> {
    if let Some((service_id, kind)) = &write.owned {
        require_owned_service(state.store.as_ref(), principal, service_id, *kind).await?;
    }
    let payload = (write.body)(body);
    forward_call(state, principal, write.product, &write.method, &write.path, Some(payload)).await
}

/// `body.<name>` (`undefined` when absent).
fn field(body: &Map<String, Value>, name: &str) -> Option<Value> {
    body.get(name).cloned()
}

// ---------------------------------------------------------------------------------------------
// Route wrappers

fn json_body(request: &ApiRequest) -> Result<(String, Map<String, Value>)> {
    let raw = request.text();
    if raw.is_empty() {
        return Ok((raw, Map::new()));
    }
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(body)) => Ok((raw, body)),
        _ => Err(ApiError::new(400, "invalid_json", "Request body must be a JSON object.").into()),
    }
}

static IDEMPOTENCY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._:-]{8,128}$").expect("regex"));

fn idempotency_key(request: &ApiRequest) -> Result<String> {
    let key = request.header("idempotency-key").map(str::trim).unwrap_or("");
    if !IDEMPOTENCY.is_match(key) {
        return Err(ApiError::new(
            400,
            "idempotency_key_required",
            "Provide an Idempotency-Key containing 8 to 128 letters, numbers, dots, underscores, colons, or dashes.",
        )
        .into());
    }
    Ok(key.to_string())
}

async fn read_route(state: &AppState, request: &ApiRequest, id: &str, scope: &str, operation: &str, read: Read) -> Result<Response> {
    let db = state.store.as_ref();
    let principal = authenticate(db, request).await?;
    let result = async {
        check_access(&principal, scope, request)?;
        guard::check_read(db, principal.user_value(), operation, scope).await?;
        perform_read(state, &principal, id, read).await
    }
    .await;
    match result {
        Ok(output) => {
            let _ = record_usage(db, &principal, id, operation, "succeeded", request, "read", 200).await;
            Ok(match output {
                Output::Json(data) => json_response(state, request, Some(&json!({ "data": data, "request_id": id })), 200, id, &[]),
                Output::File { bytes, content_type } => {
                    let mut headers = cors_headers(request, &state.config.cors_origins);
                    set(&mut headers, "Content-Type", &content_type);
                    set(&mut headers, "X-Request-Id", id);
                    set(&mut headers, "Cache-Control", "no-store");
                    let mut response = plain(StatusCode::OK, Body::from(bytes));
                    *response.headers_mut() = headers;
                    response
                }
            })
        }
        Err(error) => {
            let _ = record_usage(db, &principal, id, operation, "rejected", request, "read", error.status_or(500)).await;
            Err(error)
        }
    }
}

/// `claim.response_status ?? 200`, refused (as `new Response` would) when it is not a valid status.
fn replay_status(value: Option<&Value>) -> Result<u16> {
    match value {
        None | Some(Value::Null) => Ok(200),
        Some(v) => v
            .as_f64()
            .filter(|f| f.fract() == 0.0 && (200.0..=599.0).contains(f))
            .map(|f| f as u16)
            .ok_or_else(|| Error::internal("The status provided is outside the range [200, 599].")),
    }
}

async fn write_route(
    state: &AppState,
    request: &ApiRequest,
    id: &str,
    scope: &str,
    operation: &str,
    path: &str,
    work: impl Into<Work>,
) -> Result<Response> {
    let work = work.into();
    let db = state.store.as_ref();
    let principal = authenticate(db, request).await?;
    if let Err(error) = check_access(&principal, scope, request) {
        let _ = record_usage(
            db,
            &principal,
            id,
            operation,
            "rejected",
            request,
            "operation",
            error.status_or(500),
        )
        .await;
        return Err(error);
    }
    let (raw, body, key) = match json_body(request).and_then(|(raw, body)| idempotency_key(request).map(|key| (raw, body, key))) {
        Ok(parts) => parts,
        Err(error) => {
            let _ = record_usage(db, &principal, id, operation, "rejected", request, "mutation", error.status_or(400)).await;
            return Err(error);
        }
    };
    let fingerprint = sha256(&[request.method.as_str(), path, raw.as_str()].join("\n"));
    let claim = match principal.kind {
        Kind::ApiKey => {
            let args = object(vec![
                ("p_api_key_id", principal.id()),
                ("p_operation", Some(json!(operation))),
                ("p_idempotency_key", Some(json!(key))),
                ("p_request_hash", Some(json!(fingerprint))),
            ]);
            db.rpc("claim_dashboard_api_idempotency_key", args).await?
        }
        Kind::OAuth => {
            let args = object(vec![
                ("p_oauth_token_id", principal.id()),
                ("p_operation", Some(json!(operation))),
                ("p_idempotency_key", Some(json!(key))),
                ("p_request_hash", Some(json!(fingerprint))),
            ]);
            db.rpc("claim_dashboard_oauth_idempotency_key", args).await?
        }
    };
    if !claim.is_object() {
        return Err(Error::internal("Cannot read properties of the idempotency claim (reading 'state')"));
    }
    match claim.get("state").and_then(Value::as_str) {
        Some("conflict") => {
            return Err(ApiError::new(
                409,
                "idempotency_key_conflict",
                "This Idempotency-Key was used with a different request.",
            )
            .into());
        }
        Some("pending") => {
            return Err(ApiError::new(
                409,
                "request_in_progress",
                "A request with this Idempotency-Key is still in progress.",
            )
            .into());
        }
        Some("replay") => {
            let status = replay_status(claim.get("response_status"))?;
            return Ok(json_response(state, request, claim.get("response_body"), status, id, &[]));
        }
        _ => {}
    }
    // Free plans, free hosting and per-account quotas: after the claim, so a replay is not counted
    // again, and answered and kept like any other failure of the operation.
    let outcome = match guard::check_write(db, principal.user_value(), operation, scope, path, &body).await {
        Ok(()) => perform_work(state, &principal, id, &key, &body, work).await,
        Err(error) => Err(error),
    };
    let (status, response_body, headers) = match outcome {
        Ok((data, upstream_status)) => {
            let status = if upstream_status == 201 || upstream_status == 202 {
                upstream_status
            } else {
                200
            };
            let kind = if status == 202 { "operation" } else { "mutation" };
            let _ = record_usage(db, &principal, id, operation, "succeeded", request, kind, status).await;
            (status, json!({ "data": data, "request_id": id }), Vec::new())
        }
        Err(error) => {
            let api_error = match error {
                Error::Api(e) => e,
                _ => ApiError::new(500, "internal_error", "An unexpected error occurred."),
            };
            let _ = record_usage(db, &principal, id, operation, "rejected", request, "mutation", api_error.status).await;
            (api_error.status, api_error_body(&api_error, id), api_error.headers)
        }
    };
    match principal.kind {
        Kind::ApiKey => {
            let args = object(vec![
                ("p_api_key_id", principal.id()),
                ("p_operation", Some(json!(operation))),
                ("p_idempotency_key", Some(json!(key))),
                ("p_response_status", Some(json!(status))),
                ("p_response_body", Some(response_body.clone())),
            ]);
            db.rpc("complete_dashboard_api_idempotency_key", args).await?;
        }
        Kind::OAuth => {
            let args = object(vec![
                ("p_oauth_token_id", principal.id()),
                ("p_operation", Some(json!(operation))),
                ("p_idempotency_key", Some(json!(key))),
                ("p_response_status", Some(json!(status))),
                ("p_response_body", Some(response_body.clone())),
            ]);
            db.rpc("complete_dashboard_oauth_idempotency_key", args).await?;
        }
    }
    Ok(json_response(state, request, Some(&response_body), status, id, &headers))
}

enum Merchant {
    Create,
    Read(String),
}

/// Merchant routes take an API key only: an OAuth token acts for a customer, never for a merchant.
/// Creation does not use the generic idempotency store: the database keys it per merchant, so a retry
/// still works after a key rotation, and a failed attempt is not replayed.
async fn merchant_route(state: &AppState, request: &ApiRequest, id: &str, operation: &str, kind: &str, work: Merchant) -> Result<Response> {
    let db = state.store.as_ref();
    let principal = authenticate(db, request).await?;
    let result = async {
        if principal.kind != Kind::ApiKey {
            return Err(ApiError::new(403, "api_key_required", "This operation requires a merchant API key.").into());
        }
        require_scope(principal.scopes(), CHARGE_SCOPE)?;
        require_allowed_ipv4(principal.row.get("allowed_ipv4"), CHARGE_SCOPE, request.client_ipv4().as_deref())?;
        let key_id = principal.id().unwrap_or(Value::Null);
        match work {
            Merchant::Create => {
                let key = idempotency_key(request)?;
                let (_, body) = json_body(request)?;
                guard::consume(db, principal.user_value(), guard::CHARGE_REQUESTS).await?;
                create_charge_request(db, &state.config.dashboard_url, &key_id, &key, &body).await
            }
            Merchant::Read(charge_id) => Ok((
                read_charge_request(db, &state.config.dashboard_url, &key_id, &charge_id).await?,
                200,
            )),
        }
    }
    .await;
    match result {
        Ok((data, status)) => {
            let _ = record_usage(db, &principal, id, operation, "succeeded", request, kind, status).await;
            Ok(json_response(
                state,
                request,
                Some(&json!({ "data": data, "request_id": id })),
                status,
                id,
                &[],
            ))
        }
        Err(error) => {
            let _ = record_usage(db, &principal, id, operation, "rejected", request, kind, error.status_or(500)).await;
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Dispatch

/// A case-insensitive, ASCII-only path pattern (JavaScript `/.../i`).
fn path_regex(pattern: &str) -> Regex {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .unicode(false)
        .build()
        .expect("path regex")
}

static CHARGE: LazyLock<Regex> = LazyLock::new(|| path_regex(r"^/v1/charge-requests/([0-9a-f-]{36})$"));
static SERVICE: LazyLock<Regex> = LazyLock::new(|| path_regex(r"^/v1/services/([0-9a-f-]{36})$"));
static DOMAIN: LazyLock<Regex> =
    LazyLock::new(|| path_regex(r"^/v1/domains/([0-9a-f-]{36})(?:/(auto-renew|nameservers|dns)(?:/([0-9a-f-]{36}))?)?$"));
static EMAIL: LazyLock<Regex> = LazyLock::new(|| path_regex(r"^/v1/email/services/([0-9a-f-]{36})/(provision|dns/sync)$"));
static HOSTING: LazyLock<Regex> = LazyLock::new(|| path_regex(r"^/v1/hosting/services/([0-9a-f-]{36})/(stats|panel-access)$"));
static LXC: LazyLock<Regex> = LazyLock::new(|| {
    path_regex(
        r"^/v1/lxc/instances/([0-9a-f-]{36})(?:/(actions|metrics|snapshots|password|reinstall|terminal-ticket|auto-renew|billing-period))?$",
    )
});
static KVM: LazyLock<Regex> = LazyLock::new(|| {
    path_regex(
        r"^/v1/kvm/instances/([0-9a-f-]{36})(?:/(actions|snapshots|auto-renew|password|renew|cancel|keep-service))?(?:/(rollback|[A-Za-z0-9._:-]{1,160}))?$",
    )
});

fn capture(c: &regex::Captures<'_>, i: usize) -> Option<String> {
    c.get(i).map(|m| m.as_str().to_string())
}

fn asset(bytes: &'static [u8], content_type: &str) -> Response {
    let mut response = plain(StatusCode::OK, Body::from(bytes));
    set(response.headers_mut(), "Content-Type", content_type);
    set(response.headers_mut(), "Cache-Control", "public, max-age=86400");
    response
}

async fn route(state: &AppState, request: &ApiRequest, id: &str) -> Result<Response> {
    let method = request.method.as_str();
    let trimmed = request.pathname.strip_suffix('/').unwrap_or(&request.pathname);
    let path = if trimmed.is_empty() { "/" } else { trimmed };
    let get = method == "GET";
    let post = method == "POST";
    let put = method == "PUT";

    if method == "OPTIONS" {
        let mut response = plain(StatusCode::NO_CONTENT, Body::empty());
        *response.headers_mut() = cors_headers(request, &state.config.cors_origins);
        return Ok(response);
    }
    if state.config.read_only && !matches!(method, "GET" | "HEAD") {
        return Err(Error::Api(ApiError::new(
            403,
            "read_only",
            "This is a read-only test copy of the KmerHosting API: changes are turned off.",
        )));
    }
    if path == "/health" && get {
        return Ok(json_response(
            state,
            request,
            Some(&json!({ "status": "ok", "version": "v1", "request_id": id })),
            200,
            id,
            &[],
        ));
    }
    if path == "/openapi.json" && get {
        let mut response = json_response(state, request, None, 200, id, &[]);
        *response.body_mut() = Body::from(state.openapi.as_str().to_string());
        return Ok(response);
    }
    if path == "/docs" && get {
        let mut response = plain(StatusCode::OK, Body::from(DOCS_HTML));
        set(response.headers_mut(), "Content-Type", "text/html; charset=utf-8");
        set(response.headers_mut(), "Cache-Control", "no-store");
        return Ok(response);
    }
    if path == "/docs/rapidoc-min.js" && get {
        return Ok(asset(RAPIDOC_JS, "text/javascript;charset=utf-8"));
    }
    if path == "/v1/account" && get {
        return read_route(state, request, id, "account:read", "account.read", Read::Account).await;
    }
    if path == "/v1/account/api-usage" && get {
        return read_route(state, request, id, "account:usage:read", "account.api_usage", Read::ApiUsage).await;
    }
    if path == "/v1/charge-requests" && post {
        return merchant_route(state, request, id, "charge_requests.create", "mutation", Merchant::Create).await;
    }
    if let Some(c) = CHARGE.captures(path)
        && get
    {
        return merchant_route(state, request, id, "charge_requests.read", "read", Merchant::Read(c[1].to_string())).await;
    }
    if path == "/v1/services" && get {
        return read_route(state, request, id, "services:read", "services.list", Read::Services).await;
    }
    if let Some(c) = SERVICE.captures(path)
        && get
    {
        return read_route(
            state,
            request,
            id,
            "services:read",
            "services.read",
            Read::Service(c[1].to_string()),
        )
        .await;
    }
    if path == "/v1/domains" && get {
        return read_route(state, request, id, "domains:read", "domains.list", Read::Domains).await;
    }
    if let Some(c) = DOMAIN.captures(path) {
        let domain_id = c[1].to_string();
        let area = capture(&c, 2);
        let record_id = capture(&c, 3);
        let upstream = format!(
            "/domains/{domain_id}{}{}",
            area.as_ref().map(|a| format!("/{a}")).unwrap_or_default(),
            record_id.as_ref().map(|r| format!("/{r}")).unwrap_or_default()
        );
        let area = area.as_deref();
        if get && (area.is_none() || area == Some("dns")) {
            let operation = if area == Some("dns") { "domains.dns.list" } else { "domains.read" };
            let read = Read::Forward {
                product: Product::Domain,
                path: upstream,
                body: None,
                owned: None,
            };
            return read_route(state, request, id, "domains:read", operation, read).await;
        }
        if let Some(a @ ("auto-renew" | "nameservers")) = area
            && put
        {
            let write = Write::new(Product::Domain, "PUT", upstream, |body| Value::Object(body.clone()));
            return write_route(state, request, id, "domains:write", &format!("domains.{a}"), path, write).await;
        }
        if area == Some("dns") && matches!(method, "POST" | "PUT" | "DELETE") {
            let write = Write::new(Product::Domain, method, upstream, |body| Value::Object(body.clone()));
            return write_route(
                state,
                request,
                id,
                "domains:dns:write",
                &format!("domains.dns.{}", method.to_lowercase()),
                path,
                write,
            )
            .await;
        }
    }
    if path == "/v1/email/services" && get {
        return read_route(state, request, id, "email:read", "email.services.list", Read::EmailServices).await;
    }
    if let Some(c) = EMAIL.captures(path)
        && post
    {
        let service_id = c[1].to_string();
        let provision = &c[2] == "provision";
        let operation = if provision {
            "email.services.provision"
        } else {
            "email.services.dns.sync"
        };
        let action = if provision { "provision_service" } else { "sync_dns" };
        let write = Write::new(
            Product::Email,
            "POST",
            "/",
            move |_| json!({ "action": action, "serviceId": service_id }),
        );
        return write_route(state, request, id, "email:write", operation, path, write).await;
    }
    if path == "/v1/hosting/services" && get {
        return read_route(state, request, id, "hosting:read", "hosting.services.list", Read::HostingServices).await;
    }
    if let Some(c) = HOSTING.captures(path) {
        let service_id = c[1].to_string();
        if &c[2] == "stats" && get {
            let read = Read::Forward {
                product: Product::Hosting,
                path: "/service/stats".into(),
                body: Some(json!({ "serviceId": service_id })),
                owned: Some((service_id.clone(), Owned::Hosting)),
            };
            return read_route(state, request, id, "hosting:read", "hosting.services.stats", read).await;
        }
        if &c[2] == "panel-access" && post {
            let sid = service_id.clone();
            let write = Write::new(Product::Hosting, "POST", "/service/login", move |body| {
                object(vec![("serviceId", Some(json!(sid))), ("target", field(body, "target"))])
            })
            .owned(&service_id, Owned::Hosting);
            return write_route(
                state,
                request,
                id,
                "hosting:panel:access",
                "hosting.services.panel_access",
                path,
                write,
            )
            .await;
        }
    }
    if path.starts_with("/v1/vps/") {
        return Err(ApiError::new(410, "vps_resource_retired", "Use the explicit /v1/lxc or /v1/kvm resources.").into());
    }
    if path == "/v1/lxc/instances" && get {
        let read = Read::Forward {
            product: Product::Lxc,
            path: "/instances".into(),
            body: Some(json!({})),
            owned: None,
        };
        return read_route(state, request, id, "lxc:read", "lxc.instances.list", read).await;
    }
    if let Some(c) = LXC.captures(path) {
        let service_id = c[1].to_string();
        let area = capture(&c, 2);
        let base = format!("/instances/{service_id}");
        let lxc_read = |path: String, body: Value| Read::Forward {
            product: Product::Lxc,
            path,
            body: Some(body),
            owned: None,
        };
        match (area.as_deref(), method) {
            (None, "GET") => return read_route(state, request, id, "lxc:read", "lxc.instances.read", lxc_read(base, json!({}))).await,
            (Some("metrics"), "GET") => {
                return read_route(
                    state,
                    request,
                    id,
                    "lxc:read",
                    "lxc.instances.metrics",
                    lxc_read(format!("{base}/metrics"), json!({})),
                )
                .await;
            }
            (Some("actions"), "POST") => {
                let write = Write::new(Product::Lxc, "POST", format!("{base}/actions"), |b| {
                    object(vec![("action", field(b, "action"))])
                });
                return write_route(state, request, id, "lxc:power:write", "lxc.instances.action", path, write).await;
            }
            (Some("snapshots"), "GET") => {
                let read = lxc_read(format!("{base}/snapshots"), json!({ "action": "list" }));
                return read_route(state, request, id, "lxc:read", "lxc.snapshots.list", read).await;
            }
            (Some("snapshots"), "POST") => {
                let write = Write::new(Product::Lxc, "POST", format!("{base}/snapshots"), |b| {
                    object(vec![("action", field(b, "action")), ("name", field(b, "name"))])
                });
                return write_route(state, request, id, "lxc:snapshots:write", "lxc.snapshots.mutate", path, write).await;
            }
            (Some("password"), "POST") => {
                let write = Write::new(Product::Lxc, "POST", format!("{base}/root-password"), |b| {
                    object(vec![("password", field(b, "password"))])
                });
                return write_route(state, request, id, "lxc:credentials:write", "lxc.instances.password", path, write).await;
            }
            (Some("reinstall"), "POST") => {
                let write = Write::new(Product::Lxc, "POST", format!("{base}/reinstall"), |b| {
                    object(vec![("distribution", field(b, "distribution"))])
                });
                return write_route(state, request, id, "lxc:reinstall", "lxc.instances.reinstall", path, write).await;
            }
            (Some("terminal-ticket"), "POST") => {
                let write = Write::new(Product::Lxc, "POST", format!("{base}/terminal-ticket"), |_| json!({}));
                return write_route(
                    state,
                    request,
                    id,
                    "lxc:terminal:access",
                    "lxc.instances.terminal_ticket",
                    path,
                    write,
                )
                .await;
            }
            (Some("auto-renew"), "PUT") => {
                let write = Write::new(Product::Lxc, "POST", format!("{base}/subscription"), |b| {
                    object(vec![("action", Some(json!("set_auto_renew"))), ("enabled", field(b, "enabled"))])
                });
                return write_route(
                    state,
                    request,
                    id,
                    "lxc:subscription:write",
                    "lxc.instances.auto_renew",
                    path,
                    write,
                )
                .await;
            }
            (Some("billing-period"), "PUT") => {
                let write = Write::new(Product::Lxc, "POST", format!("{base}/subscription"), |b| {
                    object(vec![
                        ("action", Some(json!("set_billing_period"))),
                        ("billingMonths", field(b, "billingMonths")),
                    ])
                });
                return write_route(
                    state,
                    request,
                    id,
                    "lxc:subscription:write",
                    "lxc.instances.billing_period",
                    path,
                    write,
                )
                .await;
            }
            _ => {}
        }
    }
    if path == "/v1/kvm/instances" && get {
        return read_route(state, request, id, "kvm:read", "kvm.instances.list", Read::KvmList).await;
    }
    if let Some(c) = KVM.captures(path) {
        let service_id = c[1].to_string();
        let area = capture(&c, 2);
        let snapshot_id = capture(&c, 3);
        let sid = service_id.clone();
        let kvm_write = |path: &str, body: BodyFn| {
            Write {
                product: Product::Kvm,
                method: "POST".into(),
                path: path.into(),
                owned: None,
                body,
            }
            .owned(&sid, Owned::Kvm)
        };
        let kvm_read = |path: &str| Read::Forward {
            product: Product::Kvm,
            path: path.into(),
            body: Some(json!({ "serviceId": service_id })),
            owned: Some((service_id.clone(), Owned::Kvm)),
        };
        let s = service_id.clone();
        let with_service = move |members: Vec<(&str, Option<Value>)>| {
            let mut all = vec![("serviceId", Some(json!(s)))];
            all.extend(members);
            object(all)
        };
        match (area.as_deref(), snapshot_id.as_deref(), method) {
            (None, _, "GET") => return read_route(state, request, id, "kvm:read", "kvm.instances.read", kvm_read("/details")).await,
            (Some("actions"), _, "POST") => {
                let write = kvm_write("/action", Box::new(move |b| with_service(vec![("action", field(b, "action"))])));
                return write_route(state, request, id, "kvm:power:write", "kvm.instances.action", path, write).await;
            }
            (Some("auto-renew"), _, "PUT") => {
                let write = kvm_write(
                    "/auto-renew",
                    Box::new(move |b| with_service(vec![("enabled", field(b, "enabled"))])),
                );
                return write_route(
                    state,
                    request,
                    id,
                    "kvm:subscription:write",
                    "kvm.instances.auto_renew",
                    path,
                    write,
                )
                .await;
            }
            (Some("password"), _, "POST") => {
                let write = kvm_write(
                    "/reset-password",
                    Box::new(move |b| with_service(vec![("password", field(b, "password"))])),
                );
                return write_route(state, request, id, "kvm:credentials:write", "kvm.instances.password", path, write).await;
            }
            (Some("renew"), _, "POST") => {
                let write = kvm_write(
                    "/renew",
                    Box::new(move |b| with_service(vec![("billingMonths", field(b, "billingMonths"))])),
                );
                return write_route(state, request, id, "kvm:subscription:write", "kvm.instances.renew", path, write).await;
            }
            (Some("cancel"), _, "POST") => {
                let write = kvm_write("/cancel", Box::new(move |_| with_service(vec![])));
                return write_route(state, request, id, "kvm:subscription:write", "kvm.instances.cancel", path, write).await;
            }
            (Some("keep-service"), _, "POST") => {
                let write = kvm_write("/keep-service", Box::new(move |_| with_service(vec![])));
                return write_route(
                    state,
                    request,
                    id,
                    "kvm:subscription:write",
                    "kvm.instances.keep_service",
                    path,
                    write,
                )
                .await;
            }
            (Some("snapshots"), None, "GET") => {
                return read_route(state, request, id, "kvm:read", "kvm.snapshots.list", kvm_read("/snapshots/list")).await;
            }
            (Some("snapshots"), None, "POST") => {
                let write = kvm_write(
                    "/snapshots/create",
                    Box::new(move |b| with_service(vec![("name", field(b, "name")), ("description", field(b, "description"))])),
                );
                return write_route(state, request, id, "kvm:snapshots:write", "kvm.snapshots.create", path, write).await;
            }
            (Some("snapshots"), Some(snapshot), "PATCH") => {
                let snapshot = snapshot.to_string();
                let write = kvm_write(
                    "/snapshots/update",
                    Box::new(move |b| {
                        with_service(vec![
                            ("snapshotId", Some(json!(snapshot))),
                            ("name", field(b, "name")),
                            ("description", field(b, "description")),
                        ])
                    }),
                );
                return write_route(state, request, id, "kvm:snapshots:write", "kvm.snapshots.update", path, write).await;
            }
            (Some("snapshots"), Some(snapshot), "DELETE") => {
                let snapshot = snapshot.to_string();
                let write = kvm_write(
                    "/snapshots/delete",
                    Box::new(move |_| with_service(vec![("snapshotId", Some(json!(snapshot)))])),
                );
                return write_route(state, request, id, "kvm:snapshots:write", "kvm.snapshots.delete", path, write).await;
            }
            (Some("snapshots"), Some("rollback"), "POST") => {
                let write = kvm_write(
                    "/snapshots/rollback",
                    Box::new(move |b| with_service(vec![("snapshotId", field(b, "snapshotId"))])),
                );
                return write_route(state, request, id, "kvm:snapshots:write", "kvm.snapshots.rollback", path, write).await;
            }
            _ => {}
        }
    }
    if let Some((op, params)) = catalog::find(method, path) {
        if op.write {
            let work = Work::Catalog { op, params };
            return write_route(state, request, id, op.scope, op.operation, path, work).await;
        }
        let input = if method == "GET" {
            Ok(catalog::query_members(&request.query))
        } else {
            json_body(request).map(|(_, body)| body)
        };
        return read_route(state, request, id, op.scope, op.operation, Read::Catalog { op, params, input }).await;
    }
    Err(ApiError::new(404, "not_found", "The requested endpoint does not exist.").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_routes_for_usage_records() {
        assert_eq!(
            route_template("/v1/kvm/instances/22222222-2222-4222-8222-222222222222/snapshots/abc"),
            "/v1/kvm/instances/:id/snapshots/abc"
        );
        assert_eq!(route_template("/v1/account/"), "/v1/account/");
    }

    #[test]
    fn normalizes_paths_like_the_url_parser() {
        assert_eq!(normalize_pathname("/v1/./account/../account"), "/v1/account");
        assert_eq!(normalize_pathname("/v1/a b"), "/v1/a%20b");
        assert_eq!(normalize_pathname("/"), "/");
    }

    #[test]
    fn reads_replay_statuses_like_new_response() {
        assert_eq!(replay_status(None).unwrap(), 200);
        assert_eq!(replay_status(Some(&json!(202))).unwrap(), 202);
        assert!(replay_status(Some(&json!(99))).is_err());
    }
}
