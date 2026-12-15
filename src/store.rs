//! Supabase access over PostgREST: the port of `src/supabase.ts`.
//!
//! Routes talk to the database through the [`Store`] trait so tests can replace it, exactly as the
//! TypeScript `ApiStore` type allowed. [`SupabaseRest`] is the real implementation: every call uses
//! the service-role key and goes to `${SUPABASE_URL}/rest/v1/...`.

use async_trait::async_trait;
use serde_json::Value;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::js;

#[async_trait]
pub trait Store: Send + Sync {
    /// `GET /rest/v1/{path}` and its JSON answer.
    async fn rest(&self, path: &str) -> Result<Value>;
    /// `POST /rest/v1/rpc/{name}` with `body` and its JSON answer.
    async fn rpc(&self, name: &str, body: Value) -> Result<Value>;
    /// `PATCH /rest/v1/{path}` with `Prefer: return=minimal`.
    async fn update(&self, path: &str, body: Value) -> Result<()>;
    /// `POST /rest/v1/{path}` with `Prefer: return=minimal`.
    async fn insert(&self, path: &str, body: Value) -> Result<()>;
    /// The external user id of a product (`domain` or `emails`) linked to a KmerHosting account, or
    /// [`Error::ProductNotLinked`].
    async fn product_identity(&self, user_id: &str, product: &'static str) -> Result<String> {
        let rows = self
            .rest(&format!(
                "dashboard_product_identities?select=external_user_id&user_id=eq.{user_id}&product=eq.{product}&limit=1"
            ))
            .await?;
        match js::first(&rows).and_then(|row| row.get("external_user_id")) {
            None | Some(Value::Null) => Err(Error::ProductNotLinked(product)),
            Some(Value::String(id)) if !id.trim().is_empty() => Ok(id.trim().to_string()),
            Some(Value::String(_)) => Err(Error::ProductNotLinked(product)),
            // `external_user_id.trim` is not a function: a TypeError in the TypeScript code.
            Some(_) => Err(Error::internal("external_user_id?.trim is not a function")),
        }
    }
}

/// The PostgREST client used in production.
#[derive(Clone)]
pub struct SupabaseRest {
    http: reqwest::Client,
    url: String,
    service_role_key: String,
}

impl SupabaseRest {
    pub fn new(config: &Config, http: reqwest::Client) -> Self {
        SupabaseRest {
            http,
            url: config.supabase_url.clone(),
            service_role_key: config.service_role_key.clone(),
        }
    }

    async fn request(&self, method: reqwest::Method, path: &str, prefer: Option<&str>, body: Option<&Value>) -> Result<reqwest::Response> {
        let target = url::Url::parse(&format!("{}{path}", self.url)).map_err(|e| Error::internal(format!("Invalid Supabase URL: {e}")))?;
        let mut request = self
            .http
            .request(method, target)
            .header("apikey", &self.service_role_key)
            .header("Authorization", format!("Bearer {}", self.service_role_key))
            .header("Content-Type", "application/json");
        if let Some(prefer) = prefer {
            request = request.header("Prefer", prefer);
        }
        if let Some(body) = body {
            request = request.body(js::stringify(body));
        }
        request
            .send()
            .await
            .map_err(|e| Error::internal(format!("Supabase request failed: {e}")))
    }
}

/// `await response.json()`. An empty body (PostgREST answers `204 No Content` for functions that return
/// `void`) reads as `null`; see PORTING.md.
async fn json(response: reqwest::Response) -> Result<Value> {
    let bytes = response
        .bytes()
        .await
        .map_err(|e| Error::internal(format!("Supabase response failed: {e}")))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|e| Error::internal(format!("Supabase answered invalid JSON: {e}")))
}

#[async_trait]
impl Store for SupabaseRest {
    async fn rest(&self, path: &str) -> Result<Value> {
        let response = self.request(reqwest::Method::GET, &format!("/rest/v1/{path}"), None, None).await?;
        if !response.status().is_success() {
            return Err(Error::internal(format!(
                "Supabase REST request failed ({}).",
                response.status().as_u16()
            )));
        }
        json(response).await
    }

    async fn rpc(&self, name: &str, body: Value) -> Result<Value> {
        let response = self
            .request(reqwest::Method::POST, &format!("/rest/v1/rpc/{name}"), None, Some(&body))
            .await?;
        if !response.status().is_success() {
            return Err(Error::internal(format!(
                "Supabase RPC request failed ({}).",
                response.status().as_u16()
            )));
        }
        json(response).await
    }

    async fn update(&self, path: &str, body: Value) -> Result<()> {
        let response = self
            .request(
                reqwest::Method::PATCH,
                &format!("/rest/v1/{path}"),
                Some("return=minimal"),
                Some(&body),
            )
            .await?;
        if !response.status().is_success() {
            return Err(Error::internal(format!("Supabase update failed ({}).", response.status().as_u16())));
        }
        Ok(())
    }

    async fn insert(&self, path: &str, body: Value) -> Result<()> {
        let response = self
            .request(
                reqwest::Method::POST,
                &format!("/rest/v1/{path}"),
                Some("return=minimal"),
                Some(&body),
            )
            .await?;
        if !response.status().is_success() {
            return Err(Error::internal(format!("Supabase insert failed ({}).", response.status().as_u16())));
        }
        Ok(())
    }
}
