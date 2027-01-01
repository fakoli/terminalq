import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  PROBLEM_MEDIA_TYPE,
  hasExactKeys,
  hasMediaType,
  isRecord,
  parseProblemText,
  type ContractSchemas,
  type FetchImplementation,
} from "./client";

export type VoiceStatus = ContractSchemas["VoiceStatus"];
export type VoiceTranscribeResult = ContractSchemas["VoiceTranscribeResult"];

export interface VoiceClientOptions {
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
}

function buildUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, "")}/${path.replace(/^\//, "")}`;
}

function isVoiceStatusShape(value: unknown): value is VoiceStatus {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["configured", "mode", "cleanup_enabled"]) &&
    typeof value.configured === "boolean" &&
    (value.mode === "synthetic" || value.mode === "live") &&
    typeof value.cleanup_enabled === "boolean"
  );
}

function isVoiceTranscribeResultShape(value: unknown): value is VoiceTranscribeResult {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["text", "raw_text", "cleaned"]) &&
    typeof value.text === "string" &&
    typeof value.raw_text === "string" &&
    typeof value.cleaned === "boolean"
  );
}

async function parseError(response: Response): Promise<Error> {
  const contentType = response.headers.get("content-type");
  const text = await response.text().catch(() => "");
  if (hasMediaType(contentType, PROBLEM_MEDIA_TYPE)) {
    const problem = parseProblemText(text, response.status);
    if (problem) {
      return new ApiProblemError(problem);
    }
  }
  return new ApiResponseError(
    response.status,
    `Voice request failed with status ${response.status}.`,
  );
}

export async function fetchVoiceStatus(
  options: VoiceClientOptions = {},
  signal?: AbortSignal,
): Promise<VoiceStatus> {
  const fetchImpl = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);
  const url = buildUrl(options.baseUrl ?? "/api/v1", "voice/status");
  const response = await fetchImpl(url, {
    method: "GET",
    credentials: "same-origin",
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  const data: unknown = await response.json();
  if (!isVoiceStatusShape(data)) {
    throw new ApiPayloadError();
  }
  return data;
}

export async function transcribeVoiceWav(
  wavBytes: Uint8Array,
  params: { readonly preview?: boolean; readonly cleanup?: boolean },
  options: VoiceClientOptions = {},
  signal?: AbortSignal,
): Promise<VoiceTranscribeResult> {
  const fetchImpl = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);
  const qs = new URLSearchParams();
  if (params.preview) {
    qs.set("preview", "1");
  }
  if (params.cleanup) {
    qs.set("cleanup", "1");
  }
  const suffix = qs.toString() ? `voice/transcribe?${qs.toString()}` : "voice/transcribe";
  const url = buildUrl(options.baseUrl ?? "/api/v1", suffix);
  const copy = new Uint8Array(wavBytes.byteLength);
  copy.set(wavBytes);
  const blob = new Blob([copy], { type: "audio/wav" });
  const response = await fetchImpl(url, {
    method: "POST",
    credentials: "same-origin",
    headers: {
      "Content-Type": "audio/wav",
      Accept: "application/json",
    },
    body: blob,
    signal,
  });
  if (!response.ok) {
    throw await parseError(response);
  }
  const data: unknown = await response.json();
  if (!isVoiceTranscribeResultShape(data)) {
    throw new ApiPayloadError();
  }
  return data;
}
