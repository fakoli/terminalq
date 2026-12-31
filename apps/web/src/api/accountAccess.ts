import { ApiPayloadError, hasExactKeys, isIdentifier, isRecord, isUtcTimestamp } from "./client";
import { createDevicePasskey, useDevicePasskey } from "./passkeys";
import { parseNightWireSessionText, parseStrictJsonPayload } from "../nightwire/api";
import type { components } from "./schema";

type Data = components["schemas"];
export type SignInOptions = Data["SignInOptions"];
export type TestBedPreview = Data["TestBedPreview"];
export type TestBedReset = Data["TestBedReset"];
export type AccountSecurity = Data["AccountSecurity"];
export type AccountMail = Data["AccountMail"];
export type PasskeySummary = Data["PasskeySummary"];
export type AccessRequestList = Data["AccessRequestList"];
export type PendingRequest = AccessRequestList["requests"][number];
export type Delivery = Data["MailDelivery"]["delivery"];

type Send = (path: string, method: "GET" | "POST", body?: unknown, signal?: AbortSignal) => Promise<string>;

// Only the signed WebAuthn algorithm IDs are numbers in these payloads.
const protocolNumbers = new Set(["-7", "-8"]);
function parse(raw: string) {
  return parseStrictJsonPayload(raw, 1024 * 1024, { integerKeys: new Set(), allowedNumberTokens: protocolNumbers }).parsed;
}

// Only the owner list may carry empty strings for older fields that
// normalized to nothing. Nonempty text must already be trimmed.
function isPendingRequest(value: unknown): value is PendingRequest {
  return isRecord(value) && hasExactKeys(value, ["request_id", "display_name", "email", "reason", "created_at"]) &&
    typeof value.request_id === "string" && /^req_[0-9a-f]{32}$/.test(value.request_id) &&
    typeof value.display_name === "string" && value.display_name.trim() === value.display_name &&
    !/[\p{Cc}\u202a-\u202e\u2066-\u2069]/u.test(value.display_name) && [...value.display_name].length <= 80 &&
    typeof value.email === "string" && value.email.length <= 254 && /^[A-Za-z0-9._+-]{1,64}@[A-Za-z0-9.-]+$/.test(value.email) &&
    typeof value.reason === "string" && value.reason.trim() === value.reason &&
    !/[\p{Cc}\u202a-\u202e\u2066-\u2069]/u.test(value.reason.replaceAll("\n", "")) && [...value.reason].length <= 360 &&
    typeof value.created_at === "string" && isUtcTimestamp(value.created_at);
}

function isPasskey(value: unknown): value is PasskeySummary {
  return isRecord(value) && hasExactKeys(value, ["passkey_id", "label", "rp_id", "created_at"]) &&
    typeof value.passkey_id === "string" && /^psk_[0-9a-f]{32}$/.test(value.passkey_id) &&
    typeof value.label === "string" && value.label.length > 0 && value.label.trim() === value.label &&
    !/\p{Cc}/u.test(value.label) && [...value.label].length <= 48 &&
    typeof value.rp_id === "string" && /^[a-z0-9.-]{1,253}$/.test(value.rp_id) &&
    typeof value.created_at === "string" && isUtcTimestamp(value.created_at);
}

function isPasskeySite(site: unknown): site is SignInOptions["passkey_site"] {
  return site === "localhost" || site === "https" || site === "disabled";
}

const countKeys = ["rooms", "messages", "drafts", "invitations", "members"];
function testBedPreview(raw: string): TestBedPreview {
  const { parsed, exactIntegers } = parseStrictJsonPayload(raw, 512, { integerKeys: new Set(countKeys) });
  if (!isRecord(parsed) || !hasExactKeys(parsed, ["revision", "busy", ...countKeys]) ||
      typeof parsed.revision !== "string" || !/^[a-f0-9]{32}$/.test(parsed.revision) || typeof parsed.busy !== "boolean" ||
      !countKeys.every((key) => {
        const count = exactIntegers.get(key);
        return count !== undefined && count === parsed[key] && count >= 0 && count <= 4294967295;
      })) throw new ApiPayloadError();
  return parsed as TestBedPreview;
}

function security(value: unknown): AccountSecurity {
  if (!isRecord(value) || !hasExactKeys(value, ["email", "email_enabled", "passkey_site", "verification", "passkeys",
      ...(value.test_bed === true ? ["test_bed"] : [])]) ||
      !isPasskeySite(value.passkey_site) ||
      typeof value.email_enabled !== "boolean" ||
      !(value.email === null || (typeof value.email === "string" && value.email.length <= 254 && /^[^@\s]+@[^@\s]+$/.test(value.email))) ||
      !(value.verification === "email" || value.verification === "confirmed" || value.verification === "password") ||
      (value.email_enabled && value.email !== null) !== (value.verification !== "password") ||
      !Array.isArray(value.passkeys) || value.passkeys.length > 8 || !value.passkeys.every(isPasskey) ||
      new Set(value.passkeys.map((p) => p.passkey_id)).size !== value.passkeys.length) throw new ApiPayloadError();
  return {
    email_enabled: value.email_enabled, passkey_site: value.passkey_site, email: value.email,
    passkeys: value.passkeys, verification: value.verification,
    ...(value.test_bed === true ? { test_bed: true } : {}),
  };
}

const challengeKeys = ["flow_id", "challenge", "rp_id"];
function validChallenge(data: unknown): data is Data["PasskeyChallenge"] {
  return isRecord(data) && typeof data.flow_id === "string" && /^flow_[a-f0-9]{32}$/.test(data.flow_id) &&
    typeof data.challenge === "string" && /^[A-Za-z0-9_-]{43}$/.test(data.challenge) && data.rp_id === location.hostname;
}

function isCreation(data: unknown): data is Data["PasskeyCreation"] {
  return isRecord(data) &&
    hasExactKeys(data, [...challengeKeys, "user_handle", "username", "display_name", "algorithms", "exclude_ids"]) &&
    typeof data.user_handle === "string" && /^[A-Za-z0-9_-]{43}$/.test(data.user_handle) &&
    typeof data.username === "string" && /^[a-z][a-z0-9_-]{2,31}$/.test(data.username) &&
    typeof data.display_name === "string" && !!data.display_name.trim() && [...data.display_name].length <= 80 &&
    Array.isArray(data.algorithms) && data.algorithms.length > 0 && new Set(data.algorithms).size === data.algorithms.length &&
    data.algorithms.every((alg) => alg === -7 || alg === -8) &&
    Array.isArray(data.exclude_ids) && data.exclude_ids.length <= 8 && new Set(data.exclude_ids).size === data.exclude_ids.length &&
    data.exclude_ids.every((id) => typeof id === "string" && /^[A-Za-z0-9_-]{1,1400}$/.test(id)) && validChallenge(data);
}

export function accountAccessApi(send: Send) {
  async function done(path: string, data: unknown, signal?: AbortSignal) {
    const result = parse(await send(path, "POST", data, signal));
    if (!isRecord(result) || !hasExactKeys(result, ["ok"]) || result.ok !== true) throw new ApiPayloadError();
  }
  async function deliver(path: string, data: unknown, signal?: AbortSignal): Promise<Delivery> {
    const result = parse(await send(path, "POST", data, signal));
    if (!isRecord(result) || !hasExactKeys(result, ["delivery"]) ||
        !(result.delivery === "accepted" || result.delivery === "failed" || result.delivery === "limited")) throw new ApiPayloadError();
    return result.delivery;
  }
  return {
    async signInOptions(signal: AbortSignal): Promise<SignInOptions> {
      const data = parse(await send("session/options", "GET", undefined, signal));
      if (!isRecord(data) || !hasExactKeys(data, ["email_enabled", "passkey_site"]) ||
          typeof data.email_enabled !== "boolean" || !isPasskeySite(data.passkey_site)) throw new ApiPayloadError();
      return { email_enabled: data.email_enabled, passkey_site: data.passkey_site };
    },
    async security(signal?: AbortSignal) {
      return security(parse(await send("session/security", "GET", undefined, signal)));
    },
    async testBedPreview(signal: AbortSignal) {
      return testBedPreview(await send("accounts/test-bed", "GET", undefined, signal));
    },
    resetTestBed: (data: TestBedReset, signal: AbortSignal) => done("accounts/test-bed", data, signal),
    async accessRequests(signal: AbortSignal): Promise<AccessRequestList> {
      const data = parse(await send("accounts/requests", "GET", undefined, signal));
      if (!isRecord(data) || !hasExactKeys(data, ["enabled", "requests"]) || typeof data.enabled !== "boolean" ||
          !Array.isArray(data.requests) || data.requests.length > 100 || !data.requests.every(isPendingRequest) ||
          new Set(data.requests.map(item => item.request_id)).size !== data.requests.length ||
          new Set(data.requests.map(item => item.email.toLowerCase())).size !== data.requests.length) throw new ApiPayloadError();
      return { enabled: data.enabled, requests: data.requests };
    },
    approveRequest: (data: Data["AccessRequestApproval"]) => deliver("accounts/requests/approve", data),
    declineRequest: (request_id: string) => done("accounts/requests/decline", { request_id }),
    async mailDirectory(signal?: AbortSignal): Promise<AccountMail> {
      const data = parse(await send("accounts/mail", "GET", undefined, signal));
      if (!isRecord(data) || !hasExactKeys(data, ["email_enabled", "setup", "verified"]) ||
          typeof data.email_enabled !== "boolean" || !Array.isArray(data.setup) || !data.setup.every(isIdentifier) ||
          !Array.isArray(data.verified) || !data.verified.every(isIdentifier) ||
          new Set([...data.setup, ...data.verified]).size !== data.setup.length + data.verified.length) throw new ApiPayloadError();
      return { email_enabled: data.email_enabled, setup: data.setup, verified: data.verified };
    },
    async signInWithPasskey(signal: AbortSignal) {
      const options = parse(await send("session/passkey/start", "POST", {}, signal));
      if (!validChallenge(options) || !hasExactKeys(options, challengeKeys)) throw new ApiPayloadError();
      const proof = await useDevicePasskey(options, signal);
      return parseNightWireSessionText(await send("session/passkey/finish", "POST", proof, signal));
    },
    async registerPasskey(data: Data["PasskeyRegister"], signal: AbortSignal) {
      const options = parse(await send("session/passkeys/register", "POST", data, signal));
      if (!isCreation(options)) throw new ApiPayloadError();
      await done("session/passkeys/confirm", await createDevicePasskey(options, signal), signal);
    },
    removePasskey: (data: Data["PasskeyRemove"]) => done("session/passkeys/remove", data),
    startEmail: (data: Data["EmailStart"]) => deliver("session/email/start", data),
    confirmEmail: (verification_code: string) => done("session/email/confirm", { verification_code }),
    removeEmail: (data: Data["EmailRemove"]) => done("session/email/remove", data),
    startVerification: (signal?: AbortSignal) => deliver("session/elevation/start", {}, signal),
    confirmVerification: (verification_code: string, signal?: AbortSignal) => done("session/elevation/confirm", { verification_code }, signal),
    requestRecovery: (username: string) => done("session/recovery/request", { username }),
    completeRecovery: (data: Data["RecoveryComplete"]) => done("session/recovery/complete", data),
    inviteAccount: (data: Data["AccountInvite"]) => deliver("accounts/invite", data),
    resendSetup: (principal_id: string) => deliver("accounts/resend", { principal_id }),
    emailInvitation: (invitation_id: string) => deliver("invitations/email", { invitation_id }),
  };
}
