//! Protections that keep the API from being used to automate abuse.
//!
//! The API manages the services a customer already has; it is not a way to script what the Dashboard
//! keeps for people. Three checks run before an operation reaches a product or a dashboard function:
//!
//! - **Free plans** are ordered in the Dashboard only: a purchase (`orders:write`) that names a free
//!   plan, or asks for a free grant, is refused before any call.
//! - **Free hosting is read-only** here: its panel, credentials, renewal, auto-renew, storage and
//!   downgrade stay in the Dashboard (opening the panel reactivates inactive free hosting). Upgrading
//!   to a paid plan, cancelling and keeping the service stay available.
//! - **Per-account quotas** cap the operations that create services, spend credit, send emails, open
//!   tickets or change credentials. The count is kept in Supabase by `consume_api_operation_quota`,
//!   for every key and token of the account together.
//!
//! These checks have no TypeScript counterpart (see PORTING.md).

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value, json};

use crate::error::{ApiError, Result};
use crate::js;
use crate::store::Store;

/// A per-account cap: at most `limit` operations of `bucket` per `window_seconds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quota {
    pub bucket: &'static str,
    pub limit: u32,
    pub window_seconds: u32,
}

const HOUR: u32 = 3600;
const DAY: u32 = 86_400;

const fn quota(bucket: &'static str, limit: u32, window_seconds: u32) -> Quota {
    Quota {
        bucket,
        limit,
        window_seconds,
    }
}

pub const NEW_SERVICES: Quota = quota("new_services", 10, DAY);
pub const PAID_CHANGES: Quota = quota("paid_changes", 50, DAY);
pub const RECHARGES: Quota = quota("recharges", 5, HOUR);
pub const SUPPORT_TICKETS: Quota = quota("support_tickets", 3, DAY);
pub const SUPPORT_REPLIES: Quota = quota("support_replies", 30, DAY);
pub const OUTGOING_EMAILS: Quota = quota("outgoing_emails", 3, DAY);
pub const MAIL_ACCOUNTS: Quota = quota("mail_accounts", 20, HOUR);
pub const DOMAIN_CONTACTS: Quota = quota("domain_contacts", 10, DAY);
pub const DNS_CHANGES: Quota = quota("dns_changes", 300, HOUR);
pub const REINSTALLS: Quota = quota("reinstalls", 10, DAY);
pub const PASSWORD_RESETS: Quota = quota("password_resets", 10, DAY);
pub const PROMO_CHECKS: Quota = quota("promo_checks", 10, HOUR);
pub const DATA_EXPORTS: Quota = quota("data_exports", 1, DAY);
pub const CHARGE_REQUESTS: Quota = quota("charge_requests", 100, DAY);

/// The capped operations, by operation name. DNS writes are also capped by scope ([`quota_for`]).
pub const QUOTAS: &[(&str, Quota)] = &[
    ("domains.registrations.create", NEW_SERVICES),
    ("domains.transfers.create", NEW_SERVICES),
    ("domains.included.claim", NEW_SERVICES),
    ("email.services.purchase", NEW_SERVICES),
    ("hosting.services.purchase", NEW_SERVICES),
    ("hosting.reseller.purchase", NEW_SERVICES),
    ("reseller.orders.create", NEW_SERVICES),
    ("reseller.pools.vps.create", NEW_SERVICES),
    ("domains.renewals.create", PAID_CHANGES),
    ("domains.legacy.renew", PAID_CHANGES),
    ("domains.legacy.restore", PAID_CHANGES),
    ("email.services.renew", PAID_CHANGES),
    ("email.storage.add", PAID_CHANGES),
    ("email.mailboxes.storage.add", PAID_CHANGES),
    ("hosting.services.renew", PAID_CHANGES),
    ("hosting.services.storage.add", PAID_CHANGES),
    ("hosting.services.upgrade", PAID_CHANGES),
    ("hosting.services.downgrade", PAID_CHANGES),
    ("hosting.reseller.renew", PAID_CHANGES),
    ("reseller.orders.renew", PAID_CHANGES),
    ("lxc.upgrade.purchase", PAID_CHANGES),
    ("lxc.storage.purchase", PAID_CHANGES),
    ("kvm.instances.renew", PAID_CHANGES),
    ("billing.orders.pay", PAID_CHANGES),
    ("billing.recharges.create", RECHARGES),
    ("support.tickets.create", SUPPORT_TICKETS),
    ("support.tickets.reply", SUPPORT_REPLIES),
    ("domains.contacts.verification", OUTGOING_EMAILS),
    ("email.services.dns.help", OUTGOING_EMAILS),
    ("email.mailboxes.create", MAIL_ACCOUNTS),
    ("email.aliases.create", MAIL_ACCOUNTS),
    ("email.forwarders.add", MAIL_ACCOUNTS),
    ("domains.contacts.create", DOMAIN_CONTACTS),
    ("domains.nameservers", DNS_CHANGES),
    ("domains.legacy.nameservers", DNS_CHANGES),
    ("lxc.instances.reinstall", REINSTALLS),
    ("reseller.pools.vps.delete", REINSTALLS),
    ("hosting.services.credentials.reset", PASSWORD_RESETS),
    ("email.mailboxes.password", PASSWORD_RESETS),
    ("lxc.instances.password", PASSWORD_RESETS),
    ("kvm.instances.password", PASSWORD_RESETS),
    ("reseller.vps.password", PASSWORD_RESETS),
    ("billing.promo_quote", PROMO_CHECKS),
    ("account.data_export", DATA_EXPORTS),
    ("charge_requests.create", CHARGE_REQUESTS),
];

/// The quota of an operation: by name, or [`DNS_CHANGES`] for any write with the DNS scope.
pub fn quota_for(operation: &str, scope: &str) -> Option<Quota> {
    QUOTAS
        .iter()
        .find(|(name, _)| *name == operation)
        .map(|(_, quota)| *quota)
        .or((scope == "domains:dns:write").then_some(DNS_CHANGES))
}

/// Counts one operation against the account's quota. Allowed only when the database answers `true`.
pub async fn consume(db: &dyn Store, user_id: Option<Value>, quota: Quota) -> Result<()> {
    let args = json!({
        "p_user_id": user_id.unwrap_or(Value::Null),
        "p_bucket": quota.bucket,
        "p_limit": quota.limit,
        "p_window_seconds": quota.window_seconds,
    });
    let allowed = db.rpc("consume_api_operation_quota", args).await?;
    if allowed != Value::Bool(true) {
        let window = if quota.window_seconds == HOUR { "hour" } else { "day" };
        return Err(ApiError::new(
            429,
            "operation_quota_exceeded",
            format!(
                "This account reached the API limit for this kind of operation ({} per {window}). Try again later or use the Dashboard.",
                quota.limit
            ),
        )
        .with_headers(vec![("Retry-After".into(), quota.window_seconds.to_string())])
        .into());
    }
    Ok(())
}

/// The quota of a read route (`billing.promo_quote`, `account.data_export`), if it has one.
pub async fn check_read(db: &dyn Store, user_id: Option<Value>, operation: &str, scope: &str) -> Result<()> {
    match quota_for(operation, scope) {
        Some(quota) => consume(db, user_id, quota).await,
        None => Ok(()),
    }
}

/// Every check of a write, in order: free plans, free hosting, then the quota (so a refused request
/// does not count against it).
pub async fn check_write(
    db: &dyn Store,
    user_id: Option<Value>,
    operation: &str,
    scope: &str,
    path: &str,
    body: &Map<String, Value>,
) -> Result<()> {
    if scope == "orders:write" && asks_for_free_plan(body) {
        return Err(ApiError::new(
            403,
            "free_plan_dashboard_only",
            "Free plans are ordered in the KmerHosting Dashboard.",
        )
        .into());
    }
    if let Some(service_id) = free_hosting_candidate(operation, path)
        && is_free_hosting(db, &service_id).await?
    {
        return Err(ApiError::new(
            403,
            "free_plan_dashboard_only",
            "Manage free hosting from the KmerHosting Dashboard. The API can only read it.",
        )
        .into());
    }
    match quota_for(operation, scope) {
        Some(quota) => consume(db, user_id, quota).await,
        None => Ok(()),
    }
}

const PLAN_MEMBERS: [&str; 4] = ["planCode", "plan", "plan_code", "targetPlan"];

/// A truthy `freeGrant`, or a plan member whose value is `free` or starts with `free`.
pub fn asks_for_free_plan(body: &Map<String, Value>) -> bool {
    if js::truthy(body.get("freeGrant")) {
        return true;
    }
    PLAN_MEMBERS.iter().any(|name| {
        body.get(*name)
            .and_then(Value::as_str)
            .is_some_and(|plan| plan.trim().to_lowercase().starts_with("free"))
    })
}

/// Writes that stay available for free hosting: moving to a paid plan, cancelling and keeping it.
const FREE_HOSTING_ALLOWED: [&str; 3] = ["hosting.services.upgrade", "hosting.services.cancel", "hosting.services.keep"];

const FREE_HOSTING_PLANS: [&str; 2] = ["free-da", "free-cpanel"];

static HOSTING_SERVICE: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(r"^/v1/hosting/services/([^/]+)/")
        .case_insensitive(true)
        .build()
        .expect("regex")
});

/// The service id of a hosting write that free hosting may not do, in canonical UUID form. A path
/// segment that Postgres would not read as a UUID names no service, so it needs no lookup.
fn free_hosting_candidate(operation: &str, path: &str) -> Option<String> {
    if FREE_HOSTING_ALLOWED.contains(&operation) {
        return None;
    }
    let segment = HOSTING_SERVICE.captures(path)?.get(1)?.as_str();
    canonical_uuid(segment)
}

/// The forms Postgres accepts for a `uuid` (any dashes, optional braces), as `8-4-4-4-12` lowercase.
fn canonical_uuid(raw: &str) -> Option<String> {
    let hex: String = raw.chars().filter(|c| !matches!(c, '-' | '{' | '}')).collect();
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let s = hex.to_lowercase();
    Some(format!("{}-{}-{}-{}-{}", &s[0..8], &s[8..12], &s[12..16], &s[16..20], &s[20..32]))
}

async fn is_free_hosting(db: &dyn Store, service_id: &str) -> Result<bool> {
    let rows = db
        .rest(&format!(
            "dashboard_shared_hosting_services?select=current_plan_code&service_id=eq.{service_id}&limit=1"
        ))
        .await?;
    let plan = js::first(&rows)
        .and_then(|row| row.get("current_plan_code"))
        .and_then(Value::as_str)
        .map(|plan| plan.trim().to_lowercase())
        .unwrap_or_default();
    Ok(FREE_HOSTING_PLANS.contains(&plan.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn recognises_free_plans() {
        assert!(asks_for_free_plan(&body(json!({ "planCode": "free" }))));
        assert!(asks_for_free_plan(&body(json!({ "planCode": " Free-DA " }))));
        assert!(asks_for_free_plan(&body(json!({ "targetPlan": "free-vps" }))));
        assert!(asks_for_free_plan(&body(json!({ "plan_code": "FREE" }))));
        assert!(asks_for_free_plan(&body(json!({ "plan": "freebie" }))));
        assert!(asks_for_free_plan(&body(json!({ "planCode": "starter", "freeGrant": true }))));
        assert!(asks_for_free_plan(&body(json!({ "freeGrant": "yes" }))));
        assert!(!asks_for_free_plan(&body(json!({ "planCode": "starter", "freeGrant": false }))));
        assert!(!asks_for_free_plan(&body(json!({ "planCode": "pro-free" }))));
        assert!(!asks_for_free_plan(&body(json!({ "planCode": 0, "freeGrant": 0 }))));
        assert!(!asks_for_free_plan(&Map::new()));
    }

    #[test]
    fn finds_hosting_writes_that_free_hosting_may_not_do() {
        let id = "22222222-2222-4222-8222-222222222222";
        let path = |rest: &str| format!("/v1/hosting/services/{id}/{rest}");
        assert_eq!(
            free_hosting_candidate("hosting.services.panel_access", &path("panel-access")).as_deref(),
            Some(id)
        );
        assert_eq!(
            free_hosting_candidate("hosting.services.renew", &path("renew")).as_deref(),
            Some(id)
        );
        assert_eq!(free_hosting_candidate("hosting.services.upgrade", &path("upgrade")), None);
        assert_eq!(free_hosting_candidate("hosting.services.cancel", &path("cancellation")), None);
        assert_eq!(free_hosting_candidate("hosting.services.keep", &path("cancellation")), None);
        assert_eq!(free_hosting_candidate("hosting.services.purchase", "/v1/hosting/services"), None);
        assert_eq!(
            free_hosting_candidate("hosting.services.renew", "/v1/hosting/services/not-an-id/renew"),
            None
        );
        // Every form Postgres reads as the same UUID is looked up under its canonical form.
        let compact = "22222222222242228222222222222222";
        assert_eq!(
            free_hosting_candidate("hosting.services.renew", &format!("/V1/HOSTING/SERVICES/{compact}/renew")).as_deref(),
            Some(id)
        );
        assert_eq!(
            canonical_uuid("{22222222-2222-4222-8222-22222222222A}").as_deref(),
            Some("22222222-2222-4222-8222-22222222222a")
        );
    }

    #[test]
    fn caps_dns_writes_by_scope_and_known_operations_by_name() {
        assert_eq!(quota_for("domains.glue_hosts.create", "domains:dns:write"), Some(DNS_CHANGES));
        assert_eq!(quota_for("domains.dns.post", "domains:dns:write"), Some(DNS_CHANGES));
        assert_eq!(quota_for("domains.nameservers", "domains:write"), Some(DNS_CHANGES));
        assert_eq!(quota_for("hosting.services.purchase", "orders:write"), Some(NEW_SERVICES));
        assert_eq!(quota_for("support.tickets.close", "support:write"), None);
        assert_eq!(
            quota_for("billing.recharges.create", "billing:write").map(|q| q.window_seconds),
            Some(HOUR)
        );
    }

    #[test]
    fn every_capped_operation_exists() {
        let mut native: Vec<&str> = crate::openapi::BASE_NAMES.iter().map(|(_, name)| *name).collect();
        native.extend(crate::catalog::CATALOG.iter().map(|op| op.operation));
        for (name, _) in QUOTAS {
            assert!(native.contains(name), "unknown operation {name}");
        }
        let mut seen = std::collections::HashSet::new();
        assert!(QUOTAS.iter().all(|(name, _)| seen.insert(*name)), "an operation is listed twice");
    }
}
