import { CloseIcon } from "./Icons";
import { ModalFrame } from "./ModalFrame";
import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties, FormEvent, FormEventHandler } from "react";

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

interface InvitablePerson {
  principal_id: string;
  display_name: string;
  username: string;
}

export interface RoomInviteDialogProps {
  readonly open: boolean;
  readonly mode: "create" | "accept";
  readonly people?: readonly InvitablePerson[];
  readonly nativeAccounts?: boolean;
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
  readonly people?: readonly InvitablePerson[];
  readonly nativeAccounts?: boolean;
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
  readonly onClose: () => void;
  readonly onCreateSubmit: FormEventHandler<HTMLElement>;
  readonly onAcceptSubmit: FormEventHandler<HTMLElement>;
}

const DISCLOSURE_BOX_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-hover-bg)",
  borderRadius: "var(--nw-radius)",
  padding: "var(--nw-space-md)",
  fontSize: "var(--nw-size-compact)",
};

const FIELD_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "4px",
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
      <p className="nw-micro" style={{ margin: "0 0 8px 0", color: "var(--nw-accent)" }}>
        Bot access and operator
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
      <p className="nw-micro" style={{ margin: "8px 0 0 0", color: "var(--nw-copy)" }}>
        Joining does not grant personal resource access or permission to publish private results.
      </p>
    </div>
  );
}

export function RoomInviteDialogView({
  open,
  mode,
  people,
  nativeAccounts,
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
  onClose,
  onCreateSubmit,
  onAcceptSubmit,
}: RoomInviteDialogViewProps) {
  if (!open) {
    return null;
  }

  return (
    <ModalFrame titleId={titleId} onDismiss={onClose}>
      <div
        className="tq-modal tq-room-dialog"
        data-testid={mode === "accept" ? "room-invite-accept-dialog" : "room-invite-create-dialog"}
      >
        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
          <h2 id={titleId} style={{ margin: 0, fontFamily: "var(--nw-font-ui)" }}>
            {mode === "accept"
              ? `Join ${preview?.invitation.room_title ?? roomTitle}`
              : `Invite to ${roomTitle}`}
          </h2>
          <button
            type="button"
            className="tq-icon-btn"
            onClick={onClose}
            aria-label="Close dialog"
          >
            <CloseIcon size={20} />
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
                <p className="nw-micro" style={{ margin: "0 0 8px 0", color: "var(--nw-accent)" }}>
                  Before you join
                </p>
                <dl style={{ margin: 0, display: "grid", gap: "6px" }}>
                  <div>
                    <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                      Assigned role
                    </dt>
                    <dd style={{ margin: 0 }} data-testid="invite-accept-role">
                      {nativeAccounts ? preview.invitation.room_role === "viewer" ? "Read only" : "Member" : preview.invitation.room_role}
                    </dd>
                  </div>
                  <div>
                    <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                      Message history
                    </dt>
                    <dd style={{ margin: 0 }} data-testid="invite-accept-boundary">
                      {preview.invitation.history_boundary.mode === "future_only"
                        ? "Future messages only"
                        : `Starting at sequence ${preview.invitation.history_boundary.visible_from_seq}${
                            preview.invitation.history_boundary.visible_through_seq !== undefined &&
                            preview.invitation.history_boundary.visible_through_seq !== null
                              ? ` through seq ${preview.invitation.history_boundary.visible_through_seq}`
                              : ""
                          }`}
                      {!nativeAccounts && <>{" — "}{preview.invitation.history_boundary.summary}</>}
                    </dd>
                  </div>
                  {!nativeAccounts && <div>
                    <dt className="nw-micro" style={{ color: "var(--nw-dim)" }}>
                      Included context
                    </dt>
                    <dd style={{ margin: 0 }} data-testid="invite-accept-context">
                      {preview.invitation.included_context_summary}
                    </dd>
                  </div>}
                </dl>
                {nativeAccounts ? <>
                  <p>Joining gives you access to this room only. Personal data and private results stay private.</p>
                  <details>
                    <summary>Invitation details</summary>
                    <p data-testid="invite-accept-context">{preview.invitation.included_context_summary}</p>
                  </details>
                </> : <p className="nw-micro" style={{ margin: "8px 0 0 0", color: "var(--nw-copy)" }}>
                  Joining grants neither personal resource access nor permission to publish private
                  results.
                </p>}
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
                    {nativeAccounts ? "I accept this access level and message history." : <>
                      I confirm my assigned role ({preview.invitation.room_role}) and history boundary before joining.
                    </>}
                  </span>
                </label>
              )}

              <div className="tq-modal-footer">
                <button type="button" className="tq-button" onClick={onClose}>
                  Cancel
                </button>
                <button
                  type="submit"
                  className="tq-button tq-button-primary"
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
            {!people && <div style={FIELD_STYLE}>
              <label htmlFor="nw-invite-kind" className="nw-micro">
                Participant type
              </label>
              <select
                ref={onInitialFocusElement}
                id="nw-invite-kind"
                value={inviteeKind}
                onChange={(event) =>
                  onInviteeKindChange(event.target.value === "bot" ? "bot" : "human")
                }
                className="tq-room-input"
              >
                <option value="human">Human participant</option>
                <option value="bot" disabled={botCandidates.length === 0}>
                  {botCandidates.length === 0
                    ? "Bot participant (no disclosed bots available)"
                    : "Bot participant"}
                </option>
              </select>
            </div>}

            {people ? (
              <div style={FIELD_STYLE}>
                <label htmlFor="nw-invite-person" className="nw-micro">Person</label>
                <select id="nw-invite-person" className="tq-room-input" required
                  ref={onInitialFocusElement} value={inviteePrincipalId}
                  onChange={(event) => onInviteePrincipalIdChange(event.target.value)}>
                  <option value="">Choose a member</option>
                  {people.map((person) => (
                    <option key={person.principal_id} value={person.principal_id}>
                      {person.display_name} (@{person.username})
                    </option>
                  ))}
                </select>
              </div>
            ) : inviteeKind === "bot" && botCandidates.length > 0 ? (
              <div style={FIELD_STYLE}>
                <label htmlFor="nw-invite-bot-select" className="nw-micro">
                  Choose bot
                </label>
                <select
                  id="nw-invite-bot-select"
                  value={selectedBot?.principal_id ?? ""}
                  onChange={(event) => onSelectedBotIdChange(event.target.value)}
                  className="tq-room-input"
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
                  Participant ID
                </label>
                <input
                  id="nw-invite-principal"
                  type="text"
                  value={inviteePrincipalId}
                  onChange={(event) => onInviteePrincipalIdChange(event.target.value)}
                  aria-describedby="nw-invite-help"
                  placeholder="e.g. prn_reviewer_1"
                  className="tq-room-input"
                  required
                />
                <span className="tq-modal-note" id="nw-invite-help">Ask the participant for their TerminalQ ID.</span>
              </div>
            )}

            <div style={FIELD_STYLE}>
              <label htmlFor="nw-invite-role" className="nw-micro">
                Room role
              </label>
              <select
                id="nw-invite-role"
                value={roomRole}
                onChange={(event) =>
                  onRoomRoleChange(event.target.value === "member" ? "member" : "viewer")
                }
                className="tq-room-input"
              >
                <option value="viewer">{people ? "Read only" : "Viewer (read only)"}</option>
                <option value="member">{people ? "Member · read and post" : "Member (participate within room policy)"}</option>
              </select>
            </div>

            <fieldset
              style={{ border: "1px solid var(--nw-hairline)", padding: "10px 12px", margin: 0 }}
            >
              <legend className="nw-micro">Message history</legend>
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
                    <strong>Future messages only</strong>. Earlier messages stay hidden.{!people && <> Current sequence {currentWatermarkSeq}.</>}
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
                    <strong>Include earlier messages</strong>. Choose the first sequence number they can see.
                  </span>
                </label>

                {historyMode === "explicit_range" ? (
                  <div style={{ ...FIELD_STYLE, paddingLeft: "22px" }}>
                    <label htmlFor="nw-history-from-seq" className="nw-micro">
                      First visible sequence number
                    </label>
                    <input
                      id="nw-history-from-seq"
                      type="number"
                      min={0}
                      step={1}
                      required
                      value={historyFromSeq}
                      onChange={(event) => onHistoryFromSeqChange(event.target.value)}
                      className="tq-room-input"
                    />
                  </div>
                ) : null}
              </div>
            </fieldset>

            <div style={DISCLOSURE_BOX_STYLE} data-testid="invite-create-context-summary">
              <p className="nw-micro" style={{ margin: "0 0 6px 0", color: "var(--nw-accent)" }}>
                What they’ll see
              </p>
              <p style={{ margin: "0 0 6px 0" }}>
                {people ? <strong>{roomRole === "member" ? "Member" : "Read only"} · </strong> :
                  <>Role: <strong>{roomRole}</strong> · Boundary:{" "}</>}
                <strong>
                  {historyMode === "future_only"
                    ? "Future messages only"
                    : `Starting at sequence ${historyFromSeq}`}
                </strong>
              </p>
              <p style={{ margin: 0, color: "var(--nw-copy)" }}>{includedContextSummary}</p>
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

            <div className="tq-modal-footer">
              <button type="button" className="tq-button" onClick={onClose}>
                Cancel
              </button>
              <button
                type="submit"
                className="tq-button tq-button-primary"
                disabled={submitting || (inviteeKind === "bot" && !confirmBotDisclosure)}
                data-testid="create-invite-submit"
              >
                {submitting ? "Sending…" : "Send invitation"}
              </button>
            </div>
          </form>
        )}
      </div>
    </ModalFrame>
  );
}

export function RoomInviteDialog({
  open,
  mode,
  people,
  nativeAccounts,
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
      people={people}
      nativeAccounts={nativeAccounts}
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
      onClose={onClose}
      onCreateSubmit={handleCreateSubmit}
      onAcceptSubmit={handleAcceptSubmit}
    />
  );
}
