import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties } from "react";

export type CardApprovalStatus =
  | "pending"
  | "approved"
  | "denied"
  | "cancelled"
  | "expired"
  | "consumed";

export type CardApprovalDecisionKind = "approve" | "deny";

export interface CardApprovalDisclosureAudience {
  readonly kind: "private_owner" | "room";
  readonly principal_id?: string | null;
  readonly room_id?: string | null;
}

export interface CardApprovalProcessingDestination {
  readonly kind: "local" | "external" | "paid_api";
  readonly endpoint_id?: string | null;
  readonly destination_id?: string | null;
  readonly provider_id?: string | null;
}

export interface CardApprovalBinding {
  readonly binding_ref: string;
  readonly tool_id: string;
  readonly tool_version: string;
  readonly canonical_args_digest: string;
  readonly target_resource_id: string;
  readonly acting_principal_id: string;
  readonly disclosure_audience: CardApprovalDisclosureAudience;
  readonly destination: CardApprovalProcessingDestination;
  readonly policy_revision: number;
  readonly max_uses: 1;
  readonly expires_at: string;
}

export interface CardApprovalDecisionRecord {
  readonly authorizer_principal_id: string;
  readonly decision: CardApprovalDecisionKind;
  readonly policy_revision: number;
  readonly note?: string | null;
  readonly decided_at: string;
}

export interface CardApprovalRequestSummary {
  readonly approval_id: string;
  readonly room_id: string;
  readonly turn_id: string;
  readonly run_id: string;
  readonly tool_call_id: string;
  readonly requester_bot_id: string;
  readonly requester_bot_version: number;
  readonly requester_display_name: string;
  readonly owner_principal_id: string;
  readonly purpose: string;
  readonly action_summary: string;
  readonly affected_resource_summary: string;
  readonly safe_input_summary: string;
  readonly binding: CardApprovalBinding;
  readonly status: CardApprovalStatus;
  readonly revision: number;
  readonly uses_consumed: number;
  readonly decision?: CardApprovalDecisionRecord;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface CardApprovalDecisionInput {
  readonly decision: CardApprovalDecisionKind;
  readonly expected_policy_revision: number;
  readonly expected_canonical_args_digest: string;
  readonly note?: string | null;
  readonly idempotency_key?: string;
}

export interface CardApprovalConflictNotice {
  readonly code: string;
  readonly detail: string;
  readonly requiresRefresh: true;
}

export interface ToolApprovalCardProps {
  readonly approval: CardApprovalRequestSummary;
  readonly roomTitle?: string | null;
  readonly nowIso?: string | null;
  readonly busy?: boolean;
  readonly conflict?: CardApprovalConflictNotice | null;
  readonly onDecide?: (
    approvalId: string,
    request: CardApprovalDecisionInput,
  ) => Promise<unknown> | void;
  readonly onRefreshState?: (approvalId: string) => Promise<unknown> | void;
}

interface ApprovalStatusMeta {
  readonly label: string;
  readonly color: string;
  readonly borderColor: string;
  readonly backgroundColor: string;
}

const APPROVAL_STATUS_META: Readonly<Record<CardApprovalStatus, ApprovalStatusMeta>> = {
  pending: {
    label: "Pending approval",
    color: "var(--nw-accent)",
    borderColor: "var(--nw-hairline-accent)",
    backgroundColor: "var(--nw-panel-bg)",
  },
  approved: {
    label: "Approved once",
    color: "var(--nw-positive-green)",
    borderColor: "var(--nw-positive-border)",
    backgroundColor: "var(--nw-rail-bg)",
  },
  denied: {
    label: "Denied",
    color: "var(--nw-dissent-red)",
    borderColor: "var(--nw-dissent-red)",
    backgroundColor: "var(--nw-dissent-tint)",
  },
  cancelled: {
    label: "Cancelled",
    color: "var(--nw-dim)",
    borderColor: "var(--nw-hairline)",
    backgroundColor: "var(--nw-rail-bg)",
  },
  expired: {
    label: "Expired",
    color: "var(--nw-dissent-red)",
    borderColor: "var(--nw-dissent-red)",
    backgroundColor: "var(--nw-dissent-tint)",
  },
  consumed: {
    label: "Consumed (1/1 use)",
    color: "var(--nw-system-blue)",
    borderColor: "var(--nw-hairline)",
    backgroundColor: "var(--nw-rail-bg)",
  },
};

function formatDisclosureAudience(
  audience: CardApprovalDisclosureAudience,
  roomTitle?: string | null,
): string {
  if (audience.kind === "private_owner") {
    return audience.principal_id
      ? `Owner only (private to ${audience.principal_id})`
      : "Owner only (private)";
  }
  if (roomTitle) {
    return `Room participants (${roomTitle})`;
  }
  return audience.room_id ? `Room participants (${audience.room_id})` : "Room participants";
}

function formatDestination(destination: CardApprovalProcessingDestination): string {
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

function isExpiredAt(expiresAt: string, nowIso?: string | null): boolean {
  const expiryMs = Date.parse(expiresAt);
  if (!Number.isFinite(expiryMs)) {
    return false;
  }
  const referenceMs = nowIso ? Date.parse(nowIso) : Date.now();
  if (!Number.isFinite(referenceMs)) {
    return false;
  }
  return referenceMs >= expiryMs;
}

const ARTICLE_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-ink)",
  border: "1px solid var(--nw-hairline-accent)",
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
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-dispatch-head)",
  fontWeight: 700,
  color: "var(--nw-ink)",
  lineHeight: 1.25,
};

const STATUS_BADGE_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: "4px",
  padding: "3px 8px",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
};

const DL_STYLE: CSSProperties = {
  margin: 0,
  display: "grid",
  gridTemplateColumns: "repeat(auto-fit, minmax(min(100%, 220px), 1fr))",
  gap: "var(--nw-space-sm) var(--nw-space-md)",
  minWidth: 0,
};

const DT_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  color: "var(--nw-dim)",
  marginBottom: "2px",
};

const DD_STYLE: CSSProperties = {
  margin: 0,
  color: "var(--nw-ink)",
  fontSize: "var(--nw-size-body)",
  overflowWrap: "anywhere",
};

const APPROVAL_LIMITS_STYLE: CSSProperties = {
  paddingTop: "var(--nw-space-md)",
  borderTop: "1px solid var(--nw-hairline)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-xs)",
  fontSize: "var(--nw-size-compact)",
};

const ALERT_STYLE: CSSProperties = {
  padding: "var(--nw-space-md)",
  backgroundColor: "var(--nw-dissent-tint)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  color: "var(--nw-dissent-ink)",
  fontSize: "var(--nw-size-compact)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
};

const NOTE_TEXTAREA_STYLE: CSSProperties = {
  width: "100%",
  boxSizing: "border-box",
  minHeight: "64px",
  padding: "var(--nw-space-sm)",
  backgroundColor: "var(--nw-input-bg)",
  color: "var(--nw-ink)",
  border: "1px solid var(--nw-field-edge)",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-compact)",
  resize: "vertical",
};

const ACTION_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  gap: "var(--nw-space-sm)",
  alignItems: "center",
};

const APPROVE_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-accent)",
  color: "var(--nw-action-ink)",
  border: "1px solid transparent",
  borderRadius: "var(--nw-radius)",
  padding: "8px 14px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 700,
  cursor: "pointer",
};

const DENY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-dissent-tint)",
  color: "var(--nw-dissent-red)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  padding: "8px 14px",
  minHeight: "36px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 700,
  cursor: "pointer",
};

const REFRESH_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-accent)",
  border: "1px solid var(--nw-hairline-accent)",
  borderRadius: "var(--nw-radius)",
  padding: "6px 12px",
  minHeight: "34px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-label)",
  cursor: "pointer",
  alignSelf: "flex-start",
};

interface ToolApprovalCardViewProps {
  readonly approval: CardApprovalRequestSummary;
  readonly roomTitle: string | null;
  readonly effectiveStatus: CardApprovalStatus;
  readonly isPendingAndActionable: boolean;
  readonly busy: boolean;
  readonly conflict: CardApprovalConflictNotice | null;
  readonly note: string;
  readonly headingId: string;
  readonly noteId: string;
  readonly hasOnDecide: boolean;
  readonly hasOnRefreshState: boolean;
  readonly onRefreshButtonElement: (node: HTMLButtonElement | null) => void;
  readonly onNoteChange: (value: string) => void;
  readonly onApprove: () => void;
  readonly onDeny: () => void;
  readonly onRefresh: () => void;
}

function ToolApprovalCardView({
  approval,
  roomTitle,
  effectiveStatus,
  isPendingAndActionable,
  busy,
  conflict,
  note,
  headingId,
  noteId,
  hasOnDecide,
  hasOnRefreshState,
  onRefreshButtonElement,
  onNoteChange,
  onApprove,
  onDeny,
  onRefresh,
}: ToolApprovalCardViewProps) {
  const statusMeta = APPROVAL_STATUS_META[effectiveStatus];

  return (
    <article
      aria-labelledby={headingId}
      data-approval-id={approval.approval_id}
      data-approval-status={effectiveStatus}
      style={ARTICLE_STYLE}
    >
      <header style={HEADER_STYLE}>
        <div>
          <h3 id={headingId} style={TITLE_STYLE}>
            {approval.action_summary}
          </h3>
          <p style={{ margin: "4px 0 0", color: "var(--nw-dim)", fontSize: "var(--nw-size-note)" }}>
            Requested by <strong style={{ color: "var(--nw-ink)" }}>{approval.requester_display_name}</strong>{" "}
            (<code>{approval.requester_bot_id}</code> v{approval.requester_bot_version}) · acting for{" "}
            <code>{approval.binding.acting_principal_id}</code>
          </p>
        </div>
        <span
          style={{
            ...STATUS_BADGE_STYLE,
            color: statusMeta.color,
            border: `1px solid ${statusMeta.borderColor}`,
            backgroundColor: statusMeta.backgroundColor,
          }}
        >
          <span>{statusMeta.label}</span>
        </span>
      </header>

      <dl style={DL_STYLE}>
        <div>
          <dt style={DT_STYLE}>Purpose</dt>
          <dd style={DD_STYLE}>{approval.purpose}</dd>
        </div>

        <div>
          <dt style={DT_STYLE}>Tool and version</dt>
          <dd style={DD_STYLE}>
            <code>{approval.binding.tool_id}</code> v{approval.binding.tool_version}
          </dd>
        </div>

        <div>
          <dt style={DT_STYLE}>Affected resource</dt>
          <dd style={DD_STYLE}>
            {approval.affected_resource_summary} (<code>{approval.binding.target_resource_id}</code>)
          </dd>
        </div>

        <div>
          <dt style={DT_STYLE}>Who can see the result</dt>
          <dd style={DD_STYLE}>
            {formatDisclosureAudience(approval.binding.disclosure_audience, roomTitle)}
          </dd>
        </div>

        <div>
          <dt style={DT_STYLE}>Processing destination</dt>
          <dd style={DD_STYLE}>{formatDestination(approval.binding.destination)}</dd>
        </div>

        <div>
          <dt style={DT_STYLE}>Expiry</dt>
          <dd style={DD_STYLE}>
            <time dateTime={approval.binding.expires_at}>{approval.binding.expires_at}</time>
            {effectiveStatus === "expired" ? " (Expired)" : ""}
          </dd>
        </div>

        <div>
          <dt style={DT_STYLE}>Inputs</dt>
          <dd style={DD_STYLE}>{approval.safe_input_summary}</dd>
        </div>
      </dl>

      <section aria-label="Single-use invocation binding" style={APPROVAL_LIMITS_STYLE}>
        <div style={DT_STYLE}>Approval limits</div>
        <div>
          <strong>Single-use only (max {approval.binding.max_uses} use)</strong> · uses consumed:{" "}
          {approval.uses_consumed}/{approval.binding.max_uses} · policy revision{" "}
          <code>v{approval.binding.policy_revision}</code>
        </div>
        <div style={{ color: "var(--nw-dim)" }}>
          Reference <code>{approval.binding.binding_ref}</code> · input fingerprint{" "}
          <code title={approval.binding.canonical_args_digest}>
            {approval.binding.canonical_args_digest.slice(0, 16)}…
          </code>
        </div>
      </section>

      {effectiveStatus === "expired" && !conflict ? (
        <div role="alert" style={ALERT_STYLE}>
          <strong>Approval expired</strong>
          <span>
            This single-use approval passed its expiry ({approval.binding.expires_at}) and can no
            longer be approved. Request a fresh invocation if this action is still needed.
          </span>
        </div>
      ) : null}

      {conflict ? (
        <div role="alert" style={ALERT_STYLE}>
          <strong>Conflict ({conflict.code})</strong>
          <span>{conflict.detail}</span>
          {hasOnRefreshState ? (
            <button
              ref={onRefreshButtonElement}
              type="button"
              disabled={busy}
              onClick={onRefresh}
              style={REFRESH_BUTTON_STYLE}
            >
              Refresh approval state
            </button>
          ) : null}
        </div>
      ) : null}

      {approval.decision ? (
        <section
          aria-label="Recorded approval decision"
          style={{
            padding: "var(--nw-space-sm) var(--nw-space-md)",
            backgroundColor: "var(--nw-rail-bg)",
            border: "1px solid var(--nw-hairline)",
            fontSize: "var(--nw-size-compact)",
          }}
        >
          <div style={DT_STYLE}>Recorded decision</div>
          <div>
            <strong>{approval.decision.decision === "approve" ? "Approved" : "Denied"}</strong> by{" "}
            <code>{approval.decision.authorizer_principal_id}</code> at{" "}
            <time dateTime={approval.decision.decided_at}>{approval.decision.decided_at}</time>{" "}
            (policy v{approval.decision.policy_revision})
            {approval.decision.note ? ` — “${approval.decision.note}”` : ""}
          </div>
        </section>
      ) : null}

      {approval.status === "pending" ? (
        <div style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-sm)" }}>
          <div>
            <label htmlFor={noteId} style={{ ...DT_STYLE, display: "block" }}>
              Decision note (optional)
            </label>
            <textarea
              id={noteId}
              value={note}
              onChange={(event) => onNoteChange(event.target.value)}
              disabled={busy || !isPendingAndActionable}
              style={NOTE_TEXTAREA_STYLE}
            />
          </div>

          <div style={ACTION_ROW_STYLE}>
            <button
              type="button"
              disabled={busy || !isPendingAndActionable || !hasOnDecide}
              aria-busy={busy || undefined}
              onClick={onApprove}
              style={{
                ...APPROVE_BUTTON_STYLE,
                opacity: busy || !isPendingAndActionable || !hasOnDecide ? 0.55 : 1,
                cursor: busy || !isPendingAndActionable || !hasOnDecide ? "not-allowed" : "pointer",
              }}
            >
              Approve once
            </button>
            <button
              type="button"
              disabled={busy || !isPendingAndActionable || !hasOnDecide}
              aria-busy={busy || undefined}
              onClick={onDeny}
              style={{
                ...DENY_BUTTON_STYLE,
                opacity: busy || !isPendingAndActionable || !hasOnDecide ? 0.55 : 1,
                cursor: busy || !isPendingAndActionable || !hasOnDecide ? "not-allowed" : "pointer",
              }}
            >
              Deny
            </button>
          </div>
        </div>
      ) : null}
    </article>
  );
}

export function ToolApprovalCard({
  approval,
  roomTitle = null,
  nowIso = null,
  busy = false,
  conflict = null,
  onDecide,
  onRefreshState,
}: ToolApprovalCardProps) {
  const [note, setNote] = useState("");
  const headingId = useId();
  const noteId = useId();
  const refreshButtonRef = useRef<HTMLButtonElement | null>(null);

  const expiredByClock = approval.status === "pending" && isExpiredAt(approval.binding.expires_at, nowIso);
  const effectiveStatus: CardApprovalStatus = expiredByClock ? "expired" : approval.status;
  const isPendingAndActionable =
    approval.status === "pending" && !expiredByClock && !conflict?.requiresRefresh;

  useEffect(() => {
    if (conflict?.requiresRefresh) {
      refreshButtonRef.current?.focus();
    }
  }, [conflict?.requiresRefresh]);

  const submitDecision = (decision: CardApprovalDecisionKind) => {
    if (!onDecide || !isPendingAndActionable || busy) {
      return;
    }
    const trimmedNote = note.trim();
    void onDecide(approval.approval_id, {
      decision,
      expected_policy_revision: approval.binding.policy_revision,
      expected_canonical_args_digest: approval.binding.canonical_args_digest,
      note: trimmedNote.length > 0 ? trimmedNote : null,
    });
  };

  return (
    <ToolApprovalCardView
      approval={approval}
      roomTitle={roomTitle}
      effectiveStatus={effectiveStatus}
      isPendingAndActionable={isPendingAndActionable}
      busy={busy}
      conflict={conflict}
      note={note}
      headingId={headingId}
      noteId={noteId}
      hasOnDecide={Boolean(onDecide)}
      hasOnRefreshState={Boolean(onRefreshState)}
      onRefreshButtonElement={(node) => {
        refreshButtonRef.current = node;
      }}
      onNoteChange={setNote}
      onApprove={() => submitDecision("approve")}
      onDeny={() => submitDecision("deny")}
      onRefresh={() => void onRefreshState?.(approval.approval_id)}
    />
  );
}
