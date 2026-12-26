import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties, FormEvent, FormEventHandler, KeyboardEvent, KeyboardEventHandler } from "react";

export type RoomCreateKind = "persistent" | "temporary";

export interface RoomCreatePayload {
  readonly title: string;
  readonly purpose?: string | null;
  readonly profile: "night_wire" | "general";
  readonly room_kind: RoomCreateKind;
  readonly preset_id?: string | null;
  readonly initial_bot_principal_ids?: string[];
  readonly ttl_hours?: number | null;
  readonly acknowledge_temporary_exceptions?: boolean;
  readonly idempotency_key: string;
}

export interface RoomPromotePayload {
  readonly confirm_promotion: true;
  readonly enable_durable_memory?: boolean;
  readonly expected_revision: number;
  readonly idempotency_key?: string;
}

export interface RoomRosterPreset {
  readonly preset_id: string;
  readonly label: string;
  readonly description: string;
  readonly bot_principal_ids: readonly string[];
}

export interface RoomPromotionTarget {
  readonly room_id: string;
  readonly title: string;
  readonly revision: number;
  readonly expires_at?: string | null;
}

export interface RoomCreateDialogProps {
  readonly open: boolean;
  readonly mode?: "create" | "promote";
  readonly presets?: readonly RoomRosterPreset[];
  readonly promotionTarget?: RoomPromotionTarget | null;
  readonly submitting?: boolean;
  readonly error?: string | null;
  readonly onClose: () => void;
  readonly onCreateRoom?: (request: RoomCreatePayload) => Promise<void> | void;
  readonly onPromoteRoom?: (
    roomId: string,
    request: RoomPromotePayload,
  ) => Promise<void> | void;
}

export interface RoomCreateDialogViewProps {
  readonly open: boolean;
  readonly mode: "create" | "promote";
  readonly titleId: string;
  readonly presets: readonly RoomRosterPreset[];
  readonly promotionTarget: RoomPromotionTarget | null;
  readonly submitting: boolean;
  readonly visibleError: string | null;
  readonly title: string;
  readonly purpose: string;
  readonly profile: "night_wire" | "general";
  readonly roomKind: RoomCreateKind;
  readonly rosterChoice: string;
  readonly acknowledgeTemporary: boolean;
  readonly confirmPromotion: boolean;
  readonly enableDurableMemory: boolean;
  readonly onTitleChange: (value: string) => void;
  readonly onPurposeChange: (value: string) => void;
  readonly onProfileChange: (value: "night_wire" | "general") => void;
  readonly onRoomKindChange: (value: RoomCreateKind) => void;
  readonly onRosterChoiceChange: (value: string) => void;
  readonly onAcknowledgeTemporaryChange: (checked: boolean) => void;
  readonly onConfirmPromotionChange: (checked: boolean) => void;
  readonly onEnableDurableMemoryChange: (checked: boolean) => void;
  readonly onTitleInputElement: (element: HTMLInputElement | null) => void;
  readonly onPromoteCheckboxElement: (element: HTMLInputElement | null) => void;
  readonly onKeyDown: KeyboardEventHandler<HTMLElement>;
  readonly onClose: () => void;
  readonly onCreateSubmit: FormEventHandler<HTMLElement>;
  readonly onPromoteSubmit: FormEventHandler<HTMLElement>;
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
  width: "min(560px, 100%)",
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

const NOTICE_BOX_STYLE: CSSProperties = {
  backgroundColor: "var(--nw-card-bg)",
  border: "1px solid var(--nw-hairline-amber)",
  padding: "var(--nw-space-md)",
  fontSize: "var(--nw-size-compact)",
  color: "var(--nw-bone)",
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

const EMPTY_PRESETS: readonly RoomRosterPreset[] = [];

function makeIdempotencyKey(prefix: string, counter: number): string {
  return `${prefix}_${Date.now()}_${counter}`;
}

function buildRoomCreatePayload(params: {
  readonly title: string;
  readonly purpose: string;
  readonly profile: "night_wire" | "general";
  readonly roomKind: RoomCreateKind;
  readonly selectedPreset: RoomRosterPreset | null;
  readonly idempotencyKey: string;
}): RoomCreatePayload {
  return {
    title: params.title,
    purpose: params.purpose.length > 0 ? params.purpose : null,
    profile: params.profile,
    room_kind: params.roomKind,
    preset_id: params.selectedPreset ? params.selectedPreset.preset_id : null,
    initial_bot_principal_ids: params.selectedPreset
      ? [...params.selectedPreset.bot_principal_ids]
      : [],
    ...(params.roomKind === "temporary"
      ? {
          ttl_hours: 24,
          acknowledge_temporary_exceptions: true,
        }
      : {}),
    idempotency_key: params.idempotencyKey,
  };
}

export function RoomCreateDialogView({
  open,
  mode,
  titleId,
  presets,
  promotionTarget,
  submitting,
  visibleError,
  title,
  purpose,
  profile,
  roomKind,
  rosterChoice,
  acknowledgeTemporary,
  confirmPromotion,
  enableDurableMemory,
  onTitleChange,
  onPurposeChange,
  onProfileChange,
  onRoomKindChange,
  onRosterChoiceChange,
  onAcknowledgeTemporaryChange,
  onConfirmPromotionChange,
  onEnableDurableMemoryChange,
  onTitleInputElement,
  onPromoteCheckboxElement,
  onKeyDown,
  onClose,
  onCreateSubmit,
  onPromoteSubmit,
}: RoomCreateDialogViewProps) {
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
        data-testid={mode === "promote" ? "room-promote-dialog" : "room-create-dialog"}
      >
        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
          <h2 id={titleId} style={{ margin: 0, fontFamily: "var(--nw-font-editorial)" }}>
            {mode === "promote" ? "Promote Temporary Room" : "Create Room"}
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

        {mode === "promote" ? (
          <form
            onSubmit={onPromoteSubmit}
            style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-md)" }}
          >
            <div style={NOTICE_BOX_STYLE}>
              <p style={{ margin: "0 0 8px 0" }}>
                Promoting <strong>{promotionTarget?.title ?? "this temporary room"}</strong>{" "}
                converts it into a persistent room, removes its 24-hour expiry deadline, and
                includes future room history in workspace backups.
              </p>
              {promotionTarget?.expires_at ? (
                <p className="nw-micro" style={{ margin: 0, color: "var(--nw-dim)" }}>
                  Current expiry: {promotionTarget.expires_at}
                </p>
              ) : null}
            </div>

            <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
              <input
                type="checkbox"
                checked={enableDurableMemory}
                onChange={(event) => onEnableDurableMemoryChange(event.target.checked)}
              />
              <span>Enable durable memory for this room after promotion</span>
            </label>

            <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
              <input
                ref={onPromoteCheckboxElement}
                type="checkbox"
                checked={confirmPromotion}
                onChange={(event) => onConfirmPromotionChange(event.target.checked)}
                data-testid="confirm-promotion-checkbox"
              />
              <span>
                Owner confirmation: I confirm promoting this temporary room to persistent storage.
              </span>
            </label>

            <div style={FOOTER_STYLE}>
              <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onClose}>
                Cancel
              </button>
              <button
                type="submit"
                style={PRIMARY_BUTTON_STYLE}
                disabled={submitting || !confirmPromotion || !promotionTarget}
                data-testid="confirm-promotion-submit"
              >
                {submitting ? "Promoting…" : "Confirm promotion"}
              </button>
            </div>
          </form>
        ) : (
          <form
            onSubmit={onCreateSubmit}
            style={{ display: "flex", flexDirection: "column", gap: "var(--nw-space-md)" }}
          >
            <div style={FIELD_STYLE}>
              <label htmlFor="nw-room-title" className="nw-micro">
                ROOM TITLE
              </label>
              <input
                ref={onTitleInputElement}
                id="nw-room-title"
                type="text"
                value={title}
                onChange={(event) => onTitleChange(event.target.value)}
                placeholder="e.g. Q4 Earnings Scratchpad"
                style={INPUT_STYLE}
                required
              />
            </div>

            <div style={FIELD_STYLE}>
              <label htmlFor="nw-room-purpose" className="nw-micro">
                PURPOSE (OPTIONAL)
              </label>
              <input
                id="nw-room-purpose"
                type="text"
                value={purpose}
                onChange={(event) => onPurposeChange(event.target.value)}
                placeholder="Short description of the room's focus"
                style={INPUT_STYLE}
              />
            </div>

            <div style={FIELD_STYLE}>
              <label htmlFor="nw-room-profile" className="nw-micro">
                ROOM PROFILE
              </label>
              <select
                id="nw-room-profile"
                value={profile}
                onChange={(event) =>
                  onProfileChange(event.target.value === "night_wire" ? "night_wire" : "general")
                }
                style={INPUT_STYLE}
              >
                <option value="general">General room</option>
                <option value="night_wire">Night Wire desk</option>
              </select>
            </div>

            <fieldset
              style={{ border: "1px solid var(--nw-hairline)", padding: "10px 12px", margin: 0 }}
            >
              <legend className="nw-micro">ROOM LIFETIME</legend>
              <div style={{ display: "flex", gap: "16px", flexWrap: "wrap" }}>
                <label style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                  <input
                    type="radio"
                    name="room-kind"
                    value="persistent"
                    checked={roomKind === "persistent"}
                    onChange={() => onRoomKindChange("persistent")}
                  />
                  <span>Persistent room</span>
                </label>
                <label style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                  <input
                    type="radio"
                    name="room-kind"
                    value="temporary"
                    checked={roomKind === "temporary"}
                    onChange={() => onRoomKindChange("temporary")}
                  />
                  <span>Temporary room (24h expiry)</span>
                </label>
              </div>
            </fieldset>

            {roomKind === "temporary" ? (
              <div style={NOTICE_BOX_STYLE} data-testid="temporary-room-rules">
                <p className="nw-micro" style={{ margin: "0 0 6px 0", color: "var(--nw-amber)" }}>
                  TEMPORARY ROOM RETENTION &amp; EXPIRY RULES
                </p>
                <ul style={{ margin: "0 0 10px 0", paddingLeft: "18px" }}>
                  <li>Expires after 24 hours (renewable or promotable by owner before expiry).</li>
                  <li>Excluded from workspace backups.</li>
                  <li>Content is purged within ≤1 hour after expiry.</li>
                  <li>Only a minimal non-content tombstone remains after purge.</li>
                  <li>Durable memory is disabled by default until explicit owner promotion.</li>
                </ul>
                <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
                  <input
                    type="checkbox"
                    checked={acknowledgeTemporary}
                    onChange={(event) => onAcknowledgeTemporaryChange(event.target.checked)}
                    data-testid="acknowledge-temporary-checkbox"
                  />
                  <span>
                    I understand the 24h expiry, backup exclusion, ≤1h purge, non-content
                    tombstone, and durable-memory-disabled rules.
                  </span>
                </label>
              </div>
            ) : null}

            <fieldset
              style={{ border: "1px solid var(--nw-hairline)", padding: "10px 12px", margin: 0 }}
            >
              <legend className="nw-micro">INITIAL ROSTER</legend>
              <div style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
                <label style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}>
                  <input
                    type="radio"
                    name="roster-preset"
                    value="empty"
                    checked={rosterChoice === "empty"}
                    onChange={() => onRosterChoiceChange("empty")}
                  />
                  <span>
                    <strong>Empty roster</strong> — start with only you as owner and invite
                    participants later.
                  </span>
                </label>
                {presets.map((preset) => (
                  <label
                    key={preset.preset_id}
                    style={{ display: "flex", alignItems: "flex-start", gap: "8px" }}
                  >
                    <input
                      type="radio"
                      name="roster-preset"
                      value={preset.preset_id}
                      checked={rosterChoice === preset.preset_id}
                      onChange={() => onRosterChoiceChange(preset.preset_id)}
                    />
                    <span>
                      <strong>{preset.label}</strong> — {preset.description}
                    </span>
                  </label>
                ))}
              </div>
            </fieldset>

            <div style={FOOTER_STYLE}>
              <button type="button" style={SECONDARY_BUTTON_STYLE} onClick={onClose}>
                Cancel
              </button>
              <button
                type="submit"
                style={PRIMARY_BUTTON_STYLE}
                disabled={submitting || (roomKind === "temporary" && !acknowledgeTemporary)}
                data-testid="create-room-submit"
              >
                {submitting ? "Creating…" : "Create room"}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}

export function RoomCreateDialog({
  open,
  mode = "create",
  presets = EMPTY_PRESETS,
  promotionTarget = null,
  submitting = false,
  error = null,
  onClose,
  onCreateRoom,
  onPromoteRoom,
}: RoomCreateDialogProps) {
  const titleId = useId();
  const titleInputRef = useRef<HTMLInputElement | null>(null);
  const promoteCheckboxRef = useRef<HTMLInputElement | null>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const keyCounterRef = useRef(0);
  const pendingKeyRef = useRef<{ signature: string; key: string } | null>(null);
  const submitGenRef = useRef(0);

  const [title, setTitle] = useState("");
  const [purpose, setPurpose] = useState("");
  const [profile, setProfile] = useState<"night_wire" | "general">("general");
  const [roomKind, setRoomKind] = useState<RoomCreateKind>("persistent");
  const [rosterChoice, setRosterChoice] = useState<string>("empty");
  const [acknowledgeTemporary, setAcknowledgeTemporary] = useState(false);

  const [confirmPromotion, setConfirmPromotion] = useState(false);
  const [enableDurableMemory, setEnableDurableMemory] = useState(true);
  const [localError, setLocalError] = useState<string | null>(null);

  const handleTitleInputElement = (element: HTMLInputElement | null) => {
    titleInputRef.current = element;
  };

  const handlePromoteCheckboxElement = (element: HTMLInputElement | null) => {
    promoteCheckboxRef.current = element;
  };

  const promotionTargetRoomId = promotionTarget?.room_id ?? null;

  useEffect(() => {
    if (!open) {
      pendingKeyRef.current = null;
      submitGenRef.current += 1;
      return;
    }
    previousFocusRef.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setLocalError(null);
    pendingKeyRef.current = null;
    submitGenRef.current += 1;

    if (mode === "promote") {
      setConfirmPromotion(false);
      setEnableDurableMemory(true);
      promoteCheckboxRef.current?.focus();
    } else {
      setTitle("");
      setPurpose("");
      setProfile("general");
      setRoomKind("persistent");
      setRosterChoice("empty");
      setAcknowledgeTemporary(false);
      titleInputRef.current?.focus();
    }

    return () => {
      const returnTarget = previousFocusRef.current;
      previousFocusRef.current = null;
      if (returnTarget && returnTarget.isConnected) {
        returnTarget.focus();
      }
    };
  }, [mode, open, promotionTargetRoomId]);

  const handleKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  };

  const handleRoomKindChange = (nextKind: RoomCreateKind) => {
    setRoomKind(nextKind);
    if (nextKind === "persistent") {
      setAcknowledgeTemporary(false);
    }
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
    const trimmedTitle = title.trim();
    if (!trimmedTitle) {
      setLocalError("Enter a room title before creating the room.");
      return;
    }
    if (roomKind === "temporary" && !acknowledgeTemporary) {
      setLocalError(
        "Confirm that you have reviewed the 24-hour temporary room expiry and retention rules.",
      );
      return;
    }
    setLocalError(null);

    const selectedPreset =
      rosterChoice === "empty"
        ? null
        : (presets.find((preset) => preset.preset_id === rosterChoice) ?? null);

    const trimmedPurpose = purpose.trim();
    const signature = JSON.stringify([
      "create",
      trimmedTitle,
      trimmedPurpose,
      profile,
      roomKind,
      selectedPreset?.preset_id ?? null,
    ]);
    const idempotencyKey = resolveStableIdempotencyKey("idem_room_create", signature);
    const submitGen = (submitGenRef.current += 1);

    const request = buildRoomCreatePayload({
      title: trimmedTitle,
      purpose: trimmedPurpose,
      profile,
      roomKind,
      selectedPreset,
      idempotencyKey,
    });

    void (async () => {
      try {
        await onCreateRoom?.(request);
        if (pendingKeyRef.current?.key === idempotencyKey) {
          pendingKeyRef.current = null;
        }
      } catch (err: unknown) {
        if (submitGenRef.current === submitGen) {
          setLocalError(err instanceof Error ? err.message : "Failed to create room.");
        }
      }
    })();
  };

  const handlePromoteSubmit = (event: FormEvent<HTMLElement>) => {
    event.preventDefault();
    if (!promotionTarget) {
      setLocalError("No temporary room is selected for promotion.");
      return;
    }
    if (!confirmPromotion) {
      setLocalError("Explicit owner confirmation is required before promoting a temporary room.");
      return;
    }
    setLocalError(null);

    const signature = JSON.stringify([
      "promote",
      promotionTarget.room_id,
      promotionTarget.revision,
      enableDurableMemory,
    ]);
    const idempotencyKey = resolveStableIdempotencyKey("idem_room_promote", signature);
    const submitGen = (submitGenRef.current += 1);

    const request: RoomPromotePayload = {
      confirm_promotion: true,
      enable_durable_memory: enableDurableMemory,
      expected_revision: promotionTarget.revision,
      idempotency_key: idempotencyKey,
    };

    void (async () => {
      try {
        await onPromoteRoom?.(promotionTarget.room_id, request);
        if (pendingKeyRef.current?.key === idempotencyKey) {
          pendingKeyRef.current = null;
        }
      } catch (err: unknown) {
        if (submitGenRef.current === submitGen) {
          setLocalError(err instanceof Error ? err.message : "Failed to promote room.");
        }
      }
    })();
  };

  return (
    <RoomCreateDialogView
      open={open}
      mode={mode}
      titleId={titleId}
      presets={presets}
      promotionTarget={promotionTarget}
      submitting={submitting}
      visibleError={localError ?? error}
      title={title}
      purpose={purpose}
      profile={profile}
      roomKind={roomKind}
      rosterChoice={rosterChoice}
      acknowledgeTemporary={acknowledgeTemporary}
      confirmPromotion={confirmPromotion}
      enableDurableMemory={enableDurableMemory}
      onTitleChange={setTitle}
      onPurposeChange={setPurpose}
      onProfileChange={setProfile}
      onRoomKindChange={handleRoomKindChange}
      onRosterChoiceChange={setRosterChoice}
      onAcknowledgeTemporaryChange={setAcknowledgeTemporary}
      onConfirmPromotionChange={setConfirmPromotion}
      onEnableDurableMemoryChange={setEnableDurableMemory}
      onTitleInputElement={handleTitleInputElement}
      onPromoteCheckboxElement={handlePromoteCheckboxElement}
      onKeyDown={handleKeyDown}
      onClose={onClose}
      onCreateSubmit={handleCreateSubmit}
      onPromoteSubmit={handlePromoteSubmit}
    />
  );
}
