//! KmerHosting public API gateway (`api.kmerhosting.com`), in Rust.
//!
//! The port of the Bun service in KmerHosting/api: the same paths, methods, JSON bodies, status codes,
//! headers and OpenAPI document. Supabase stays the backend: API keys, OAuth tokens, rate limits,
//! idempotency and usage records live in Postgres and are reached over PostgREST with the
//! service-role key; product operations are forwarded, signed, to the product services, and account
//! operations go, signed for the credential's owner, to the dashboard functions ([`catalog`]).

pub mod catalog;
pub mod charges;
pub mod config;
pub mod delegated;
pub mod error;
pub mod gateway;
pub mod guard;
pub mod js;
pub mod openapi;
pub mod routes;
pub mod security;
pub mod store;

pub use config::Config;
pub use routes::{ApiRequest, AppState, app, handle};
pub use store::{Store, SupabaseRest};
