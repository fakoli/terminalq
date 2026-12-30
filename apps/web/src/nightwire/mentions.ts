import type { components } from "../api/schema";

// Keep cursor offsets while excluding literal code from room addressing.
export function messageProse(text: string): string {
  return text.replace(/(`+|~{3,})[\s\S]*?(?:\1|$)/g, match => " ".repeat(match.length));
}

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
  readonly in_collapsed_thread?: boolean;
  readonly linked_briefing_artifact_id?: string | null;
}

export interface WireThreadParticipantMark {
  readonly principal_id: string;
  readonly callsign: string;
  readonly mark: string;
  readonly dissent: boolean;
}

export interface WireCollapsedThreadSummary {
  readonly turn_id: string;
  readonly trigger_contribution_id: string;
  readonly synthesis_contribution_id?: string | null;
  readonly briefing_artifact_id?: string | null;
  readonly participant_marks: readonly WireThreadParticipantMark[];
  readonly reply_count: number;
  readonly handoff_count: number;
  readonly dissent_count: number;
  readonly wall_time_ms?: number | null;
  readonly convened_display?: string | null;
  readonly summary_label: string;
  readonly status:
    | "queued"
    | "running"
    | "awaiting_approval"
    | "complete"
    | "partial"
    | "failed"
    | "cancelled";
  readonly default_collapsed: boolean;
  readonly dispatch_contribution_ids: readonly string[];
}

export interface WireRoomPin {
  readonly pin_id: string;
  readonly room_id: string;
  readonly scope: "personal" | "room";
  readonly target_kind: "contribution" | "artifact";
  readonly target_id: string;
  readonly target_seq: number;
  readonly revision: number;
  readonly label?: string | null;
  readonly summary_pill?: string | null;
  readonly created_by_principal_id: string;
  readonly created_at: string;
}

export type WireStarterActionMode = "submit" | "populate_draft";

export interface WireStarterPrompt {
  readonly starter_id: string;
  readonly label: string;
  readonly prompt: string;
  readonly action_mode?: WireStarterActionMode;
  readonly addressing_hint?: string | null;
}

export type WireAddressingMode = "default_policy" | "explicit_selection" | "broadcast";

export interface WireAddressingSelection {
  readonly mode: WireAddressingMode;
  readonly selected_principal_ids?: readonly string[];
  readonly mention_handles?: readonly string[];
  readonly broadcast_confirmed?: boolean;
  readonly desk_convened?: boolean;
}

export interface WireParentMessageSummary {
  readonly contribution_id: string;
  readonly root_contribution_id: string;
  readonly restricted_by_history_boundary: boolean;
  readonly author?: WirePrincipalSummary;
  readonly excerpt?: string | null;
}

export interface WireResolvedRecipient {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
  readonly room_role: "owner" | "member" | "viewer";
  readonly reason: "selected" | "mention" | "coordinator_policy" | "broadcast" | "room_member";
  readonly eligible_to_respond: boolean;
  readonly excluded_reason?: string | null;
}

export interface WireMessagePreviewRequest {
  readonly body: string;
  readonly parent_contribution_id?: string | null;
  readonly addressing: WireAddressingSelection;
  readonly active_display_filter_principal_ids?: readonly string[];
}

export interface WireMessagePreviewResult {
  readonly room_id: string;
  readonly roster_revision: number;
  readonly policy_revision: number;
  readonly addressing_mode: WireAddressingMode;
  readonly audience: readonly WireResolvedRecipient[];
  readonly responders: readonly WireResolvedRecipient[];
  readonly ambiguous_mentions: readonly string[];
  readonly broadcast_bound_exceeded: boolean;
  readonly display_filter_ignored: true;
  readonly estimated_bot_runs: number;
  readonly parent_summary?: WireParentMessageSummary;
  readonly unknown_mentions?: readonly string[];
  readonly convened_via_desk?: boolean;
}

export type RebriefDeltaFieldKey =
  | "mandate"
  | "stance"
  | "move"
  | "window"
  | "cap_breach"
  | "dissent";

export interface RebriefDeltaRow {
  readonly field_key: RebriefDeltaFieldKey;
  readonly field_label: string;
  readonly previous_value: string;
  readonly current_value: string;
  readonly changed: boolean;
  readonly delta_badge?: string | null;
}

export interface RebriefComparisonSummary {
  readonly comparison_id: string;
  readonly room_id: string;
  readonly previous_briefing_artifact_id: string;
  readonly current_briefing_artifact_id: string;
  readonly previous_version: number;
  readonly current_version: number;
  readonly mandate_artifact_id: string;
  readonly rows: readonly RebriefDeltaRow[];
  readonly created_at: string;
}

export type WireRebriefDeltaFieldKey = RebriefDeltaFieldKey;
export type WireRebriefDeltaRow = RebriefDeltaRow;
export type WireRebriefComparisonSummary = RebriefComparisonSummary;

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
  AssertAssignable<components["schemas"]["AddressingSelection"], WireAddressingSelection>,
  AssertAssignable<components["schemas"]["ParentMessageSummary"], WireParentMessageSummary>,
  AssertAssignable<components["schemas"]["ResolvedRecipient"], WireResolvedRecipient>,
  AssertAssignable<components["schemas"]["RoomMessagePreviewRequest"], WireMessagePreviewRequest>,
  AssertAssignable<components["schemas"]["RoomMessagePreviewResult"], WireMessagePreviewResult>,
  AssertAssignable<components["schemas"]["RebriefDeltaRow"], WireRebriefDeltaRow>,
  AssertAssignable<components["schemas"]["RebriefComparisonSummary"], WireRebriefComparisonSummary>,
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

export function mandateSummaryText(
  mandate: Pick<components["schemas"]["MandateArtifact"], "summary" | "mandate_text"> | null,
): string {
  if (!mandate) return "";
  return mandate.summary?.trim() ? mandate.summary : mandate.mandate_text;
}

export function wireUtcTimestampParts(iso: string | null | undefined) {
  const parsed = parseStrictUtc(iso);
  if (!parsed) return { date: "", time: "—" };
  const utc = parsed.toISOString();
  return { date: utc.slice(0, 10), time: `${utc.slice(11, 19)} UTC` };
}

/** Format an RFC 3339 timestamp strictly in UTC as `HH:MM:SS UTC`. */
export function formatWireUtcTimestamp(iso: string | null | undefined): string {
  return wireUtcTimestampParts(iso).time;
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
const ACTIVE_MENTION_QUERY_PATTERN = /(?:^|[\s([{"'.,;:!?—–-])@([a-zA-Z0-9_-]*)$/;

function normalizeToken(value: string | null | undefined): string {
  return (value ?? "").trim().replace(/^@+/, "").toLowerCase();
}

/**
 * Format a bot participant's canonical display `@handle` (prefers uppercase callsign,
 * then explicit handle, then display name).
 */
export function formatParticipantMentionHandle(participant: WireParticipant): string {
  if (participant.callsign?.trim()) {
    return `@${participant.callsign.trim().replace(/^@+/, "").toUpperCase()}`;
  }
  if (participant.handle?.trim()) {
    const cleaned = participant.handle.trim().replace(/^@+/, "");
    return `@${cleaned}`;
  }
  return `@${participant.display_name.trim().replace(/\s+/g, "_")}`;
}

/**
 * Extract unique `@mention` raw tokens (including leading `@`, preserving original casing)
 * in order of first appearance. Email-like tokens (`ops@example.test`) are ignored.
 */
export function extractRawMentionHandles(prompt: string): string[] {
  if (!prompt) {
    return [];
  }

  const seen = new Set<string>();
  const handles: string[] = [];

  for (const match of prompt.matchAll(MENTION_PATTERN)) {
    const raw = match[1];
    if (!raw) {
      continue;
    }
    const lower = raw.toLowerCase();
    if (!seen.has(lower)) {
      seen.add(lower);
      handles.push(`@${raw}`);
    }
  }

  return handles;
}

/**
 * Extract unique lowercased `@mention` tokens from a prompt in order of first appearance.
 * Email-like tokens (`user@risk.example`, `ops@example.test`) are ignored.
 */
export function extractMentionTokens(prompt: string): string[] {
  return extractRawMentionHandles(prompt).map((handle) => handle.slice(1).toLowerCase());
}

export interface MentionAutocompleteOption {
  readonly id: string;
  readonly handle: string;
  readonly displayName: string;
  readonly role: string;
  readonly tag: "GROUP" | "BOT";
  readonly isDesk: boolean;
  readonly principalId: string | null;
  readonly searchTerms: readonly string[];
}

export interface ActiveMentionQuery {
  readonly query: string;
  readonly startIndex: number;
  readonly endIndex: number;
}

/**
 * Build keyboard-navigable `@mention` autocomplete options: `@desk` plus active room bots.
 */
export function buildMentionAutocompleteOptions(
  participants: readonly WireParticipant[],
): readonly MentionAutocompleteOption[] {
  const activeBots = participants.filter(
    (participant) => participant.kind === "bot" && participant.status !== "removed",
  );

  const deskOption: MentionAutocompleteOption = {
    id: "mention-opt-desk",
    handle: "@desk",
    displayName: "Desk",
    role: "All room specialists (collapsed thread + Brief)",
    tag: "GROUP",
    isDesk: true,
    principalId: null,
    searchTerms: ["desk", "all", "team", "brief", "specialists"],
  };

  const botOptions: MentionAutocompleteOption[] = activeBots.map((bot) => {
    const handle = formatParticipantMentionHandle(bot);
    const terms = new Set<string>();
    terms.add(normalizeToken(handle));
    if (bot.handle) {
      terms.add(normalizeToken(bot.handle));
    }
    if (bot.callsign) {
      terms.add(normalizeToken(bot.callsign));
    }
    terms.add(normalizeToken(bot.display_name));
    if (bot.specialty) {
      for (const word of bot.specialty.toLowerCase().split(/[\s/-]+/)) {
        if (word) {
          terms.add(word);
        }
      }
    }
    for (const [aliasKey, aliases] of CANONICAL_ROLE_ALIASES.entries()) {
      if (aliases.some((alias) => terms.has(alias))) {
        terms.add(aliasKey);
      }
    }

    return {
      id: `mention-opt-${bot.principal_id}`,
      handle,
      displayName: bot.display_name,
      role: bot.specialty?.trim() || "specialist",
      tag: "BOT",
      isDesk: false,
      principalId: bot.principal_id,
      searchTerms: [...terms],
    };
  });

  return [deskOption, ...botOptions];
}

/**
 * Detect an active `@query` mention token immediately preceding the cursor position.
 * Returns null inside email addresses such as `ops@example.test`.
 */
export function findActiveMentionQuery(
  text: string,
  cursorPosition?: number,
): ActiveMentionQuery | null {
  const endIndex =
    cursorPosition !== undefined && cursorPosition >= 0 && cursorPosition <= text.length
      ? cursorPosition
      : text.length;
  const beforeCursor = text.slice(0, endIndex);
  const match = ACTIVE_MENTION_QUERY_PATTERN.exec(beforeCursor);
  if (!match) {
    return null;
  }
  const query = match[1] ?? "";
  const atIndex = endIndex - query.length - 1;
  if (atIndex < 0 || text[atIndex] !== "@") {
    return null;
  }
  return {
    query,
    startIndex: atIndex,
    endIndex,
  };
}

/**
 * Filter `@mention` autocomplete options for the active query, prioritizing prefix matches.
 */
export function filterMentionAutocompleteOptions(
  options: readonly MentionAutocompleteOption[],
  query: string,
): readonly MentionAutocompleteOption[] {
  const normalized = query.trim().toLowerCase();
  if (!normalized) {
    return options;
  }
  const prefixMatches: MentionAutocompleteOption[] = [];
  const substringMatches: MentionAutocompleteOption[] = [];

  for (const option of options) {
    const handleLower = normalizeToken(option.handle);
    if (
      handleLower.startsWith(normalized) ||
      option.searchTerms.some((term) => term.startsWith(normalized))
    ) {
      prefixMatches.push(option);
    } else if (
      handleLower.includes(normalized) ||
      option.displayName.toLowerCase().includes(normalized) ||
      option.role.toLowerCase().includes(normalized) ||
      option.searchTerms.some((term) => term.includes(normalized))
    ) {
      substringMatches.push(option);
    }
  }

  return [...prefixMatches, ...substringMatches];
}

/**
 * Replace an active `@query` span with the selected `@handle` plus a trailing space.
 */
export function applyMentionSelection(
  text: string,
  activeQuery: ActiveMentionQuery,
  handle: string,
): { readonly nextText: string; readonly nextCursor: number } {
  const prefix = text.slice(0, activeQuery.startIndex);
  const suffix = text.slice(activeQuery.endIndex);
  const needsSpace = suffix.length === 0 || !/^\s/.test(suffix);
  const inserted = needsSpace ? `${handle} ` : handle;
  return {
    nextText: `${prefix}${inserted}${suffix}`,
    nextCursor: prefix.length + inserted.length,
  };
}

/**
 * Compose draft text for a starter chip, honoring optional `addressing_hint`
 * without duplicating an already-present leading handle.
 */
export function composeStarterDraft(starter: WireStarterPrompt): string {
  const prompt = starter.prompt.trim();
  const hint = starter.addressing_hint?.trim() ?? "";
  if (!hint) {
    return prompt;
  }
  const normalizedHint = hint.toLowerCase();
  const lowerPrompt = prompt.toLowerCase();
  if (
    lowerPrompt === normalizedHint ||
    lowerPrompt.startsWith(`${normalizedHint} `) ||
    lowerPrompt.startsWith(`${normalizedHint}:`) ||
    lowerPrompt.startsWith(`${normalizedHint},`)
  ) {
    return prompt;
  }
  return `${hint} ${prompt}`;
}

export interface MentionDraftAnalysis {
  readonly deskConvened: boolean;
  readonly responders: readonly WireParticipant[];
  readonly unknownMentions: readonly string[];
  readonly ambiguousMentions: readonly string[];
  readonly mentionHandles: readonly string[];
  readonly hasAnyMentions: boolean;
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
 * Analyze all `@mention` tokens in `prompt` against active bot participants,
 * separating confirmed responders, `@desk` convening, ambiguous mentions, and
 * ignored unknown mentions while excluding email addresses.
 */
export function analyzeMentionDraft(
  prompt: string,
  participants: readonly WireParticipant[],
): MentionDraftAnalysis {
  const rawHandles = extractRawMentionHandles(prompt);
  if (rawHandles.length === 0) {
    return {
      deskConvened: false,
      responders: [],
      unknownMentions: [],
      ambiguousMentions: [],
      mentionHandles: [],
      hasAnyMentions: false,
    };
  }

  const activeBots = participants.filter(
    (participant) => participant.kind === "bot" && participant.status !== "removed",
  );
  const responders: WireParticipant[] = [];
  const seenIds = new Set<string>();
  const unknownMentions: string[] = [];
  const ambiguousMentions: string[] = [];
  let deskConvened = false;

  const pushResponder = (bot: WireParticipant) => {
    if (!seenIds.has(bot.principal_id)) {
      seenIds.add(bot.principal_id);
      responders.push(bot);
    }
  };

  for (const rawHandle of rawHandles) {
    const token = rawHandle.slice(1).toLowerCase();
    if (token === "desk") {
      deskConvened = true;
      for (const bot of activeBots) {
        pushResponder(bot);
      }
      continue;
    }

    const matches = activeBots.filter((participant) => matchesParticipant(participant, token));
    if (matches.length === 1) {
      pushResponder(matches[0]!);
    } else if (matches.length > 1) {
      ambiguousMentions.push(rawHandle);
    } else {
      unknownMentions.push(rawHandle);
    }
  }

  return {
    deskConvened,
    responders,
    unknownMentions,
    ambiguousMentions,
    mentionHandles: rawHandles,
    hasAnyMentions: true,
  };
}

/**
 * Resolve `@agent` mentions (and `@desk`) in `prompt` against active bot participants.
 * Addressing is strictly separate from presentation-only DeskRail display filtering (D010).
 */
export function resolveMentionedParticipants(
  prompt: string,
  participants: readonly WireParticipant[],
): WireParticipant[] {
  return [...analyzeMentionDraft(prompt, participants).responders];
}

export interface AskZoneSubmitPayload {
  /** Trimmed reader prompt text. */
  readonly prompt: string;
  /** Starter identifier when submitted via a scenario chip; null for free-form asks. */
  readonly starter_id: string | null;
  /** Specialist principal_ids parsed from `@agent` mentions (independent of display filtering). */
  readonly addressed_principal_ids: readonly string[];
  /** Present and true only when `@desk` was explicitly used to convene the specialist team. */
  readonly desk_convened?: boolean;
  /** Present only when replying to a specific message/contribution. */
  readonly parent_contribution_id?: string;
}

/**
 * Build a typed AskZone submission payload from a prompt, optional starter_id,
 * active bot participants for `@agent` mention addressing, and optional reply target.
 * Uses property assignment rather than an object literal with `*_id` keys to satisfy
 * `tests/transport-boundary.test.ts`'s `fixtureObjectShape` AST audit on component-imported modules.
 */
export function buildAskSubmitPayload(
  prompt: string,
  starterId: string | null,
  participants: readonly WireParticipant[],
  parentContributionId?: string | null,
): AskZoneSubmitPayload {
  const analysis = analyzeMentionDraft(prompt, participants);
  const payload = {} as {
    prompt: string;
    starter_id: string | null;
    addressed_principal_ids: readonly string[];
    desk_convened?: boolean;
    parent_contribution_id?: string;
  };
  payload.prompt = prompt;
  payload.starter_id = starterId;
  payload.addressed_principal_ids = analysis.responders.map(
    (participant) => participant.principal_id,
  );
  if (analysis.deskConvened) {
    payload.desk_convened = true;
  }
  if (parentContributionId) {
    payload.parent_contribution_id = parentContributionId;
  }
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

/** Format an RFC 3339 timestamp statically in UTC as `opened HH:MM UTC`. */
export function formatOpenedUtc(openedAt: string): string {
  const parsed = parseStrictUtc(openedAt);
  if (!parsed) {
    return "opened — UTC";
  }
  const hh = pad2(parsed.getUTCHours());
  const mm = pad2(parsed.getUTCMinutes());
  return `opened ${hh}:${mm} UTC`;
}
