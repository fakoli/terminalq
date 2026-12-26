import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties } from "react";

export type CardDisclosureStatus =
  | "pending"
  | "approved"
  | "denied"
  | "expired"
  | "invalidated";

export type CardDisclosureAudienceScope =
  | "owner_only"
  | "room_members"
  | "room_all_participants";

export type CardDisclosureDecisionKind = "approve_once" | "deny";

export interface CardProcessingDestination {
  readonly kind: "local" | "external" | "paid_api";
  readonly endpoint_id?: string | null;
  readonly destination_id?: string | null;
  readonly provider_id?: string | null;
}

export interface CardDisclosureDecisionRecord {
  readonly decider_principal_id: string;
  readonly decision: CardDisclosureDecisionKind;
  readonly policy_version: number;
  readonly non_recallable_acknowledged: boolean;
  readonly note?: string | null;
  readonly decided_at: string;
}

export interface CardDisclosureProposal {
  readonly disclosure_id: string;
  readonly owner_principal_id: string;
  readonly requester_bot_id: string;
  readonly requester_display_name: string;
  readonly initiating_principal_id: string;
  readonly source_binding_id?: string | null;
  readonly source_run_id: string;
  readonly destination_room_id: string;
  readonly audience_scope: CardDisclosureAudienceScope;
  readonly proposed_summary: string;
  readonly content_sha256: string;
  readonly non_recallable_notice: string;
  readonly processing_destination: CardProcessingDestination;
  readonly policy_version: number;
  readonly status: CardDisclosureStatus;
  readonly revision: number;
  readonly expires_at: string;
  readonly decision?: CardDisclosureDecisionRecord;
  readonly published_contribution_id?: string | null;
  readonly invalidation_reason?: string | null;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface CardDisclosureDecisionInput {
  readonly decision: CardDisclosureDecisionKind;
  readonly expected_revision: number;
  readonly expected_content_sha256: string;
  readonly expected_destination_room_id: string;
  readonly expected_audience_scope: CardDisclosureAudienceScope;
  readonly expected_policy_version: number;
  readonly acknowledge_non_recallable?: boolean;
  readonly note?: string | null;
}

export interface CardDisclosureConflictNotice {
  readonly code: string;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export interface DisclosureApprovalCardProps {
  readonly proposal: CardDisclosureProposal;
  readonly destinationRoomTitle?: string | null;
  readonly busy?: boolean;
  readonly conflict?: CardDisclosureConflictNotice | null;
  readonly onDecide?: (
    disclosureId: string,
    request: CardDisclosureDecisionInput,
  ) => Promise<unknown> | void;
  readonly onRefreshState?: (disclosureId: string) => Promise<unknown> | void;
}

const STATUS_LABELS: Readonly<Record<CardDisclosureStatus, string>> = {
  pending: "Pending approval",
  approved: "Approved once",
  denied: "Denied",
  expired: "Expired",
  invalidated: "Invalidated",
};

const AUDIENCE_LABELS: Readonly<Record<CardDisclosureAudienceScope, string>> = {
  owner_only: "Owner only (private)",
  room_members: "Room members",
  room_all_participants: "All room participants (humans and bots)",
};

function formatProcessingDestination(destination: CardProcessingDestination): string {
  if (destination.kind === "local") {
    return destination.endpoint_id
      ? `Local Anvil router (${destination.endpoint_id})`
      : "Local Anvil router";
  }
  if (destination.kind === "external") {
    return destination.destination_id
      ? `External destination (${destination.destination_id})`
      : "External destination";
  }
  return "Paid API (disabled in v1)";
}

const ARTICLE_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline-amber)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-lg)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-md)",
  maxWidth: "100%",
  minWidth: 0,
  boxSizing: "border-box",
  overflowWrap: "anywhere",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

const HEADER_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "flex-start",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  paddingBottom: "var(--nw-space-sm)",
  borderBottom: "1px solid var(--nw-hairline)",
  minWidth: 0,
};

const TITLE_STYLE: CSSProperties = {
  margin: 0,
  fontFamily: "var(--nw-font-editorial)",
  fontSize: "var(--nw-size-dispatch-head)",
  fontWeight: 600,
  color: "var(--nw-bone)",
  lineHeight: 1.25,
};

const META_LABEL_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.06em",
  textTransform: "uppercase",
  color: "var(--nw-dim)",
};

const DL_STYLE: CSSProperties = {
  margin: 0,
  display: "grid",
  gridTemplateColumns: "minmax(0, 1fr)",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
};

const DD_STYLE: CSSProperties = {
  margin: 0,
  color: "var(--nw-bone)",
  fontSize: "var(--nw-size-body)",
  overflowWrap: "anywhere",
};

const SUMMARY_BOX_STYLE: CSSProperties = {
  margin: 0,
  padding: "var(--nw-space-md)",
  backgroundColor: "var(--nw-rail-bg)",
  borderLeft: "3px solid var(--nw-amber)",
  borderTop: "1px solid var(--nw-hairline)",
  borderRight: "1px solid var(--nw-hairline)",
  borderBottom: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  color: "var(--nw-bone)",
  fontFamily: "var(--nw-font-editorial)",
  fontSize: "var(--nw-size-ui-base)",
  lineHeight: 1.55,
  whiteSpace: "pre-wrap",
  overflowWrap: "anywhere",
};

const BOUNDARY_NOTICE_STYLE: CSSProperties = {
  padding: "var(--nw-space-md)",
  backgroundColor: "var(--nw-panel-bg)",
  border: "1px solid var(--nw-hairline-amber)",
  borderRadius: "var(--nw-radius)",
  color: "var(--nw-bone)",
  fontSize: "var(--nw-size-compact)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
  overflowWrap: "anywhere",
};

const CONFLICT_ALERT_STYLE: CSSProperties = {
  padding: "var(--nw-space-md)",
  backgroundColor: "var(--nw-dissent-tint)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  color: "var(--nw-dissent-ink)",
  fontSize: "var(--nw-size-compact)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
  overflowWrap: "anywhere",
};

const ACTION_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "var(--nw-space-sm)",
  alignItems: "center",
  minWidth: 0,
};

const APPROVE_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-positive-green)",
  color: "var(--nw-action-ink)",
  border: "1px solid var(--nw-positive-border)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 14px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 600,
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const DENY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-dissent-tint)",
  color: "var(--nw-dissent-red)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 14px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const REFRESH_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-amber)",
  color: "var(--nw-masthead-ink)",
  border: "1px solid var(--nw-mast-rule)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 14px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
};

const INPUT_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-input-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 10px",
  minHeight: "36px",
  width: "100%",
  maxWidth: "100%",
  boxSizing: "border-box",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

function statusBadgeStyle(status: CardDisclosureStatus): CSSProperties {
  const base: CSSProperties = {
    display: "inline-block",
    padding: "2px 6px",
    fontFamily: "var(--nw-font-mono)",
    fontSize: "var(--nw-size-label)",
    letterSpacing: "0.06em",
    textTransform: "uppercase",
    borderRadius: "var(--nw-radius)",
    border: "1px solid var(--nw-hairline)",
    backgroundColor: "var(--nw-rail-bg)",
  };
  if (status === "approved") {
    return { ...base, borderColor: "var(--nw-positive-green)", color: "var(--nw-positive-green)" };
  }
  if (status === "denied" || status === "invalidated" || status === "expired") {
    return { ...base, borderColor: "var(--nw-dissent-red)", color: "var(--nw-dissent-red)" };
  }
  return { ...base, borderColor: "var(--nw-amber)", color: "var(--nw-amber)" };
}

export interface DisclosureApprovalCardViewProps {
  readonly headingId: string;
  readonly ackCheckboxId: string;
  readonly noteInputId: string;
  readonly proposal: CardDisclosureProposal;
  readonly destinationRoomTitle: string | null;
  readonly busy: boolean;
  readonly conflict: CardDisclosureConflictNotice | null;
  readonly acknowledged: boolean;
  readonly note: string;
  readonly validationError: string | null;
  readonly hasOnDecide: boolean;
  readonly hasOnRefreshState: boolean;
  readonly onRefreshButtonElement: (element: HTMLButtonElement | null) => void;
  readonly onAcknowledgedChange: (checked: boolean) => void;
  readonly onNoteChange: (value: string) => void;
  readonly onApproveOnce: () => void;
  readonly onDeny: () => void;
  readonly onRefresh: () => void;
}

export function DisclosureApprovalCardView({
  headingId,
  ackCheckboxId,
  noteInputId,
  proposal,
  destinationRoomTitle,
  busy,
  conflict,
  acknowledged,
  note,
  validationError,
  hasOnDecide,
  hasOnRefreshState,
  onRefreshButtonElement,
  onAcknowledgedChange,
  onNoteChange,
  onApproveOnce,
  onDeny,
  onRefresh,
}: DisclosureApprovalCardViewProps) {
  const isPending = proposal.status === "pending";
  const controlsDisabled = busy || Boolean(conflict);

  return (
    <article
      aria-labelledby={headingId}
      style={ARTICLE_STYLE}
      data-testid={`disclosure-card-${proposal.disclosure_id}`}
    >
      <div style={HEADER_STYLE}>
        <div style={{ minWidth: 0 }}>
          <h3 id={headingId} style={TITLE_STYLE}>
            Disclosure Approval Request
          </h3>
          <p style={{ ...META_LABEL_STYLE, margin: "4px 0 0 0" }}>
            Requested by {proposal.requester_display_name} ({proposal.requester_bot_id})
          </p>
        </div>
        <span style={statusBadgeStyle(proposal.status)}>
          {STATUS_LABELS[proposal.status]}
        </span>
      </div>

      {conflict ? (
        <div role="alert" style={CONFLICT_ALERT_STYLE}>
          <strong>Conflict (HTTP 409 · {conflict.code}):</strong>
          <span>{conflict.detail}</span>
          {hasOnRefreshState ? (
            <div>
              <button
                ref={onRefreshButtonElement}
                type="button"
                style={REFRESH_BUTTON_STYLE}
                disabled={busy}
                onClick={onRefresh}
              >
                Refresh proposal state
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      <dl style={DL_STYLE}>
        <div>
          <dt style={META_LABEL_STYLE}>Requester</dt>
          <dd style={DD_STYLE}>
            {proposal.requester_display_name} ({proposal.requester_bot_id})
          </dd>
        </div>

        <div>
          <dt style={META_LABEL_STYLE}>Destination room</dt>
          <dd style={DD_STYLE}>
            {destinationRoomTitle
              ? `${destinationRoomTitle} (${proposal.destination_room_id})`
              : proposal.destination_room_id}
          </dd>
        </div>

        <div>
          <dt style={META_LABEL_STYLE}>Audience</dt>
          <dd style={DD_STYLE}>{AUDIENCE_LABELS[proposal.audience_scope]}</dd>
        </div>

        <div>
          <dt style={META_LABEL_STYLE}>Processing destination</dt>
          <dd style={DD_STYLE}>
            {formatProcessingDestination(proposal.processing_destination)}
          </dd>
        </div>

        <div>
          <dt style={META_LABEL_STYLE}>Expires at</dt>
          <dd style={DD_STYLE}>{proposal.expires_at}</dd>
        </div>
      </dl>

      <div style={{ display: "flex", flexDirection: "column", gap: "6px", minWidth: 0 }}>
        <div style={META_LABEL_STYLE}>
          Exact proposed summary (SHA-256: {proposal.content_sha256.slice(0, 12)}…)
        </div>
        <blockquote aria-label="Exact proposed summary" style={SUMMARY_BOX_STYLE}>
          {proposal.proposed_summary}
        </blockquote>
      </div>

      <div role="note" aria-label="Non-recallable sharing boundary" style={BOUNDARY_NOTICE_STYLE}>
        <strong style={{ color: "var(--nw-amber)" }}>Non-recallable sharing boundary</strong>
        <span>{proposal.non_recallable_notice}</span>
        {isPending ? (
          <label
            htmlFor={ackCheckboxId}
            style={{
              display: "flex",
              alignItems: "flex-start",
              gap: "8px",
              cursor: controlsDisabled ? "not-allowed" : "pointer",
            }}
          >
            <input
              id={ackCheckboxId}
              type="checkbox"
              checked={acknowledged}
              disabled={controlsDisabled}
              onChange={(event) => onAcknowledgedChange(event.target.checked)}
            />
            <span>
              I understand this summary cannot be recalled once published to the destination room.
            </span>
          </label>
        ) : null}
      </div>

      {validationError ? (
        <div role="alert" style={CONFLICT_ALERT_STYLE}>
          {validationError}
        </div>
      ) : null}

      {isPending && hasOnDecide ? (
        <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)" }}>
          <label
            htmlFor={noteInputId}
            style={{ display: "flex", flexDirection: "column", gap: "4px" }}
          >
            <span style={META_LABEL_STYLE}>Optional decision note</span>
            <input
              id={noteInputId}
              type="text"
              style={INPUT_STYLE}
              value={note}
              disabled={controlsDisabled}
              placeholder="Optional note recorded with your decision"
              onChange={(event) => onNoteChange(event.target.value)}
            />
          </label>

          <div style={ACTION_ROW_STYLE}>
            <button
              type="button"
              style={{
                ...APPROVE_BUTTON_STYLE,
                opacity: controlsDisabled || !acknowledged ? 0.65 : 1,
              }}
              disabled={controlsDisabled}
              aria-disabled={controlsDisabled || !acknowledged}
              onClick={onApproveOnce}
            >
              Approve once
            </button>
            <button
              type="button"
              style={DENY_BUTTON_STYLE}
              disabled={controlsDisabled}
              onClick={onDeny}
            >
              Deny
            </button>
          </div>
        </div>
      ) : null}

      {!isPending && proposal.decision ? (
        <div
          style={{
            borderTop: "1px solid var(--nw-hairline)",
            paddingTop: "var(--nw-space-sm)",
            color: "var(--nw-bone-2)",
            fontSize: "var(--nw-size-compact)",
          }}
        >
          <strong>Decision recorded:</strong>{" "}
          {proposal.decision.decision === "approve_once" ? "Approved once" : "Denied"} at{" "}
          {proposal.decision.decided_at}
          {proposal.decision.note ? ` · Note: ${proposal.decision.note}` : ""}
        </div>
      ) : null}

      {proposal.status === "invalidated" && proposal.invalidation_reason ? (
        <div role="status" style={CONFLICT_ALERT_STYLE}>
          <strong>Invalidation reason:</strong> {proposal.invalidation_reason}
        </div>
      ) : null}
    </article>
  );
}

function buildDisclosureDecisionPayload(
  proposal: CardDisclosureProposal,
  decision: CardDisclosureDecisionKind,
  note: string,
): CardDisclosureDecisionInput {
  return {
    decision,
    expected_revision: proposal.revision,
    expected_content_sha256: proposal.content_sha256,
    expected_destination_room_id: proposal.destination_room_id,
    expected_audience_scope: proposal.audience_scope,
    expected_policy_version: proposal.policy_version,
    acknowledge_non_recallable: decision === "approve_once" ? true : undefined,
    note: note.trim() || null,
  };
}

export function DisclosureApprovalCard({
  proposal,
  destinationRoomTitle = null,
  busy = false,
  conflict = null,
  onDecide,
  onRefreshState,
}: DisclosureApprovalCardProps) {
  const headingId = useId();
  const ackCheckboxId = useId();
  const noteInputId = useId();

  const [acknowledged, setAcknowledged] = useState(false);
  const [note, setNote] = useState("");
  const [validationError, setValidationError] = useState<string | null>(null);
  const refreshButtonRef = useRef<HTMLButtonElement | null>(null);

  // Reset acknowledgement whenever the proposal digest or revision changes
  useEffect(() => {
    setAcknowledged(false);
    setValidationError(null);
  }, [proposal.disclosure_id, proposal.content_sha256, proposal.revision]);

  // Clear decision note when switching to a different disclosure proposal (prevents carryover)
  useEffect(() => {
    setNote("");
  }, [proposal.disclosure_id]);

  // Preserve keyboard focus onto the refresh action when a 409 conflict appears
  useEffect(() => {
    if (conflict) {
      refreshButtonRef.current?.focus();
    }
  }, [conflict]);

  const handleDecision = (decision: CardDisclosureDecisionKind) => {
    if (decision === "approve_once" && !acknowledged) {
      setValidationError(
        "Confirm that you understand this summary cannot be recalled before approving.",
      );
      return;
    }
    setValidationError(null);
    void onDecide?.(
      proposal.disclosure_id,
      buildDisclosureDecisionPayload(proposal, decision, note),
    );
  };

  return (
    <DisclosureApprovalCardView
      headingId={headingId}
      ackCheckboxId={ackCheckboxId}
      noteInputId={noteInputId}
      proposal={proposal}
      destinationRoomTitle={destinationRoomTitle}
      busy={busy}
      conflict={conflict}
      acknowledged={acknowledged}
      note={note}
      validationError={validationError}
      hasOnDecide={Boolean(onDecide)}
      hasOnRefreshState={Boolean(onRefreshState)}
      onRefreshButtonElement={(node) => {
        refreshButtonRef.current = node;
      }}
      onAcknowledgedChange={(checked) => {
        setAcknowledged(checked);
        setValidationError(null);
      }}
      onNoteChange={setNote}
      onApproveOnce={() => handleDecision("approve_once")}
      onDeny={() => handleDecision("deny")}
      onRefresh={() => void onRefreshState?.(proposal.disclosure_id)}
    />
  );
}
