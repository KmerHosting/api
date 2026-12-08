import { CHARGE_SCOPE, createChargeRequest, readChargeRequest } from "./charges";
import { loadConfig, type Config } from "./config";
import { callProduct, productError, type Product } from "./gateway";
import { openapi } from "./openapi";
import { ApiError, assertActiveKey, assertActiveToken, extractBearerCredential, requireAllowedIpv4, rateLimitHeaders, requireScope, sha256, trustedClientIpv4 } from "./security";
import { ProductIdentityNotLinkedError, SupabaseRest } from "./supabase";

type ApiKey = {
  id: string;
  user_id: string;
  scopes: string[];
  rate_limit_per_minute: number;
  expires_at: string | null;
  revoked_at: string | null;
  disabled_at: string | null;
  allowed_ipv4?: string[];
};

type OAuthToken = {
  id: string;
  user_id: string;
  scopes: string[];
  rate_limit_per_minute: number;
  expires_at: string;
  revoked_at: string | null;
};

type Principal = { kind: "api_key"; key: ApiKey; userId: string } | { kind: "oauth"; token: OAuthToken; userId: string };
type IdempotencyClaim = { state: "created" | "replay" | "pending" | "conflict"; response_status?: number; response_body?: unknown };
type MutationOutcome = { data: unknown; status?: number };

export type ApiStore = Pick<SupabaseRest, "rest" | "rpc" | "update" | "insert" | "productIdentity">;

const noStore = { "Cache-Control": "no-store" };
const productForIdentity: Record<"domain" | "email", "domain" | "emails"> = { domain: "domain", email: "emails" };

function requestId(): string { return crypto.randomUUID(); }

function corsHeaders(request: Request, config: Config): Headers {
  const headers = new Headers({ Vary: "Origin" });
  const origin = request.headers.get("origin");
  if (origin && config.corsOrigins.has(origin)) {
    headers.set("Access-Control-Allow-Origin", origin);
    headers.set("Access-Control-Allow-Headers", "Authorization, Content-Type, Idempotency-Key, X-Request-Id");
    headers.set("Access-Control-Expose-Headers", "Retry-After, X-RateLimit-Limit, X-RateLimit-Remaining, X-Request-Id");
    headers.set("Access-Control-Allow-Methods", "GET, POST, PUT, PATCH, DELETE, OPTIONS");
    headers.set("Access-Control-Max-Age", "600");
  }
  return headers;
}

function responseJson(request: Request, config: Config, body: unknown, status = 200, id = requestId(), extraHeaders: Record<string, string> = {}): Response {
  const headers = corsHeaders(request, config);
  for (const [key, value] of Object.entries(extraHeaders)) headers.set(key, value);
  headers.set("Content-Type", "application/json; charset=utf-8");
  headers.set("X-Request-Id", id);
  for (const [key, value] of Object.entries(noStore)) headers.set(key, value);
  return new Response(JSON.stringify(body), { status, headers });
}

function apiErrorBody(error: ApiError, id: string) { return { error: { code: error.code, message: error.message, request_id: id } }; }

function errorResponse(request: Request, config: Config, error: unknown, id: string): Response {
  if (error instanceof ApiError) return responseJson(request, config, apiErrorBody(error, id), error.status, id, error.headers);
  console.error(JSON.stringify({ request_id: id, message: error instanceof Error ? error.message : "Unknown error" }));
  return responseJson(request, config, { error: { code: "internal_error", message: "An unexpected error occurred.", request_id: id } }, 500, id);
}

async function jsonBody(request: Request): Promise<{ raw: string; body: Record<string, unknown> }> {
  const raw = await request.text();
  if (!raw) return { raw, body: {} };
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") throw new Error("not an object");
    return { raw, body: parsed as Record<string, unknown> };
  } catch { throw new ApiError(400, "invalid_json", "Request body must be a JSON object."); }
}

async function authenticate(request: Request, db: ApiStore): Promise<Principal> {
  const credential = extractBearerCredential(request.headers.get("authorization"));
  const hash = await sha256(credential);
  if (credential.startsWith("kh_live_")) {
    const keys = await db.rest<ApiKey[]>(`dashboard_api_keys?select=id,user_id,scopes,rate_limit_per_minute,expires_at,revoked_at,disabled_at,allowed_ipv4&secret_hash=eq.${hash}&limit=1`);
    const key = keys[0];
    if (!key) throw new ApiError(401, "invalid_api_key", "The API key is invalid.");
    assertActiveKey(key);
    if (!Array.isArray(key.scopes)) throw new ApiError(503, "api_key_schema_not_ready", "The API-key scope migration has not been applied.");
    const allowed = await db.rpc<boolean>("consume_dashboard_api_key_rate_limit", { p_api_key_id: key.id, p_limit: key.rate_limit_per_minute });
    if (!allowed) throw new ApiError(429, "rate_limit_exceeded", "Too many requests. Try again in one minute.", rateLimitHeaders(key.rate_limit_per_minute));
    await db.update(`dashboard_api_keys?id=eq.${key.id}`, { last_used_at: new Date().toISOString() });
    return { kind: "api_key", key, userId: key.user_id };
  }

  const tokens = await db.rest<OAuthToken[]>(`dashboard_oauth_access_tokens?select=id,user_id,scopes,rate_limit_per_minute,expires_at,revoked_at&token_hash=eq.${hash}&limit=1`);
  const token = tokens[0];
  if (!token) throw new ApiError(401, "invalid_token", "The OAuth access token is invalid.");
  assertActiveToken(token);
  if (!Array.isArray(token.scopes)) throw new ApiError(503, "oauth_schema_not_ready", "The OAuth migration has not been applied.");
  const allowed = await db.rpc<boolean>("consume_dashboard_oauth_rate_limit", { p_token_id: token.id, p_limit: token.rate_limit_per_minute });
  if (!allowed) throw new ApiError(429, "rate_limit_exceeded", "Too many requests. Try again in one minute.", rateLimitHeaders(token.rate_limit_per_minute));
  await db.update(`dashboard_oauth_access_tokens?id=eq.${token.id}`, { last_used_at: new Date().toISOString() });
  return { kind: "oauth", token, userId: token.user_id };
}

async function productUserId(db: ApiStore, principal: Principal, product: Product): Promise<string> {
  if (product === "domain" || product === "email") {
    try {
      return await db.productIdentity(principal.userId, productForIdentity[product]);
    } catch (error) {
      if (error instanceof ProductIdentityNotLinkedError) {
        throw new ApiError(404, "product_not_linked", "This product is not linked to the KmerHosting account.");
      }
      throw error;
    }
  }
  return principal.userId;
}

async function optionalProductUserId(db: ApiStore, principal: Principal, product: "domain" | "email"): Promise<string | null> {
  try {
    return await db.productIdentity(principal.userId, productForIdentity[product]);
  } catch (error) {
    if (error instanceof ProductIdentityNotLinkedError) return null;
    throw error;
  }
}

async function requireOwnedService(db: ApiStore, principal: Principal, serviceId: string, product: "hosting" | "kvm"): Promise<void> {
  const filter = product === "hosting" ? "&source_system=eq.shared-hosting" : "&service_type=eq.kvm_vps";
  const rows = await db.rest<Record<string, unknown>[]>(
    `dashboard_services?select=id&id=eq.${serviceId}&user_id=eq.${principal.userId}${filter}&limit=1`,
  );
  if (!rows[0]) throw new ApiError(404, "service_not_found", "The service was not found.");
}

function routeTemplate(path: string): string {
  return path.replace(/[0-9a-f]{8}-[0-9a-f-]{27,}/gi, ":id");
}

async function recordUsage(db: ApiStore, principal: Principal, id: string, operation: string, status: string, request: Request, kind: "read" | "mutation" | "operation" = "read", httpStatus?: number): Promise<void> {
  if (principal.kind === "api_key") {
    await db.insert("dashboard_api_key_usage", {
      api_key_id: principal.key.id, user_id: principal.userId, request_id: id, product: "developer_api", service: "public-api", operation, status,
      billable: false, cost_usd_micros: 0, client_ipv4: trustedClientIpv4(request), user_agent: (request.headers.get("user-agent") ?? "").slice(0, 500),
      http_method: request.method, route: routeTemplate(new URL(request.url).pathname), http_status: httpStatus ?? (status === "succeeded" ? 200 : 500), request_kind: kind, metadata: {},
    });
  } else {
    await db.insert("dashboard_oauth_usage", { oauth_token_id: principal.token.id, user_id: principal.userId, request_id: id, operation, status, metadata: {} });
  }
}

async function readRoute(request: Request, config: Config, db: ApiStore, id: string, scope: string, operation: string, work: (principal: Principal) => Promise<unknown>): Promise<Response> {
  const principal = await authenticate(request, db);
  try {
    requireScope(principal.kind === "api_key" ? principal.key.scopes : principal.token.scopes, scope);
    if (principal.kind === "api_key") requireAllowedIpv4(principal.key, scope, trustedClientIpv4(request));
    const data = await work(principal);
    await recordUsage(db, principal, id, operation, "succeeded", request, "read", 200).catch(() => undefined);
    return responseJson(request, config, { data, request_id: id }, 200, id);
  } catch (error) {
    await recordUsage(db, principal, id, operation, "rejected", request, "read", error instanceof ApiError ? error.status : 500).catch(() => undefined);
    throw error;
  }
}

function idempotencyKey(request: Request): string {
  const key = request.headers.get("idempotency-key")?.trim() ?? "";
  if (!/^[A-Za-z0-9._:-]{8,128}$/.test(key)) throw new ApiError(400, "idempotency_key_required", "Provide an Idempotency-Key containing 8 to 128 letters, numbers, dots, underscores, colons, or dashes.");
  return key;
}

async function writeRoute(request: Request, config: Config, db: ApiStore, id: string, scope: string, operation: string, path: string, work: (principal: Principal, body: Record<string, unknown>, idempotency: string) => Promise<MutationOutcome>): Promise<Response> {
  const principal = await authenticate(request, db);
  try {
    requireScope(principal.kind === "api_key" ? principal.key.scopes : principal.token.scopes, scope);
    if (principal.kind === "api_key") requireAllowedIpv4(principal.key, scope, trustedClientIpv4(request));
  } catch (error) {
    await recordUsage(db, principal, id, operation, "rejected", request, "operation", error instanceof ApiError ? error.status : 500).catch(() => undefined);
    throw error;
  }
  let raw: string; let body: Record<string, unknown>; let key: string;
  try { ({ raw, body } = await jsonBody(request)); key = idempotencyKey(request); }
  catch (error) {
    await recordUsage(db, principal, id, operation, "rejected", request, "mutation", error instanceof ApiError ? error.status : 400).catch(() => undefined);
    throw error;
  }
  const fingerprint = await sha256([request.method, path, raw].join("\n"));
  const claim = principal.kind === "api_key"
    ? await db.rpc<IdempotencyClaim>("claim_dashboard_api_idempotency_key", { p_api_key_id: principal.key.id, p_operation: operation, p_idempotency_key: key, p_request_hash: fingerprint })
    : await db.rpc<IdempotencyClaim>("claim_dashboard_oauth_idempotency_key", { p_oauth_token_id: principal.token.id, p_operation: operation, p_idempotency_key: key, p_request_hash: fingerprint });
  if (claim.state === "conflict") throw new ApiError(409, "idempotency_key_conflict", "This Idempotency-Key was used with a different request.");
  if (claim.state === "pending") throw new ApiError(409, "request_in_progress", "A request with this Idempotency-Key is still in progress.");
  if (claim.state === "replay") return responseJson(request, config, claim.response_body, claim.response_status ?? 200, id);
  let response: { status: number; body: unknown };
  try {
    const outcome = await work(principal, body, key);
    const status = outcome.status === 201 || outcome.status === 202 ? outcome.status : 200;
    response = { status, body: { data: outcome.data, request_id: id } };
    await recordUsage(db, principal, id, operation, "succeeded", request, status === 202 ? "operation" : "mutation", status).catch(() => undefined);
  } catch (error) {
    const apiError = error instanceof ApiError ? error : new ApiError(500, "internal_error", "An unexpected error occurred.");
    response = { status: apiError.status, body: apiErrorBody(apiError, id) };
    await recordUsage(db, principal, id, operation, "rejected", request, "mutation", apiError.status).catch(() => undefined);
  }
  if (principal.kind === "api_key") {
    await db.rpc("complete_dashboard_api_idempotency_key", { p_api_key_id: principal.key.id, p_operation: operation, p_idempotency_key: key, p_response_status: response.status, p_response_body: response.body });
  } else {
    await db.rpc("complete_dashboard_oauth_idempotency_key", { p_oauth_token_id: principal.token.id, p_operation: operation, p_idempotency_key: key, p_response_status: response.status, p_response_body: response.body });
  }
  return responseJson(request, config, response.body, response.status, id);
}

// Merchant routes take an API key only: an OAuth token acts for a customer, never for a merchant.
// Creation does not use the generic idempotency store: the database keys it per merchant, so a retry
// still works after a key rotation, and a failed attempt is not replayed.
async function merchantRoute(request: Request, config: Config, db: ApiStore, id: string, operation: string, kind: "read" | "mutation", work: (apiKeyId: string) => Promise<MutationOutcome>): Promise<Response> {
  const principal = await authenticate(request, db);
  try {
    if (principal.kind !== "api_key") throw new ApiError(403, "api_key_required", "This operation requires a merchant API key.");
    requireScope(principal.key.scopes, CHARGE_SCOPE);
    requireAllowedIpv4(principal.key, CHARGE_SCOPE, trustedClientIpv4(request));
    const outcome = await work(principal.key.id);
    const status = outcome.status ?? 200;
    await recordUsage(db, principal, id, operation, "succeeded", request, kind, status).catch(() => undefined);
    return responseJson(request, config, { data: outcome.data, request_id: id }, status, id);
  } catch (error) {
    await recordUsage(db, principal, id, operation, "rejected", request, kind, error instanceof ApiError ? error.status : 500).catch(() => undefined);
    throw error;
  }
}

async function forward(config: Config, db: ApiStore, principal: Principal, product: Product, method: string, path: string, body?: unknown): Promise<unknown> {
  const response = await callProduct(config, { product, productUserId: await productUserId(db, principal, product), method, path, body });
  if (response.status >= 400) productError(response);
  return response.payload;
}

async function forwardMutation(config: Config, db: ApiStore, principal: Principal, product: Product, method: string, path: string, body?: unknown): Promise<MutationOutcome> {
  const response = await callProduct(config, { product, productUserId: await productUserId(db, principal, product), method, path, body });
  if (response.status >= 400) productError(response);
  return { data: response.payload, status: response.status };
}

const docsHtml = `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>KmerHosting API</title><link rel="stylesheet" href="/docs/swagger-ui.css"></head><body><div id="swagger-ui"></div><script src="/docs/swagger-ui-bundle.js"></script><script>SwaggerUIBundle({url:'/openapi.json',dom_id:'#swagger-ui',persistAuthorization:true})</script></body></html>`;

export async function handle(request: Request, config: Config = loadConfig(), store?: ApiStore): Promise<Response> {
  const id = requestId();
  const path = new URL(request.url).pathname.replace(/\/$/, "") || "/";
  const db: ApiStore = store ?? new SupabaseRest(config);
  try {
    if (request.method === "OPTIONS") return new Response(null, { status: 204, headers: corsHeaders(request, config) });
    if (path === "/health" && request.method === "GET") return responseJson(request, config, { status: "ok", version: "v1", request_id: id }, 200, id);
    if (path === "/openapi.json" && request.method === "GET") return responseJson(request, config, openapi, 200, id);
    if (path === "/docs" && request.method === "GET") return new Response(docsHtml, { headers: { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" } });
    if ((path === "/docs/swagger-ui.css" || path === "/docs/swagger-ui-bundle.js") && request.method === "GET") {
      const asset = Bun.file(`${import.meta.dir}/../node_modules/swagger-ui-dist/${path.slice("/docs/".length)}`);
      if (!(await asset.exists())) throw new ApiError(404, "not_found", "Documentation asset not found.");
      return new Response(asset, { headers: { "Cache-Control": "public, max-age=86400" } });
    }
    if (path === "/v1/account" && request.method === "GET") return await readRoute(request, config, db, id, "account:read", "account.read", async (principal) => {
      const rows = await db.rest<Record<string, unknown>[]>(`dashboard_users?select=id,email,full_name,first_name,last_name,company_name,country,preferred_language,timezone,status,created_at&id=eq.${principal.userId}&limit=1`);
      if (!rows[0]) throw new ApiError(404, "account_not_found", "The account was not found.");
      return rows[0];
    });
    if (path === "/v1/account/api-usage" && request.method === "GET") return await readRoute(request, config, db, id, "account:usage:read", "account.api_usage", async (principal) => {
      const rows = await db.rest<Record<string, unknown>[]>(`dashboard_api_key_usage?select=id,request_id,product,service,operation,status,billable,cost_usd_micros,balance_after_usd_micros,client_ipv4,user_agent,http_method,route,http_status,request_kind,operation_id,occurred_at&user_id=eq.${principal.userId}&order=occurred_at.desc&limit=500`);
      return {
        entries: rows,
        summary: {
          total: rows.length,
          successful: rows.filter((entry) => entry.status === "succeeded").length,
          rejected: rows.filter((entry) => entry.status !== "succeeded").length,
          distinctIpv4: new Set(rows.map((entry) => String(entry.client_ipv4 || "")).filter(Boolean)).size,
        },
      };
    });
    if (path === "/v1/charge-requests" && request.method === "POST") return await merchantRoute(request, config, db, id, "charge_requests.create", "mutation", async (apiKeyId) => {
      const key = idempotencyKey(request);
      const { body } = await jsonBody(request);
      return createChargeRequest(db, config.dashboardUrl, apiKeyId, key, body);
    });
    const charge = path.match(/^\/v1\/charge-requests\/([0-9a-f-]{36})$/i);
    if (charge && request.method === "GET") return await merchantRoute(request, config, db, id, "charge_requests.read", "read", async (apiKeyId) => ({ data: await readChargeRequest(db, config.dashboardUrl, apiKeyId, charge[1]) }));
    if (path === "/v1/services" && request.method === "GET") return await readRoute(request, config, db, id, "services:read", "services.list", (principal) => db.rest(`dashboard_services?select=id,service_type,source_system,source_record_id,display_name,status,management_mode,plan_name,renewal_price,renewal_currency,billing_months,activated_at,renews_at,auto_renew,grace_ends_at,cancellation_requested_at,cancel_at,created_at,updated_at&user_id=eq.${principal.userId}&order=created_at.desc`));
    const service = path.match(/^\/v1\/services\/([0-9a-f-]{36})$/i);
    if (service && request.method === "GET") return await readRoute(request, config, db, id, "services:read", "services.read", async (principal) => {
      const rows = await db.rest<Record<string, unknown>[]>(`dashboard_services?select=id,service_type,source_system,source_record_id,display_name,status,management_mode,plan_name,renewal_price,renewal_currency,billing_months,activated_at,renews_at,auto_renew,grace_ends_at,cancellation_requested_at,cancel_at,created_at,updated_at&id=eq.${service[1]}&user_id=eq.${principal.userId}&limit=1`);
      if (!rows[0]) throw new ApiError(404, "service_not_found", "The service was not found.");
      return rows[0];
    });
    if (path === "/v1/domains" && request.method === "GET") return await readRoute(request, config, db, id, "domains:read", "domains.list", async (principal) => {
      const userId = await optionalProductUserId(db, principal, "domain");
      return userId ? forward(config, db, principal, "domain", "GET", "/domains") : [];
    });
    const domain = path.match(/^\/v1\/domains\/([0-9a-f-]{36})(?:\/(auto-renew|nameservers|dns)(?:\/([0-9a-f-]{36}))?)?$/i);
    if (domain) {
      const [, domainId, area, recordId] = domain;
      const upstream = `/domains/${domainId}${area ? `/${area}` : ""}${recordId ? `/${recordId}` : ""}`;
      if (request.method === "GET" && (!area || area === "dns")) return await readRoute(request, config, db, id, "domains:read", area === "dns" ? "domains.dns.list" : "domains.read", (principal) => forward(config, db, principal, "domain", "GET", upstream));
      if ((area === "auto-renew" || area === "nameservers") && request.method === "PUT") return await writeRoute(request, config, db, id, "domains:write", `domains.${area}`, path, (principal, body) => forwardMutation(config, db, principal, "domain", "PUT", upstream, body));
      if (area === "dns" && ["POST", "PUT", "DELETE"].includes(request.method)) return await writeRoute(request, config, db, id, "domains:dns:write", `domains.dns.${request.method.toLowerCase()}`, path, (principal, body) => forwardMutation(config, db, principal, "domain", request.method, upstream, body));
    }
    if (path === "/v1/email/services" && request.method === "GET") return await readRoute(request, config, db, id, "email:read", "email.services.list", async (principal) => {
      const userId = await optionalProductUserId(db, principal, "email");
      if (!userId) return [];
      return db.rest(`eh_services?select=id,plan_id,term_months,domain_name,status,mailbox_limit,storage_bytes_per_mailbox,domain_limit,auto_renew,starts_at,renews_at,grace_ends_at,suspended_at,cancelled_at,created_at,updated_at&user_id=eq.${userId}&order=created_at.desc`);
    });
    const email = path.match(/^\/v1\/email\/services\/([0-9a-f-]{36})\/(provision|dns\/sync)$/i);
    if (email && request.method === "POST") {
      const [, serviceId, action] = email;
      const operation = action === "provision" ? "email.services.provision" : "email.services.dns.sync";
      return await writeRoute(request, config, db, id, "email:write", operation, path, (principal) => forwardMutation(config, db, principal, "email", "POST", "/", { action: action === "provision" ? "provision_service" : "sync_dns", serviceId }));
    }
    if (path === "/v1/hosting/services" && request.method === "GET") return await readRoute(request, config, db, id, "hosting:read", "hosting.services.list", (principal) => db.rest(`dashboard_services?select=id,display_name,status,plan_name,management_mode,renewal_price,renewal_currency,renews_at,auto_renew,created_at&user_id=eq.${principal.userId}&source_system=eq.shared-hosting&order=created_at.desc`));
    const hosting = path.match(/^\/v1\/hosting\/services\/([0-9a-f-]{36})\/(stats|panel-access)$/i);
    if (hosting) {
      const [, serviceId, action] = hosting;
      if (action === "stats" && request.method === "GET") return await readRoute(request, config, db, id, "hosting:read", "hosting.services.stats", async (principal) => {
        await requireOwnedService(db, principal, serviceId, "hosting");
        return forward(config, db, principal, "hosting", "POST", "/service/stats", { serviceId });
      });
      if (action === "panel-access" && request.method === "POST") return await writeRoute(request, config, db, id, "hosting:panel:access", "hosting.services.panel_access", path, async (principal, body) => {
        await requireOwnedService(db, principal, serviceId, "hosting");
        return forwardMutation(config, db, principal, "hosting", "POST", "/service/login", { serviceId, target: body.target });
      });
    }
    if (path.startsWith("/v1/vps/")) throw new ApiError(410, "vps_resource_retired", "Use the explicit /v1/lxc or /v1/kvm resources.");
    if (path === "/v1/lxc/instances" && request.method === "GET") return await readRoute(request, config, db, id, "lxc:read", "lxc.instances.list", (principal) => forward(config, db, principal, "lxc", "POST", "/instances", {}));
    const lxc = path.match(/^\/v1\/lxc\/instances\/([0-9a-f-]{36})(?:\/(actions|metrics|snapshots|password|reinstall|terminal-ticket|auto-renew|billing-period))?$/i);
    if (lxc) {
      const [, serviceId, area] = lxc;
      if (!area && request.method === "GET") return await readRoute(request, config, db, id, "lxc:read", "lxc.instances.read", (principal) => forward(config, db, principal, "lxc", "POST", `/instances/${serviceId}`, {}));
      if (area === "metrics" && request.method === "GET") return await readRoute(request, config, db, id, "lxc:read", "lxc.instances.metrics", (principal) => forward(config, db, principal, "lxc", "POST", `/instances/${serviceId}/metrics`, {}));
      if (area === "actions" && request.method === "POST") return await writeRoute(request, config, db, id, "lxc:power:write", "lxc.instances.action", path, (principal, body) => forwardMutation(config, db, principal, "lxc", "POST", `/instances/${serviceId}/actions`, { action: body.action }));
      if (area === "snapshots" && request.method === "GET") return await readRoute(request, config, db, id, "lxc:read", "lxc.snapshots.list", (principal) => forward(config, db, principal, "lxc", "POST", `/instances/${serviceId}/snapshots`, { action: "list" }));
      if (area === "snapshots" && request.method === "POST") return await writeRoute(request, config, db, id, "lxc:snapshots:write", "lxc.snapshots.mutate", path, (principal, body) => forwardMutation(config, db, principal, "lxc", "POST", `/instances/${serviceId}/snapshots`, { action: body.action, name: body.name }));
      if (area === "password" && request.method === "POST") return await writeRoute(request, config, db, id, "lxc:credentials:write", "lxc.instances.password", path, (principal, body) => forwardMutation(config, db, principal, "lxc", "POST", `/instances/${serviceId}/root-password`, { password: body.password }));
      if (area === "reinstall" && request.method === "POST") return await writeRoute(request, config, db, id, "lxc:reinstall", "lxc.instances.reinstall", path, (principal, body) => forwardMutation(config, db, principal, "lxc", "POST", `/instances/${serviceId}/reinstall`, { distribution: body.distribution }));
      if (area === "terminal-ticket" && request.method === "POST") return await writeRoute(request, config, db, id, "lxc:terminal:access", "lxc.instances.terminal_ticket", path, (principal) => forwardMutation(config, db, principal, "lxc", "POST", `/instances/${serviceId}/terminal-ticket`, {}));
      if (area === "auto-renew" && request.method === "PUT") return await writeRoute(request, config, db, id, "lxc:subscription:write", "lxc.instances.auto_renew", path, (principal, body) => forwardMutation(config, db, principal, "lxc", "POST", `/instances/${serviceId}/subscription`, { action: "set_auto_renew", enabled: body.enabled }));
      if (area === "billing-period" && request.method === "PUT") return await writeRoute(request, config, db, id, "lxc:subscription:write", "lxc.instances.billing_period", path, (principal, body) => forwardMutation(config, db, principal, "lxc", "POST", `/instances/${serviceId}/subscription`, { action: "set_billing_period", billingMonths: body.billingMonths }));
    }
    if (path === "/v1/kvm/instances" && request.method === "GET") return await readRoute(request, config, db, id, "kvm:read", "kvm.instances.list", (principal) => db.rest(`dashboard_services?select=id,display_name,status,plan_name,renews_at,auto_renew,created_at&user_id=eq.${principal.userId}&service_type=eq.kvm_vps&order=created_at.desc`));
    const kvm = path.match(/^\/v1\/kvm\/instances\/([0-9a-f-]{36})(?:\/(actions|snapshots|auto-renew|password|renew|cancel|keep-service))?(?:\/(rollback|[A-Za-z0-9._:-]{1,160}))?$/i);
    if (kvm) {
      const [, serviceId, area, snapshotId] = kvm;
      if (!area && request.method === "GET") return await readRoute(request, config, db, id, "kvm:read", "kvm.instances.read", async (principal) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forward(config, db, principal, "kvm", "POST", "/details", { serviceId }); });
      if (area === "actions" && request.method === "POST") return await writeRoute(request, config, db, id, "kvm:power:write", "kvm.instances.action", path, async (principal, body) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/action", { serviceId, action: body.action }); });
      if (area === "auto-renew" && request.method === "PUT") return await writeRoute(request, config, db, id, "kvm:subscription:write", "kvm.instances.auto_renew", path, async (principal, body) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/auto-renew", { serviceId, enabled: body.enabled }); });
      if (area === "password" && request.method === "POST") return await writeRoute(request, config, db, id, "kvm:credentials:write", "kvm.instances.password", path, async (principal, body) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/reset-password", { serviceId, password: body.password }); });
      if (area === "renew" && request.method === "POST") return await writeRoute(request, config, db, id, "kvm:subscription:write", "kvm.instances.renew", path, async (principal, body) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/renew", { serviceId, billingMonths: body.billingMonths }); });
      if (area === "cancel" && request.method === "POST") return await writeRoute(request, config, db, id, "kvm:subscription:write", "kvm.instances.cancel", path, async (principal) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/cancel", { serviceId }); });
      if (area === "keep-service" && request.method === "POST") return await writeRoute(request, config, db, id, "kvm:subscription:write", "kvm.instances.keep_service", path, async (principal) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/keep-service", { serviceId }); });
      if (area === "snapshots" && !snapshotId && request.method === "GET") return await readRoute(request, config, db, id, "kvm:read", "kvm.snapshots.list", async (principal) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forward(config, db, principal, "kvm", "POST", "/snapshots/list", { serviceId }); });
      if (area === "snapshots" && !snapshotId && request.method === "POST") return await writeRoute(request, config, db, id, "kvm:snapshots:write", "kvm.snapshots.create", path, async (principal, body) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/snapshots/create", { serviceId, name: body.name, description: body.description }); });
      if (area === "snapshots" && snapshotId && request.method === "PATCH") return await writeRoute(request, config, db, id, "kvm:snapshots:write", "kvm.snapshots.update", path, async (principal, body) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/snapshots/update", { serviceId, snapshotId, name: body.name, description: body.description }); });
      if (area === "snapshots" && snapshotId && request.method === "DELETE") return await writeRoute(request, config, db, id, "kvm:snapshots:write", "kvm.snapshots.delete", path, async (principal) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/snapshots/delete", { serviceId, snapshotId }); });
      if (area === "snapshots" && snapshotId === "rollback" && request.method === "POST") return await writeRoute(request, config, db, id, "kvm:snapshots:write", "kvm.snapshots.rollback", path, async (principal, body) => { await requireOwnedService(db, principal, serviceId, "kvm"); return forwardMutation(config, db, principal, "kvm", "POST", "/snapshots/rollback", { serviceId, snapshotId: body.snapshotId }); });
    }
    throw new ApiError(404, "not_found", "The requested endpoint does not exist.");
  } catch (error) { return errorResponse(request, config, error, id); }
}

if (import.meta.main) {
  const config = loadConfig();
  Bun.serve({ hostname: config.host, port: config.port, fetch: (request) => handle(request, config) });
  console.info(`KmerHosting API listening on http://${config.host}:${config.port}`);
}
