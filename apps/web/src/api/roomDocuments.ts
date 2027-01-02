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

export type DocumentScope = ContractSchemas["DocumentScope"];
export type DocumentKind = ContractSchemas["DocumentKind"];
export type DocumentExtractionStatus = ContractSchemas["DocumentExtractionStatus"];
export type DocumentUploadRequest = ContractSchemas["DocumentUploadRequest"];
export type DocumentRecord = ContractSchemas["DocumentRecord"];
export type DocumentListResponse = ContractSchemas["DocumentListResponse"];
export type DocumentExcerpt = ContractSchemas["DocumentExcerpt"];
export type DocumentExcerptListResponse = ContractSchemas["DocumentExcerptListResponse"];
export type DocumentDeleteResult = ContractSchemas["DocumentDeleteResult"];

export type AllowedDocumentMimeType = DocumentUploadRequest["mime_type"];

export const MAX_DOCUMENT_BYTES = 25 * 1024 * 1024;
export const DOCUMENT_ACCEPT_ATTR =
  ".pdf,.csv,.md,.markdown,.txt,application/pdf,text/csv,text/markdown,text/plain";

const MAX_DOCUMENT_RESPONSE_BYTES = 4 * 1024 * 1024;
const ROOM_ID_PATTERN = /^room_[a-z0-9][a-z0-9_.-]*$/;
const DOC_ID_PATTERN = /^doc_[a-z0-9][a-z0-9_.-]*$/;
const ID_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const SHA256_PATTERN = /^[0-9a-f]{64}$/;
const SCOPES: ReadonlySet<string> = new Set(["owner_private", "room_shared"]);
const KINDS: ReadonlySet<string> = new Set(["pdf", "csv", "markdown", "plain_text"]);
const EXTRACTION_STATUSES: ReadonlySet<string> = new Set(["extracted", "image_only_no_text"]);
const MIME_TYPES: ReadonlySet<string> = new Set([
  "application/pdf",
  "text/csv",
  "text/markdown",
  "text/plain",
]);

export class RoomDocumentApiError extends Error {
  readonly status: number;
  readonly detail: string;

  constructor(status: number, detail: string) {
    super(detail || `Document request failed (HTTP ${status})`);
    this.name = "RoomDocumentApiError";
    this.status = status;
    this.detail = detail;
  }
}

export interface RoomDocumentsApiClient {
  list(roomId: string, signal?: AbortSignal): Promise<DocumentListResponse>;
  upload(
    roomId: string,
    request: DocumentUploadRequest,
    signal?: AbortSignal,
  ): Promise<DocumentRecord>;
  excerpts(
    roomId: string,
    documentId: string,
    options?: { readonly pageOrRow?: number; readonly q?: string },
    signal?: AbortSignal,
  ): Promise<DocumentExcerptListResponse>;
  remove(
    roomId: string,
    documentId: string,
    signal?: AbortSignal,
  ): Promise<DocumentDeleteResult>;
}

/** Infer a contract-approved MIME type from a browser File's MIME type or extension. */
export function inferDocumentMimeType(file: Pick<File, "name" | "type">): AllowedDocumentMimeType | null {
  const mime = file.type.split(";", 1)[0]?.trim().toLowerCase() ?? "";
  if (MIME_TYPES.has(mime)) {
    return mime as AllowedDocumentMimeType;
  }
  const lowerName = file.name.trim().toLowerCase();
  if (lowerName.endsWith(".pdf")) return "application/pdf";
  if (lowerName.endsWith(".csv")) return "text/csv";
  if (lowerName.endsWith(".md") || lowerName.endsWith(".markdown")) return "text/markdown";
  if (lowerName.endsWith(".txt")) return "text/plain";
  return null;
}

function isNonNegativeInt(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

export function isDocumentRecord(value: unknown): value is DocumentRecord {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "document_id",
        "room_id",
        "owner_principal_id",
        "filename",
        "mime_type",
        "kind",
        "scope",
        "sha256",
        "byte_size",
        "extraction_status",
        "unit_count",
        "chunk_count",
        "license_class",
        "warnings",
        "created_at",
      ],
      [],
    ) &&
    typeof value.document_id === "string" &&
    DOC_ID_PATTERN.test(value.document_id) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    typeof value.owner_principal_id === "string" &&
    ID_PATTERN.test(value.owner_principal_id) &&
    typeof value.filename === "string" &&
    value.filename.length > 0 &&
    value.filename.length <= 160 &&
    typeof value.mime_type === "string" &&
    MIME_TYPES.has(value.mime_type) &&
    typeof value.kind === "string" &&
    KINDS.has(value.kind) &&
    typeof value.scope === "string" &&
    SCOPES.has(value.scope) &&
    typeof value.sha256 === "string" &&
    SHA256_PATTERN.test(value.sha256) &&
    isNonNegativeInt(value.byte_size) &&
    value.byte_size >= 1 &&
    value.byte_size <= MAX_DOCUMENT_BYTES &&
    typeof value.extraction_status === "string" &&
    EXTRACTION_STATUSES.has(value.extraction_status) &&
    isNonNegativeInt(value.unit_count) &&
    isNonNegativeInt(value.chunk_count) &&
    value.license_class === "user_supplied" &&
    Array.isArray(value.warnings) &&
    value.warnings.length <= 16 &&
    value.warnings.every((w) => typeof w === "string" && w.length > 0) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at)
  );
}

function isDocumentListResponse(value: unknown): value is DocumentListResponse {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["room_id", "items", "vault_used_bytes", "vault_cap_bytes"], []) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    Array.isArray(value.items) &&
    value.items.length <= 500 &&
    value.items.every(isDocumentRecord) &&
    isNonNegativeInt(value.vault_used_bytes) &&
    isNonNegativeInt(value.vault_cap_bytes) &&
    value.vault_cap_bytes >= 1
  );
}

function isDocumentExcerpt(value: unknown): value is DocumentExcerpt {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "chunk_seq",
        "page_or_row",
        "locator_label",
        "section_title",
        "char_start",
        "char_end",
        "text",
        "citation_id",
      ],
      [],
    ) &&
    isNonNegativeInt(value.chunk_seq) &&
    isNonNegativeInt(value.page_or_row) &&
    value.page_or_row >= 1 &&
    typeof value.locator_label === "string" &&
    value.locator_label.length >= 1 &&
    value.locator_label.length <= 24 &&
    (value.section_title === null || typeof value.section_title === "string") &&
    isNonNegativeInt(value.char_start) &&
    isNonNegativeInt(value.char_end) &&
    typeof value.text === "string" &&
    value.text.length >= 1 &&
    typeof value.citation_id === "string" &&
    value.citation_id.length >= 5
  );
}

function isDocumentExcerptListResponse(value: unknown): value is DocumentExcerptListResponse {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "document_id",
        "room_id",
        "scope",
        "filename",
        "extraction_status",
        "license_class",
        "excerpts",
      ],
      [],
    ) &&
    typeof value.document_id === "string" &&
    DOC_ID_PATTERN.test(value.document_id) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    typeof value.scope === "string" &&
    SCOPES.has(value.scope) &&
    typeof value.filename === "string" &&
    value.filename.length > 0 &&
    typeof value.extraction_status === "string" &&
    EXTRACTION_STATUSES.has(value.extraction_status) &&
    value.license_class === "user_supplied" &&
    Array.isArray(value.excerpts) &&
    value.excerpts.length <= 500 &&
    value.excerpts.every(isDocumentExcerpt)
  );
}

function isDocumentDeleteResult(value: unknown): value is DocumentDeleteResult {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["document_id", "room_id", "deleted", "blob_unlinked", "vault_used_bytes"],
      [],
    ) &&
    typeof value.document_id === "string" &&
    DOC_ID_PATTERN.test(value.document_id) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    typeof value.deleted === "boolean" &&
    typeof value.blob_unlinked === "boolean" &&
    isNonNegativeInt(value.vault_used_bytes)
  );
}

async function readProblemOrThrow(response: Response): Promise<never> {
  if (hasMediaType(response.headers.get("content-type"), "application/problem+json")) {
    const text = await readBoundedResponseText(response, MAX_DOCUMENT_RESPONSE_BYTES);
    try {
      const raw = parseStrictJsonPayload(text, MAX_DOCUMENT_RESPONSE_BYTES, {
        integerKeys: new Set<string>(),
      }).parsed;
      if (isRecord(raw) && typeof raw.detail === "string" && raw.detail.length > 0) {
        throw new RoomDocumentApiError(response.status, raw.detail);
      }
      if (isRecord(raw) && typeof raw.title === "string" && raw.title.length > 0) {
        throw new RoomDocumentApiError(response.status, raw.title);
      }
    } catch (err) {
      if (err instanceof RoomDocumentApiError) throw err;
    }
    throw await parseProblemResponse(
      new Response(text, { status: response.status, headers: response.headers }),
    );
  }
  throw new RoomDocumentApiError(
    response.status,
    `Document request failed (HTTP ${response.status})`,
  );
}

async function parseJsonOrThrow<T>(
  response: Response,
  validator: (value: unknown) => value is T,
): Promise<T> {
  if (!response.ok) {
    return readProblemOrThrow(response);
  }
  if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
    throw new ApiPayloadError();
  }
  const text = await readBoundedResponseText(response, MAX_DOCUMENT_RESPONSE_BYTES);
  const parsed = parseStrictJsonPayload(text, MAX_DOCUMENT_RESPONSE_BYTES, {
    integerKeys: new Set<string>(),
  }).parsed;
  if (!validator(parsed)) {
    throw new ApiPayloadError();
  }
  return parsed;
}

export function createRoomDocumentsClient(
  fetchImpl: FetchImplementation = fetch,
): RoomDocumentsApiClient {
  return {
    async list(roomId, signal) {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new RoomDocumentApiError(400, "Choose a valid room before loading documents.");
      }
      const response = await fetchImpl(
        `/api/v1/rooms/${encodeURIComponent(roomId)}/documents`,
        {
          method: "GET",
          credentials: "same-origin",
          cache: "no-store",
          signal,
          headers: { Accept: "application/json, application/problem+json" },
        },
      );
      return parseJsonOrThrow(response, isDocumentListResponse);
    },

    async upload(roomId, request, signal) {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new RoomDocumentApiError(400, "Choose a valid room before uploading a document.");
      }
      const response = await fetchImpl(
        `/api/v1/rooms/${encodeURIComponent(roomId)}/documents`,
        {
          method: "POST",
          credentials: "same-origin",
          cache: "no-store",
          signal,
          headers: {
            Accept: "application/json, application/problem+json",
            "Content-Type": "application/json",
          },
          body: JSON.stringify(request),
        },
      );
      return parseJsonOrThrow(response, isDocumentRecord);
    },

    async excerpts(roomId, documentId, options, signal) {
      if (!ROOM_ID_PATTERN.test(roomId) || !DOC_ID_PATTERN.test(documentId)) {
        throw new RoomDocumentApiError(400, "Invalid room or document identifier.");
      }
      const params = new URLSearchParams();
      if (options?.pageOrRow !== undefined) {
        params.set("page_or_row", String(options.pageOrRow));
      }
      if (options?.q !== undefined && options.q.trim().length > 0) {
        params.set("q", options.q.trim());
      }
      const suffix = params.toString().length > 0 ? `?${params.toString()}` : "";
      const response = await fetchImpl(
        `/api/v1/rooms/${encodeURIComponent(roomId)}/documents/${encodeURIComponent(documentId)}/excerpts${suffix}`,
        {
          method: "GET",
          credentials: "same-origin",
          cache: "no-store",
          signal,
          headers: { Accept: "application/json, application/problem+json" },
        },
      );
      return parseJsonOrThrow(response, isDocumentExcerptListResponse);
    },

    async remove(roomId, documentId, signal) {
      if (!ROOM_ID_PATTERN.test(roomId) || !DOC_ID_PATTERN.test(documentId)) {
        throw new RoomDocumentApiError(400, "Invalid room or document identifier.");
      }
      const response = await fetchImpl(
        `/api/v1/rooms/${encodeURIComponent(roomId)}/documents/${encodeURIComponent(documentId)}`,
        {
          method: "DELETE",
          credentials: "same-origin",
          cache: "no-store",
          signal,
          headers: { Accept: "application/json, application/problem+json" },
        },
      );
      return parseJsonOrThrow(response, isDocumentDeleteResult);
    },
  };
}
