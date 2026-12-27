import type { CSSProperties } from "react";

export interface HandoffPrincipalSummary {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
}

export type HandoffCardStatus = "accepted" | "completed" | "failed" | "cancelled" | "rejected";

export interface HandoffCardData {
  readonly handoff_id: string;
  readonly turn_id: string;
  readonly room_id: string;
  readonly requester_principal_id: string;
  readonly target_principal_id: string;
  readonly task: string;
  readonly parent_run_id: string;
  readonly originating_message_id: string;
  readonly child_run_id?: string | null;
  readonly result_contribution_id?: string | null;
  readonly hop_depth: number;
  readonly status: HandoffCardStatus;
  readonly rejection_reason?: string | null;
  readonly created_at: string;
}

export interface HandoffCardProps {
  readonly handoff: HandoffCardData;
  readonly participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>;
  readonly maxHandoffHops?: number | null;
  readonly idPrefix?: string;
  readonly onSelectMessage?: (contributionId: string) => void;
  readonly onSelectResult?: (contributionId: string) => void;
}

const CARD_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderLeft: "3px solid var(--nw-system-blue)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-compact)",
};

const REJECTED_CARD_STYLE: CSSProperties = {
  ...CARD_STYLE,
  borderLeft: "3px solid var(--nw-dissent-red)",
  backgroundColor: "var(--nw-dissent-card-tint)",
};

const HEADER_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  borderBottom: "1px solid var(--nw-hairline)",
  paddingBottom: "var(--nw-space-xs)",
};

const META_LIST_STYLE: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "auto 1fr",
  gap: "4px 12px",
  margin: 0,
  fontSize: "var(--nw-size-note)",
};

const TERM_STYLE: CSSProperties = {
  color: "var(--nw-dim)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
};

const DETAIL_STYLE: CSSProperties = {
  margin: 0,
  color: "var(--nw-bone-2)",
  wordBreak: "break-word",
};

const LINK_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  color: "var(--nw-amber)",
  border: "none",
  padding: 0,
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-data)",
  textDecoration: "underline",
  cursor: "pointer",
  textAlign: "left",
};

const REJECTION_BOX_STYLE: CSSProperties = {
  border: "1px solid var(--nw-dissent-red)",
  backgroundColor: "var(--nw-dissent-tint)",
  color: "var(--nw-dissent-ink)",
  padding: "var(--nw-space-sm)",
  fontSize: "var(--nw-size-note)",
};

function formatHandoffStatus(status: HandoffCardStatus): string {
  switch (status) {
    case "accepted":
      return "Accepted";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
    case "rejected":
      return "Rejected";
  }
}

function statusBadgeStyle(status: HandoffCardStatus): CSSProperties {
  const color =
    status === "completed"
      ? "var(--nw-positive-green)"
      : status === "rejected" || status === "failed"
        ? "var(--nw-dissent-red)"
        : status === "cancelled"
          ? "var(--nw-dim)"
          : "var(--nw-amber)";
  return {
    fontFamily: "var(--nw-font-mono)",
    fontSize: "var(--nw-size-label)",
    textTransform: "uppercase",
    letterSpacing: "0.08em",
    color,
    border: `1px solid ${color}`,
    padding: "1px 6px",
  };
}

function resolvePrincipalLabel(
  principalId: string,
  participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>,
): string {
  const found =
    participantsById && Object.hasOwn(participantsById, principalId)
      ? participantsById[principalId]
      : undefined;
  if (!found) {
    return principalId;
  }
  return found.handle ? `${found.display_name} (${found.handle})` : found.display_name;
}

function resolvePrincipalShortName(
  principalId: string,
  participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>,
): string {
  const found =
    participantsById && Object.hasOwn(participantsById, principalId)
      ? participantsById[principalId]
      : undefined;
  return found ? found.display_name : principalId;
}

export function HandoffCard({
  handoff,
  participantsById,
  maxHandoffHops = null,
  idPrefix,
  onSelectMessage,
  onSelectResult,
}: HandoffCardProps) {
  const isRejected = handoff.status === "rejected" || Boolean(handoff.rejection_reason);
  const headingId = `${idPrefix ? `${idPrefix}-` : ""}handoff-heading-${handoff.handoff_id}`;
  const requesterLabel = resolvePrincipalLabel(handoff.requester_principal_id, participantsById);
  const targetLabel = resolvePrincipalLabel(handoff.target_principal_id, participantsById);
  const requesterShort = resolvePrincipalShortName(handoff.requester_principal_id, participantsById);
  const targetShort = resolvePrincipalShortName(handoff.target_principal_id, participantsById);
  const statusWords = formatHandoffStatus(handoff.status);
  const depthLabel =
    typeof maxHandoffHops === "number" && maxHandoffHops > 0
      ? `HANDOFF · DEPTH ${handoff.hop_depth}/${maxHandoffHops}`
      : `Handoff · Hop ${handoff.hop_depth}`;

  return (
    <article
      aria-labelledby={headingId}
      data-handoff-id={handoff.handoff_id}
      data-handoff-status={handoff.status}
      data-hop-depth={handoff.hop_depth}
      style={isRejected ? REJECTED_CARD_STYLE : CARD_STYLE}
    >
      <div style={HEADER_STYLE}>
        <h4
          id={headingId}
          style={{
            margin: 0,
            fontFamily: "var(--nw-font-mono)",
            fontSize: "var(--nw-size-data)",
            color: isRejected ? "var(--nw-dissent-red)" : "var(--nw-system-blue)",
            letterSpacing: "0.06em",
            textTransform: "uppercase",
          }}
        >
          {depthLabel}
        </h4>
        <span style={statusBadgeStyle(handoff.status)}>{statusWords}</span>
      </div>

      <div
        style={{
          fontFamily: "var(--nw-font-ui)",
          fontSize: "var(--nw-size-compact)",
          fontWeight: 600,
          color: "var(--nw-bone)",
          overflowWrap: "anywhere",
        }}
        data-handoff-route="true"
      >
        {requesterShort} → {targetShort}
      </div>

      <p
        style={{
          margin: 0,
          color: "var(--nw-bone)",
          fontFamily: "var(--nw-font-editorial)",
          fontSize: "var(--nw-size-body)",
        }}
      >
        {handoff.task}
      </p>

      <dl style={META_LIST_STYLE}>
        <dt style={TERM_STYLE}>Requester</dt>
        <dd style={DETAIL_STYLE}>{requesterLabel}</dd>

        <dt style={TERM_STYLE}>Target</dt>
        <dd style={DETAIL_STYLE}>{targetLabel}</dd>

        <dt style={TERM_STYLE}>Parent run</dt>
        <dd style={{ ...DETAIL_STYLE, fontFamily: "var(--nw-font-mono)" }}>
          {handoff.parent_run_id}
        </dd>

        <dt style={TERM_STYLE}>Originating message</dt>
        <dd style={DETAIL_STYLE}>
          {onSelectMessage ? (
            <button
              type="button"
              style={LINK_BUTTON_STYLE}
              onClick={() => onSelectMessage(handoff.originating_message_id)}
            >
              {handoff.originating_message_id}
            </button>
          ) : (
            <span style={{ fontFamily: "var(--nw-font-mono)" }}>
              {handoff.originating_message_id}
            </span>
          )}
        </dd>

        <dt style={TERM_STYLE}>Linked result</dt>
        <dd style={DETAIL_STYLE}>
          {handoff.result_contribution_id ? (
            onSelectResult ? (
              <button
                type="button"
                style={LINK_BUTTON_STYLE}
                onClick={() => onSelectResult(handoff.result_contribution_id!)}
              >
                {handoff.result_contribution_id}
              </button>
            ) : (
              <span style={{ fontFamily: "var(--nw-font-mono)" }}>
                {handoff.result_contribution_id}
              </span>
            )
          ) : (
            <span style={{ color: "var(--nw-dim)" }}>
              {handoff.status === "rejected"
                ? "No result (handoff rejected)"
                : handoff.status === "cancelled"
                  ? "No result (handoff cancelled)"
                  : "Pending result"}
            </span>
          )}
        </dd>
      </dl>

      {isRejected ? (
        <div role="status" style={REJECTION_BOX_STYLE} data-handoff-rejection="true">
          <strong>Handoff rejected:</strong>{" "}
          {handoff.rejection_reason ?? "Rejected by room cycle or handoff limit policy."}
        </div>
      ) : null}
    </article>
  );
}
