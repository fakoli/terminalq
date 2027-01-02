import {
  ApiPayloadError,
  hasAllowedKeys,
  hasMediaType,
  isRecord,
  isUtcTimestamp,
  parseProblemResponse,
  type ContractSchemas,
  type FetchImplementation,
} from "./client";
import { parseStrictJsonPayload, readBoundedResponseText } from "../nightwire/api";

export type CompiledBriefRedactionMode = ContractSchemas["CompiledBriefRedactionMode"];
export type CompiledBriefKeyNumber = ContractSchemas["CompiledBriefKeyNumber"];
export type CompiledBriefCitation = ContractSchemas["CompiledBriefCitation"];
export type CompiledBriefCompileRequest = ContractSchemas["CompiledBriefCompileRequest"];
export type CompiledBrief = ContractSchemas["CompiledBrief"];
export type CompiledBriefListResponse = ContractSchemas["CompiledBriefListResponse"];

export interface CompiledBriefMarkdownDownload {
  readonly filename: string;
  readonly markdown: string;
}

export class CompiledBriefsApiError extends Error {
  readonly status: number;
  readonly detail: string;

  constructor(status: number, detail: string) {
    super(detail || `Compiled briefs request failed (HTTP ${status})`);
    this.name = "CompiledBriefsApiError";
    this.status = status;
    this.detail = detail;
  }
}

export interface CompiledBriefsApiClient {
  list(roomId: string, signal?: AbortSignal): Promise<CompiledBriefListResponse>;
  compile(
    roomId: string,
    request?: CompiledBriefCompileRequest,
    signal?: AbortSignal,
  ): Promise<CompiledBrief>;
  downloadMarkdown(
    roomId: string,
    briefId: string,
    signal?: AbortSignal,
  ): Promise<CompiledBriefMarkdownDownload>;
}

const MAX_BRIEFS_RESPONSE_BYTES = 512 * 1024;
const MAX_MARKDOWN_RESPONSE_BYTES = 512 * 1024;
const ROOM_ID_PATTERN = /^room_[a-z0-9][a-z0-9_.-]*$/;
const BRIEF_ID_PATTERN = /^brief_[a-z0-9][a-z0-9_.-]*$/;
const ID_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const TICKER_PATTERN = /^[A-Z0-9][A-Z0-9.-]{0,15}$/;
const MARKDOWN_URL_PATTERN =
  /^\/api\/v1\/rooms\/[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*\/briefs\/[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*\/markdown$/;
const SAFE_DISPOSITION_FILENAME = /filename="([A-Za-z0-9._-]+\.md)"/;

const VISIBILITIES: ReadonlySet<string> = new Set(["owner_private", "shared"]);
const REDACTION_MODES: ReadonlySet<string> = new Set([
  "owner_private_excluded",
  "approved_disclosure_included",
  "owner_room_unredacted",
]);
const LICENSE_CLASSES: ReadonlySet<string> = new Set([
  "open_government",
  "open_reference",
  "personal_free_tier",
  "byo_commercial",
  "user_supplied",
]);
const BRIEF_INTEGER_KEYS = new Set(["version", "source_watermark_seq", "total"]);

function isStringArray(value: unknown, maxItems: number): value is string[] {
  return (
    Array.isArray(value) &&
    value.length <= maxItems &&
    value.every((item) => typeof item === "string" && item.length > 0)
  );
}

function isKeyNumber(value: unknown): value is CompiledBriefKeyNumber {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["metric", "value_display", "as_of", "source_label", "citation_id"]) &&
    typeof value.metric === "string" &&
    value.metric.length > 0 &&
    typeof value.value_display === "string" &&
    value.value_display.length > 0 &&
    (value.as_of === undefined || value.as_of === null || typeof value.as_of === "string") &&
    typeof value.source_label === "string" &&
    value.source_label.length > 0 &&
    (value.citation_id === undefined ||
      value.citation_id === null ||
      typeof value.citation_id === "string")
  );
}

function isCitation(value: unknown): value is CompiledBriefCitation {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, [
      "citation_id",
      "title",
      "source_label",
      "provider_id",
      "locator",
      "source_url",
      "license_class",
      "redistribution_allowed",
      "observed_at",
    ]) &&
    typeof value.citation_id === "string" &&
    value.citation_id.length > 0 &&
    typeof value.title === "string" &&
    value.title.length > 0 &&
    typeof value.source_label === "string" &&
    value.source_label.length > 0 &&
    (value.provider_id === undefined ||
      value.provider_id === null ||
      typeof value.provider_id === "string") &&
    (value.locator === undefined || value.locator === null || typeof value.locator === "string") &&
    (value.source_url === undefined ||
      value.source_url === null ||
      typeof value.source_url === "string") &&
    typeof value.license_class === "string" &&
    LICENSE_CLASSES.has(value.license_class) &&
    typeof value.redistribution_allowed === "boolean" &&
    (value.observed_at === undefined ||
      value.observed_at === null ||
      (typeof value.observed_at === "string" && isUtcTimestamp(value.observed_at)))
  );
}

function isCompiledBrief(value: unknown): value is CompiledBrief {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, [
      "brief_id",
      "room_id",
      "version",
      "supersedes_brief_id",
      "title",
      "subject_tickers",
      "compiled_by_principal_id",
      "room_visibility",
      "redaction_mode",
      "verdict",
      "stance_label",
      "bull_case",
      "dissent_bear_case",
      "key_numbers",
      "cited_sources",
      "open_risks",
      "disclaimers",
      "source_watermark_seq",
      "markdown_url",
      "compiled_at",
    ]) &&
    typeof value.brief_id === "string" &&
    BRIEF_ID_PATTERN.test(value.brief_id) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    typeof value.version === "number" &&
    Number.isInteger(value.version) &&
    value.version >= 1 &&
    (value.supersedes_brief_id === null ||
      (typeof value.supersedes_brief_id === "string" &&
        BRIEF_ID_PATTERN.test(value.supersedes_brief_id))) &&
    typeof value.title === "string" &&
    value.title.length > 0 &&
    Array.isArray(value.subject_tickers) &&
    value.subject_tickers.length <= 5 &&
    value.subject_tickers.every((t) => typeof t === "string" && TICKER_PATTERN.test(t)) &&
    typeof value.compiled_by_principal_id === "string" &&
    ID_PATTERN.test(value.compiled_by_principal_id) &&
    typeof value.room_visibility === "string" &&
    VISIBILITIES.has(value.room_visibility) &&
    typeof value.redaction_mode === "string" &&
    REDACTION_MODES.has(value.redaction_mode) &&
    typeof value.verdict === "string" &&
    value.verdict.length > 0 &&
    (value.stance_label === null || typeof value.stance_label === "string") &&
    isStringArray(value.bull_case, 20) &&
    isStringArray(value.dissent_bear_case, 20) &&
    Array.isArray(value.key_numbers) &&
    value.key_numbers.length <= 40 &&
    value.key_numbers.every(isKeyNumber) &&
    Array.isArray(value.cited_sources) &&
    value.cited_sources.length <= 64 &&
    value.cited_sources.every(isCitation) &&
    isStringArray(value.open_risks, 20) &&
    isStringArray(value.disclaimers, 16) &&
    value.disclaimers.length >= 1 &&
    typeof value.source_watermark_seq === "number" &&
    Number.isInteger(value.source_watermark_seq) &&
    value.source_watermark_seq >= 0 &&
    typeof value.markdown_url === "string" &&
    MARKDOWN_URL_PATTERN.test(value.markdown_url) &&
    typeof value.compiled_at === "string" &&
    isUtcTimestamp(value.compiled_at)
  );
}

function isCompiledBriefListResponse(value: unknown): value is CompiledBriefListResponse {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["room_id", "items", "total"]) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    Array.isArray(value.items) &&
    value.items.length <= 200 &&
    value.items.every(isCompiledBrief) &&
    typeof value.total === "number" &&
    Number.isInteger(value.total) &&
    value.total >= 0
  );
}

async function throwResponseError(response: Response, fallbackMessage: string): Promise<never> {
  if (hasMediaType(response.headers.get("content-type"), "application/problem+json")) {
    const text = await readBoundedResponseText(response, MAX_BRIEFS_RESPONSE_BYTES);
    try {
      const raw = parseStrictJsonPayload(text, MAX_BRIEFS_RESPONSE_BYTES, {
        integerKeys: new Set<string>(),
      }).parsed;
      if (isRecord(raw) && typeof raw.detail === "string" && raw.detail.length > 0) {
        throw new CompiledBriefsApiError(response.status, raw.detail);
      }
    } catch (err) {
      if (err instanceof CompiledBriefsApiError) throw err;
    }
    throw await parseProblemResponse(
      new Response(text, { status: response.status, headers: response.headers }),
    );
  }
  throw new CompiledBriefsApiError(response.status, fallbackMessage);
}

export function createCompiledBriefsClient(
  fetchImpl: FetchImplementation = fetch,
): CompiledBriefsApiClient {
  return {
    async list(roomId: string, signal?: AbortSignal): Promise<CompiledBriefListResponse> {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new CompiledBriefsApiError(400, "Invalid room identifier.");
      }
      const response = await fetchImpl(`/api/v1/rooms/${encodeURIComponent(roomId)}/briefs`, {
        method: "GET",
        credentials: "same-origin",
        headers: { Accept: "application/json" },
        signal,
      });
      if (!response.ok) {
        return throwResponseError(response, "Unable to load compiled briefs.");
      }
      if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
        throw new ApiPayloadError();
      }
      const rawText = await readBoundedResponseText(response, MAX_BRIEFS_RESPONSE_BYTES);
      const parsed = parseStrictJsonPayload(rawText, MAX_BRIEFS_RESPONSE_BYTES, {
        integerKeys: BRIEF_INTEGER_KEYS,
      }).parsed;
      if (!isCompiledBriefListResponse(parsed)) {
        throw new ApiPayloadError();
      }
      return parsed;
    },

    async compile(
      roomId: string,
      request: CompiledBriefCompileRequest = {},
      signal?: AbortSignal,
    ): Promise<CompiledBrief> {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new CompiledBriefsApiError(400, "Invalid room identifier.");
      }
      const response = await fetchImpl(`/api/v1/rooms/${encodeURIComponent(roomId)}/briefs`, {
        method: "POST",
        credentials: "same-origin",
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
        },
        body: JSON.stringify(request),
        signal,
      });
      if (!response.ok) {
        return throwResponseError(response, "Unable to compile investment brief.");
      }
      if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
        throw new ApiPayloadError();
      }
      const rawText = await readBoundedResponseText(response, MAX_BRIEFS_RESPONSE_BYTES);
      const parsed = parseStrictJsonPayload(rawText, MAX_BRIEFS_RESPONSE_BYTES, {
        integerKeys: BRIEF_INTEGER_KEYS,
      }).parsed;
      if (!isCompiledBrief(parsed)) {
        throw new ApiPayloadError();
      }
      return parsed;
    },

    async downloadMarkdown(
      roomId: string,
      briefId: string,
      signal?: AbortSignal,
    ): Promise<CompiledBriefMarkdownDownload> {
      if (!ROOM_ID_PATTERN.test(roomId) || !BRIEF_ID_PATTERN.test(briefId)) {
        throw new CompiledBriefsApiError(400, "Invalid room or brief identifier.");
      }
      const response = await fetchImpl(
        `/api/v1/rooms/${encodeURIComponent(roomId)}/briefs/${encodeURIComponent(briefId)}/markdown`,
        {
          method: "GET",
          credentials: "same-origin",
          headers: { Accept: "text/markdown" },
          signal,
        },
      );
      if (!response.ok) {
        return throwResponseError(response, "Unable to export compiled brief Markdown.");
      }
      if (!hasMediaType(response.headers.get("content-type"), "text/markdown")) {
        throw new ApiPayloadError();
      }
      const markdown = await readBoundedResponseText(response, MAX_MARKDOWN_RESPONSE_BYTES);
      const disp = response.headers.get("content-disposition") ?? "";
      const match = SAFE_DISPOSITION_FILENAME.exec(disp);
      const filename = match?.[1] ?? `${briefId}.md`;
      return { filename, markdown };
    },
  };
}
