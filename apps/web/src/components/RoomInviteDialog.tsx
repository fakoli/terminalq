import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties, FormEvent, FormEventHandler, KeyboardEvent, KeyboardEventHandler } from "react";

export interface InviteBotDisclosure {
  readonly operator_name: string;
  readonly processing_destination: string;
  readonly requested_capabilities: readonly string[];
  readonly effective_permissions: readonly string[];
  readonly personal_resource_access_granted: false;
  readonly private_publish_permission_granted: false;
}

export interface InviteHistoryBoundary {
  readonly mode: "future_only" | "explicit_range";
  readonly visible_from_seq: number;
  readonly visible_through_seq?: number | null;
  readonly summary: string;
}

export interface InvitePreviewRecord {
  readonly invitation_id: string;
  readonly room_id: string;
  readonly room_title: string;
  readonly invitation_code: string;
  readonly room_role: "member" | "viewer";
  readonly history_boundary: InviteHistoryBoundary;
  readonly included_context_summary: string;
  readonly bot_disclosure?: InviteBotDisclosure;
}

export interface InvitePreviewData {
  readonly invitation: InvitePreviewRecord;
  readonly personal_resource_access_granted: false;
  readonly private_publish_permission_granted: false;
  readonly can_accept: boolean;
  readonly unavailable_reason?: string | null;
}

export interface InviteCreatePayload {
  readonly invitee_principal_id: string;
  readonly invitee_kind: "human" | "bot";
  readonly room_role: "member" | "viewer";
  readonly history_mode: "future_only" | "explicit_range";
  readonly history_visible_from_seq?: number | null;
  readonly confirm_bot_disclosure?: boolean;
  readonly expected_roster_revision?: number;
  readonly idempotency_key: string;
}

export interface InviteAcceptPayload {
  readonly confirm_role_and_boundary: true;
  readonly invitation_code?: string;
  readonly idempotency_key: string;
}

export interface InvitableBotCandidate {
  readonly principal_id: string;
  readonly display_name: string;
  readonly handle?: string;
  readonly disclosure: InviteBotDisclosure;
}

export interface RoomInviteDialogProps {
  readonly open: boolean;
  readonly mode: "create" | "accept";
  readonly roomTitle?: string;
  readonly includedContextSummary?: string;
  readonly currentWatermarkSeq?: number;
  readonly rosterRevision?: number;
  readonly botCandidates?: readonly InvitableBotCandidate[];
  readonly preview?: InvitePreviewData | null;
  readonly submitting?: boolean;
  readonly error?: string | null;
  readonly onClose: () => void;
  readonly onCreateInvitation?: (request: InviteCreatePayload) => Promise<void> | void;
  readonly onAcceptInvitation?: (
    invitationId: string,
    request: InviteAcceptPayload,
  ) => Promise<void> | void;
}

export interface RoomInviteDialogViewProps {
  readonly open: boolean;
  readonly mode: "create" | "accept";
  readonly titleId: string;
  readonly roomTitle: string;
  readonly includedContextSummary: string;
  readonly currentWatermarkSeq: number;
  readonly botCandidates: readonly InvitableBotCandidate[];
  readonly selectedBot: InvitableBotCandidate | null;
  readonly preview: InvitePreviewData | null;
  readonly submitting: boolean;
  readonly visibleError: string | null;
  readonly inviteeKind: "human" | "bot";
  readonly inviteePrincipalId: string;
  readonly roomRole: "member" | "viewer";
  readonly historyMode: "future_only" | "explicit_range";
  readonly historyFromSeq: string;
  readonly confirmBotDisclosure: boolean;
  readonly confirmAcceptTerms: boolean;
  readonly onInviteeKindChange: (kind: "human" | "bot") => void;
  readonly onInviteePrincipalIdChange: (value: string) => void;
  readonly onSelectedBotIdChange: (botId: string) => void;
  readonly onRoomRoleChange: (role: "member" | "viewer") => void;
  readonly onHistoryModeChange: (mode: "future_only" | "explicit_range") => void;
  readonly onHistoryFromSeqChange: (value: string) => void;
  readonly onConfirmBotDisclosureChange: (checked: boolean) => void;
  readonly onConfirmAcceptTermsChange: (checked: boolean) => void;
  readonly onInitialFocusElement: (element: HTMLElement | null) => void;
  readonly onAcceptCheckboxElement: (element: HTMLInputElement | null) => void;
  readonly onKeyDown: KeyboardEventHandler<HTMLElement>;
  readonly onClose: () => void;
  readonly onCreateSubmit: FormEventHandler<HTMLElement>;
  readonly onAcceptSubmit: FormEventHandler<HTMLElement>;
}

const BACKDROP_STYLE: CSSProperties = {
  position: "fixed",
  inset: 0,
  zIndex: 200,
  backgroundColor: "rgba(14, 12, 9, 0.82)",
  display: "flex",
  alignItems: "center",
  justifyContent: "center",
  padding: "var(--nw-space-lg)",
};

const DIALOG_STYLE: CSSProperties = {
  width: "min(580px, 100%)",
  maxHeight: "90vh",
  overflowY: "auto",
  backgroundColor: "var(--nw-panel-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline-amber)",
  padding: "var(--nw-space-lg)",
  display: "flex",
  flexDirection: "column",
  gap: "var(--nw-space-md)",
};

const DISCLOSURE_BOX_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  border: "1px solid var(--nw-hairline-amber)",
  padding: "var(--nw-space-md)",
  fontSize: "var(--nw-size-compact)",
};

const FIELD_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "4px",
};

const INPUT_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-input-bg)",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  padding: "8px 10px",
  fontFamily: "var(--nw-font-ui)",
  fontSize: "var(--nw-size-ui-base)",
};

const FOOTER_STYLE: CSSProperties = {
  display: "flex",
  justifyContent: "flex-end",
  gap: "var(--nw-space-sm)",
  paddingTop: "var(--nw-space-sm)",
  borderTop: "1px solid var(--nw-hairline)",
};

const PRIMARY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-amber)",
  color: "var(--nw-masthead-ink)",
  border: "1px solid var(--nw-mast-rule)",
  padding: "8px 14px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  textTransform: "uppercase",
  letterSpacing: "0.08em",
  cursor: "pointer",
};

const SECONDARY_BUTTON_STYLE: CSSProperties = {
  backgroundColor: "transparent",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  padding: "8px 14px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  textTransform: "uppercase",
  letterSpacing: "0.08em",
  cursor: "pointer",
};

function makeIdempotencyKey(prefix: string, counter: number): string {
  return `${prefix}_${Date.now()}_${counter}`;
}

function botDisclosureSignature(candidate: InvitableBotCandidate | null): string | null {
  if (!candidate) {
    return null;
  }
  return JSON.stringify([
    candidate.principal_id,
    candidate.disclosure.operator_name,
    candidate.disclosure.processing_destination,
    candidate.disclosure.requested_capabilities,
    candidate.disclosure.effective_permissions,
  ]);
}

function buildInviteCreatePayload(params: {
  readonly targetPrincipal: string;
  readonly inviteeKind: "human" | "bot";
  readonly roomRole: "member" | "viewer";
  readonly historyMode: "future_only" | "explicit_range";
  readonly parsedFromSeq: number | null;
  readonly rosterRevision?: number;
  readonly idempotencyKey: string;
}): InviteCreatePayload {
  return {
    invitee_principal_id: params.targetPrincipal,
    invitee_kind: params.inviteeKind,
    room_role: params.roomRole,
    history_mode: params.historyMode,
    history_visible_from_seq:
      params.historyMode === "explicit_range" ? params.parsedFromSeq : null,
    ...(params.inviteeKind === "bot" ? { confirm_bot_disclosure: true } : {}),
    ...(params.rosterRevision !== undefined
      ? { expected_roster_revision: params.rosterRevision }
      : {}),
    idempotency_key: params.idempotencyKey,
  };
}

interface BotDisclosureSectionProps {
  readonly disclosure: InviteBotDisclosure;
}

function BotDisclosureSection({ disclosure }: BotDisclosureSectionProps) {
  return (
    <div style={DISCLOSURE_BOX_STYLE} data-testid="bot-disclosure-panel">
      <p className="nw-micro" style={{ margin: "0 0 8px 0", color: "var(--nw-amber)" }}>
        BOT CAPABILITY &amp; OPERATOR DISCLOSURE
      </p>
      <dl style={{ margin: 0, display: "grid", gap: "6px" }}>
        <div>
          <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
            Operator
          </dt>
          <dd style={{ margin: 0 }} data-testid="bot-disclosure-operator">
            {disclosure.operator_name}
          </dd>
        </div>
        <div>
          <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
            Processing destination
          </dt>
          <dd style={{ margin: 0 }} data-testid="bot-disclosure-destination">
            {disclosure.processing_destination}
          </dd>
        </div>
        <div>
          <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
            Requested capabilities
          </dt>
          <dd style={{ margin: 0 }} data-testid="bot-disclosure-capabilities">
            {disclosure.requested_capabilities.length > 0
              ? disclosure.requested_capabilities.join(", ")
              : "None"}
          </dd>
        </div>
        <div>
          <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
            Effective room permissions
          </dt>
          <dd style={{ margin: 0 }} data-testid="bot-disclosure-permissions">
            {disclosure.effective_permissions.length > 0
              ? disclosure.effective_permissions.join(", ")
              : "None"}
          </dd>
        </div>
      </dl>
      <p className="nw-micro" style={{ margin: "8px 0 0 0", color: "var(--nw-bone-2)" }}>
        Joining does not grant personal resource access or permission to publish private results.
      </p>
    </div>
  );
}

export function RoomInviteDialogView({
  open,
  mode,
  titleId,
  roomTitle,
  includedContextSummary,
  currentWatermarkSeq,
  botCandidates,
  selectedBot,
  preview,
  submitting,
  visibleError,
  inviteeKind,
  inviteePrincipalId,
  roomRole,
  historyMode,
  historyFromSeq,
  confirmBotDisclosure,
  confirmAcceptTerms,
  onInviteeKindChange,
  onInviteePrincipalIdChange,
  onSelectedBotIdChange,
  onRoomRoleChange,
  onHistoryModeChange,
  onHistoryFromSeqChange,
  onConfirmBotDisclosureChange,
  onConfirmAcceptTermsChange,
  onInitialFocusElement,
  onAcceptCheckboxElement,
  onKeyDown,
  onClose,
  onCreateSubmit,
  onAcceptSubmit,
}: RoomInviteDialogViewProps) {
  if (!open) {
    return null;
  }

  return (
    <div style={BACKDROP_STYLE} onKeyDown={onKeyDown}>
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        style={DIALOG_STYLE}
        data-testid={mode === "accept" ? "room-invite-accept-dialog" : "room-invite-create-dialog"}
      >
        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
          <h2 id={titleId} style={{ margin: 0, fontFamily: "var(--nw-font-editorial)" }}>
            {mode === "accept"
              ? `Join ${preview?.invitation.room_title ?? roomTitle}`
              : `Invite to ${roomTitle}`}
          </h2>
          <button
            type="button"
            style={SECONDARY_BUTTON_STYLE}
            onClick={onClose}
            aria-label="Close dialog"
          >
            Close
          </button>
        </div>

        {visibleError ? (
          <div
            role="alert"
            style={{
              padding: "8px 10px",
              border: "1px solid var(--nw-dissent-red)",
              backgroundColor: "var(--nw-dissent-tint)",
              color: "var(--nw-dissent-ink)",
            }}
          >
            {visibleError}
          </div>
        ) : null}

        {mode === "accept" ? (
          preview ? (
            <form
              onSubmit={onAcceptSubmit}
              style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-md)" }}
            >
              <div style={DISCLOSURE_BOX_STYLE} data-testid="invite-accept-summary">
                <p className="nw-micro" style={{ margin: "0 0 8px 0", color: "var(--nw-amber)" }}>
                  INVITATION TERMS BEFORE JOINING
                </p>
                <dl style={{ margin: 0, display: "grid", gap: "6px" }}>
                  <div>
                    <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                      Assigned role
                    </dt>
                    <dd style={{ margin: 0 }} data-testid="invite-accept-role">
                      {preview.invitation.room_role}
                    </dd>
                  </div>
                  <div>
                    <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                      History boundary
                    </dt>
                    <dd style={{ margin: 0 }} data-testid="invite-accept-boundary">
                      {preview.invitation.history_boundary.mode === "future_only"
                        ? "Future messages only"
                        : `Explicit range (from seq ${preview.invitation.history_boundary.visible_from_seq}${
                            preview.invitation.history_boundary.visible_through_seq !== undefined &&
                            preview.invitation.history_boundary.visible_through_seq !== null
                              ? ` through seq ${preview.invitation.history_boundary.visible_through_seq}`
                              : ""
                          })`}
                      {" — "}
                      {preview.invitation.history_boundary.summary}
                    </dd>
                  </div>
                  <div>
                    <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                      Included context
                    </dt>
                    <dd style={{ margin: 0 }} data-testid="invite-accept-context">
                      {preview.invitation.included_context_summary}
                    </dd>
                  </div>
                </dl>
                <p className="nw-micro" style={{ margin: "8px 0 0 0", color: "var(--nw-bone-2)" }}>
                  Joining grants neither personal resource access nor permission to publish private
                  results.
                </p>
              </div>

              {preview.invitation.bot_disclosure ? (
                <BotDisclosureSection disclosure={preview.invitation.bot_disclosure} />
              ) : null}

              {!preview.can_accept ? (
                <div
                  role="alert"
                  style={{
                    padding: "8px 10px",
                    border: "1px solid var(--nw-dissent-red)",
                    color: "var(--nw-dissent-ink)",
                  }}
                >
                  {preview.unavailable_reason ?? "This invitation cannot be accepted."}
                </div>
              ) : (
                <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
                  <input
                    ref={onAcceptCheckboxElement}
                    type="checkbox"
                    checked={confirmAcceptTerms}
                    onChange={(event) => onConfirmAcceptTermsChange(event.target.checked)}
                    data-testid="confirm-accept-invite-checkbox"
                  />
                  <span>
                    I confirm my assigned role ({preview.invitation.room_role}) and history
                    boundary before joining.
                  </span>
                </label>
              )}

              <div style={FOOTER_STYLE}>
                <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onClose}>
                  Cancel
                </button>
                <button
                  type="submit"
                  style={PRIMARY_BUTTON_STYLE}
                  disabled={submitting || !preview.can_accept || !confirmAcceptTerms}
                  data-testid="confirm-accept-invite-submit"
                >
                  {submitting ? "Joining…" : "Accept and join room"}
                </button>
              </div>
            </form>
          ) : (
            <p className="nw-desk-empty">Loading invitation terms…</p>
          )
        ) : (
          <form
            onSubmit={onCreateSubmit}
            style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-md)" }}
          >
            <div style={FIELD_STYLE}>
              <label htmlFor="nw-invite-kind" className="nw-micro">
                PARTICIPANT TYPE
              </label>
              <select
                ref={onInitialFocusElement}
                id="nw-invite-kind"
                value={inviteeKind}
                onChange={(event) =>
                  onInviteeKindChange(event.target.value === "bot" ? "bot" : "human")
                }
                style={INPUT_STYLE}
              >
                <option value="human">Human participant</option>
                <option value="bot" disabled={botCandidates.length === 0}>
                  {botCandidates.length === 0
                    ? "Bot participant (no disclosed bots available)"
                    : "Bot participant"}
                </option>
              </select>
            </div>

            {inviteeKind === "bot" && botCandidates.length > 0 ? (
              <div style={FIELD_STYLE}>
                <label htmlFor="nw-invite-bot-select" className="nw-micro">
                  SELECT BOT
                </label>
                <select
                  id="nw-invite-bot-select"
                  value={selectedBot?.principal_id ?? ""}
                  onChange={(event) => onSelectedBotIdChange(event.target.value)}
                  style={INPUT_STYLE}
                >
                  {botCandidates.map((candidate) => (
                    <option key={candidate.principal_id} value={candidate.principal_id}>
                      {candidate.display_name}
                      {candidate.handle ? ` (${candidate.handle})` : ""}
                    </option>
                  ))}
                </select>
              </div>
            ) : (
              <div style={FIELD_STYLE}>
                <label htmlFor="nw-invite-principal" className="nw-micro">
                  INVITEE PRINCIPAL ID
                </label>
                <input
                  id="nw-invite-principal"
                  type="text"
                  value={inviteePrincipalId}
                  onChange={(event) => onInviteePrincipalIdChange(event.target.value)}
                  placeholder="e.g. prn_reviewer_1"
                  style={INPUT_STYLE}
                  required
                />
              </div>
            )}

            <div style={FIELD_STYLE}>
              <label htmlFor="nw-invite-role" className="nw-micro">
                ROOM ROLE
              </label>
              <select
                id="nw-invite-role"
                value={roomRole}
                onChange={(event) =>
                  onRoomRoleChange(event.target.value === "member" ? "member" : "viewer")
                }
                style={INPUT_STYLE}
              >
                <option value="viewer">Viewer (read-only within history boundary)</option>
                <option value="member">Member (participate within room policy)</option>
              </select>
            </div>

            <fieldset
              style={{ border: "1px solid var(--nw-hairline)", padding: "10px 12px", margin: 0 }}
            >
              <legend className="nw-micro">HISTORY BOUNDARY</legend>
              <div style={{ display: "flex", flexDirection: "column", gap: "8px" }}>
                <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
                  <input
                    type="radio"
                    name="history-mode"
                    value="future_only"
                    checked={historyMode === "future_only"}
                    onChange={() => onHistoryModeChange("future_only")}
                  />
                  <span>
                    <strong>Future messages only (default)</strong> — starts at current sequence{" "}
                    {currentWatermarkSeq}; earlier messages remain hidden.
                  </span>
                </label>
                <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
                  <input
                    type="radio"
                    name="history-mode"
                    value="explicit_range"
                    checked={historyMode === "explicit_range"}
                    onChange={() => onHistoryModeChange("explicit_range")}
                  />
                  <span>
                    <strong>Explicit history range</strong> — grant visibility starting at a chosen
                    sequence number.
                  </span>
                </label>

                {historyMode === "explicit_range" ? (
                  <div style={{ ...FIELD_STYLE, paddingLeft: "22px" }}>
                    <label htmlFor="nw-history-from-seq" className="nw-micro">
                      VISIBLE FROM SEQUENCE
                    </label>
                    <input
                      id="nw-history-from-seq"
                      type="number"
                      min={0}
                      step={1}
                      required
                      value={historyFromSeq}
                      onChange={(event) => onHistoryFromSeqChange(event.target.value)}
                      style={INPUT_STYLE}
                    />
                  </div>
                ) : null}
              </div>
            </fieldset>

            <div style={DISCLOSURE_BOX_STYLE} data-testid="invite-create-context-summary">
              <p className="nw-micro" style={{ margin: "0 0 6px 0", color: "var(--nw-amber)" }}>
                INCLUDED CONTEXT SUMMARY
              </p>
              <p style={{ margin: "0 0 6px 0" }}>
                Role: <strong>{roomRole}</strong> · Boundary:{" "}
                <strong>
                  {historyMode === "future_only"
                    ? "Future messages only"
                    : `Explicit range from seq ${historyFromSeq}`}
                </strong>
              </p>
              <p style={{ margin: 0, color: "var(--nw-bone-2)" }}>{includedContextSummary}</p>
            </div>

            {inviteeKind === "bot" ? (
              selectedBot ? (
                <>
                  <BotDisclosureSection disclosure={selectedBot.disclosure} />
                  <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
                    <input
                      type="checkbox"
                      checked={confirmBotDisclosure}
                      onChange={(event) => onConfirmBotDisclosureChange(event.target.checked)}
                      data-testid="confirm-bot-disclosure-checkbox"
                    />
                    <span>
                      I confirm this bot&apos;s operator, processing destination, requested
                      capabilities, and effective room permissions.
                    </span>
                  </label>
                </>
              ) : (
                <div role="alert" style={DISCLOSURE_BOX_STYLE}>
                  No bots with verified capability disclosures are currently available to invite.
                </div>
              )
            ) : null}

            <div style={FOOTER_STYLE}>
              <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onClose}>
                Cancel
              </button>
              <button
                type="submit"
                style={PRIMARY_BUTTON_STYLE}
                disabled={submitting || (inviteeKind === "bot" && !confirmBotDisclosure)}
                data-testid="create-invite-submit"
              >
                {submitting ? "Sending…" : "Send invitation"}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}

export function RoomInviteDialog({
  open,
  mode,
  roomTitle = "Room",
  includedContextSummary = "Active room roster, future authorized dispatches, and permitted evidence citations within the history boundary.",
  currentWatermarkSeq = 0,
  rosterRevision,
  botCandidates = [],
  preview = null,
  submitting = false,
  error = null,
  onClose,
  onCreateInvitation,
  onAcceptInvitation,
}: RoomInviteDialogProps) {
  const titleId = useId();
  const initialFocusRef = useRef<HTMLElement | null>(null);
  const acceptCheckboxRef = useRef<HTMLInputElement | null>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const keyCounterRef = useRef(0);
  const pendingKeyRef = useRef<{ signature: string; key: string } | null>(null);
  const submitGenRef = useRef(0);

  const [inviteeKind, setInviteeKind] = useState<"human" | "bot">("human");
  const [inviteePrincipalId, setInviteePrincipalId] = useState("");
  const [selectedBotId, setSelectedBotId] = useState<string>(
    botCandidates[0]?.principal_id ?? "",
  );
  const [roomRole, setRoomRole] = useState<"member" | "viewer">("viewer");
  const [historyMode, setHistoryMode] = useState<"future_only" | "explicit_range">("future_only");
  const [historyFromSeq, setHistoryFromSeq] = useState<string>("0");
  const [confirmedBotSignature, setConfirmedBotSignature] = useState<string | null>(null);

  const [confirmAcceptTerms, setConfirmAcceptTerms] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  const handleInitialFocusElement = (element: HTMLElement | null) => {
    initialFocusRef.current = element;
  };

  const handleAcceptCheckboxElement = (element: HTMLInputElement | null) => {
    acceptCheckboxRef.current = element;
  };

  const previewInvitationId = preview?.invitation.invitation_id ?? null;
  const previewCanAccept = Boolean(preview?.can_accept);

  useEffect(() => {
    if (!open) {
      pendingKeyRef.current = null;
      submitGenRef.current += 1;
      return;
    }
    previousFocusRef.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setLocalError(null);
    setConfirmAcceptTerms(false);
    setConfirmedBotSignature(null);
    pendingKeyRef.current = null;
    submitGenRef.current += 1;

    if (mode === "accept") {
      acceptCheckboxRef.current?.focus();
    } else {
      initialFocusRef.current?.focus();
    }

    return () => {
      const returnTarget = previousFocusRef.current;
      previousFocusRef.current = null;
      if (returnTarget && returnTarget.isConnected) {
        returnTarget.focus();
      }
    };
  }, [mode, open]);

  useEffect(() => {
    setConfirmAcceptTerms(false);
    setLocalError(null);
    pendingKeyRef.current = null;
    submitGenRef.current += 1;
  }, [previewInvitationId]);

  useEffect(() => {
    if (open && mode === "accept" && previewCanAccept) {
      acceptCheckboxRef.current?.focus();
    }
  }, [mode, open, previewCanAccept, previewInvitationId]);

  useEffect(() => {
    if (botCandidates.length === 0) {
      setInviteeKind((current) => (current === "bot" ? "human" : current));
      setConfirmedBotSignature(null);
    }
  }, [botCandidates.length]);

  const selectedBot =
    botCandidates.find((candidate) => candidate.principal_id === selectedBotId) ??
    botCandidates[0] ??
    null;

  const selectedBotSignature = botDisclosureSignature(selectedBot);

  const handleKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  };

  const handleInviteeKindChange = (nextKind: "human" | "bot") => {
    setInviteeKind(nextKind);
    setConfirmedBotSignature(null);
  };

  const handleSelectedBotIdChange = (nextId: string) => {
    setSelectedBotId(nextId);
    setConfirmedBotSignature(null);
  };

  const handleConfirmBotDisclosureChange = (checked: boolean) => {
    setConfirmedBotSignature(checked ? selectedBotSignature : null);
  };

  const resolveStableIdempotencyKey = (prefix: string, signature: string): string => {
    if (pendingKeyRef.current && pendingKeyRef.current.signature === signature) {
      return pendingKeyRef.current.key;
    }
    keyCounterRef.current += 1;
    const key = makeIdempotencyKey(prefix, keyCounterRef.current);
    pendingKeyRef.current = { signature, key };
    return key;
  };

  const handleCreateSubmit = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    const targetPrincipal =
      inviteeKind === "bot"
        ? (selectedBot?.principal_id ?? "")
        : inviteePrincipalId.trim();

    if (!targetPrincipal) {
      setLocalError("Select or enter the invitee principal identifier.");
      return;
    }

    let parsedFromSeq: number | null = null;
    if (historyMode === "explicit_range") {
      const trimmedSeq = historyFromSeq.trim();
      if (!/^\d+$/.test(trimmedSeq)) {
        setLocalError("Enter a valid non-negative sequence number for the history boundary.");
        return;
      }
      const parsed = Number(trimmedSeq);
      if (!Number.isSafeInteger(parsed)) {
        setLocalError("Enter a valid non-negative sequence number for the history boundary.");
        return;
      }
      parsedFromSeq = parsed;
    }

    const isDisclosureConfirmed =
      selectedBotSignature !== null && confirmedBotSignature === selectedBotSignature;
    if (inviteeKind === "bot" && !isDisclosureConfirmed) {
      setLocalError(
        "Confirm the bot operator, processing destination, capabilities, and room permissions before inviting.",
      );
      return;
    }

    setLocalError(null);
    const signature = JSON.stringify([
      "invite_create",
      targetPrincipal,
      inviteeKind,
      roomRole,
      historyMode,
      parsedFromSeq,
      rosterRevision ?? null,
    ]);
    const idempotencyKey = resolveStableIdempotencyKey("idem_invite_create", signature);
    const submitGen = (submitGenRef.current += 1);

    const request = buildInviteCreatePayload({
      targetPrincipal,
      inviteeKind,
      roomRole,
      historyMode,
      parsedFromSeq,
      rosterRevision,
      idempotencyKey,
    });

    void (async () => {
      try {
        await onCreateInvitation?.(request);
        if (pendingKeyRef.current?.key === idempotencyKey) {
          pendingKeyRef.current = null;
        }
      } catch (err: unknown) {
        if (submitGenRef.current === submitGen) {
          setLocalError(err instanceof Error ? err.message : "Failed to send invitation.");
        }
      }
    })();
  };

  const handleAcceptSubmit = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    if (!preview || !preview.can_accept) {
      setLocalError(preview?.unavailable_reason ?? "This invitation is no longer available.");
      return;
    }
    if (!confirmAcceptTerms) {
      setLocalError("Confirm your room role and history boundary before joining.");
      return;
    }
    setLocalError(null);

    const signature = JSON.stringify([
      "invite_accept",
      preview.invitation.invitation_id,
      preview.invitation.invitation_code,
    ]);
    const idempotencyKey = resolveStableIdempotencyKey("idem_invite_accept", signature);
    const submitGen = (submitGenRef.current += 1);

    const request: InviteAcceptPayload = {
      confirm_role_and_boundary: true,
      invitation_code: preview.invitation.invitation_code,
      idempotency_key: idempotencyKey,
    };

    void (async () => {
      try {
        await onAcceptInvitation?.(preview.invitation.invitation_id, request);
        if (pendingKeyRef.current?.key === idempotencyKey) {
          pendingKeyRef.current = null;
        }
      } catch (err: unknown) {
        if (submitGenRef.current === submitGen) {
          setLocalError(err instanceof Error ? err.message : "Failed to accept invitation.");
        }
      }
    })();
  };

  return (
    <RoomInviteDialogView
      open={open}
      mode={mode}
      titleId={titleId}
      roomTitle={roomTitle}
      includedContextSummary={includedContextSummary}
      currentWatermarkSeq={currentWatermarkSeq}
      botCandidates={botCandidates}
      selectedBot={selectedBot}
      preview={preview}
      submitting={submitting}
      visibleError={localError ?? error}
      inviteeKind={inviteeKind}
      inviteePrincipalId={inviteePrincipalId}
      roomRole={roomRole}
      historyMode={historyMode}
      historyFromSeq={historyFromSeq}
      confirmBotDisclosure={
        selectedBotSignature !== null && confirmedBotSignature === selectedBotSignature
      }
      confirmAcceptTerms={confirmAcceptTerms}
      onInviteeKindChange={handleInviteeKindChange}
      onInviteePrincipalIdChange={setInviteePrincipalId}
      onSelectedBotIdChange={handleSelectedBotIdChange}
      onRoomRoleChange={setRoomRole}
      onHistoryModeChange={setHistoryMode}
      onHistoryFromSeqChange={setHistoryFromSeq}
      onConfirmBotDisclosureChange={handleConfirmBotDisclosureChange}
      onConfirmAcceptTermsChange={setConfirmAcceptTerms}
      onInitialFocusElement={handleInitialFocusElement}
      onAcceptCheckboxElement={handleAcceptCheckboxElement}
      onKeyDown={handleKeyDown}
      onClose={onClose}
      onCreateSubmit={handleCreateSubmit}
      onAcceptSubmit={handleAcceptSubmit}
    />
  );
}
