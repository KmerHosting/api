import { ApiError } from "./security";
import type { SupabaseRest } from "./supabase";

// Charge requests: a merchant application asks a KmerHosting customer to pay from their account credit.
// The customer approves each one on the dashboard; this API can only ask and read. The rules (which
// merchant a key speaks for, amounts, return addresses, idempotency) are enforced by the database
// functions, so they hold for every key of a merchant.

export const CHARGE_SCOPE = "charges:write";

type Store = Pick<SupabaseRest, "rpc">;
type Result = { error?: string; created?: boolean; charge?: Record<string, unknown> & { id: string } };

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

const errors: Record<string, [number, string]> = {
  merchant_key_not_authorized: [403, "This API key is not registered as a merchant key."],
  merchant_inactive: [403, "This merchant cannot create charge requests."],
  idempotency_key_required: [400, "Provide an Idempotency-Key containing 8 to 128 letters, numbers, dots, underscores, colons, or dashes."],
  idempotency_key_conflict: [409, "This Idempotency-Key was used with a different request."],
  unsupported_currency: [400, "Only USD is supported."],
  invalid_amount: [400, "amount_micros must be a whole number of cents (1 USD is 1000000) within the merchant limit."],
  invalid_customer_id: [400, "customer_id must be a KmerHosting account id."],
  invalid_reference: [400, "reference must be 1 to 128 letters, numbers, dots, underscores, colons, or dashes."],
  invalid_description: [400, "description must be 1 to 200 printable characters."],
  return_url_not_allowed: [400, "return_url is not one of the merchant's registered addresses."],
  customer_not_found: [404, "The customer account was not found."],
  reference_already_used: [409, "A pending or paid charge request already uses this reference."],
  too_many_pending_charge_requests: [429, "This customer already has too many unpaid charge requests."],
  charge_request_not_found: [404, "The charge request was not found."],
};

function fail(code: string): never {
  const [status, message] = errors[code] ?? [500, "An unexpected error occurred."];
  throw new ApiError(status, errors[code] ? code : "internal_error", message);
}

function answer(result: Result, dashboardUrl: string): Record<string, unknown> {
  if (result.error) fail(result.error);
  if (!result.charge) fail("internal_error");
  return { ...result.charge, approval_url: `${dashboardUrl}/pay/?request=${result.charge.id}` };
}

const text = (value: unknown, code: string): string => {
  // PostgreSQL cannot store a NUL character; refuse it here instead of failing there.
  if (typeof value !== "string" || value.includes("\u0000")) fail(code);
  return value;
};

export async function createChargeRequest(db: Store, dashboardUrl: string, apiKeyId: string, idempotencyKey: string, body: Record<string, unknown>) {
  const customer = text(body.customer_id, "invalid_customer_id");
  if (!UUID.test(customer)) fail("invalid_customer_id");
  const amount = body.amount_micros;
  if (typeof amount !== "number" || !Number.isSafeInteger(amount) || amount <= 0) fail("invalid_amount");
  const result = await db.rpc<Result>("dashboard_charge_request_create", {
    p_api_key_id: apiKeyId,
    p_customer_id: customer.toLowerCase(),
    p_amount_micros: amount,
    p_currency: text(body.currency, "unsupported_currency"),
    p_reference: text(body.reference, "invalid_reference"),
    p_description: text(body.description, "invalid_description"),
    p_return_url: text(body.return_url, "return_url_not_allowed"),
    p_idempotency_key: idempotencyKey,
  });
  const data = answer(result, dashboardUrl);
  return { data, status: result.created ? 201 : 200 };
}

export async function readChargeRequest(db: Store, dashboardUrl: string, apiKeyId: string, requestId: string) {
  if (!UUID.test(requestId)) fail("charge_request_not_found");
  return answer(await db.rpc<Result>("dashboard_charge_request_get", { p_api_key_id: apiKeyId, p_request_id: requestId }), dashboardUrl);
}
