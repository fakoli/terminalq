import type { components } from "../api/schema";

export interface WirePrincipalSummary {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
}

export interface WireParticipant {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
  readonly role: "owner" | "member" | "bot";
  readonly specialty?: string | null;
  readonly status: "active" | "invited" | "removed";
  readonly joined_at: string;
  readonly callsign?: string;
  readonly mark?: string;
  readonly activity?: string | null;
  readonly activity_status?:
    | "ready"
    | "reading"
    | "dissent"
    | "watching"
    | "awaiting_approval"
    | "paused"
    | "unavailable";
}

export interface WireDissentItem {
  readonly dissent_id: string;
  readonly contributor: WirePrincipalSummary;
  readonly label: "challenge" | "objection";
  readonly position: string;
  readonly rationale: string;
  readonly evidence_ids: readonly string[];
}

export interface WireEvidenceItem {
  readonly evidence_id: string;
  readonly room_id: string;
  readonly source_name: string;
  readonly source_kind: "filing" | "market_data" | "portfolio" | "calculation" | "document";
  readonly title: string;
  readonly locator: string;
  readonly excerpt: string;
  readonly observation_time: string;
  readonly retrieved_at: string;
}

export interface WireBriefingArtifact {
  readonly artifact_id: string;
  readonly room_id: string;
  readonly kind: "briefing";
  readonly revision: number;
  readonly created_at: string;
  readonly title: string;
  readonly lede: string;
  readonly version: number;
  readonly status: "current" | "superseded";
  readonly supersedes?: string | null;
  readonly contribution_ids: readonly string[];
  readonly evidence_ids: readonly string[];
}

export interface WireVerdictArtifact {
  readonly artifact_id: string;
  readonly room_id: string;
  readonly kind: "verdict";
  readonly revision: number;
  readonly created_at: string;
  readonly verdict: string;
  readonly verdict_code: string;
  readonly confidence_label: string;
  readonly dissent: readonly WireDissentItem[];
  readonly status: "current" | "superseded";
  readonly stance_label?: string;
  readonly move_summary?: string;
  readonly window_label?: string;
  readonly foot_note?: string;
}

export interface WireContribution {
  readonly contribution_id: string;
  readonly room_id: string;
  readonly order: number;
  readonly author: WirePrincipalSummary;
  readonly kind: "message" | "dispatch" | "synthesis";
  readonly title: string;
  readonly summary: string;
  readonly body: string;
  readonly status: "filing" | "filed" | "superseded";
  readonly stance?: "supports" | "challenges" | "neutral" | null;
  readonly revision: number;
  readonly created_at: string;
  readonly evidence_ids: readonly string[];
  readonly linked_contribution_ids?: readonly string[];
  readonly latency_ms?: number | null;
  readonly latency_display?: string | null;
  readonly dissent?: boolean;
  readonly query?: string | null;
}

export interface WireStarterPrompt {
  readonly starter_id: string;
  readonly label: string;
  readonly prompt: string;
}

export interface WireFilingStep {
  readonly step_id: string;
  readonly label: string;
  readonly status: "pending" | "active" | "complete" | "skipped";
  readonly started_at: string | null;
  readonly completed_at: string | null;
}

export interface WireFilingProgress {
  readonly submission_id: string;
  readonly room_id: string;
  readonly status: "filed" | "unsupported";
  readonly steps: readonly WireFilingStep[];
  readonly started_at: string;
  readonly completed_at: string | null;
  readonly scope_explanation: string | null;
  readonly starter_id?: string | null;
  readonly convened_ms?: number | null;
}

export interface WireProblemFieldError {
  readonly field: string;
  readonly code: string;
  readonly message: string;
}

export interface WireProblem {
  readonly type: string;
  readonly title: string;
  readonly status: number;
  readonly detail: string;
  readonly code: string;
  readonly instance: string;
  readonly errors?: readonly WireProblemFieldError[];
}

export interface WireSnapshotCounts {
  readonly participants: number;
  readonly human_participants: number;
  readonly bot_participants: number;
  readonly contributions: number;
  readonly messages: number;
  readonly dispatches: number;
  readonly syntheses: number;
  readonly evidence_items: number;
  readonly dissent_items: number;
}

// Compile-time contract alignment checks against generated OpenAPI schema.d.ts.
type AssertAssignable<Source, Target> = Source extends Target ? true : never;
export type NightWireSchemaContractChecks = readonly [
  AssertAssignable<components["schemas"]["Participant"], WireParticipant>,
  AssertAssignable<components["schemas"]["Contribution"], WireContribution>,
  AssertAssignable<components["schemas"]["BriefingArtifact"], WireBriefingArtifact>,
  AssertAssignable<components["schemas"]["VerdictArtifact"], WireVerdictArtifact>,
  AssertAssignable<components["schemas"]["DissentItem"], WireDissentItem>,
  AssertAssignable<components["schemas"]["EvidenceItem"], WireEvidenceItem>,
  AssertAssignable<components["schemas"]["StarterPrompt"], WireStarterPrompt>,
  AssertAssignable<components["schemas"]["FilingProgress"], WireFilingProgress>,
  AssertAssignable<components["schemas"]["Problem"], WireProblem>,
  AssertAssignable<components["schemas"]["SnapshotCounts"], WireSnapshotCounts>,
];

const STRICT_ISO_TIMESTAMP_PATTERN =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d{1,9})?)?(Z|[+-]\d{2}:\d{2})$/;

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

function parseStrictUtc(iso: string | null | undefined): Date | null {
  if (!iso) {
    return null;
  }
  const trimmed = iso.trim();
  const match = STRICT_ISO_TIMESTAMP_PATTERN.exec(trimmed);
  if (!match) {
    return null;
  }

  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = match[6] === undefined ? 0 : Number(match[6]);
  const offset = match[7]!;

  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59) {
    return null;
  }

  const calendarCheck = new Date(Date.UTC(year, month - 1, day));
  if (
    calendarCheck.getUTCFullYear() !== year ||
    calendarCheck.getUTCMonth() !== month - 1 ||
    calendarCheck.getUTCDate() !== day
  ) {
    return null;
  }

  if (offset !== "Z") {
    const offsetHour = Number(offset.slice(1, 3));
    const offsetMinute = Number(offset.slice(4, 6));
    if (offsetHour > 23 || offsetMinute > 59) {
      return null;
    }
  }

  const epochMs = Date.parse(trimmed);
  if (!Number.isFinite(epochMs)) {
    return null;
  }
  return new Date(epochMs);
}

/** Format an RFC 3339 timestamp strictly in UTC as `HH:MM:SS UTC`. */
export function formatWireUtcTimestamp(iso: string | null | undefined): string {
  const parsed = parseStrictUtc(iso);
  if (!parsed) {
    return "—";
  }
  return `${pad2(parsed.getUTCHours())}:${pad2(parsed.getUTCMinutes())}:${pad2(parsed.getUTCSeconds())} UTC`;
}

/**
 * Canonical Night Wire mention aliases mapping shorthand role/handle tokens
 * to specialist handles, callsigns, or specialty keywords.
 * Stored in a Map to avoid Object.prototype lookups (e.g. `@constructor`).
 */
const CANONICAL_ROLE_ALIASES: ReadonlyMap<string, readonly string[]> = new Map([
  ["atlas", ["atlas", "chief"]],
  ["chief", ["atlas", "chief"]],
  ["mara", ["macro", "mara"]],
  ["macro", ["macro", "mara"]],
  ["vigil", ["risk", "vigil"]],
  ["risk", ["risk", "vigil"]],
  ["quill", ["quill", "research"]],
  ["research", ["quill", "research"]],
  ["ledger", ["ledger", "data"]],
  ["data", ["ledger", "data"]],
]);

export interface ResolvedEvidenceSet {
  readonly items: readonly WireEvidenceItem[];
  readonly missingIds: readonly string[];
}

/**
 * Deduplicate referenced `evidence_ids` in order of first appearance and split them
 * into resolved `WireEvidenceItem` entries plus explicit missing IDs so broken
 * provenance links are surfaced rather than silently dropped.
 */
export function resolveEvidenceForIds(
  evidenceIds: readonly string[],
  evidence: readonly WireEvidenceItem[],
): ResolvedEvidenceSet {
  if (evidenceIds.length === 0) {
    return { items: [], missingIds: [] };
  }
  const byId = new Map(evidence.map((item) => [item.evidence_id, item]));
  const seen = new Set<string>();
  const items: WireEvidenceItem[] = [];
  const missingIds: string[] = [];

  for (const id of evidenceIds) {
    if (seen.has(id)) {
      continue;
    }
    seen.add(id);
    const matched = byId.get(id);
    if (matched) {
      items.push(matched);
    } else {
      missingIds.push(id);
    }
  }

  return { items, missingIds };
}

const MENTION_PATTERN = /(?:^|[\s([{"'.,;:!?—–-])@([a-zA-Z][a-zA-Z0-9_-]*)(?!\.[a-zA-Z0-9])/g;

function normalizeToken(value: string | null | undefined): string {
  return (value ?? "").trim().replace(/^@+/, "").toLowerCase();
}

/**
 * Extract unique lowercased `@mention` tokens from a prompt in order of first appearance.
 * Email-like tokens (`user@risk.example`) are ignored.
 */
export function extractMentionTokens(prompt: string): string[] {
  if (!prompt) {
    return [];
  }

  const seen = new Set<string>();
  const tokens: string[] = [];

  for (const match of prompt.matchAll(MENTION_PATTERN)) {
    const raw = match[1];
    if (!raw) {
      continue;
    }
    const token = raw.toLowerCase();
    if (!seen.has(token)) {
      seen.add(token);
      tokens.push(token);
    }
  }

  return tokens;
}

function matchesParticipant(participant: WireParticipant, token: string): boolean {
  if (participant.kind !== "bot" || participant.status === "removed") {
    return false;
  }

  const handle = normalizeToken(participant.handle);
  const callsign = normalizeToken(participant.callsign);
  const displayName = normalizeToken(participant.display_name);
  const specialty = (participant.specialty ?? "").trim().toLowerCase();

  if (handle === token || callsign === token || displayName === token) {
    return true;
  }

  const aliases = CANONICAL_ROLE_ALIASES.get(token);
  if (!aliases) {
    return false;
  }

  return aliases.some(
    (alias) =>
      handle === alias ||
      callsign === alias ||
      displayName === alias ||
      (specialty.length > 0 && specialty.split(/[\s/-]+/).includes(alias)),
  );
}

/**
 * Resolve `@agent` mentions in `prompt` against active bot participants.
 * Addressing is strictly separate from presentation-only DeskRail display filtering (D010).
 */
export function resolveMentionedParticipants(
  prompt: string,
  participants: readonly WireParticipant[],
): WireParticipant[] {
  const tokens = extractMentionTokens(prompt);
  if (tokens.length === 0 || participants.length === 0) {
    return [];
  }

  const resolved: WireParticipant[] = [];
  const seenIds = new Set<string>();

  for (const token of tokens) {
    const matches = participants.filter((participant) => matchesParticipant(participant, token));
    if (matches.length !== 1) {
      // Ignore unknown or ambiguous mentions rather than guessing a recipient.
      continue;
    }
    const matched = matches[0]!;
    if (!seenIds.has(matched.principal_id)) {
      seenIds.add(matched.principal_id);
      resolved.push(matched);
    }
  }

  return resolved;
}

export interface AskZoneSubmitPayload {
  /** Trimmed reader prompt text. */
  readonly prompt: string;
  /** Starter identifier when submitted via a scenario chip; null for free-form asks. */
  readonly starter_id: string | null;
  /** Specialist principal_ids parsed from `@agent` mentions (independent of display filtering). */
  readonly addressed_principal_ids: readonly string[];
}

/**
 * Build a typed AskZone submission payload from a prompt, optional starter_id,
 * and active bot participants for `@agent` mention addressing.
 */
export function buildAskSubmitPayload(
  prompt: string,
  starterId: string | null,
  participants: readonly WireParticipant[],
): AskZoneSubmitPayload {
  const payload = {} as {
    prompt: string;
    starter_id: string | null;
    addressed_principal_ids: readonly string[];
  };
  payload.prompt = prompt;
  payload.starter_id = starterId;
  payload.addressed_principal_ids = parseAddressedMentions(prompt, participants);
  return payload;
}

/**
 * Parse `@risk`, `@macro`, `@quill`, `@ledger`, `@atlas` (and callsign/role aliases)
 * into unique server `principal_id` values for `SubmissionRequest.addressed_principal_ids`.
 */
export function parseAddressedMentions(
  prompt: string,
  participants: readonly WireParticipant[],
): string[] {
  return resolveMentionedParticipants(prompt, participants).map(
    (participant) => participant.principal_id,
  );
}

/**
 * Pair a briefing artifact with its corresponding verdict artifact without projecting
 * an ambiguous historical verdict onto an archived briefing.
 *
 * Resolution order:
 * 1. Exact paired ID (`brief_<suffix>` -> `verdict_<suffix>`) with matching status.
 * 2. Unambiguous match by `status`, `revision`, and `created_at` (requires exactly 1 match).
 * 3. Unambiguous match by `status` and `revision` (requires exactly 1 match).
 * 4. For `status === "current"`, fall back to the current verdict (or current `fallbackVerdict`).
 */
export function matchVerdictForBriefing(
  briefing: WireBriefingArtifact | null,
  verdicts: readonly WireVerdictArtifact[],
  fallbackVerdict?: WireVerdictArtifact | null,
): WireVerdictArtifact | null {
  if (!briefing) {
    return null;
  }

  if (briefing.artifact_id.startsWith("brief_")) {
    const pairedVerdictId = `verdict_${briefing.artifact_id.slice("brief_".length)}`;
    const byId = verdicts.find(
      (verdict) => verdict.artifact_id === pairedVerdictId && verdict.status === briefing.status,
    );
    if (byId) {
      return byId;
    }
  }

  const byTimestamp = verdicts.filter(
    (verdict) =>
      verdict.status === briefing.status &&
      verdict.revision === briefing.revision &&
      verdict.created_at === briefing.created_at,
  );
  if (byTimestamp.length === 1) {
    return byTimestamp[0]!;
  }

  const byRevision = verdicts.filter(
    (verdict) => verdict.status === briefing.status && verdict.revision === briefing.revision,
  );
  if (byRevision.length === 1) {
    return byRevision[0]!;
  }

  if (briefing.status === "current") {
    const currentVerdict = verdicts.find((verdict) => verdict.status === "current");
    if (currentVerdict) {
      return currentVerdict;
    }
    return fallbackVerdict?.status === "current" ? fallbackVerdict : null;
  }

  return null;
}
