export class ApiError extends Error {
  constructor(
    public readonly status: number,
    public readonly code: string,
    message: string,
    public readonly headers: Record<string, string> = {},
  ) {
    super(message);
  }
}

export function extractBearerCredential(header: string | null): string {
  const match = header?.match(/^Bearer\s+(kh_(?:live|oauth)_[A-Za-z0-9_-]+)$/i);
  if (!match) {
    throw new ApiError(401, "invalid_token", "Use Authorization: Bearer KMERHOSTING_API_KEY or an OAuth access token.");
  }
  return match[1];
}

export function extractBearerKey(header: string | null): string {
  const credential = extractBearerCredential(header);
  if (!credential.startsWith("kh_live_")) {
    throw new ApiError(401, "invalid_api_key", "Use a kh_live_ API key for this operation.");
  }
  return credential;
}

export async function sha256(value: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value)));
  return Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export function requireScope(scopes: string[], scope: string): void {
  if (!scopes.includes(scope)) {
    throw new ApiError(403, "insufficient_scope", `This credential requires the ${scope} scope.`);
  }
}

export function assertActiveKey(key: { revoked_at: string | null; disabled_at: string | null; expires_at: string | null }): void {
  if (key.revoked_at || key.disabled_at || !key.expires_at || Date.parse(key.expires_at) <= Date.now()) {
    throw new ApiError(401, "invalid_api_key", "This API key is inactive, revoked, or expired.");
  }
}

const IPV4 = /^(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}$/;

export function trustedClientIpv4(request: Request): string | null {
  // Nginx overwrites this header from the TCP peer; do not consult a
  // client-provided X-Forwarded-For chain here.
  const value = request.headers.get("x-real-ip")?.trim() ?? "";
  return IPV4.test(value) ? value : null;
}

export function requireAllowedIpv4(key: { allowed_ipv4?: string[] | null }, scope: string, clientIpv4: string | null): void {
  const dangerous = new Set(["lxc:power:write", "lxc:snapshots:write", "lxc:credentials:write", "lxc:reinstall", "lxc:terminal:access", "kvm:power:write", "kvm:snapshots:write", "kvm:credentials:write", "charges:write"]);
  if (!dangerous.has(scope)) return;
  const allowed = Array.isArray(key.allowed_ipv4) ? key.allowed_ipv4.map(String) : [];
  if (!clientIpv4 || !allowed.includes(clientIpv4)) {
    throw new ApiError(403, "source_ipv4_not_allowed", "This dangerous operation is not allowed from the current IPv4 address.");
  }
}

export function assertActiveToken(token: { revoked_at: string | null; expires_at: string | null }): void {
  if (token.revoked_at || (token.expires_at && Date.parse(token.expires_at) <= Date.now())) {
    throw new ApiError(401, "invalid_token", "This OAuth access token is inactive, revoked, or expired.");
  }
}

/** Headers for a rate-limit rejection. Limits use a fixed one-minute window, so retry at the next minute boundary. */
export function rateLimitHeaders(limit: number, now = Date.now()): Record<string, string> {
  const retryAfter = Math.max(1, 60 - Math.floor((now % 60_000) / 1000));
  return { "Retry-After": String(retryAfter), "X-RateLimit-Limit": String(limit), "X-RateLimit-Remaining": "0" };
}
