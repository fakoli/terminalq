import {
  ApiPayloadError, hasExactKeys, hasMediaType, isIdentifier, isRecord, isSafeIntegerAtLeast,
  isUtcTimestamp, parseProblemResponse, type FetchImplementation,
} from "./client";
import { parseMarketHistory, type ChartRequest } from "./marketHistory";
import { createRoomsApiClient } from "./rooms";
import { accountAccessApi } from "./accountAccess";
import type { components } from "./schema";
import { parseNightWireSession, parseNightWireSessionText, parseStrictJsonPayload, readBoundedResponseText } from "../nightwire/api";

type Data = components["schemas"];
export type NativeSession = Data["Session"];
export type Account = Data["Account"];
export type Invitation = Data["InvitationInbox"]["invitations"][number];

function isAccount(value: unknown): value is Account {
  return isRecord(value) && hasExactKeys(value, [
    "principal_id", "username", "display_name", "role", "enabled", "must_change", "revision",
  ]) && isIdentifier(value.principal_id) &&
    typeof value.username === "string" && /^[a-z][a-z0-9_-]{2,31}$/.test(value.username) &&
    typeof value.display_name === "string" && value.display_name.trim().length > 0 &&
    [...value.display_name].length <= 80 && (value.role === "owner" || value.role === "member") &&
    typeof value.enabled === "boolean" && typeof value.must_change === "boolean" &&
    isSafeIntegerAtLeast(value.revision, 1);
}

function isInvitation(value: unknown): value is Invitation {
  return isRecord(value) && hasExactKeys(value, [
    "invitation_id", "room_id", "room_title", "room_role", "history_boundary_summary", "expires_at",
  ]) && isIdentifier(value.invitation_id) && isIdentifier(value.room_id) &&
    typeof value.room_title === "string" && typeof value.history_boundary_summary === "string" &&
    (value.room_role === "member" || value.room_role === "viewer") &&
    typeof value.expires_at === "string" && isUtcTimestamp(value.expires_at);
}

const maxBytes = 1024 * 1024;
const integers = new Set(["revision"]);

function parse(raw: string) {
  return parseStrictJsonPayload(raw, maxBytes, { integerKeys: integers }).parsed;
}

function parseAccount(raw: string) {
  const value = parse(raw);
  if (!isAccount(value)) throw new ApiPayloadError();
  return value;
}

function signedOut(raw: string) {
  const value = parse(raw);
  if (!isRecord(value) || !hasExactKeys(value, ["signed_out"]) || value.signed_out !== true) {
    throw new ApiPayloadError();
  }
}

// The public session ID is only a stale-tab precondition. Authentication always uses the cookie.
export function createAccountApi(sessionId?: string) {
  const request: FetchImplementation = (input, init) => {
    const headers = new Headers(init?.headers);
    if (sessionId) headers.set("X-TQ-Session-Id", sessionId);
    return fetch(input, { ...init, headers, credentials: "same-origin", redirect: "error", cache: "no-store" });
  };

  async function send(path: string, method: "GET" | "POST" | "PATCH", body?: unknown, signal?: AbortSignal) {
    const response = await request(`/api/v1/${path}`, {
      method, signal,
      headers: {
        Accept: "application/json, application/problem+json",
        ...(body === undefined ? {} : { "Content-Type": "application/json" }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    if (!response.ok) throw await parseProblemResponse(response);
    if (path === "accounts/test-bed" && response.status !== (method === "GET" ? 200 : 202)) throw new ApiPayloadError();
    if (!hasMediaType(response.headers.get("content-type"), "application/json")) throw new ApiPayloadError();
    return readBoundedResponseText(response, maxBytes);
  }

  return {
    ...accountAccessApi(send),
    rooms: createRoomsApiClient({ fetchImplementation: request }),
    request,
    async marketHistory(query: ChartRequest, signal: AbortSignal) {
      return parseMarketHistory(await send("market/history", "POST", query, signal), query);
    },
    async current(signal?: AbortSignal) {
      return parseNightWireSessionText(await send("session", "GET", undefined, signal));
    },
    async login(data: Data["LoginRequest"]): Promise<Data["LoginResult"]> {
      const result = parse(await send("session/login", "POST", data));
      if (isRecord(result) && hasExactKeys(result, ["change_required"]) && result.change_required === true) {
        return { change_required: true };
      }
      return parseNightWireSession(result);
    },
    async logout() { signedOut(await send("session/logout", "POST")); },
    async changePassword(data: Data["ChangePasswordRequest"]) {
      signedOut(await send("session/password", "POST", data));
    },
    async accounts(signal?: AbortSignal): Promise<Account[]> {
      const result = parse(await send("accounts", "GET", undefined, signal));
      if (!isRecord(result) || !hasExactKeys(result, ["accounts"]) ||
          !Array.isArray(result.accounts) || !result.accounts.every(isAccount)) throw new ApiPayloadError();
      return result.accounts;
    },
    async create(data: Data["AccountCreateRequest"]) {
      return parseAccount(await send("accounts", "POST", data));
    },
    async update(account: Account, change: { enabled: boolean } | { password: string }) {
      const saved = parseAccount(await send(`accounts/${account.principal_id}`, "PATCH", {
        expected_revision: account.revision, ...change,
      }));
      if (saved.principal_id !== account.principal_id) throw new ApiPayloadError();
      return saved;
    },
    async inbox(signal?: AbortSignal): Promise<Invitation[]> {
      const result = parse(await send("invitations", "GET", undefined, signal));
      if (!isRecord(result) || !hasExactKeys(result, ["invitations"]) ||
          !Array.isArray(result.invitations) || !result.invitations.every(isInvitation)) throw new ApiPayloadError();
      return result.invitations;
    },
  };
}

export type AccountApi = ReturnType<typeof createAccountApi>;
