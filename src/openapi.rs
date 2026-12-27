//! The OpenAPI 3.1 contract served at `/openapi.json`: the port of `src/openapi.ts`.
//!
//! `openapi.json` holds the document as the TypeScript object literal built it. [`document`] then runs
//! the same post-processing as the TypeScript module: every authenticated operation (no `security`
//! override) gets a `429` response, and every operation an `operationId` derived from its method and
//! path. The result is printed with [`crate::js::stringify`]. The operations the Bun service served are
//! kept unchanged (checked against `tests/fixtures/openapi.ts.json`); the account operations of the
//! catalogue are added to them, and the whole document is checked against `tests/fixtures/openapi.json`.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use crate::js;

const BASE: &str = include_str!("openapi.json");
const HTTP_METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

static BRACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[{}]").expect("regex"));
static NON_ALNUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^A-Za-z0-9]+").expect("regex"));

/// `${method}_${path}` with braces removed, other non-alphanumeric runs turned into `_`, and one
/// leading or trailing `_` removed.
pub fn operation_id(method: &str, path: &str) -> String {
    let joined = format!("{method}_{path}");
    let id = NON_ALNUM.replace_all(&BRACES.replace_all(&joined, ""), "_").into_owned();
    let id = id.strip_prefix('_').unwrap_or(&id);
    id.strip_suffix('_').unwrap_or(id).to_string()
}

/// The document's description: what the API covers.
const DESCRIPTION: &str = "KmerHosting API. Manage the services you already have: domains and DNS, Email Hosting, Shared Hosting, VPS, billing and support. Purchases and renewals are paid from account credit, need the `orders:write` scope and are limited per day; credit is added with a CamerPay or NotchPay recharge that the customer confirms on the payment page. Some actions stay in the Dashboard on purpose: account security (password, two-step sign-in, sessions, API keys, account deletion), free plans, refund requests, payouts, referrals and partner agreements. Requests are rate limited and some operations are capped per account to keep the platform fair for every customer. Public domain availability search remains unauthenticated on api.kmerhosting.com and is documented here with operation-level servers.";

/// The names of the base contract's operations, by `operationId` (the routes log them under these names).
pub(crate) const BASE_NAMES: [(&str, &str); 49] = [
    ("get_health", "health"),
    ("get_api_domain_search", "public.domain_search"),
    ("post_api_domain_search", "public.domain_search.bulk"),
    ("get_api_domain_domain_search_fast", "public.domain_search_fast"),
    ("post_api_domain_domain_search_fast", "public.domain_search_fast.bulk"),
    ("get_v1_account", "account.read"),
    ("get_v1_account_api_usage", "account.api_usage"),
    ("post_v1_charge_requests", "charge_requests.create"),
    ("get_v1_charge_requests_chargeRequestId", "charge_requests.read"),
    ("get_v1_services", "services.list"),
    ("get_v1_services_serviceId", "services.read"),
    ("get_v1_domains", "domains.list"),
    ("get_v1_domains_domainId", "domains.read"),
    ("put_v1_domains_domainId_auto_renew", "domains.auto_renew"),
    ("put_v1_domains_domainId_nameservers", "domains.nameservers"),
    ("get_v1_domains_domainId_dns", "domains.dns.list"),
    ("post_v1_domains_domainId_dns", "domains.dns.create"),
    ("put_v1_domains_domainId_dns_recordId", "domains.dns.update"),
    ("delete_v1_domains_domainId_dns_recordId", "domains.dns.delete"),
    ("get_v1_email_services", "email.services.list"),
    ("post_v1_email_services_serviceId_provision", "email.services.provision"),
    ("post_v1_email_services_serviceId_dns_sync", "email.services.dns.sync"),
    ("get_v1_hosting_services", "hosting.services.list"),
    ("get_v1_hosting_services_serviceId_stats", "hosting.services.stats"),
    ("post_v1_hosting_services_serviceId_panel_access", "hosting.services.panel_access"),
    ("get_v1_lxc_instances", "lxc.instances.list"),
    ("get_v1_lxc_instances_serviceId", "lxc.instances.read"),
    ("get_v1_lxc_instances_serviceId_metrics", "lxc.instances.metrics"),
    ("post_v1_lxc_instances_serviceId_actions", "lxc.instances.action"),
    ("get_v1_lxc_instances_serviceId_snapshots", "lxc.snapshots.list"),
    ("post_v1_lxc_instances_serviceId_snapshots", "lxc.snapshots.mutate"),
    ("post_v1_lxc_instances_serviceId_password", "lxc.instances.password"),
    ("post_v1_lxc_instances_serviceId_reinstall", "lxc.instances.reinstall"),
    ("post_v1_lxc_instances_serviceId_terminal_ticket", "lxc.instances.terminal_ticket"),
    ("put_v1_lxc_instances_serviceId_auto_renew", "lxc.instances.auto_renew"),
    ("put_v1_lxc_instances_serviceId_billing_period", "lxc.instances.billing_period"),
    ("get_v1_kvm_instances", "kvm.instances.list"),
    ("get_v1_kvm_instances_serviceId", "kvm.instances.read"),
    ("post_v1_kvm_instances_serviceId_actions", "kvm.instances.action"),
    ("put_v1_kvm_instances_serviceId_auto_renew", "kvm.instances.auto_renew"),
    ("post_v1_kvm_instances_serviceId_password", "kvm.instances.password"),
    ("post_v1_kvm_instances_serviceId_renew", "kvm.instances.renew"),
    ("post_v1_kvm_instances_serviceId_cancel", "kvm.instances.cancel"),
    ("post_v1_kvm_instances_serviceId_keep_service", "kvm.instances.keep_service"),
    ("get_v1_kvm_instances_serviceId_snapshots", "kvm.snapshots.list"),
    ("post_v1_kvm_instances_serviceId_snapshots", "kvm.snapshots.create"),
    ("patch_v1_kvm_instances_serviceId_snapshots_snapshotId", "kvm.snapshots.update"),
    ("delete_v1_kvm_instances_serviceId_snapshots_snapshotId", "kvm.snapshots.delete"),
    ("post_v1_kvm_instances_serviceId_snapshots_rollback", "kvm.snapshots.rollback"),
];

/// The finished OpenAPI document: the base contract, then the account operations of [`crate::catalog`].
pub fn document() -> Value {
    let mut doc: Value = serde_json::from_str(BASE).expect("src/openapi.json is valid JSON");
    doc["info"]["description"] = Value::String(DESCRIPTION.into());
    if let Some(paths) = doc.get_mut("paths").and_then(Value::as_object_mut) {
        crate::catalog::openapi_paths(paths);
    }
    if let Some(tags) = doc.get_mut("tags").and_then(Value::as_array_mut) {
        for op in crate::catalog::CATALOG.iter() {
            if !tags.iter().any(|t| t["name"] == op.tag) {
                tags.push(json!({ "name": op.tag }));
            }
        }
    }
    if let Some(paths) = doc.get_mut("paths").and_then(Value::as_object_mut) {
        for (path, item) in paths.iter_mut() {
            let Some(item) = item.as_object_mut() else { continue };
            for (method, operation) in item.iter_mut() {
                if !HTTP_METHODS.contains(&method.as_str()) {
                    continue;
                }
                let Some(op) = operation.as_object_mut() else { continue };
                // Every authenticated operation can be rate limited per credential.
                if !op.contains_key("security")
                    && let Some(responses) = op.get_mut("responses").and_then(Value::as_object_mut)
                {
                    responses.insert("429".into(), json!({ "$ref": "#/components/responses/RateLimited" }));
                }
                let id = operation_id(method, path);
                if let Some((_, name)) = BASE_NAMES.iter().find(|(base, _)| *base == id) {
                    op.insert("x-kmerhosting-operation".into(), json!(name));
                }
                op.insert("operationId".into(), Value::String(id));
            }
        }
    }
    doc
}

/// The served bytes of `/openapi.json` (`JSON.stringify(openapi)`).
pub fn served() -> String {
    js::stringify(&document())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_operation_ids_like_the_typescript_loop() {
        assert_eq!(
            operation_id("get", "/v1/kvm/instances/{serviceId}/snapshots/{snapshotId}"),
            "get_v1_kvm_instances_serviceId_snapshots_snapshotId"
        );
        assert_eq!(
            operation_id("post", "/api/domain/domain-search-fast"),
            "post_api_domain_domain_search_fast"
        );
        assert_eq!(operation_id("get", "/health"), "get_health");
    }
}
