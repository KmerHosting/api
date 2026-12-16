//! The account operations the customer can do in the dashboard, served through the API.
//!
//! Each entry maps one REST route to the dashboard function, function route or product call the
//! dashboard itself makes for that operation. The call is signed for the owner of the credential
//! (see [`crate::delegated`]), so the function applies the same checks as in the dashboard: who owns
//! the service, what the account may do, and the account credit for any purchase.
//!
//! What stays out on purpose: account deletion, password, two-step sign-in, sessions, API keys,
//! OAuth consent, saved cards, payout destinations, agreement signatures, card payments (only CamerPay
//! and NotchPay recharges are offered), new KVM features, and anything an administrator does.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::delegated::{FunctionCall, Routing};
use crate::error::{ApiError, Result};
use crate::gateway::{Product, encode_uri_component};
use crate::security::sha256;

/// Where an operation goes.
#[derive(Debug, Clone, Copy)]
pub enum Target {
    /// A function routed by its URL suffix.
    Function(&'static str, &'static str),
    /// A function routed by `?path=`.
    Query(&'static str, &'static str),
    /// A function routed by the body field `action`.
    Action(&'static str, &'static str),
    /// A product call through `dashboard-product-gateway`.
    Product {
        product: &'static str,
        service: &'static str,
        method: &'static str,
        path: &'static str,
    },
    /// An Email Hosting action (`eh-mail-api`) through `dashboard-product-gateway`.
    Email(&'static str),
    /// An LXC VPS feature (`/instances/{serviceId}/{feature}` with `action`), sent to the LXC service
    /// through the signed product gateway, like the other `/v1/lxc` routes.
    Lxc(&'static str, &'static str),
}

/// The call an operation makes.
#[derive(Debug, Clone)]
pub enum Call {
    /// A signed call to a dashboard function.
    Function(FunctionCall),
    /// A signed call to a product service.
    Product { product: Product, path: String, body: Value },
}

/// Extra handling of a few operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Special {
    None,
    /// A credit recharge: CamerPay or NotchPay only.
    Recharge,
    /// The status of a CamerPay or NotchPay recharge.
    RechargeStatus,
    /// The answer is a file (a PDF), passed through as it is.
    File,
}

/// One documented operation.
#[derive(Debug, Clone)]
pub struct Op {
    pub method: &'static str,
    pub path: &'static str,
    pub operation: &'static str,
    pub scope: &'static str,
    /// Writes need an `Idempotency-Key` and are replayed on retry.
    pub write: bool,
    pub target: Target,
    pub tag: &'static str,
    pub summary: &'static str,
    /// Body field the function uses as its own idempotency key, filled from the `Idempotency-Key`.
    pub inject: Option<&'static str>,
    pub special: Special,
    /// Documented fields: query parameters of a GET, body members otherwise. A leading `*` marks a
    /// required member. Types are JSON Schema types.
    pub fields: &'static [(&'static str, &'static str)],
}

impl Op {
    fn new(method: &'static str, path: &'static str, operation: &'static str, scope: &'static str, target: Target) -> Self {
        Op {
            method,
            path,
            operation,
            scope,
            write: false,
            target,
            tag: "",
            summary: "",
            inject: None,
            special: Special::None,
            fields: &[],
        }
    }

    fn write(mut self) -> Self {
        self.write = true;
        self
    }

    fn doc(mut self, tag: &'static str, summary: &'static str) -> Self {
        self.tag = tag;
        self.summary = summary;
        self
    }

    fn fields(mut self, fields: &'static [(&'static str, &'static str)]) -> Self {
        self.fields = fields;
        self
    }

    /// A purchase: the function's own idempotency key comes from the `Idempotency-Key` header.
    fn keyed(mut self, field: &'static str) -> Self {
        self.inject = Some(field);
        self
    }

    fn special(mut self, special: Special) -> Self {
        self.special = special;
        self
    }

    /// The names of the `{param}` segments of the path, in order.
    pub fn params(&self) -> Vec<&'static str> {
        self.path
            .split('/')
            .filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
            .collect()
    }
}

const AUTH: &str = "dashboard-auth";
const AUTH2: &str = "dashboard-auth-v2";
const INVENTORY: &str = "dashboard-service-inventory-v2";
const LEGACY: &str = "dashboard-spaceship-provider";
const PARTNER: &str = "partner-program";
const AFFILIATE: &str = "affiliate-program";

const fn product(product: &'static str, service: &'static str, method: &'static str, path: &'static str) -> Target {
    Target::Product {
        product,
        service,
        method,
        path,
    }
}

const ACCOUNT: &str = "Account";
const SUPPORT: &str = "Support";
const BILLING: &str = "Billing";
const DOMAINS: &str = "Domains";
const LEGACY_DOMAINS: &str = "Legacy Domains";
const EMAIL: &str = "Email Hosting";
const HOSTING: &str = "Shared Hosting";
const PARTNERS: &str = "Partner and Reseller";
const AFFILIATES: &str = "Affiliate";
const LXC: &str = "LXC";

/// Every catalogue operation.
pub static CATALOG: LazyLock<Vec<Op>> = LazyLock::new(|| {
    use Target::{Action, Email, Function, Lxc, Query};
    vec![
        // Account
        Op::new(
            "GET",
            "/v1/account/summary",
            "account.summary",
            "account:read",
            Query(INVENTORY, "/account/summary"),
        )
        .doc(ACCOUNT, "Account summary: profile, credit balance and services"),
        Op::new(
            "GET",
            "/v1/account/analysis",
            "account.analysis",
            "account:read",
            Query(INVENTORY, "/account/analysis"),
        )
        .doc(ACCOUNT, "Spending and service analysis"),
        Op::new(
            "GET",
            "/v1/account/network",
            "account.network",
            "account:read",
            Query(INVENTORY, "/account/network"),
        )
        .doc(ACCOUNT, "Servers and addresses of the account's services"),
        Op::new(
            "GET",
            "/v1/account/activity",
            "account.activity",
            "account:read",
            Function(AUTH, "/account/activity"),
        )
        .doc(ACCOUNT, "Account activity log")
        .fields(&[
            ("limit", "integer"),
            ("offset", "integer"),
            ("query", "string"),
            ("action", "string"),
        ]),
        Op::new(
            "PATCH",
            "/v1/account/profile",
            "account.profile.update",
            "account:write",
            Function(AUTH, "/account/profile/update"),
        )
        .write()
        .doc(ACCOUNT, "Update profile details")
        .fields(&[
            ("full_name", "string"),
            ("first_name", "string"),
            ("last_name", "string"),
            ("username", "string"),
            ("phone", "string"),
            ("whatsapp", "string"),
            ("company_name", "string"),
            ("address", "string"),
            ("city", "string"),
            ("state_region", "string"),
            ("postal_code", "string"),
            ("country", "string"),
            ("preferred_language", "string"),
            ("timezone", "string"),
            ("preferred_contact_method", "string"),
            ("bio", "string"),
            ("website", "string"),
            ("notification_preferences", "object"),
        ]),
        Op::new(
            "GET",
            "/v1/account/data-export",
            "account.data_export",
            "account:read",
            Function(AUTH, "/account/data-export"),
        )
        .doc(ACCOUNT, "Export the account's data")
        .fields(&[("format", "string")]),
        Op::new(
            "GET",
            "/v1/account/notification-emails",
            "account.notification_emails",
            "account:read",
            Function(AUTH2, "/account/notification-emails"),
        )
        .doc(ACCOUNT, "Emails sent to the account"),
        Op::new(
            "GET",
            "/v1/account/offers",
            "account.offers",
            "account:read",
            Function(AUTH2, "/account/offers"),
        )
        .doc(ACCOUNT, "Offers and free grants available to the account"),
        Op::new(
            "GET",
            "/v1/account/lxc-offers",
            "account.lxc_offers",
            "lxc:read",
            Action("dashboard-lxc-offers", "mine"),
        )
        .doc(ACCOUNT, "Custom LXC offers made to the account"),
        Op::new(
            "GET",
            "/v1/notifications",
            "notifications.list",
            "account:read",
            Function(AUTH2, "/account/notifications/list"),
        )
        .doc(ACCOUNT, "List notifications")
        .fields(&[
            ("limit", "integer"),
            ("before", "string"),
            ("product", "string"),
            ("unreadOnly", "boolean"),
        ]),
        Op::new(
            "POST",
            "/v1/notifications/{id}/read",
            "notifications.mark_read",
            "account:write",
            Function(AUTH2, "/account/notifications/mark-read"),
        )
        .write()
        .doc(ACCOUNT, "Mark a notification as read"),
        Op::new(
            "POST",
            "/v1/notifications/read-all",
            "notifications.mark_all_read",
            "account:write",
            Function(AUTH2, "/account/notifications/mark-all-read"),
        )
        .write()
        .doc(ACCOUNT, "Mark every notification as read"),
        Op::new(
            "DELETE",
            "/v1/notifications/{id}",
            "notifications.delete",
            "account:write",
            Function(AUTH2, "/account/notifications/delete"),
        )
        .write()
        .doc(ACCOUNT, "Delete a notification"),
        Op::new(
            "POST",
            "/v1/notifications/delete",
            "notifications.delete_many",
            "account:write",
            Function(AUTH2, "/account/notifications/delete-many"),
        )
        .write()
        .doc(ACCOUNT, "Delete several notifications")
        .fields(&[("*ids", "array")]),
        Op::new(
            "GET",
            "/v1/referral",
            "referral.read",
            "account:read",
            Function(AUTH2, "/account/referral"),
        )
        .doc(ACCOUNT, "Referral code and referred accounts"),
        Op::new(
            "POST",
            "/v1/referral/attach",
            "referral.attach",
            "account:write",
            Function(AUTH2, "/account/referral/attach"),
        )
        .write()
        .doc(ACCOUNT, "Attach the account to a referral code")
        .fields(&[("*referralCode", "string"), ("referralSub", "string")]),
        // Support
        Op::new(
            "GET",
            "/v1/support/tickets",
            "support.tickets.list",
            "support:read",
            Function(AUTH, "/account/support/list"),
        )
        .doc(SUPPORT, "List support tickets"),
        Op::new(
            "POST",
            "/v1/support/tickets",
            "support.tickets.create",
            "support:write",
            Function(AUTH, "/account/support/tickets"),
        )
        .write()
        .doc(SUPPORT, "Open a support ticket")
        .fields(&[
            ("*subject", "string"),
            ("*message", "string"),
            ("recipient", "string"),
            ("attachments", "array"),
        ]),
        Op::new(
            "GET",
            "/v1/support/tickets/{ticketId}",
            "support.tickets.read",
            "support:read",
            Function(AUTH, "/account/support/view"),
        )
        .doc(SUPPORT, "Read a support ticket and its replies"),
        Op::new(
            "POST",
            "/v1/support/tickets/{ticketId}/replies",
            "support.tickets.reply",
            "support:write",
            Function(AUTH, "/account/support/reply"),
        )
        .write()
        .doc(SUPPORT, "Reply to a support ticket")
        .fields(&[("*message", "string"), ("attachments", "array")]),
        Op::new(
            "POST",
            "/v1/support/tickets/{ticketId}/close",
            "support.tickets.close",
            "support:write",
            Function(AUTH, "/account/support/close"),
        )
        .write()
        .doc(SUPPORT, "Close a support ticket"),
        Op::new(
            "POST",
            "/v1/support/tickets/{ticketId}/rating",
            "support.tickets.rate",
            "support:write",
            Function(AUTH, "/account/support/rate"),
        )
        .write()
        .doc(SUPPORT, "Rate a closed support ticket")
        .fields(&[("*rating", "integer"), ("comment", "string")]),
        Op::new(
            "GET",
            "/v1/support/attachments/{attachmentId}",
            "support.attachments.read",
            "support:read",
            Function(AUTH, "/account/support/attachment"),
        )
        .doc(SUPPORT, "Download a support attachment"),
        // Billing
        Op::new(
            "GET",
            "/v1/billing/documents",
            "billing.documents.list",
            "billing:read",
            Function(AUTH2, "/account/billing-documents"),
        )
        .doc(BILLING, "List invoices and receipts"),
        Op::new(
            "GET",
            "/v1/billing/documents/{documentId}/pdf",
            "billing.documents.pdf",
            "billing:read",
            Function(AUTH2, "/account/billing-documents/download"),
        )
        .special(Special::File)
        .doc(BILLING, "Download an invoice or receipt as PDF"),
        Op::new(
            "GET",
            "/v1/billing/credit-history",
            "billing.credit_history",
            "billing:read",
            Function(AUTH2, "/account/credit/history"),
        )
        .doc(BILLING, "Account credit history")
        .fields(&[("type", "string"), ("page", "integer"), ("limit", "integer")]),
        Op::new(
            "GET",
            "/v1/billing/refunds",
            "billing.refunds.list",
            "billing:read",
            Function(AUTH2, "/account/refunds"),
        )
        .doc(BILLING, "List refund requests"),
        Op::new(
            "POST",
            "/v1/billing/refunds",
            "billing.refunds.create",
            "billing:write",
            Function(AUTH2, "/account/refunds/create"),
        )
        .write()
        .doc(BILLING, "Request a refund of a billing document")
        .fields(&[("*documentId", "string"), ("reason", "string")]),
        Op::new(
            "GET",
            "/v1/billing/renewals",
            "billing.renewals.list",
            "billing:read",
            Function("dashboard-renewals", "/summary"),
        )
        .doc(BILLING, "Upcoming renewals of every service"),
        Op::new(
            "PUT",
            "/v1/billing/renewals/auto-renew",
            "billing.renewals.auto_renew",
            "billing:write",
            Function("dashboard-renewals", "/set"),
        )
        .write()
        .doc(BILLING, "Turn automatic renewal of a service on or off")
        .fields(&[("*source", "string"), ("*serviceId", "string"), ("*enabled", "boolean")]),
        Op::new(
            "POST",
            "/v1/billing/recharges",
            "billing.recharges.create",
            "billing:write",
            Function("dashboard-camerpay", "/initiate"),
        )
        .write()
        .keyed("requestKey")
        .special(Special::Recharge)
        .doc(BILLING, "Start a credit recharge with CamerPay or NotchPay")
        .fields(&[
            ("*amountUsd", "number"),
            ("*gateway", "string"),
            ("continueUrl", "string"),
            ("paymentCountry", "string"),
            ("paymentCurrency", "string"),
            ("retryOf", "array"),
        ]),
        Op::new(
            "GET",
            "/v1/billing/recharges",
            "billing.recharges.list",
            "billing:read",
            Function("dashboard-camerpay", "/list"),
        )
        .doc(BILLING, "List credit recharges, with the failed ones that can be retried"),
        Op::new(
            "POST",
            "/v1/billing/recharges/abandon",
            "billing.recharges.abandon",
            "billing:write",
            Function("dashboard-camerpay", "/abandon"),
        )
        .write()
        .doc(
            BILLING,
            "Mark failed recharges as abandoned, so they are no longer offered for retry",
        )
        .fields(&[("*topupIds", "array")]),
        Op::new(
            "GET",
            "/v1/billing/orders",
            "billing.orders.list",
            "billing:read",
            Function("dashboard-orders", "/list"),
        )
        .doc(BILLING, "List orders: pending orders with their payment link, and past purchases"),
        Op::new(
            "POST",
            "/v1/billing/orders/pay",
            "billing.orders.pay",
            "orders:write",
            Function("dashboard-orders", "/pay-with-credit"),
        )
        .write()
        .doc(BILLING, "Pay a pending order from account credit")
        .fields(&[("*token", "string")]),
        Op::new(
            "GET",
            "/v1/billing/recharges/{invoiceId}",
            "billing.recharges.status",
            "billing:read",
            Function("dashboard-camerpay", "/status"),
        )
        .special(Special::RechargeStatus)
        .doc(BILLING, "Status of a credit recharge"),
        Op::new(
            "GET",
            "/v1/billing/charge-requests/{requestId}",
            "billing.charge_requests.read",
            "billing:read",
            Function(AUTH2, "/account/charge-requests/view"),
        )
        .doc(BILLING, "Read a merchant charge request made to the account"),
        Op::new(
            "POST",
            "/v1/billing/charge-requests/{requestId}/cancel",
            "billing.charge_requests.cancel",
            "billing:write",
            Function(AUTH2, "/account/charge-requests/cancel"),
        )
        .write()
        .doc(BILLING, "Refuse a merchant charge request"),
        Op::new(
            "POST",
            "/v1/billing/promo-quote",
            "billing.promo_quote",
            "billing:read",
            Function(AUTH, "/account/promo/quote"),
        )
        .doc(BILLING, "Check a promo code against an amount")
        .fields(&[("*code", "string"), ("*product", "string"), ("amountMicros", "integer")]),
        // Domains
        Op::new(
            "GET",
            "/v1/domains/overview",
            "domains.overview",
            "domains:read",
            product("domain", "api", "GET", "/dash"),
        )
        .doc(DOMAINS, "Domain account overview"),
        Op::new(
            "POST",
            "/v1/domains/search",
            "domains.search",
            "domains:read",
            product("domain", "search", "POST", "/"),
        )
        .doc(DOMAINS, "Check the availability of domain names")
        .fields(&[("domainName", "string"), ("domains", "array")]),
        Op::new(
            "GET",
            "/v1/domains/prices",
            "domains.prices",
            "domains:read",
            product("domain", "search", "GET", "/prices"),
        )
        .doc(DOMAINS, "Registration, transfer and renewal prices"),
        Op::new(
            "POST",
            "/v1/domains/pricing",
            "domains.pricing",
            "domains:read",
            product("domain", "pricing", "POST", "/"),
        )
        .doc(DOMAINS, "Price of one domain name"),
        Op::new(
            "POST",
            "/v1/domains/registrations",
            "domains.registrations.create",
            "orders:write",
            product("domain", "order", "POST", "/registration"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(DOMAINS, "Register a domain, paid from account credit"),
        Op::new(
            "POST",
            "/v1/domains/transfers",
            "domains.transfers.create",
            "orders:write",
            product("domain", "order", "POST", "/transfer"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(DOMAINS, "Transfer a domain in, paid from account credit"),
        Op::new(
            "POST",
            "/v1/domains/renewals",
            "domains.renewals.create",
            "orders:write",
            product("domain", "order", "POST", "/renewal"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(DOMAINS, "Renew a domain, paid from account credit"),
        Op::new(
            "GET",
            "/v1/domains/included",
            "domains.included.list",
            "domains:read",
            product("domain", "order", "GET", "/included-domains"),
        )
        .doc(DOMAINS, "Free domains included with hosting plans"),
        Op::new(
            "POST",
            "/v1/domains/included/claim",
            "domains.included.claim",
            "orders:write",
            product("domain", "order", "POST", "/included-domains/claim"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(DOMAINS, "Claim an included domain"),
        Op::new(
            "GET",
            "/v1/domains/contacts",
            "domains.contacts.list",
            "domains:read",
            product("domain", "api", "GET", "/contacts"),
        )
        .doc(DOMAINS, "List registrant contacts"),
        Op::new(
            "POST",
            "/v1/domains/contacts",
            "domains.contacts.create",
            "domains:write",
            product("domain", "api", "POST", "/contacts"),
        )
        .write()
        .doc(DOMAINS, "Create a registrant contact"),
        Op::new(
            "PUT",
            "/v1/domains/contacts/{contactId}",
            "domains.contacts.update",
            "domains:write",
            product("domain", "api", "PUT", "/contacts/{contactId}"),
        )
        .write()
        .doc(DOMAINS, "Update a registrant contact"),
        Op::new(
            "DELETE",
            "/v1/domains/contacts/{contactId}",
            "domains.contacts.delete",
            "domains:write",
            product("domain", "api", "DELETE", "/contacts/{contactId}"),
        )
        .write()
        .doc(DOMAINS, "Delete a registrant contact"),
        Op::new(
            "POST",
            "/v1/domains/contacts/{contactId}/verification",
            "domains.contacts.verification",
            "domains:write",
            product("domain", "customer", "POST", "/contacts/{contactId}/verification"),
        )
        .write()
        .doc(DOMAINS, "Send the contact verification email again"),
        Op::new(
            "GET",
            "/v1/domains/orders",
            "domains.orders.list",
            "domains:read",
            product("domain", "api", "GET", "/orders"),
        )
        .doc(DOMAINS, "List domain orders"),
        Op::new(
            "GET",
            "/v1/domains/orders/{orderId}",
            "domains.orders.read",
            "domains:read",
            product("domain", "api", "GET", "/orders/{orderId}"),
        )
        .doc(DOMAINS, "Read a domain order"),
        Op::new(
            "GET",
            "/v1/domains/orders/{orderId}/payment",
            "domains.orders.payment",
            "domains:read",
            product("domain", "api", "GET", "/payments/{orderId}/status"),
        )
        .doc(DOMAINS, "Payment status of a domain order"),
        Op::new(
            "GET",
            "/v1/domains/invoices",
            "domains.invoices",
            "domains:read",
            product("domain", "api", "GET", "/invoices"),
        )
        .doc(DOMAINS, "Domain invoices"),
        Op::new(
            "GET",
            "/v1/domains/notifications",
            "domains.notifications.list",
            "domains:read",
            product("domain", "api", "GET", "/notifications"),
        )
        .doc(DOMAINS, "Domain notifications"),
        Op::new(
            "POST",
            "/v1/domains/notifications/{notificationId}/read",
            "domains.notifications.read",
            "domains:write",
            product("domain", "api", "PUT", "/notifications/{notificationId}/read"),
        )
        .write()
        .doc(DOMAINS, "Mark a domain notification as read"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/sync",
            "domains.sync",
            "domains:write",
            product("domain", "customer", "POST", "/domains/{domainId}/sync"),
        )
        .write()
        .doc(DOMAINS, "Refresh a domain from the registry"),
        Op::new(
            "PUT",
            "/v1/domains/{domainId}/lock",
            "domains.lock",
            "domains:transfer:write",
            product("domain", "customer", "PUT", "/domains/{domainId}/lock"),
        )
        .write()
        .doc(DOMAINS, "Lock or unlock a domain for transfers")
        .fields(&[("*locked", "boolean")]),
        Op::new(
            "PUT",
            "/v1/domains/{domainId}/privacy",
            "domains.privacy",
            "domains:write",
            product("domain", "customer", "PUT", "/domains/{domainId}/privacy"),
        )
        .write()
        .doc(DOMAINS, "Turn WHOIS privacy on or off")
        .fields(&[("*enabled", "boolean")]),
        Op::new(
            "PUT",
            "/v1/domains/{domainId}/contacts",
            "domains.contacts.assign",
            "domains:write",
            product("domain", "customer", "PUT", "/domains/{domainId}/contacts"),
        )
        .write()
        .doc(DOMAINS, "Assign the contacts of a domain"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/transfer-code",
            "domains.transfer_code",
            "domains:transfer:write",
            product("domain", "customer", "POST", "/domains/{domainId}/transfer-code"),
        )
        .write()
        .doc(DOMAINS, "Get the transfer authorization code"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/transfer/query",
            "domains.transfer.query",
            "domains:write",
            product("domain", "customer", "POST", "/domains/{domainId}/transfer/query"),
        )
        .write()
        .doc(DOMAINS, "Refresh the status of an outgoing transfer"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/transfer/approve",
            "domains.transfer.approve",
            "domains:transfer:write",
            product("domain", "customer", "POST", "/domains/{domainId}/transfer/approve"),
        )
        .write()
        .doc(DOMAINS, "Approve an outgoing transfer"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/transfer/reject",
            "domains.transfer.reject",
            "domains:transfer:write",
            product("domain", "customer", "POST", "/domains/{domainId}/transfer/reject"),
        )
        .write()
        .doc(DOMAINS, "Reject an outgoing transfer"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/transfer/cancel",
            "domains.transfer.cancel",
            "domains:transfer:write",
            product("domain", "customer", "POST", "/domains/{domainId}/transfer/cancel"),
        )
        .write()
        .doc(DOMAINS, "Cancel an incoming transfer"),
        Op::new(
            "GET",
            "/v1/domains/{domainId}/forwarding",
            "domains.forwarding.read",
            "domains:read",
            product("domain", "customer", "GET", "/domains/{domainId}/forwarding"),
        )
        .doc(DOMAINS, "Read URL forwarding"),
        Op::new(
            "PUT",
            "/v1/domains/{domainId}/forwarding",
            "domains.forwarding.set",
            "domains:write",
            product("domain", "customer", "PUT", "/domains/{domainId}/forwarding"),
        )
        .write()
        .doc(DOMAINS, "Set URL forwarding"),
        Op::new(
            "DELETE",
            "/v1/domains/{domainId}/forwarding",
            "domains.forwarding.delete",
            "domains:write",
            product("domain", "customer", "DELETE", "/domains/{domainId}/forwarding"),
        )
        .write()
        .doc(DOMAINS, "Remove URL forwarding"),
        Op::new(
            "GET",
            "/v1/domains/{domainId}/glue-hosts",
            "domains.glue_hosts.list",
            "domains:read",
            product("domain", "customer", "GET", "/domains/{domainId}/glue-hosts"),
        )
        .doc(DOMAINS, "List glue records (child name servers)"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/glue-hosts",
            "domains.glue_hosts.create",
            "domains:dns:write",
            product("domain", "customer", "POST", "/domains/{domainId}/glue-hosts"),
        )
        .write()
        .doc(DOMAINS, "Create a glue record"),
        Op::new(
            "PUT",
            "/v1/domains/{domainId}/glue-hosts/{host}",
            "domains.glue_hosts.update",
            "domains:dns:write",
            product("domain", "customer", "PUT", "/domains/{domainId}/glue-hosts/{host}"),
        )
        .write()
        .doc(DOMAINS, "Update a glue record"),
        Op::new(
            "DELETE",
            "/v1/domains/{domainId}/glue-hosts/{host}",
            "domains.glue_hosts.delete",
            "domains:dns:write",
            product("domain", "customer", "DELETE", "/domains/{domainId}/glue-hosts/{host}"),
        )
        .write()
        .doc(DOMAINS, "Delete a glue record"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/dns/sync",
            "domains.dns.sync",
            "domains:dns:write",
            product("domain", "dns", "POST", "/domains/{domainId}/dns/sync"),
        )
        .write()
        .doc(DOMAINS, "Publish the DNS zone again"),
        Op::new(
            "POST",
            "/v1/domains/{domainId}/dns/{recordId}/retry",
            "domains.dns.retry",
            "domains:dns:write",
            product("domain", "dns", "POST", "/domains/{domainId}/dns/{recordId}/retry"),
        )
        .write()
        .doc(DOMAINS, "Retry a DNS record that failed to publish"),
        // Domains registered before the current registrar platform
        Op::new(
            "GET",
            "/v1/domains/legacy",
            "domains.legacy.list",
            "domains:read",
            Query(LEGACY, "/list"),
        )
        .doc(LEGACY_DOMAINS, "List legacy domains"),
        Op::new(
            "GET",
            "/v1/domains/legacy/{domainId}",
            "domains.legacy.read",
            "domains:read",
            Query(LEGACY, "/details"),
        )
        .doc(LEGACY_DOMAINS, "Read a legacy domain"),
        Op::new(
            "GET",
            "/v1/domains/legacy/{domainId}/dns",
            "domains.legacy.dns.list",
            "domains:read",
            Query(LEGACY, "/dns/list"),
        )
        .doc(LEGACY_DOMAINS, "List DNS records")
        .fields(&[("take", "integer"), ("skip", "integer")]),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/dns",
            "domains.legacy.dns.save",
            "domains:dns:write",
            Query(LEGACY, "/dns/save"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Create or update DNS records")
        .fields(&[("*items", "array"), ("force", "boolean")]),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/dns/delete",
            "domains.legacy.dns.delete",
            "domains:dns:write",
            Query(LEGACY, "/dns/delete"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Delete DNS records")
        .fields(&[("*items", "array")]),
        Op::new(
            "PUT",
            "/v1/domains/legacy/{domainId}/nameservers",
            "domains.legacy.nameservers",
            "domains:write",
            Query(LEGACY, "/nameservers"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Set name servers"),
        Op::new(
            "PUT",
            "/v1/domains/legacy/{domainId}/privacy",
            "domains.legacy.privacy",
            "domains:write",
            Query(LEGACY, "/privacy"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Set WHOIS privacy"),
        Op::new(
            "PUT",
            "/v1/domains/legacy/{domainId}/email-protection",
            "domains.legacy.email_protection",
            "domains:write",
            Query(LEGACY, "/email-protection"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Set the protected contact form")
        .fields(&[("*contactForm", "boolean")]),
        Op::new(
            "PUT",
            "/v1/domains/legacy/{domainId}/auto-renew",
            "domains.legacy.auto_renew",
            "domains:write",
            Query(LEGACY, "/auto-renew"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Set automatic renewal"),
        Op::new(
            "GET",
            "/v1/domains/legacy/{domainId}/transfer",
            "domains.legacy.transfer.status",
            "domains:read",
            Query(LEGACY, "/transfer/status"),
        )
        .doc(LEGACY_DOMAINS, "Transfer status"),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/transfer/auth-code",
            "domains.legacy.transfer.auth_code",
            "domains:transfer:write",
            Query(LEGACY, "/transfer/auth-code"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Get the transfer authorization code"),
        Op::new(
            "PUT",
            "/v1/domains/legacy/{domainId}/transfer/lock",
            "domains.legacy.transfer.lock",
            "domains:transfer:write",
            Query(LEGACY, "/transfer/lock"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Lock or unlock transfers"),
        Op::new(
            "GET",
            "/v1/domains/legacy/{domainId}/personal-nameservers",
            "domains.legacy.personal_nameservers.list",
            "domains:read",
            Query(LEGACY, "/personal-nameservers/list"),
        )
        .doc(LEGACY_DOMAINS, "List personal name servers"),
        Op::new(
            "PUT",
            "/v1/domains/legacy/{domainId}/personal-nameservers",
            "domains.legacy.personal_nameservers.update",
            "domains:dns:write",
            Query(LEGACY, "/personal-nameservers/update"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Create or update a personal name server"),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/personal-nameservers/delete",
            "domains.legacy.personal_nameservers.delete",
            "domains:dns:write",
            Query(LEGACY, "/personal-nameservers/delete"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Delete a personal name server"),
        Op::new(
            "GET",
            "/v1/domains/legacy/{domainId}/contacts/{contactId}",
            "domains.legacy.contacts.read",
            "domains:read",
            Query(LEGACY, "/contact/read"),
        )
        .doc(LEGACY_DOMAINS, "Read a domain contact"),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/contacts",
            "domains.legacy.contacts.save",
            "domains:write",
            Query(LEGACY, "/contact/save-and-assign"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Save a contact and assign it to the domain")
        .fields(&[("*role", "string"), ("*contact", "object")]),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/renew",
            "domains.legacy.renew",
            "orders:write",
            Query(LEGACY, "/renew"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(LEGACY_DOMAINS, "Renew, paid from account credit")
        .fields(&[("*years", "integer"), ("*confirmationPhrase", "string")]),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/restore",
            "domains.legacy.restore",
            "orders:write",
            Query(LEGACY, "/restore"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(LEGACY_DOMAINS, "Restore an expired domain, paid from account credit"),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/cancel-renewal",
            "domains.legacy.cancel_renewal",
            "domains:write",
            Query(LEGACY, "/cancel-renewal"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Let the domain expire at the end of its term"),
        Op::new(
            "POST",
            "/v1/domains/legacy/{domainId}/keep",
            "domains.legacy.keep",
            "domains:write",
            Query(LEGACY, "/keep-domain"),
        )
        .write()
        .doc(LEGACY_DOMAINS, "Keep a domain whose renewal was cancelled"),
        // Email Hosting
        Op::new("GET", "/v1/email/dashboard", "email.dashboard", "email:read", Email("dashboard"))
            .doc(EMAIL, "Email Hosting services, mailboxes and notifications"),
        Op::new(
            "GET",
            "/v1/email/catalog",
            "email.catalog",
            "email:read",
            product("emails", "catalog", "POST", "/"),
        )
        .doc(EMAIL, "Email Hosting plans"),
        Op::new(
            "GET",
            "/v1/email/transactions",
            "email.transactions",
            "email:read",
            Email("wallet_transactions"),
        )
        .doc(EMAIL, "Email Hosting payments"),
        Op::new(
            "POST",
            "/v1/email/services",
            "email.services.purchase",
            "orders:write",
            Email("purchase_service"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(EMAIL, "Buy an Email Hosting plan, paid from account credit"),
        Op::new(
            "POST",
            "/v1/email/services/{serviceId}/renew",
            "email.services.renew",
            "orders:write",
            Email("renew_service"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(EMAIL, "Renew an Email Hosting service, paid from account credit"),
        Op::new(
            "PUT",
            "/v1/email/services/{serviceId}/auto-renew",
            "email.services.auto_renew",
            "email:write",
            Email("set_service_auto_renew"),
        )
        .write()
        .doc(EMAIL, "Set automatic renewal")
        .fields(&[("*enabled", "boolean")]),
        Op::new(
            "POST",
            "/v1/email/services/{serviceId}/cancellation",
            "email.services.cancel",
            "email:write",
            Email("request_service_cancellation"),
        )
        .write()
        .doc(EMAIL, "Cancel at the end of the term"),
        Op::new(
            "DELETE",
            "/v1/email/services/{serviceId}/cancellation",
            "email.services.keep",
            "email:write",
            Email("revoke_service_cancellation"),
        )
        .write()
        .doc(EMAIL, "Withdraw a cancellation"),
        Op::new(
            "GET",
            "/v1/email/services/{serviceId}/dns",
            "email.services.dns",
            "email:read",
            Email("service_dns"),
        )
        .doc(EMAIL, "DNS records to publish"),
        Op::new(
            "POST",
            "/v1/email/services/{serviceId}/dns/verify",
            "email.services.dns.verify",
            "email:write",
            Email("verify_dns"),
        )
        .write()
        .doc(EMAIL, "Verify the DNS records"),
        Op::new(
            "POST",
            "/v1/email/services/{serviceId}/dns/help",
            "email.services.dns.help",
            "email:write",
            Email("send_dns_help"),
        )
        .write()
        .doc(EMAIL, "Email the DNS instructions"),
        Op::new(
            "POST",
            "/v1/email/services/{serviceId}/mailboxes",
            "email.mailboxes.create",
            "email:write",
            Email("create_mailbox"),
        )
        .write()
        .doc(EMAIL, "Create a mailbox")
        .fields(&[("*localPart", "string"), ("*password", "string"), ("displayName", "string")]),
        Op::new(
            "DELETE",
            "/v1/email/mailboxes/{mailboxId}",
            "email.mailboxes.delete",
            "email:write",
            Email("delete_mailbox"),
        )
        .write()
        .doc(EMAIL, "Delete a mailbox"),
        Op::new(
            "POST",
            "/v1/email/mailboxes/{mailboxId}/password",
            "email.mailboxes.password",
            "email:credentials:write",
            Email("change_mailbox_password"),
        )
        .write()
        .doc(EMAIL, "Change a mailbox password")
        .fields(&[("*password", "string")]),
        Op::new(
            "POST",
            "/v1/email/mailboxes/{mailboxId}/storage/quote",
            "email.mailboxes.storage.quote",
            "email:read",
            Email("quote_mailbox_storage"),
        )
        .doc(EMAIL, "Price of more mailbox storage"),
        Op::new(
            "POST",
            "/v1/email/mailboxes/{mailboxId}/storage",
            "email.mailboxes.storage.add",
            "orders:write",
            Email("add_mailbox_storage"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(EMAIL, "Add mailbox storage, paid from account credit"),
        Op::new(
            "GET",
            "/v1/email/mailboxes/{mailboxId}/forwarders",
            "email.forwarders.list",
            "email:read",
            Email("list_forwarders"),
        )
        .doc(EMAIL, "List forwarders of a mailbox"),
        Op::new(
            "POST",
            "/v1/email/mailboxes/{mailboxId}/forwarders",
            "email.forwarders.add",
            "email:write",
            Email("add_forwarder"),
        )
        .write()
        .doc(EMAIL, "Add a forwarder")
        .fields(&[("*destination", "string"), ("keepCopy", "boolean")]),
        Op::new(
            "DELETE",
            "/v1/email/mailboxes/{mailboxId}/forwarders",
            "email.forwarders.remove",
            "email:write",
            Email("remove_forwarder"),
        )
        .write()
        .doc(EMAIL, "Remove a forwarder")
        .fields(&[("*destination", "string")]),
        Op::new(
            "GET",
            "/v1/email/services/{serviceId}/aliases",
            "email.aliases.list",
            "email:read",
            Email("list_aliases"),
        )
        .doc(EMAIL, "List aliases"),
        Op::new(
            "POST",
            "/v1/email/services/{serviceId}/aliases",
            "email.aliases.create",
            "email:write",
            Email("create_alias"),
        )
        .write()
        .doc(EMAIL, "Create an alias")
        .fields(&[("*localPart", "string"), ("*destinations", "array")]),
        Op::new(
            "DELETE",
            "/v1/email/services/{serviceId}/aliases",
            "email.aliases.delete",
            "email:write",
            Email("delete_alias"),
        )
        .write()
        .doc(EMAIL, "Delete an alias")
        .fields(&[("*email", "string")]),
        Op::new(
            "POST",
            "/v1/email/notifications/{id}/read",
            "email.notifications.read",
            "email:write",
            Email("mark_notification_read"),
        )
        .write()
        .doc(EMAIL, "Mark an Email Hosting notification as read"),
        Op::new(
            "POST",
            "/v1/email/storage/quote",
            "email.storage.quote",
            "email:read",
            product("emails", "storage", "POST", "/quote"),
        )
        .doc(EMAIL, "Price of more service storage"),
        Op::new(
            "POST",
            "/v1/email/storage",
            "email.storage.add",
            "orders:write",
            product("emails", "storage", "POST", "/add"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(EMAIL, "Add service storage, paid from account credit"),
        // Shared Hosting
        Op::new(
            "GET",
            "/v1/hosting/catalog",
            "hosting.catalog",
            "hosting:read",
            product("hosting", "api", "POST", "/catalog"),
        )
        .doc(HOSTING, "Shared Hosting plans"),
        Op::new(
            "POST",
            "/v1/hosting/domain-check",
            "hosting.domain_check",
            "hosting:read",
            product("hosting", "api", "POST", "/domain/check"),
        )
        .doc(HOSTING, "Check a domain for a new hosting account"),
        Op::new(
            "GET",
            "/v1/hosting/bootstrap",
            "hosting.bootstrap",
            "hosting:read",
            product("hosting", "management", "POST", "/bootstrap"),
        )
        .doc(HOSTING, "Plans, prices and options for ordering"),
        Op::new(
            "POST",
            "/v1/hosting/quote",
            "hosting.quote",
            "hosting:read",
            product("hosting", "management", "POST", "/quote"),
        )
        .doc(HOSTING, "Price of a hosting order"),
        Op::new(
            "POST",
            "/v1/hosting/dns",
            "hosting.dns",
            "hosting:read",
            product("hosting", "management", "POST", "/dns"),
        )
        .doc(HOSTING, "DNS records to point a domain at a hosting account"),
        Op::new(
            "POST",
            "/v1/hosting/services",
            "hosting.services.purchase",
            "orders:write",
            product("hosting", "management", "POST", "/purchase"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(HOSTING, "Buy a hosting plan, paid from account credit")
        .fields(&[
            ("*planCode", "string"),
            ("*primaryDomain", "string"),
            ("billingMonths", "integer"),
            ("supportLevel", "string"),
            ("promoCode", "string"),
        ]),
        Op::new(
            "GET",
            "/v1/hosting/services/{serviceId}/invoices",
            "hosting.services.invoices",
            "hosting:read",
            product("hosting", "api", "POST", "/service/invoices"),
        )
        .doc(HOSTING, "Invoices of a hosting service"),
        Op::new(
            "GET",
            "/v1/hosting/services/{serviceId}/credentials",
            "hosting.services.credentials",
            "hosting:read",
            product("hosting", "api", "POST", "/service/credentials"),
        )
        .doc(HOSTING, "Panel user name of a hosting service"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/credentials/reveal",
            "hosting.services.credentials.reveal",
            "hosting:credentials:write",
            product("hosting", "api", "POST", "/service/credentials"),
        )
        .write()
        .doc(HOSTING, "Reveal the panel password"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/credentials/reset",
            "hosting.services.credentials.reset",
            "hosting:credentials:write",
            product("hosting", "api", "POST", "/service/credentials/reset"),
        )
        .write()
        .doc(HOSTING, "Reset the panel password"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/renew",
            "hosting.services.renew",
            "orders:write",
            product("hosting", "management", "POST", "/renew"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(HOSTING, "Renew, paid from account credit")
        .fields(&[("*billingMonths", "integer")]),
        Op::new(
            "PUT",
            "/v1/hosting/services/{serviceId}/auto-renew",
            "hosting.services.auto_renew",
            "hosting:write",
            product("hosting", "management", "POST", "/auto-renew"),
        )
        .write()
        .doc(HOSTING, "Set automatic renewal")
        .fields(&[("*enabled", "boolean")]),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/storage/quote",
            "hosting.services.storage.quote",
            "hosting:read",
            product("hosting", "management", "POST", "/storage/quote"),
        )
        .doc(HOSTING, "Price of more storage"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/storage",
            "hosting.services.storage.add",
            "orders:write",
            product("hosting", "management", "POST", "/storage"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(HOSTING, "Add storage, paid from account credit"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/upgrade/quote",
            "hosting.services.upgrade.quote",
            "hosting:read",
            product("hosting", "management", "POST", "/upgrade/quote"),
        )
        .doc(HOSTING, "Price of a plan upgrade"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/upgrade",
            "hosting.services.upgrade",
            "orders:write",
            product("hosting", "management", "POST", "/upgrade"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(HOSTING, "Upgrade the plan, paid from account credit"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/downgrade/quote",
            "hosting.services.downgrade.quote",
            "hosting:read",
            product("hosting", "management", "POST", "/downgrade/quote"),
        )
        .doc(HOSTING, "Effect of a plan downgrade"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/downgrade",
            "hosting.services.downgrade",
            "orders:write",
            product("hosting", "management", "POST", "/downgrade"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(HOSTING, "Downgrade the plan"),
        Op::new(
            "GET",
            "/v1/hosting/cancellation",
            "hosting.cancellation.bootstrap",
            "hosting:read",
            product("hosting", "cancellation", "POST", "/bootstrap"),
        )
        .doc(HOSTING, "Cancellation options"),
        Op::new(
            "POST",
            "/v1/hosting/services/{serviceId}/cancellation",
            "hosting.services.cancel",
            "hosting:write",
            product("hosting", "cancellation", "POST", "/request"),
        )
        .write()
        .doc(HOSTING, "Cancel a hosting service")
        .fields(&[("reason", "string")]),
        Op::new(
            "DELETE",
            "/v1/hosting/services/{serviceId}/cancellation",
            "hosting.services.keep",
            "hosting:write",
            product("hosting", "cancellation", "POST", "/revoke"),
        )
        .write()
        .doc(HOSTING, "Withdraw a cancellation"),
        Op::new(
            "GET",
            "/v1/hosting/reseller/bootstrap",
            "hosting.reseller.bootstrap",
            "hosting:read",
            product("hosting", "management", "POST", "/reseller/bootstrap"),
        )
        .doc(HOSTING, "Reseller Hosting plans and options"),
        Op::new(
            "POST",
            "/v1/hosting/reseller/quote",
            "hosting.reseller.quote",
            "hosting:read",
            product("hosting", "management", "POST", "/reseller/quote"),
        )
        .doc(HOSTING, "Price of a Reseller Hosting order"),
        Op::new(
            "POST",
            "/v1/hosting/reseller/services",
            "hosting.reseller.purchase",
            "orders:write",
            product("hosting", "management", "POST", "/reseller/purchase"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(HOSTING, "Buy a Reseller Hosting plan, paid from account credit")
        .fields(&[
            ("*planCode", "string"),
            ("primaryDomain", "string"),
            ("billingMonths", "integer"),
            ("promoCode", "string"),
        ]),
        Op::new(
            "POST",
            "/v1/hosting/reseller/services/{serviceId}/renew",
            "hosting.reseller.renew",
            "orders:write",
            product("hosting", "management", "POST", "/reseller/renew"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(HOSTING, "Renew Reseller Hosting, paid from account credit")
        .fields(&[("*billingMonths", "integer")]),
        // Partner program and VPS reseller pools
        Op::new(
            "GET",
            "/v1/partner/status",
            "partner.status",
            "reseller:read",
            Action(PARTNER, "account_partner_status"),
        )
        .doc(PARTNERS, "Partner status"),
        Op::new(
            "POST",
            "/v1/partner/activate",
            "partner.activate",
            "orders:write",
            Action(PARTNER, "account_partner_activate"),
        )
        .write()
        .doc(PARTNERS, "Activate the partner account once the agreement is signed"),
        Op::new(
            "GET",
            "/v1/partner/agreements",
            "partner.agreements.list",
            "reseller:read",
            Action(PARTNER, "account_agreements"),
        )
        .doc(PARTNERS, "Partner agreements"),
        Op::new(
            "GET",
            "/v1/partner/agreements/{id}",
            "partner.agreements.read",
            "reseller:read",
            Action(PARTNER, "account_agreement_view"),
        )
        .doc(PARTNERS, "Read a partner agreement"),
        Op::new(
            "GET",
            "/v1/reseller/catalog",
            "reseller.catalog",
            "reseller:read",
            Action(PARTNER, "account_reseller_catalog"),
        )
        .doc(PARTNERS, "Reseller plans with the partner discount"),
        Op::new(
            "POST",
            "/v1/reseller/quote",
            "reseller.quote",
            "reseller:read",
            Action(PARTNER, "account_reseller_quote"),
        )
        .doc(PARTNERS, "Price of a reseller order"),
        Op::new(
            "GET",
            "/v1/reseller/orders",
            "reseller.orders.list",
            "reseller:read",
            Action(PARTNER, "account_reseller_orders"),
        )
        .doc(PARTNERS, "Reseller orders"),
        Op::new(
            "POST",
            "/v1/reseller/orders",
            "reseller.orders.create",
            "orders:write",
            Action(PARTNER, "account_reseller_order"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(PARTNERS, "Order a reseller plan, paid from account credit"),
        Op::new(
            "POST",
            "/v1/reseller/orders/{orderId}/renew",
            "reseller.orders.renew",
            "orders:write",
            Action(PARTNER, "account_reseller_order_renew"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(PARTNERS, "Renew a reseller order, paid from account credit"),
        Op::new(
            "PUT",
            "/v1/reseller/orders/{orderId}/auto-renew",
            "reseller.orders.auto_renew",
            "reseller:write",
            Action(PARTNER, "account_reseller_order_auto_renew"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(PARTNERS, "Set automatic renewal of a reseller order")
        .fields(&[("*autoRenew", "boolean")]),
        Op::new(
            "POST",
            "/v1/reseller/orders/{orderId}/cancel",
            "reseller.orders.cancel",
            "reseller:write",
            Action(PARTNER, "account_reseller_order_cancel"),
        )
        .write()
        .doc(PARTNERS, "Cancel a reseller order at the end of its term"),
        Op::new(
            "GET",
            "/v1/reseller/pools",
            "reseller.pools.list",
            "reseller:read",
            Action(PARTNER, "account_reseller_pools"),
        )
        .doc(PARTNERS, "VPS pools and their instances"),
        Op::new(
            "POST",
            "/v1/reseller/pools/{poolId}/vps",
            "reseller.pools.vps.create",
            "reseller:write",
            Action(PARTNER, "account_reseller_pool_vps_create"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(PARTNERS, "Create a VPS in a pool")
        .fields(&[
            ("*hostname", "string"),
            ("*distro", "string"),
            ("*ramMb", "integer"),
            ("*vcpu", "integer"),
            ("*diskGb", "integer"),
            ("rootPassword", "string"),
            ("sshKey", "string"),
        ]),
        Op::new(
            "DELETE",
            "/v1/reseller/pools/{poolId}/vps/{instanceId}",
            "reseller.pools.vps.delete",
            "lxc:reinstall",
            Action(PARTNER, "account_reseller_pool_vps_delete"),
        )
        .write()
        .doc(PARTNERS, "Delete a pool VPS and its data"),
        Op::new(
            "POST",
            "/v1/reseller/vps/{instanceId}/actions",
            "reseller.vps.action",
            "lxc:power:write",
            Action(PARTNER, "account_reseller_pool_vps_action"),
        )
        .write()
        .doc(PARTNERS, "Start, stop or restart a pool VPS")
        .fields(&[("*vpsAction", "string")]),
        Op::new(
            "POST",
            "/v1/reseller/vps/{instanceId}/password",
            "reseller.vps.password",
            "lxc:credentials:write",
            Action(PARTNER, "account_reseller_pool_vps_password"),
        )
        .write()
        .doc(PARTNERS, "Set the root password of a pool VPS")
        .fields(&[("*password", "string")]),
        Op::new(
            "POST",
            "/v1/reseller/vps/{instanceId}/terminal",
            "reseller.vps.terminal",
            "lxc:terminal:access",
            Action(PARTNER, "account_reseller_pool_vps_terminal"),
        )
        .write()
        .doc(PARTNERS, "Open a web terminal on a pool VPS"),
        Op::new(
            "GET",
            "/v1/reseller/vps/{instanceId}/domains",
            "reseller.vps.domains.list",
            "reseller:read",
            Action(PARTNER, "account_reseller_pool_vps_domains"),
        )
        .doc(PARTNERS, "Domains routed to a pool VPS"),
        Op::new(
            "POST",
            "/v1/reseller/vps/{instanceId}/domains/check",
            "reseller.vps.domains.check",
            "reseller:write",
            Action(PARTNER, "account_reseller_pool_vps_domain_check"),
        )
        .write()
        .doc(PARTNERS, "Check that a domain points at the VPS")
        .fields(&[("*domain", "string")]),
        Op::new(
            "POST",
            "/v1/reseller/vps/{instanceId}/domains",
            "reseller.vps.domains.add",
            "reseller:write",
            Action(PARTNER, "account_reseller_pool_vps_domain_add"),
        )
        .write()
        .doc(PARTNERS, "Route a domain to the VPS")
        .fields(&[("*domain", "string"), ("targetPort", "integer"), ("free", "boolean")]),
        Op::new(
            "PUT",
            "/v1/reseller/vps/{instanceId}/domains/{domainId}",
            "reseller.vps.domains.update",
            "reseller:write",
            Action(PARTNER, "account_reseller_pool_vps_domain_update"),
        )
        .write()
        .doc(PARTNERS, "Change the target port of a routed domain")
        .fields(&[("*targetPort", "integer")]),
        Op::new(
            "DELETE",
            "/v1/reseller/vps/{instanceId}/domains/{domainId}",
            "reseller.vps.domains.delete",
            "reseller:write",
            Action(PARTNER, "account_reseller_pool_vps_domain_delete"),
        )
        .write()
        .doc(PARTNERS, "Stop routing a domain to the VPS"),
        // Affiliate program
        Op::new(
            "GET",
            "/v1/affiliate",
            "affiliate.read",
            "affiliate:read",
            Function(AUTH2, "/account/affiliate"),
        )
        .doc(AFFILIATES, "Affiliate account and earnings"),
        Op::new(
            "GET",
            "/v1/affiliate/program",
            "affiliate.program",
            "affiliate:read",
            Function(AUTH2, "/account/affiliate-program"),
        )
        .doc(AFFILIATES, "Affiliate program terms and status"),
        Op::new(
            "GET",
            "/v1/affiliate/payouts",
            "affiliate.payouts.list",
            "affiliate:read",
            Action(AFFILIATE, "account_payouts"),
        )
        .doc(AFFILIATES, "Payouts and payout methods"),
        Op::new(
            "POST",
            "/v1/affiliate/payouts",
            "affiliate.payouts.request",
            "affiliate:payouts:write",
            Action(AFFILIATE, "account_payout_request"),
        )
        .write()
        .doc(AFFILIATES, "Request a payout to a payout method set up in the dashboard")
        .fields(&[("*methodId", "string")]),
        Op::new(
            "GET",
            "/v1/lxc/instances/{serviceId}/domains",
            "lxc.domains.list",
            "lxc:read",
            Lxc("domains", "list"),
        )
        .doc(
            LXC,
            "Web domains routed to the VPS, the free subdomain limit and the IPv4 to point at",
        ),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/domains/check",
            "lxc.domains.check",
            "lxc:read",
            Lxc("domains", "check"),
        )
        .doc(LXC, "Check where a domain points compared with the VPS")
        .fields(&[("*domain", "string")]),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/domains",
            "lxc.domains.create",
            "domains:write",
            Lxc("domains", "create"),
        )
        .write()
        .doc(
            LXC,
            "Route a domain, or a free KmerHosting subdomain (free: true), to a port of the VPS with HTTPS",
        )
        .fields(&[("domain", "string"), ("free", "boolean"), ("targetPort", "integer")]),
        Op::new(
            "PATCH",
            "/v1/lxc/instances/{serviceId}/domains/{id}",
            "lxc.domains.update",
            "domains:write",
            Lxc("domains", "update"),
        )
        .write()
        .doc(LXC, "Change the internal port a domain route points to")
        .fields(&[("*targetPort", "integer")]),
        Op::new(
            "DELETE",
            "/v1/lxc/instances/{serviceId}/domains/{id}",
            "lxc.domains.delete",
            "domains:write",
            Lxc("domains", "delete"),
        )
        .write()
        .doc(LXC, "Remove a domain route"),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/upgrade/quote",
            "lxc.upgrade.quote",
            "lxc:read",
            Lxc("upgrade", "quote"),
        )
        .doc(LXC, "Price of an upgrade to a bigger plan")
        .fields(&[("*targetPlan", "string")]),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/upgrade",
            "lxc.upgrade.purchase",
            "orders:write",
            Lxc("upgrade", "purchase"),
        )
        .write()
        .doc(LXC, "Upgrade the VPS to a bigger plan, paid from the account credit")
        .fields(&[("*targetPlan", "string")]),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/storage/quote",
            "lxc.storage.quote",
            "lxc:read",
            Lxc("storage-addon", "quote"),
        )
        .doc(LXC, "Price of extra storage blocks")
        .fields(&[("blocks", "integer")]),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/storage",
            "lxc.storage.purchase",
            "orders:write",
            Lxc("storage-addon", "purchase"),
        )
        .write()
        .keyed("idempotencyKey")
        .doc(LXC, "Add storage blocks, paid from the account credit")
        .fields(&[("blocks", "integer")]),
        Op::new(
            "GET",
            "/v1/lxc/instances/{serviceId}/ssh-keys",
            "lxc.ssh_keys.list",
            "lxc:read",
            Lxc("ssh-keys", "list"),
        )
        .doc(LXC, "SSH keys allowed on the VPS"),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/ssh-keys",
            "lxc.ssh_keys.add",
            "lxc:credentials:write",
            Lxc("ssh-keys", "add"),
        )
        .write()
        .doc(LXC, "Allow an SSH public key on the VPS")
        .fields(&[("*publicKey", "string")]),
        Op::new(
            "POST",
            "/v1/lxc/instances/{serviceId}/ssh-keys/remove",
            "lxc.ssh_keys.remove",
            "lxc:credentials:write",
            Lxc("ssh-keys", "remove"),
        )
        .write()
        .doc(LXC, "Remove an SSH key by its fingerprint")
        .fields(&[("*fingerprint", "string")]),
    ]
});

/// Characters allowed in a path parameter: ids, host names and codes, never a slash or an escape.
static PARAM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._:@-]{1,253}$").expect("regex"));

/// The operation for `method` and `path`, with its path parameters. When two operations match, the
/// one with more literal segments wins (`/v1/domains/legacy/...` before `/v1/domains/{domainId}/...`).
pub fn find(method: &str, path: &str) -> Option<(&'static Op, Vec<(&'static str, String)>)> {
    let segments: Vec<&str> = path.split('/').collect();
    let matches = CATALOG.iter().filter(|op| op.method == method).filter_map(|op| {
        let pattern: Vec<&str> = op.path.split('/').collect();
        if pattern.len() != segments.len() {
            return None;
        }
        let mut params = Vec::new();
        for (p, s) in pattern.iter().zip(&segments) {
            if let Some(name) = p.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
                if !PARAM.is_match(s) {
                    return None;
                }
                params.push((name, s.to_string()));
            } else if p != s {
                return None;
            }
        }
        Some((op, params))
    });
    // Fewer parameters first, then the one whose first parameter comes later.
    matches.min_by_key(|(op, params)| {
        let first = op.path.split('/').position(|s| s.starts_with('{')).unwrap_or(usize::MAX);
        (params.len(), std::cmp::Reverse(first))
    })
}

/// A query parameter as a JSON value: `true`/`false` as booleans, short integers as numbers.
fn query_value(value: &str) -> Value {
    match value {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        v if v.len() <= 15 && !v.is_empty() && v.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) && v != "-" => {
            v.parse::<i64>().map(Value::from).unwrap_or_else(|_| Value::String(v.into()))
        }
        v => Value::String(v.into()),
    }
}

/// The query string of a GET as body members. A repeated name gives an array.
pub fn query_members(query: &str) -> Map<String, Value> {
    let mut members = Map::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let value = query_value(&value);
        match members.get_mut(key.as_ref()) {
            Some(Value::Array(items)) => items.push(value),
            Some(existing) => {
                let first = existing.take();
                *existing = Value::Array(vec![first, value]);
            }
            None => {
                members.insert(key.into_owned(), value);
            }
        }
    }
    members
}

/// A stable UUID for the function's own idempotency key: the same credential, operation and
/// `Idempotency-Key` always give the same value, so a retry cannot buy twice.
pub fn derived_key(credential_id: &str, operation: &str, key: &str) -> String {
    let hash = sha256(&format!("{credential_id}\n{operation}\n{key}"));
    let mut hex: Vec<char> = hash.chars().take(32).collect();
    hex[12] = '4';
    hex[16] = match hex[16] {
        '0' | '4' | '8' | 'c' => '8',
        '1' | '5' | '9' | 'd' => '9',
        '2' | '6' | 'a' | 'e' => 'a',
        _ => 'b',
    };
    let s: String = hex.into_iter().collect();
    format!("{}-{}-{}-{}-{}", &s[0..8], &s[8..12], &s[12..16], &s[16..20], &s[20..32])
}

const RECHARGE_GATEWAYS: [&str; 4] = ["camerpay", "paypal", "notchpay", "camerpay_momo"];

/// The call for an operation: `input` is the caller's body (or query), `params` the path parameters,
/// `key` the value for [`Op::inject`].
pub fn prepare(op: &Op, mut input: Map<String, Value>, params: &[(&'static str, String)], key: Option<String>) -> Result<Call> {
    match op.special {
        Special::Recharge => {
            let gateway = input
                .get("gateway")
                .and_then(Value::as_str)
                .map(|g| g.trim().to_lowercase())
                .unwrap_or_default();
            if !RECHARGE_GATEWAYS.contains(&gateway.as_str()) {
                return Err(ApiError::new(
                    400,
                    "invalid_gateway",
                    "Choose camerpay, paypal, notchpay or camerpay_momo. Card payments are not available.",
                )
                .into());
            }
            if gateway == "notchpay" {
                input.entry("paymentCountry").or_insert_with(|| json!("CM"));
                input.entry("paymentCurrency").or_insert_with(|| json!("XAF"));
            }
            input.insert("gateway".into(), json!(gateway));
        }
        Special::RechargeStatus => {
            let invoice = params
                .iter()
                .find(|(n, _)| *n == "invoiceId")
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if invoice.to_uppercase().starts_with("KH-CARD-") {
                return Err(ApiError::new(404, "recharge_not_found", "The recharge was not found.").into());
            }
        }
        _ => {}
    }
    if let (Some(field), Some(key)) = (op.inject, key) {
        input.insert(field.into(), json!(key));
    }
    let mut product_path = match op.target {
        Target::Product { path, .. } => path.to_string(),
        Target::Lxc(feature, _) => format!("/instances/{{serviceId}}/{feature}"),
        _ => String::new(),
    };
    for (name, value) in params {
        let placeholder = format!("{{{name}}}");
        if product_path.contains(&placeholder) {
            product_path = product_path.replace(&placeholder, &encode_uri_component(value));
        } else {
            input.insert((*name).to_string(), json!(value));
        }
    }
    let call = |function: &'static str, route: &str, routing: Routing, body: Value| {
        Call::Function(FunctionCall {
            function,
            route: route.to_string(),
            routing,
            body,
        })
    };
    Ok(match op.target {
        Target::Function(function, route) => call(function, route, Routing::Suffix, Value::Object(input)),
        Target::Query(function, route) => call(function, route, Routing::Query, Value::Object(input)),
        Target::Action(function, action) => {
            input.insert("action".into(), json!(action));
            call(function, "/", Routing::Suffix, Value::Object(input))
        }
        Target::Product {
            product, service, method, ..
        } => {
            let (payload, query) = if method == "GET" {
                (json!({}), Value::Object(input))
            } else {
                (Value::Object(input), json!({}))
            };
            call(
                "dashboard-product-gateway",
                "/",
                Routing::Suffix,
                json!({ "product": product, "service": service, "method": method, "path": product_path, "payload": payload, "query": query }),
            )
        }
        Target::Email(action) => {
            input.insert("action".into(), json!(action));
            call(
                "dashboard-product-gateway",
                "/",
                Routing::Suffix,
                json!({ "product": "emails", "service": "api", "method": "POST", "path": "/", "payload": Value::Object(input), "query": {} }),
            )
        }
        Target::Lxc(_, action) => {
            input.insert("action".into(), json!(action));
            Call::Product {
                product: Product::Lxc,
                path: product_path,
                body: Value::Object(input),
            }
        }
    })
}

/// The OpenAPI path items of the catalogue, merged into `paths`.
pub fn openapi_paths(paths: &mut Map<String, Value>) {
    for op in CATALOG.iter() {
        let mut parameters: Vec<Value> = op
            .params()
            .into_iter()
            .map(|name| json!({ "in": "path", "required": true, "schema": { "type": "string" }, "name": name }))
            .collect();
        let documented = |name: &str| name.trim_start_matches('*').to_string();
        let mut item = Map::new();
        item.insert("tags".into(), json!([op.tag]));
        item.insert("summary".into(), json!(op.summary));
        let mut description = format!("Requires the `{}` scope", op.scope);
        if crate::security::DANGEROUS_SCOPES.contains(&op.scope) {
            description.push_str(", which an API key may use only from its allowed IPv4 addresses");
        }
        if op.write {
            description.push_str(" and a unique `Idempotency-Key` header");
        }
        description.push('.');
        if op.inject.is_some() {
            description.push_str(" The amount is taken from the account credit; a retry with the same `Idempotency-Key` never pays twice.");
        }
        if op.special == Special::Recharge {
            description.push_str(" Returns `payUrl`, the CamerPay or NotchPay page where the customer confirms the payment.");
        }
        if op.method == "GET" {
            parameters.extend(
                op.fields
                    .iter()
                    .map(|(name, ty)| json!({ "in": "query", "required": false, "schema": { "type": ty }, "name": documented(name) })),
            );
        } else {
            let properties: Map<String, Value> = op
                .fields
                .iter()
                .map(|(name, ty)| (documented(name), json!({ "type": ty })))
                .collect();
            let required: Vec<String> = op
                .fields
                .iter()
                .filter(|(n, _)| n.starts_with('*'))
                .map(|(n, _)| documented(n))
                .collect();
            let mut schema = json!({ "type": "object", "properties": properties, "additionalProperties": true });
            if !required.is_empty() {
                schema["required"] = json!(required);
            }
            item.insert(
                "requestBody".into(),
                json!({ "required": !required.is_empty(), "content": { "application/json": { "schema": schema } } }),
            );
        }
        if op.write {
            parameters.push(json!({ "$ref": "#/components/parameters/IdempotencyKey" }));
        }
        item.insert("description".into(), json!(description));
        // Read by the SDK, the CLI and the MCP server to name and check the operation.
        item.insert("x-kmerhosting-operation".into(), json!(op.operation));
        item.insert("x-kmerhosting-scope".into(), json!(op.scope));
        if !parameters.is_empty() {
            item.insert("parameters".into(), Value::Array(parameters));
        }
        let ok = if op.special == Special::File {
            json!({ "description": "PDF document", "content": { "application/pdf": { "schema": { "type": "string", "format": "binary" } } } })
        } else {
            json!({ "description": "OK", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Envelope" } } } })
        };
        let mut responses = Map::new();
        responses.insert("200".into(), ok);
        for status in ["400", "401", "403", "404", "409"] {
            responses.insert(status.into(), json!({ "$ref": "#/components/responses/Error" }));
        }
        item.insert("responses".into(), Value::Object(responses));
        let entry = paths.entry(op.path.to_string()).or_insert_with(|| json!({}));
        entry
            .as_object_mut()
            .expect("path item")
            .insert(op.method.to_lowercase(), Value::Object(item));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_route_is_unique_and_every_scope_is_known() {
        let mut seen = std::collections::HashSet::new();
        for op in CATALOG.iter() {
            assert!(seen.insert((op.method, op.path)), "duplicate {} {}", op.method, op.path);
            assert!(crate::security::KNOWN_SCOPES.contains(&op.scope), "unknown scope {}", op.scope);
            assert!(!op.summary.is_empty() && !op.tag.is_empty(), "undocumented {}", op.path);
            if op.inject.is_some() {
                assert!(op.write, "{} injects a key but is not a write", op.path);
            }
            if op.scope == "orders:write" {
                assert!(op.write, "{} spends credit but is not a write", op.path);
            }
        }
    }

    #[test]
    fn finds_routes_with_parameters() {
        let (op, params) = find("GET", "/v1/support/tickets/abc-123").unwrap();
        assert_eq!(op.operation, "support.tickets.read");
        assert_eq!(params, vec![("ticketId", "abc-123".to_string())]);
        assert!(find("PATCH", "/v1/support/tickets/abc-123").is_none());
        assert!(find("GET", "/v1/support/tickets/a%2Fb").is_none());
        assert!(find("GET", "/v1/support/tickets/").is_none());
        let (op, _) = find("GET", "/v1/domains/legacy/forwarding").unwrap();
        assert_eq!(op.operation, "domains.legacy.read");
    }

    #[test]
    fn reads_query_strings_as_typed_members() {
        let members = query_members("limit=20&unreadOnly=true&q=abc&ids=1&ids=2&neg=-3");
        assert_eq!(
            Value::Object(members),
            json!({ "limit": 20, "unreadOnly": true, "q": "abc", "ids": [1, 2], "neg": -3 })
        );
    }

    #[test]
    fn derives_a_stable_uuid_from_the_idempotency_key() {
        let a = derived_key("key-1", "op", "abcdefgh");
        assert_eq!(a, derived_key("key-1", "op", "abcdefgh"));
        assert_ne!(a, derived_key("key-2", "op", "abcdefgh"));
        assert!(uuid::Uuid::parse_str(&a).is_ok());
        assert_eq!(&a[14..15], "4");
    }

    #[test]
    fn builds_product_calls_with_ids_in_the_product_path() {
        let (op, params) = find("PUT", "/v1/domains/contacts/11111111-1111-4111-8111-111111111111").unwrap();
        let call = function(prepare(op, Map::new(), &params, None).unwrap());
        assert_eq!(call.function, "dashboard-product-gateway");
        assert_eq!(call.body["path"], "/contacts/11111111-1111-4111-8111-111111111111");
        assert_eq!(call.body["method"], "PUT");
        assert!(call.body["payload"].get("contactId").is_none());
    }

    #[test]
    fn refuses_card_recharges() {
        let (op, params) = find("POST", "/v1/billing/recharges").unwrap();
        let body = |g: &str| json!({ "amountUsd": 5, "gateway": g }).as_object().unwrap().clone();
        assert!(prepare(op, body("stripe"), &params, Some("k".into())).is_err());
        assert!(prepare(op, Map::new(), &params, Some("k".into())).is_err());
        let call = function(prepare(op, body("NotchPay"), &params, Some("k".into())).unwrap());
        assert_eq!(call.body["gateway"], "notchpay");
        assert_eq!(call.body["paymentCountry"], "CM");
        assert_eq!(call.body["requestKey"], "k");
        let (status, params) = find("GET", "/v1/billing/recharges/KH-CARD-1").unwrap();
        assert!(prepare(status, Map::new(), &params, None).is_err());
    }

    #[test]
    fn reaches_pending_orders_and_failed_recharges() {
        let (op, params) = find("GET", "/v1/billing/orders").unwrap();
        assert_eq!((op.operation, op.scope, op.write), ("billing.orders.list", "billing:read", false));
        let call = function(prepare(op, Map::new(), &params, None).unwrap());
        assert_eq!((call.function, call.route.as_str()), ("dashboard-orders", "/list"));

        let (op, params) = find("POST", "/v1/billing/orders/pay").unwrap();
        assert_eq!((op.operation, op.scope, op.write), ("billing.orders.pay", "orders:write", true));
        let body = json!({ "token": "tok" }).as_object().unwrap().clone();
        let call = function(prepare(op, body, &params, None).unwrap());
        assert_eq!((call.function, call.route.as_str()), ("dashboard-orders", "/pay-with-credit"));
        assert_eq!(call.body, json!({ "token": "tok" }));

        let (op, params) = find("GET", "/v1/billing/recharges").unwrap();
        assert_eq!(op.operation, "billing.recharges.list");
        let call = function(prepare(op, Map::new(), &params, None).unwrap());
        assert_eq!((call.function, call.route.as_str()), ("dashboard-camerpay", "/list"));

        let (op, params) = find("POST", "/v1/billing/recharges/abandon").unwrap();
        assert_eq!(
            (op.operation, op.scope, op.write),
            ("billing.recharges.abandon", "billing:write", true)
        );
        let ids = json!({ "topupIds": ["11111111-1111-4111-8111-111111111111"] })
            .as_object()
            .unwrap()
            .clone();
        let call = function(prepare(op, ids, &params, None).unwrap());
        assert_eq!(call.route, "/abandon");

        // A retry is a new recharge that names the failed ones it settles.
        let (op, params) = find("POST", "/v1/billing/recharges").unwrap();
        let body = json!({ "amountUsd": 5, "gateway": "camerpay", "retryOf": ["11111111-1111-4111-8111-111111111111"] });
        let call = function(prepare(op, body.as_object().unwrap().clone(), &params, Some("k".into())).unwrap());
        assert_eq!(call.body["retryOf"], json!(["11111111-1111-4111-8111-111111111111"]));
        // The status route still wins for an invoice id.
        let (op, _) = find("GET", "/v1/billing/recharges/KH-1").unwrap();
        assert_eq!(op.operation, "billing.recharges.status");
    }

    fn function(call: Call) -> FunctionCall {
        match call {
            Call::Function(call) => call,
            Call::Product { .. } => panic!("expected a function call"),
        }
    }

    #[test]
    fn sends_lxc_features_to_the_instance_with_their_action() {
        let id = "11111111-1111-4111-8111-111111111111";
        let route = "22222222-2222-4222-8222-222222222222";
        let (op, params) = find("PATCH", &format!("/v1/lxc/instances/{id}/domains/{route}")).unwrap();
        assert_eq!(op.scope, "domains:write");
        let body = json!({ "targetPort": 8080, "action": "delete" }).as_object().unwrap().clone();
        let Call::Product { product, path, body } = prepare(op, body, &params, None).unwrap() else {
            panic!("expected a product call")
        };
        assert_eq!(product, Product::Lxc);
        assert_eq!(path, format!("/instances/{id}/domains"));
        assert_eq!(body, json!({ "targetPort": 8080, "action": "update", "id": route }));
        let (op, params) = find("POST", &format!("/v1/lxc/instances/{id}/storage")).unwrap();
        assert_eq!(op.scope, "orders:write");
        let Call::Product { path, body, .. } = prepare(op, Map::new(), &params, Some("k".repeat(36))).unwrap() else {
            panic!()
        };
        assert_eq!(path, format!("/instances/{id}/storage-addon"));
        assert_eq!(body, json!({ "action": "purchase", "idempotencyKey": "k".repeat(36) }));
        let (op, _) = find("POST", &format!("/v1/lxc/instances/{id}/ssh-keys/remove")).unwrap();
        assert_eq!(op.scope, "lxc:credentials:write");
        let (op, _) = find("POST", &format!("/v1/lxc/instances/{id}/domains/check")).unwrap();
        assert!(!op.write);
    }
}
