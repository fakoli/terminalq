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

export type ChartSnapshotRequest = ContractSchemas["ChartSnapshotRequest"];
export type ChartSnapshotCard = ContractSchemas["ChartSnapshotCard"];
export type ChartSnapshotView = ContractSchemas["ChartSnapshotView"];
export type ChartSnapshotMetricRow = ContractSchemas["ChartSnapshotMetricRow"];
export type ChartSnapshotSeriesPreview = ContractSchemas["ChartSnapshotSeriesPreview"];

export class ChartSnapshotApiError extends Error {
  readonly status: number;
  readonly detail: string;

  constructor(status: number, detail: string) {
    super(detail || `Chart snapshot request failed (HTTP ${status})`);
    this.name = "ChartSnapshotApiError";
    this.status = status;
    this.detail = detail;
  }
}

export interface ChartSnapshotApiClient {
  pin(
    roomId: string,
    request: ChartSnapshotRequest,
    signal?: AbortSignal,
  ): Promise<ChartSnapshotCard>;
}

const MAX_SNAPSHOT_RESPONSE_BYTES = 256 * 1024;
const ROOM_ID_PATTERN = /^room_[a-z0-9][a-z0-9_.-]*$/;
const ID_PATTERN = /^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$/;
const VIEWS: ReadonlySet<string> = new Set([
  "price_technicals",
  "compare",
  "yield_curve",
  "book_vs_caps",
]);
const TONES: ReadonlySet<string> = new Set([
  "neutral",
  "positive",
  "negative",
  "warning",
]);
const DISCLOSURE_STATUSES: ReadonlySet<string> = new Set([
  "not_required",
  "approved",
  "pending_approval",
]);

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isMetricRow(value: unknown): value is ChartSnapshotMetricRow {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["label", "value_display"], ["tone"]) &&
    typeof value.label === "string" &&
    value.label.length > 0 &&
    typeof value.value_display === "string" &&
    value.value_display.length > 0 &&
    (value.tone === undefined ||
      (typeof value.tone === "string" && TONES.has(value.tone)))
  );
}

function isSeriesPoint(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["x_label", "y_value"], []) &&
    typeof value.x_label === "string" &&
    value.x_label.length > 0 &&
    isFiniteNumber(value.y_value)
  );
}

function isSeriesPreview(value: unknown): value is ChartSnapshotSeriesPreview {
  return (
    isRecord(value) &&
    hasAllowedKeys(value, ["series_label", "points"], []) &&
    typeof value.series_label === "string" &&
    value.series_label.length > 0 &&
    Array.isArray(value.points) &&
    value.points.length <= 370 &&
    value.points.every(isSeriesPoint)
  );
}

function isAttribution(value: unknown): boolean {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      ["provider_id", "license_class", "redistribution_allowed", "attribution_text", "observed_at"],
      ["source_url"],
    ) &&
    typeof value.provider_id === "string" &&
    value.provider_id.length > 0 &&
    typeof value.license_class === "string" &&
    value.license_class.length > 0 &&
    typeof value.redistribution_allowed === "boolean" &&
    typeof value.attribution_text === "string" &&
    value.attribution_text.length > 0 &&
    (value.source_url === undefined || value.source_url === null || typeof value.source_url === "string") &&
    typeof value.observed_at === "string" &&
    isUtcTimestamp(value.observed_at)
  );
}

export function isChartSnapshotCard(value: unknown): value is ChartSnapshotCard {
  return (
    isRecord(value) &&
    hasAllowedKeys(
      value,
      [
        "snapshot_id",
        "room_id",
        "contribution_id",
        "view",
        "title",
        "subtitle",
        "summary_metrics",
        "series_preview",
        "formula_ids",
        "source_attributions",
        "disclaimers",
        "created_at",
        "disclosure_status",
        "disclosure_id",
      ],
      [],
    ) &&
    typeof value.snapshot_id === "string" &&
    ID_PATTERN.test(value.snapshot_id) &&
    typeof value.room_id === "string" &&
    ROOM_ID_PATTERN.test(value.room_id) &&
    (value.contribution_id === null ||
      (typeof value.contribution_id === "string" && ID_PATTERN.test(value.contribution_id))) &&
    typeof value.view === "string" &&
    VIEWS.has(value.view) &&
    typeof value.title === "string" &&
    value.title.length > 0 &&
    typeof value.subtitle === "string" &&
    Array.isArray(value.summary_metrics) &&
    value.summary_metrics.length <= 24 &&
    value.summary_metrics.every(isMetricRow) &&
    Array.isArray(value.series_preview) &&
    value.series_preview.length <= 5 &&
    value.series_preview.every(isSeriesPreview) &&
    Array.isArray(value.formula_ids) &&
    value.formula_ids.length <= 16 &&
    value.formula_ids.every((id) => typeof id === "string" && id.length > 0) &&
    Array.isArray(value.source_attributions) &&
    value.source_attributions.every(isAttribution) &&
    Array.isArray(value.disclaimers) &&
    value.disclaimers.every((d) => typeof d === "string" && d.length > 0) &&
    typeof value.created_at === "string" &&
    isUtcTimestamp(value.created_at) &&
    typeof value.disclosure_status === "string" &&
    DISCLOSURE_STATUSES.has(value.disclosure_status) &&
    (value.disclosure_id === null ||
      (typeof value.disclosure_id === "string" && ID_PATTERN.test(value.disclosure_id)))
  );
}

export function createChartSnapshotClient(
  fetchImpl: FetchImplementation = fetch,
): ChartSnapshotApiClient {
  return {
    async pin(roomId, request, signal) {
      if (!ROOM_ID_PATTERN.test(roomId)) {
        throw new ChartSnapshotApiError(400, "Choose a valid room before pinning a snapshot.");
      }
      const response = await fetchImpl(
        `/api/v1/rooms/${encodeURIComponent(roomId)}/chart-snapshots`,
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
      if (!response.ok) {
        if (hasMediaType(response.headers.get("content-type"), "application/problem+json")) {
          const text = await readBoundedResponseText(response, MAX_SNAPSHOT_RESPONSE_BYTES);
          try {
            const raw = parseStrictJsonPayload(text, MAX_SNAPSHOT_RESPONSE_BYTES, {
              integerKeys: new Set<string>(),
            }).parsed;
            if (isRecord(raw) && typeof raw.detail === "string" && raw.detail.length > 0) {
              throw new ChartSnapshotApiError(response.status, raw.detail);
            }
          } catch (err) {
            if (err instanceof ChartSnapshotApiError) throw err;
          }
          throw await parseProblemResponse(
            new Response(text, { status: response.status, headers: response.headers }),
          );
        }
        throw new ChartSnapshotApiError(
          response.status,
          `Chart snapshot request failed (HTTP ${response.status})`,
        );
      }
      if (!hasMediaType(response.headers.get("content-type"), "application/json")) {
        throw new ApiPayloadError();
      }
      const text = await readBoundedResponseText(response, MAX_SNAPSHOT_RESPONSE_BYTES);
      const parsed = parseStrictJsonPayload(text, MAX_SNAPSHOT_RESPONSE_BYTES, {
        integerKeys: new Set<string>(),
      }).parsed;
      if (!isChartSnapshotCard(parsed)) {
        throw new ApiPayloadError();
      }
      return parsed;
    },
  };
}
