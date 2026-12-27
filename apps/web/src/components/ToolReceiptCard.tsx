import { useId, useState } from "react";
import type { CSSProperties } from "react";

export type ReceiptToolCallStatus =
  | "requested"
  | "awaiting_approval"
  | "authorized"
  | "running"
  | "completed"
  | "denied"
  | "failed"
  | "cancelled"
  | "timed_out"
  | "uncertain";

export type ReceiptApprovalStatus =
  | "pending"
  | "approved"
  | "denied"
  | "cancelled"
  | "expired"
  | "consumed";

export interface ReceiptCalculationLineage {
  readonly calculation_id: string;
  readonly calculation_name: string;
  readonly calculation_version: string;
  readonly input_evidence_ids: readonly string[];
  readonly formula_summary: string;
  readonly inputs_digest: string;
  readonly computed_at: string;
}

export interface ReceiptWorkerIsolation {
  readonly backend: "synthetic" | "docker" | "podman" | "apple_container";
  readonly network_egress: "none" | "brokered_allowlist";
  readonly read_only_root_fs: boolean;
  readonly limit_exceeded?: "cpu" | "memory" | "pids" | "timeout" | "output_bytes" | null;
  readonly vault_ref?: string | null;
}

export interface ReceiptCostSummary {
  readonly tokens_used: number;
  readonly duration_ms: number;
  readonly estimated_cost_micros: number;
  readonly currency: string;
  readonly quota_bucket?: string | null;
}

export interface CardToolCallReceipt {
  readonly tool_call_id: string;
  readonly run_id: string;
  readonly turn_id: string;
  readonly room_id: string;
  readonly bot_id: string;
  readonly bot_version: number;
  readonly tool_id: string;
  readonly tool_version: string;
  readonly status: ReceiptToolCallStatus;
  readonly revision: number;
  readonly execution_generation: number;
  readonly execution_mode: "synthetic" | "live";
  readonly canonical_args_digest: string;
  readonly safe_input_summary: string;
  readonly outcome_summary?: string | null;
  readonly approval_id?: string | null;
  readonly approval_status?: ReceiptApprovalStatus | null;
  readonly evidence_ids: readonly string[];
  readonly calculation_lineage?: ReceiptCalculationLineage;
  readonly isolation: ReceiptWorkerIsolation;
  readonly cost: ReceiptCostSummary;
  readonly post_revocation_redacted: boolean;
  readonly warnings: readonly string[];
  readonly requested_at: string;
  readonly started_at?: string | null;
  readonly completed_at?: string | null;
}

export interface ToolReceiptCardProps {
  readonly receipt: CardToolCallReceipt;
  readonly botDisplayName?: string | null;
  readonly defaultExpanded?: boolean;
  readonly onSelectEvidence?: (evidenceId: string) => void;
  readonly onSelectCalculation?: (calculationId: string) => void;
}

const MAX_COLLAPSED_SUMMARY_CHARS = 140;
const MAX_EXPANDED_SUMMARY_CHARS = 500;

interface StatusDescriptor {
  readonly symbol: string;
  readonly label: string;
  readonly color: string;
  readonly borderColor: string;
  readonly backgroundColor: string;
}

const TOOL_STATUS_META: Readonly<Record<ReceiptToolCallStatus, StatusDescriptor>> = {
  requested: {
    symbol: "○",
    label: "Requested",
    color: "var(--nw-dim)",
    borderColor: "var(--nw-hairline)",
    backgroundColor: "var(--nw-rail-bg)",
  },
  awaiting_approval: {
    symbol: "◈",
    label: "Awaiting approval",
    color: "var(--nw-amber)",
    borderColor: "var(--nw-hairline-amber)",
    backgroundColor: "var(--nw-panel-bg)",
  },
  authorized: {
    symbol: "◎",
    label: "Authorized",
    color: "var(--nw-system-blue)",
    borderColor: "var(--nw-hairline)",
    backgroundColor: "var(--nw-rail-bg)",
  },
  running: {
    symbol: "▶",
    label: "Running",
    color: "var(--nw-amber)",
    borderColor: "var(--nw-hairline-amber)",
    backgroundColor: "var(--nw-panel-bg)",
  },
  completed: {
    symbol: "✓",
    label: "Completed",
    color: "var(--nw-positive-green)",
    borderColor: "var(--nw-positive-border)",
    backgroundColor: "var(--nw-rail-bg)",
  },
  denied: {
    symbol: "✕",
    label: "Denied",
    color: "var(--nw-dissent-red)",
    borderColor: "var(--nw-dissent-red)",
    backgroundColor: "var(--nw-dissent-tint)",
  },
  failed: {
    symbol: "!",
    label: "Failed",
    color: "var(--nw-dissent-red)",
    borderColor: "var(--nw-dissent-red)",
    backgroundColor: "var(--nw-dissent-tint)",
  },
  cancelled: {
    symbol: "⊘",
    label: "Cancelled",
    color: "var(--nw-dim)",
    borderColor: "var(--nw-hairline)",
    backgroundColor: "var(--nw-rail-bg)",
  },
  timed_out: {
    symbol: "◷",
    label: "Timed out",
    color: "var(--nw-dissent-red)",
    borderColor: "var(--nw-dissent-red)",
    backgroundColor: "var(--nw-dissent-tint)",
  },
  uncertain: {
    symbol: "?",
    label: "Uncertain outcome",
    color: "var(--nw-amber)",
    borderColor: "var(--nw-hairline-amber)",
    backgroundColor: "var(--nw-dissent-tint)",
  },
};

const APPROVAL_STATUS_LABELS: Readonly<Record<ReceiptApprovalStatus, string>> = {
  pending: "Approval pending",
  approved: "Approved once",
  denied: "Approval denied",
  cancelled: "Approval cancelled",
  expired: "Approval expired",
  consumed: "Single-use consumed",
};

function boundText(value: string, maxChars: number): string {
  const normalized = value.replace(/\s+/g, " ").trim();
  if (normalized.length <= maxChars) {
    return normalized;
  }
  return `${normalized.slice(0, Math.max(1, maxChars - 1))}…`;
}

function formatUsdMicros(micros: number, currency: string): string {
  if (micros <= 0) {
    return `0.00 ${currency}`;
  }
  const amount = micros / 1_000_000;
  return `${amount.toFixed(4)} ${currency}`;
}

function formatDuration(durationMs: number): string {
  if (durationMs < 1000) {
    return `${durationMs} ms`;
  }
  return `${(durationMs / 1000).toFixed(2)} s`;
}

function formatProgressSummary(
  status: ReceiptToolCallStatus,
  approvalStatus: ReceiptApprovalStatus | null | undefined,
): string {
  const approvalStage = approvalStatus ? APPROVAL_STATUS_LABELS[approvalStatus] : "No approval required";
  switch (status) {
    case "requested":
      return `Request logged · ${approvalStage} · Execution pending`;
    case "awaiting_approval":
      return `Request logged · ${approvalStage} · Paused awaiting human approval`;
    case "authorized":
      return `Request logged · ${approvalStage} · Queued for isolated worker`;
    case "running":
      return `Request logged · ${approvalStage} · Executing in isolated worker`;
    case "completed":
      return `Request logged · ${approvalStage} · Execution completed`;
    case "denied":
      return `Request logged · ${approvalStage} · Execution blocked`;
    case "failed":
      return `Request logged · ${approvalStage} · Execution failed`;
    case "cancelled":
      return `Request logged · ${approvalStage} · Execution cancelled`;
    case "timed_out":
      return `Request logged · ${approvalStage} · Execution timed out`;
    case "uncertain":
      return `Request logged · ${approvalStage} · Outcome uncertain after interruption`;
  }
}

const CARD_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-md)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-sm)",
  maxWidth: "100%",
  minWidth: 0,
  boxSizing: "border-box",
  overflowWrap: "anywhere",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

const HEADER_ROW_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
};

const TITLE_GROUP_STYLE: CSSProperties = {
  display: "flex",
  flexWrap: "wrap",
  alignItems: "center",
  gap: "var(--nw-space-sm)",
  minWidth: 0,
};

const TOOL_NAME_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-compact)",
  fontWeight: 600,
  color: "var(--nw-bone)",
};

const BADGE_BASE_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: "4px",
  padding: "2px 8px",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.04em",
  textTransform: "uppercase",
};

const TOGGLE_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-amber)",
  border: "1px solid var(--nw-hairline-amber)",
  borderRadius: "var(--nw-radius)",
  padding: "6px 10px",
  minHeight: "32px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.05em",
  textTransform: "uppercase",
  cursor: "pointer",
};

const SUMMARY_LINE_STYLE: CSSProperties = {
  margin: 0,
  color: "var(--nw-bone-2)",
  fontSize: "var(--nw-size-body)",
  lineHeight: 1.45,
};

const DETAILS_REGION_STYLE: CSSProperties = {
  marginTop: "var(--nw-space-xs)",
  paddingTop: "var(--nw-space-md)",
  borderTop: "1px solid var(--nw-hairline)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-md)",
  minWidth: 0,
};

const DL_STYLE: CSSProperties = {
  margin: 0,
  display: "grid",
  gridTemplateColumns: "repeat(auto-fit, minmax(200px, 1fr))",
  gap: "var(--nw-space-sm) var(--nw-space-md)",
  minWidth: 0,
};

const DT_STYLE: CSSProperties = {
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  letterSpacing: "0.06em",
  textTransform: "uppercase",
  color: "var(--nw-dim)",
  marginBottom: "2px",
};

const DD_STYLE: CSSProperties = {
  margin: 0,
  color: "var(--nw-bone)",
  fontSize: "var(--nw-size-compact)",
  overflowWrap: "anywhere",
};

const LINK_LIST_STYLE: CSSProperties = {
  margin: 0,
  padding: 0,
  listStyle: "none",
  display: "flex",
  flexWrap: "wrap",
  gap: "var(--nw-space-xs)",
};

const EVIDENCE_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-rail-bg)",
  color: "var(--nw-system-blue)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "4px 8px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  cursor: "pointer",
};

const EVIDENCE_STATIC_BADGE_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-rail-bg)",
  color: "var(--nw-dim)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  padding: "4px 8px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  display: "inline-block",
};

const NOTICE_STYLE: CSSProperties = {
  margin: 0,
  padding: "var(--nw-space-sm) var(--nw-space-md)",
  backgroundColor: "var(--nw-dissent-tint)",
  border: "1px solid var(--nw-dissent-red)",
  borderRadius: "var(--nw-radius)",
  color: "var(--nw-dissent-ink)",
  fontSize: "var(--nw-size-compact)",
};

interface ToolReceiptCardViewProps {
  readonly receipt: CardToolCallReceipt;
  readonly botDisplayName: string | null;
  readonly expanded: boolean;
  readonly headingId: string;
  readonly detailsId: string;
  readonly onToggleExpanded: () => void;
  readonly onSelectEvidence?: (evidenceId: string) => void;
  readonly onSelectCalculation?: (calculationId: string) => void;
}

function ToolReceiptCardView({
  receipt,
  botDisplayName,
  expanded,
  headingId,
  detailsId,
  onToggleExpanded,
  onSelectEvidence,
  onSelectCalculation,
}: ToolReceiptCardViewProps) {
  const statusMeta = TOOL_STATUS_META[receipt.status];
  const approvalLabel = receipt.approval_status
    ? APPROVAL_STATUS_LABELS[receipt.approval_status]
    : null;
  const collapsedSummary = boundText(receipt.safe_input_summary, MAX_COLLAPSED_SUMMARY_CHARS);
  const expandedSummary = boundText(receipt.safe_input_summary, MAX_EXPANDED_SUMMARY_CHARS);
  const outcomeSummary = receipt.outcome_summary
    ? boundText(receipt.outcome_summary, MAX_EXPANDED_SUMMARY_CHARS)
    : null;
  const calculationLineage = receipt.calculation_lineage;

  return (
    <article
      aria-labelledby={headingId}
      data-tool-call-id={receipt.tool_call_id}
      data-tool-status={receipt.status}
      data-receipt-revision={receipt.revision}
      style={CARD_STYLE}
    >
      <header style={HEADER_ROW_STYLE}>
        <div style={TITLE_GROUP_STYLE}>
          <span id={headingId} style={TOOL_NAME_STYLE}>
            {receipt.tool_id} <span style={{ color: "var(--nw-dim)" }}>v{receipt.tool_version}</span>
          </span>
          <span
            style={{
              ...BADGE_BASE_STYLE,
              color: statusMeta.color,
              border: `1px solid ${statusMeta.borderColor}`,
              backgroundColor: statusMeta.backgroundColor,
            }}
          >
            <span aria-hidden="true">{statusMeta.symbol}</span>
            <span>{statusMeta.label}</span>
          </span>
          {approvalLabel ? (
            <span
              style={{
                ...BADGE_BASE_STYLE,
                color: "var(--nw-amber)",
                border: "1px solid var(--nw-hairline-amber)",
                backgroundColor: "var(--nw-panel-bg)",
              }}
            >
              {approvalLabel}
            </span>
          ) : null}
          <span
            style={{
              ...BADGE_BASE_STYLE,
              color: "var(--nw-dim)",
              border: "1px solid var(--nw-hairline)",
              backgroundColor: "var(--nw-rail-bg)",
            }}
          >
            {receipt.execution_mode === "live" ? "Live mode" : "Synthetic mode"}
          </span>
        </div>

        <button
          type="button"
          aria-expanded={expanded}
          aria-controls={detailsId}
          onClick={onToggleExpanded}
          style={TOGGLE_BUTTON_STYLE}
        >
          {expanded ? "Hide receipt" : "Inspect receipt"}
        </button>
      </header>

      <p style={SUMMARY_LINE_STYLE}>
        <strong style={{ color: "var(--nw-bone)" }}>
          {botDisplayName ?? receipt.bot_id}
        </strong>{" "}
        <span style={{ color: "var(--nw-dim)" }}>(v{receipt.bot_version})</span>
        {" · "}
        {collapsedSummary}
      </p>

      {expanded ? (
        <div
          id={detailsId}
          role="region"
          aria-label={`Tool receipt details for ${receipt.tool_id}`}
          style={DETAILS_REGION_STYLE}
        >
          {receipt.post_revocation_redacted ? (
            <p role="status" style={NOTICE_STYLE}>
              Restricted details withheld after evidence revocation; permitted historical attribution
              remains visible.
            </p>
          ) : null}

          <dl style={DL_STYLE}>
            <div>
              <dt style={DT_STYLE}>Execution progress</dt>
              <dd style={DD_STYLE}>
                {formatProgressSummary(receipt.status, receipt.approval_status)}
              </dd>
            </div>

            <div>
              <dt style={DT_STYLE}>Safe input summary</dt>
              <dd style={DD_STYLE}>{expandedSummary}</dd>
            </div>

            <div>
              <dt style={DT_STYLE}>Outcome</dt>
              <dd style={DD_STYLE}>
                {outcomeSummary ?? "Awaiting terminal execution outcome."}
              </dd>
            </div>

            <div>
              <dt style={DT_STYLE}>Approval state</dt>
              <dd style={DD_STYLE}>
                {receipt.approval_id
                  ? `${approvalLabel ?? "Linked"} (${receipt.approval_id})`
                  : "Not required for this invocation"}
              </dd>
            </div>

            <div>
              <dt style={DT_STYLE}>Cost &amp; quota</dt>
              <dd style={DD_STYLE}>
                {formatUsdMicros(receipt.cost.estimated_cost_micros, receipt.cost.currency)}
                {" · "}
                {receipt.cost.tokens_used} tokens
                {" · "}
                {formatDuration(receipt.cost.duration_ms)}
                {receipt.cost.quota_bucket ? ` · bucket ${receipt.cost.quota_bucket}` : ""}
              </dd>
            </div>

            <div>
              <dt style={DT_STYLE}>Isolation</dt>
              <dd style={DD_STYLE}>
                {receipt.isolation.backend} · egress: {receipt.isolation.network_egress}
                {receipt.isolation.read_only_root_fs ? " · read-only root FS" : ""}
                {receipt.isolation.limit_exceeded
                  ? ` · limit exceeded: ${receipt.isolation.limit_exceeded}`
                  : ""}
                {receipt.isolation.vault_ref ? ` · vault ref: ${receipt.isolation.vault_ref}` : ""}
              </dd>
            </div>

            <div>
              <dt style={DT_STYLE}>Invocation metadata</dt>
              <dd style={DD_STYLE}>
                <code>{receipt.tool_call_id}</code> · run <code>{receipt.run_id}</code> · gen{" "}
                {receipt.execution_generation} · rev {receipt.revision}
              </dd>
            </div>

            <div>
              <dt style={DT_STYLE}>Canonical args digest</dt>
              <dd style={DD_STYLE}>
                <code title={receipt.canonical_args_digest}>
                  {receipt.canonical_args_digest.slice(0, 16)}…
                </code>
              </dd>
            </div>
          </dl>

          {receipt.evidence_ids.length > 0 ? (
            <div>
              <div style={DT_STYLE}>Linked evidence</div>
              <ul style={LINK_LIST_STYLE} aria-label="Linked evidence">
                {receipt.evidence_ids.map((evidenceId) => (
                  <li key={evidenceId}>
                    {onSelectEvidence ? (
                      <button
                        type="button"
                        onClick={() => onSelectEvidence(evidenceId)}
                        style={EVIDENCE_BUTTON_STYLE}
                      >
                        {evidenceId}
                      </button>
                    ) : (
                      <code style={EVIDENCE_STATIC_BADGE_STYLE}>{evidenceId}</code>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}

          {calculationLineage ? (
            <section aria-label="Calculation lineage">
              <div style={DT_STYLE}>Calculation lineage</div>
              <p style={{ ...DD_STYLE, marginBottom: "var(--nw-space-xs)" }}>
                <strong>{calculationLineage.calculation_name}</strong>{" "}
                <span style={{ color: "var(--nw-dim)" }}>
                  v{calculationLineage.calculation_version}
                </span>
                {" · "}
                {calculationLineage.formula_summary}
              </p>
              <div style={LINK_LIST_STYLE}>
                {onSelectCalculation ? (
                  <button
                    type="button"
                    onClick={() => onSelectCalculation(calculationLineage.calculation_id)}
                    style={EVIDENCE_BUTTON_STYLE}
                  >
                    Calculation {calculationLineage.calculation_id}
                  </button>
                ) : (
                  <code style={EVIDENCE_STATIC_BADGE_STYLE}>
                    Calculation {calculationLineage.calculation_id}
                  </code>
                )}
                {calculationLineage.input_evidence_ids.map((inputId) =>
                  onSelectEvidence ? (
                    <button
                      key={inputId}
                      type="button"
                      onClick={() => onSelectEvidence(inputId)}
                      style={EVIDENCE_BUTTON_STYLE}
                    >
                      Input {inputId}
                    </button>
                  ) : (
                    <code key={inputId} style={EVIDENCE_STATIC_BADGE_STYLE}>
                      Input {inputId}
                    </code>
                  ),
                )}
              </div>
            </section>
          ) : null}

          {receipt.warnings.length > 0 ? (
            <div role="status" aria-label="Receipt warnings">
              <div style={DT_STYLE}>Warnings</div>
              <ul style={{ margin: 0, paddingLeft: "18px", color: "var(--nw-amber)" }}>
                {receipt.warnings.map((warning, index) => (
                  <li key={`${receipt.tool_call_id}-warn-${index}`} style={{ fontSize: "var(--nw-size-compact)" }}>
                    {boundText(warning, MAX_EXPANDED_SUMMARY_CHARS)}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}

export function ToolReceiptCard({
  receipt,
  botDisplayName = null,
  defaultExpanded = false,
  onSelectEvidence,
  onSelectCalculation,
}: ToolReceiptCardProps) {
  const [expanded, setExpanded] = useState<boolean>(defaultExpanded);
  const headingId = useId();
  const detailsId = useId();

  return (
    <ToolReceiptCardView
      receipt={receipt}
      botDisplayName={botDisplayName}
      expanded={expanded}
      headingId={headingId}
      detailsId={detailsId}
      onToggleExpanded={() => setExpanded((current) => !current)}
      onSelectEvidence={onSelectEvidence}
      onSelectCalculation={onSelectCalculation}
    />
  );
}
