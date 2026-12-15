//! Shared test helpers: an in-memory [`Store`] (the TypeScript tests' `ApiStore` objects), a tiny
//! axum server standing in for the product services (the TypeScript tests replaced `globalThis.fetch`),
//! and a request helper that drives the real axum application.
#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use kmerhosting_api::error::{Error, Result};
use kmerhosting_api::{AppState, Config, Store, app};
use serde_json::Value;
use tower::ServiceExt;

pub type RestFn = Box<dyn Fn(&str) -> Value + Send + Sync>;
pub type RpcFn = Box<dyn Fn(&str, &Value) -> Value + Send + Sync>;

/// A scripted store that records every call.
pub struct MockStore {
    pub rest: RestFn,
    pub rpc: RpcFn,
    pub identity: Option<String>,
    pub calls: Mutex<Vec<(String, String, Value)>>,
}

impl MockStore {
    pub fn new(rest: RestFn, rpc: RpcFn) -> Self {
        MockStore {
            rest,
            rpc,
            identity: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Recorded calls of one kind (`rest`, `rpc`, `update`, `insert`): `(target, body)`.
    pub fn calls(&self, kind: &str) -> Vec<(String, Value)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, ..)| k == kind)
            .map(|(_, t, b)| (t.clone(), b.clone()))
            .collect()
    }

    fn record(&self, kind: &str, target: &str, body: Value) {
        self.calls.lock().unwrap().push((kind.into(), target.into(), body));
    }
}

#[async_trait]
impl Store for MockStore {
    async fn rest(&self, path: &str) -> Result<Value> {
        self.record("rest", path, Value::Null);
        Ok((self.rest)(path))
    }
    async fn rpc(&self, name: &str, body: Value) -> Result<Value> {
        self.record("rpc", name, body.clone());
        Ok((self.rpc)(name, &body))
    }
    async fn update(&self, path: &str, body: Value) -> Result<()> {
        self.record("update", path, body);
        Ok(())
    }
    async fn insert(&self, path: &str, body: Value) -> Result<()> {
        self.record("insert", path, body);
        Ok(())
    }
    async fn product_identity(&self, user_id: &str, product: &'static str) -> Result<String> {
        match &self.identity {
            Some(id) => Ok(id.clone()),
            None => {
                let _ = (user_id, product);
                Err(Error::ProductNotLinked(product))
            }
        }
    }
}

pub fn config(products: &str, production: bool) -> Config {
    Config {
        host: "127.0.0.1".into(),
        port: 8787,
        production,
        supabase_url: "https://supabase.example.test".into(),
        service_role_key: "service-role-test".into(),
        gateway_secret: "gateway-secret-test".into(),
        domain_api_url: format!("{products}/domain"),
        email_api_url: format!("{products}/email"),
        hosting_api_url: format!("{products}/hosting"),
        lxc_api_url: format!("{products}/lxc"),
        kvm_api_url: format!("{products}/lxc"),
        cors_origins: HashSet::new(),
        dashboard_url: "https://dash.example.test".into(),
        read_only: false,
    }
}

pub fn state(config: Config, store: Arc<MockStore>) -> AppState {
    AppState::new(config, store, kmerhosting_api::routes::http_client())
}

/// A response read back: status, headers, raw body and the body as JSON (`null` when it is not JSON).
pub struct Answer {
    pub status: u16,
    pub headers: HeaderMap,
    pub text: String,
    pub json: Value,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
    pub fn code(&self) -> &str {
        self.json["error"]["code"].as_str().unwrap_or("")
    }
}

/// Sends one request through the axum application.
pub async fn send(state: &AppState, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&str>) -> Answer {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder
        .body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty))
        .unwrap();
    let response = app(state.clone()).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    Answer {
        status,
        headers,
        text,
        json,
    }
}

/// One request received by the product mock.
#[derive(Debug, Clone)]
pub struct Received {
    pub method: String,
    /// Path and query, as sent.
    pub url: String,
    pub headers: HeaderMap,
    pub body: String,
}

/// A local HTTP server that answers every request with a fixed status and body and records them.
pub struct ProductMock {
    pub base: String,
    pub received: Arc<Mutex<Vec<Received>>>,
}

impl ProductMock {
    pub async fn start(status: u16, body: &str) -> Self {
        let received: Arc<Mutex<Vec<Received>>> = Arc::default();
        let log = received.clone();
        let body = body.to_string();
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let log = log.clone();
            let body = body.clone();
            async move {
                let (parts, incoming) = request.into_parts();
                let bytes = axum::body::to_bytes(incoming, usize::MAX).await.unwrap();
                log.lock().unwrap().push(Received {
                    method: parts.method.to_string(),
                    url: parts.uri.path_and_query().map(|p| p.to_string()).unwrap_or_default(),
                    headers: parts.headers,
                    body: String::from_utf8_lossy(&bytes).into_owned(),
                });
                axum::response::Response::builder().status(status).body(Body::from(body)).unwrap()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        ProductMock { base, received }
    }

    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }
}
