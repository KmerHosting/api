import { expect, test } from "bun:test";
import { handle, type ApiStore } from "../src/index";
import type { Config } from "../src/config";

const config: Config = {
  host: "127.0.0.1", port: 8787, production: true,
  supabaseUrl: "https://supabase.example.test", serviceRoleKey: "service-role-test", gatewaySecret: "gateway-secret-test",
  domainApiUrl: "https://domain.example.test", emailApiUrl: "https://email.example.test", hostingApiUrl: "https://hosting.example.test",
  lxcApiUrl: "https://lxc.example.test", kvmApiUrl: "https://lxc.example.test",
  corsOrigins: new Set(), dashboardUrl: "https://dash.example.test",
};
const customer = "11111111-1111-4111-8111-111111111111";
const chargeId = "44444444-4444-4444-8444-444444444444";
const good = { customer_id: customer, amount_micros: 6_000_000, currency: "USD", reference: "order-1", description: "Runverse: 4000 Compute Fuel", return_url: "https://app.example.test/api/fuel" };
const stored = { id: chargeId, status: "pending", ...good };

function store(options: { scopes?: string[]; oauth?: boolean; ips?: string[]; result?: unknown } = {}) {
  const calls: Array<[string, Record<string, unknown>]> = [];
  const credential = { id: "key-id", user_id: "owner", scopes: options.scopes ?? ["charges:write"], rate_limit_per_minute: 60, expires_at: "2099-01-01T00:00:00Z", revoked_at: null, disabled_at: null, allowed_ipv4: options.ips ?? ["192.0.2.10"] };
  const db: ApiStore = {
    async rest<T>(path: string) { return (path.startsWith("dashboard_api_keys?") ? (options.oauth ? [] : [credential]) : options.oauth ? [credential] : []) as T; },
    async rpc<T>(name: string, args: Record<string, unknown>) {
      if (name.startsWith("consume_")) return true as T;
      calls.push([name, args]);
      return (options.result ?? { created: true, charge: stored }) as T;
    },
    async update() {},
    async insert() {},
    async productIdentity() { return "x"; },
  };
  return { db, calls };
}

function send(db: ApiStore, init: { method?: string; path?: string; body?: unknown; ip?: string; token?: string; idempotency?: string | null } = {}) {
  const headers = new Headers({ Authorization: `Bearer ${init.token ?? "kh_live_merchant"}`, "X-Real-IP": init.ip ?? "192.0.2.10" });
  if (init.idempotency !== null) headers.set("Idempotency-Key", init.idempotency ?? "rv-fuel-order-1");
  const method = init.method ?? "POST";
  return handle(new Request(`https://api.example.test${init.path ?? "/v1/charge-requests"}`, {
    method, headers, body: method === "POST" ? JSON.stringify(init.body ?? good) : undefined,
  }), config, db);
}

const errorCode = async (response: Response) => [response.status, ((await response.json()) as { error: { code: string } }).error.code];

test("creates a request for the authenticated key and returns the dashboard approval page", async () => {
  const { db, calls } = store();
  const response = await send(db, { body: { ...good, p_api_key_id: "other", status: "paid" } });
  expect(response.status).toBe(201);
  expect(((await response.json()) as { data: unknown }).data).toEqual({ ...stored, approval_url: `https://dash.example.test/pay/?request=${chargeId}` });
  expect(calls).toEqual([["dashboard_charge_request_create", {
    p_api_key_id: "key-id", p_customer_id: customer, p_amount_micros: 6_000_000, p_currency: "USD", p_reference: "order-1",
    p_description: good.description, p_return_url: good.return_url, p_idempotency_key: "rv-fuel-order-1",
  }]]);
});

test("a replay answers 200 and a read uses the same shape", async () => {
  expect((await send(store({ result: { created: false, charge: stored } }).db)).status).toBe(200);
  const { db, calls } = store({ result: { charge: stored } });
  const response = await send(db, { method: "GET", path: `/v1/charge-requests/${chargeId}`, idempotency: null });
  expect(response.status).toBe(200);
  expect(calls).toEqual([["dashboard_charge_request_get", { p_api_key_id: "key-id", p_request_id: chargeId }]]);
});

test("only a merchant API key from a registered address gets through", async () => {
  const cases: Array<[ReturnType<typeof store>, Parameters<typeof send>[1], string]> = [
    [store({ scopes: ["account:read"] }), {}, "insufficient_scope"],
    [store({ oauth: true }), { token: "kh_oauth_customer" }, "api_key_required"],
    [store(), { ip: "192.0.2.99" }, "source_ipv4_not_allowed"],
    [store({ ips: [] }), {}, "source_ipv4_not_allowed"],
  ];
  for (const [{ db, calls }, init, code] of cases) {
    for (const route of [{}, { method: "GET", path: `/v1/charge-requests/${chargeId}` }]) {
      expect(await errorCode(await send(db, { ...init, ...route }))).toEqual([403, code]);
    }
    expect(calls).toHaveLength(0);
  }
});

test("refuses tampered or incomplete input before the database", async () => {
  const cases: Array<[Record<string, unknown>, string]> = [
    [{ amount_micros: "6000000" }, "invalid_amount"],
    [{ amount_micros: 6_000_000.5 }, "invalid_amount"],
    [{ amount_micros: -6_000_000 }, "invalid_amount"],
    [{ amount_micros: 1e300 }, "invalid_amount"],
    [{ customer_id: "someone" }, "invalid_customer_id"],
    [{ currency: undefined }, "unsupported_currency"],
    [{ reference: 1 }, "invalid_reference"],
    [{ description: "a\u0000b" }, "invalid_description"],
    [{ return_url: undefined }, "return_url_not_allowed"],
  ];
  const { db, calls } = store();
  for (const [change, code] of cases) expect(await errorCode(await send(db, { body: { ...good, ...change } }))).toEqual([400, code]);
  expect(await errorCode(await send(db, { idempotency: null }))).toEqual([400, "idempotency_key_required"]);
  expect(calls).toHaveLength(0);
});

test("maps database refusals to stable statuses", async () => {
  for (const [code, status] of [["merchant_key_not_authorized", 403], ["idempotency_key_conflict", 409], ["reference_already_used", 409], ["too_many_pending_charge_requests", 429], ["return_url_not_allowed", 400], ["customer_not_found", 404], ["something_new", 500]] as const) {
    const response = await send(store({ result: { error: code } }).db);
    expect(await errorCode(response)).toEqual([status, status === 500 ? "internal_error" : code]);
  }
});
