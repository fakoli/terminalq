import { useEffect, useId, useState } from "react";
import type { FormEvent } from "react";

import {
  BotAvatar,
  BotAvatarPicker,
  BotAvatarStrip,
  type BotCharacterId,
} from "./BotAvatar";
import {
  BotPlusIcon,
  CloseIcon,
  CpuSpecIcon,
  GlobeIcon,
  HeartbeatIcon,
  SettingsGearIcon,
} from "./Icons";
import type { BotLoadoutRecord } from "../api/botExtensionsTypes";

export interface AddBotLibraryEntry {
  readonly bot_id: string;
  readonly principal_id: string;
  readonly status: "active" | "disabled";
  readonly display_name: string;
  readonly role: string;
  readonly instructions_summary: string;
  readonly model_id: string;
  readonly provider_alias: string;
  readonly declared_capabilities: readonly string[];
}

export interface CreateCustomBotPayload {
  readonly display_name: string;
  readonly role: string;
  readonly instructions: string;
  readonly model_id: string;
  readonly add_to_room: boolean;
  readonly avatar_character: BotCharacterId;
}

function buildCreateCustomBotPayload(
  displayName: string,
  role: string,
  instructions: string,
  modelId: string,
  addToRoom: boolean,
  avatarCharacter: BotCharacterId,
): CreateCustomBotPayload {
  return {
    display_name: displayName,
    role,
    instructions,
    model_id: modelId,
    add_to_room: addToRoom,
    avatar_character: avatarCharacter,
  };
}

export interface AddBotDialogProps {
  readonly open: boolean;
  readonly roomTitle: string;
  readonly bots: readonly AddBotLibraryEntry[];
  readonly activeMemberPrincipalIds: readonly string[];
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly onSelectBotAvatar?: (principalId: string, characterId: BotCharacterId) => void;
  readonly defaultModelId: string;
  readonly submitting?: boolean;
  readonly error?: string | null;
  readonly onClose: () => void;
  readonly onAddBotToRoom: (bot: AddBotLibraryEntry) => Promise<void> | void;
  readonly onCreateBot: (payload: CreateCustomBotPayload) => Promise<void> | void;
  readonly onInspectBotSpec?: (principalId: string) => void;
  readonly onConfigureBot?: (botId: string) => void;
  readonly onOpenCharacterCreator?: () => void;
  readonly botLoadoutsByBotId?: Readonly<Record<string, BotLoadoutRecord>>;
}

export interface AddBotDialogViewProps {
  readonly open: boolean;
  readonly titleId: string;
  readonly roomTitle: string;
  readonly activeBots: readonly AddBotLibraryEntry[];
  readonly activeMemberPrincipalIds: readonly string[];
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly onSelectBotAvatar?: (principalId: string, characterId: BotCharacterId) => void;
  readonly defaultModelId: string;
  readonly tab: "library" | "create";
  readonly busyBotId: string | null;
  readonly submitting: boolean;
  readonly visibleError: string | null;
  readonly displayName: string;
  readonly role: string;
  readonly instructions: string;
  readonly modelId: string;
  readonly avatarCharacter: BotCharacterId;
  readonly addToRoom: boolean;
  readonly onSelectTab: (tab: "library" | "create") => void;
  readonly onDisplayNameChange: (value: string) => void;
  readonly onRoleChange: (value: string) => void;
  readonly onInstructionsChange: (value: string) => void;
  readonly onModelIdChange: (value: string) => void;
  readonly onAvatarCharacterChange: (character: BotCharacterId) => void;
  readonly onAddToRoomChange: (value: boolean) => void;
  readonly onAddClick: (bot: AddBotLibraryEntry) => void;
  readonly onCreateSubmit: () => void;
  readonly onInspectBotSpec?: (principalId: string) => void;
  readonly onConfigureBot?: (botId: string) => void;
  readonly onOpenCharacterCreator?: () => void;
  readonly botLoadoutsByBotId?: Readonly<Record<string, BotLoadoutRecord>>;
  readonly onClose: () => void;
}

export function AddBotDialogView({
  open,
  titleId,
  roomTitle,
  activeBots,
  activeMemberPrincipalIds,
  botAvatarByPrincipalId,
  onSelectBotAvatar,
  defaultModelId,
  tab,
  busyBotId,
  submitting,
  visibleError,
  displayName,
  role,
  instructions,
  modelId,
  avatarCharacter,
  addToRoom,
  onSelectTab,
  onDisplayNameChange,
  onRoleChange,
  onInstructionsChange,
  onModelIdChange,
  onAvatarCharacterChange,
  onAddToRoomChange,
  onAddClick,
  onCreateSubmit,
  onInspectBotSpec,
  onConfigureBot,
  onOpenCharacterCreator,
  botLoadoutsByBotId,
  onClose,
}: AddBotDialogViewProps) {
  if (!open) {
    return null;
  }

  return (
    <div
      className="tq-modal-backdrop"
      role="presentation"
      data-testid="add-bot-dialog-backdrop"
      onClick={(event) => {
        if (event.target === event.currentTarget && !submitting) {
          onClose();
        }
      }}
    >
      <div
        className="tq-modal tq-add-bot-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        data-testid="add-bot-dialog"
      >
        <div className="tq-modal-header">
          <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
            <BotPlusIcon size={16} />
            <h2 id={titleId} className="tq-modal-title">
              Bots for {roomTitle}
            </h2>
          </div>
          <button
            type="button"
            className="tq-icon-btn"
            aria-label="Close bots dialog"
            title="Close"
            disabled={submitting}
            onClick={onClose}
          >
            <CloseIcon size={14} />
          </button>
        </div>

        <div className="tq-modal-tabs" role="tablist" aria-label="Bot management">
          <button
            type="button"
            role="tab"
            className={`tq-modal-tab${tab === "library" ? " is-active" : ""}`}
            aria-selected={tab === "library"}
            onClick={() => onSelectTab("library")}
          >
            Starter &amp; library ({activeBots.length})
          </button>
          <button
            type="button"
            role="tab"
            className={`tq-modal-tab${tab === "create" ? " is-active" : ""}`}
            aria-selected={tab === "create"}
            data-testid="open-character-creator-tab"
            onClick={() => {
              if (onOpenCharacterCreator) {
                onClose();
                onOpenCharacterCreator();
              } else {
                onSelectTab("create");
              }
            }}
          >
            Create custom bot
          </button>
        </div>

        {visibleError ? (
          <div className="tq-modal-error" role="alert">
            {visibleError}
          </div>
        ) : null}

        {tab === "library" ? (
          <div className="tq-add-bot-body">
            <p className="tq-modal-note">
              Adding a bot grants local-only room context access (future messages from this point
              forward) with zero personal-vault or private-publish permissions. Pick any character
              portrait below to customize how each bot appears.
            </p>
            {activeBots.length === 0 ? (
              <p className="nw-desk-empty">
                No bots registered yet. Switch to &ldquo;Create custom bot&rdquo; to register your
                first local bot.
              </p>
            ) : (
              <ul className="tq-bot-library-list" data-testid="bot-library-list">
                {activeBots.map((bot) => {
                  const isInRoom = activeMemberPrincipalIds.includes(bot.principal_id);
                  const isBusy = busyBotId === bot.bot_id;
                  const currentCharacter = botAvatarByPrincipalId?.[bot.principal_id] ?? null;
                  const loadout = botLoadoutsByBotId?.[bot.bot_id];
                  return (
                    <li
                      key={bot.bot_id}
                      className="tq-bot-library-item"
                      data-bot-id={bot.bot_id}
                    >
                      <BotAvatar
                        principalId={bot.principal_id}
                        displayName={bot.display_name}
                        characterId={currentCharacter}
                        size={42}
                      />
                      <div className="tq-bot-library-info">
                        <div className="tq-bot-library-head">
                          <strong>{bot.display_name}</strong>
                          <span className="tq-bot-library-role">{bot.role}</span>
                          {loadout?.internet_enabled ? (
                            <span
                              className="tq-rpg-mini-badge is-web"
                              title={`Internet enabled (${loadout.egress_mode})`}
                            >
                              <GlobeIcon size={10} /> WEB
                            </span>
                          ) : null}
                          {loadout?.heartbeat.enabled ? (
                            <span
                              className="tq-rpg-mini-badge is-heartbeat"
                              title="Proactive heartbeat enabled"
                            >
                              <HeartbeatIcon size={10} /> HEARTBEAT
                            </span>
                          ) : null}
                        </div>
                        <p className="tq-bot-library-summary">{bot.instructions_summary}</p>
                        <div className="tq-bot-library-meta">
                          <span>{bot.provider_alias}</span>
                          <span>·</span>
                          <span>{bot.model_id}</span>
                          {loadout ? (
                            <>
                              <span>·</span>
                              <span>
                                {loadout.tool_ids.length} tools · {loadout.skill_ids.length} skills
                              </span>
                            </>
                          ) : null}
                        </div>
                        {onSelectBotAvatar ? (
                          <BotAvatarStrip
                            principalId={bot.principal_id}
                            displayName={bot.display_name}
                            selectedCharacterId={currentCharacter}
                            onSelect={(characterId) =>
                              onSelectBotAvatar(bot.principal_id, characterId)
                            }
                          />
                        ) : null}
                      </div>
                      <div className="tq-bot-library-actions">
                        {onConfigureBot ? (
                          <button
                            type="button"
                            className="tq-icon-btn"
                            data-testid={`configure-library-bot-${bot.bot_id}`}
                            aria-label={`Configure ${bot.display_name} settings`}
                            title={`Configure ${bot.display_name} (prompt, tools, internet, skills, MCPs, heartbeat)`}
                            onClick={() => {
                              onClose();
                              onConfigureBot(bot.bot_id);
                            }}
                          >
                            <SettingsGearIcon size={14} />
                          </button>
                        ) : null}
                        {onInspectBotSpec ? (
                          <button
                            type="button"
                            className="tq-icon-btn"
                            aria-label={`Inspect ${bot.display_name} spec`}
                            title={`Inspect ${bot.display_name} spec`}
                            onClick={() => {
                              onInspectBotSpec(bot.principal_id);
                              onClose();
                            }}
                          >
                            <CpuSpecIcon size={14} />
                          </button>
                        ) : null}
                        {isInRoom ? (
                          <span className="tq-bot-in-room-badge" data-in-room="true">
                            In room
                          </span>
                        ) : (
                          <button
                            type="button"
                            className="tq-button tq-button-primary"
                            data-testid={`add-bot-${bot.bot_id}`}
                            disabled={submitting || isBusy}
                            onClick={() => onAddClick(bot)}
                          >
                            {isBusy ? "Adding…" : "Add"}
                          </button>
                        )}
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
        ) : (
          <form
            className="tq-create-bot-form"
            onSubmit={(event: FormEvent<HTMLFormElement>) => {
              event.preventDefault();
              onCreateSubmit();
            }}
          >
            <div className="tq-form-field">
              <span>Bot character</span>
              <BotAvatarPicker
                selectedCharacterId={avatarCharacter}
                disabled={submitting}
                onSelect={onAvatarCharacterChange}
              />
            </div>
            <label className="tq-form-field">
              <span>Name</span>
              <input
                type="text"
                value={displayName}
                placeholder="e.g. Macro Scout"
                maxLength={64}
                disabled={submitting}
                onChange={(event) => onDisplayNameChange(event.target.value)}
              />
            </label>
            <label className="tq-form-field">
              <span>Role</span>
              <input
                type="text"
                value={role}
                placeholder="e.g. Rates & earnings analyst"
                maxLength={96}
                disabled={submitting}
                onChange={(event) => onRoleChange(event.target.value)}
              />
            </label>
            <label className="tq-form-field">
              <span>Local model ID</span>
              <input
                type="text"
                value={modelId}
                placeholder={defaultModelId}
                maxLength={128}
                disabled={submitting}
                onChange={(event) => onModelIdChange(event.target.value)}
              />
            </label>
            <label className="tq-form-field">
              <span>Instructions</span>
              <textarea
                rows={4}
                value={instructions}
                placeholder="Describe how this bot should analyze questions, handle uncertainty, and format responses."
                maxLength={2000}
                disabled={submitting}
                onChange={(event) => onInstructionsChange(event.target.value)}
              />
            </label>
            <label className="tq-form-checkbox">
              <input
                type="checkbox"
                checked={addToRoom}
                disabled={submitting}
                onChange={(event) => onAddToRoomChange(event.target.checked)}
              />
              <span>Add to {roomTitle} immediately after creating</span>
            </label>
            <div className="tq-modal-footer">
              <button
                type="button"
                className="tq-button"
                disabled={submitting}
                onClick={onClose}
              >
                Cancel
              </button>
              <button
                type="submit"
                className="tq-button tq-button-primary"
                data-testid="submit-create-bot-button"
                disabled={submitting}
              >
                {submitting ? "Creating…" : "Create bot"}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}

export function AddBotDialog({
  open,
  roomTitle,
  bots,
  activeMemberPrincipalIds,
  botAvatarByPrincipalId,
  onSelectBotAvatar,
  defaultModelId,
  submitting = false,
  error = null,
  onClose,
  onAddBotToRoom,
  onCreateBot,
  onInspectBotSpec,
  onConfigureBot,
  onOpenCharacterCreator,
  botLoadoutsByBotId,
}: AddBotDialogProps) {
  const titleId = useId();
  const [tab, setTab] = useState<"library" | "create">("library");
  const [busyBotId, setBusyBotId] = useState<string | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);

  const [displayName, setDisplayName] = useState("");
  const [role, setRole] = useState("");
  const [instructions, setInstructions] = useState("");
  const [modelId, setModelId] = useState(defaultModelId);
  const [avatarCharacter, setAvatarCharacter] = useState<BotCharacterId>("assistant");
  const [addToRoom, setAddToRoom] = useState(true);

  useEffect(() => {
    if (open) {
      setLocalError(null);
      setModelId(defaultModelId);
    }
  }, [open, defaultModelId]);

  useEffect(() => {
    if (!open) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !submitting) {
        onClose();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, submitting, onClose]);

  const activeBots = bots.filter((bot) => bot.status === "active");

  const handleAddClick = (bot: AddBotLibraryEntry) => {
    setLocalError(null);
    setBusyBotId(bot.bot_id);
    void Promise.resolve(onAddBotToRoom(bot))
      .catch((err: unknown) => {
        setLocalError(err instanceof Error ? err.message : "Could not add bot to room.");
      })
      .finally(() => {
        setBusyBotId(null);
      });
  };

  const handleCreateSubmit = () => {
    const trimmedName = displayName.trim();
    const trimmedRole = role.trim();
    const trimmedInstructions = instructions.trim();
    const trimmedModel = modelId.trim() || defaultModelId;
    if (!trimmedName) {
      setLocalError("Enter a bot name.");
      return;
    }
    if (!trimmedRole) {
      setLocalError("Enter a short role for the bot.");
      return;
    }
    if (!trimmedInstructions) {
      setLocalError("Provide instructions describing how this bot should respond.");
      return;
    }
    setLocalError(null);
    void Promise.resolve(
      onCreateBot(
        buildCreateCustomBotPayload(
          trimmedName,
          trimmedRole,
          trimmedInstructions,
          trimmedModel,
          addToRoom,
          avatarCharacter,
        ),
      ),
    )
      .then(() => {
        setDisplayName("");
        setRole("");
        setInstructions("");
        setAvatarCharacter("assistant");
        setTab("library");
      })
      .catch((err: unknown) => {
        setLocalError(err instanceof Error ? err.message : "Could not create bot.");
      });
  };

  return (
    <AddBotDialogView
      open={open}
      titleId={titleId}
      roomTitle={roomTitle}
      activeBots={activeBots}
      activeMemberPrincipalIds={activeMemberPrincipalIds}
      botAvatarByPrincipalId={botAvatarByPrincipalId}
      onSelectBotAvatar={onSelectBotAvatar}
      defaultModelId={defaultModelId}
      tab={tab}
      busyBotId={busyBotId}
      submitting={submitting}
      visibleError={error ?? localError}
      displayName={displayName}
      role={role}
      instructions={instructions}
      modelId={modelId}
      avatarCharacter={avatarCharacter}
      addToRoom={addToRoom}
      onSelectTab={setTab}
      onDisplayNameChange={setDisplayName}
      onRoleChange={setRole}
      onInstructionsChange={setInstructions}
      onModelIdChange={setModelId}
      onAvatarCharacterChange={setAvatarCharacter}
      onAddToRoomChange={setAddToRoom}
      onAddClick={handleAddClick}
      onCreateSubmit={handleCreateSubmit}
      onInspectBotSpec={onInspectBotSpec}
      onConfigureBot={onConfigureBot}
      onOpenCharacterCreator={onOpenCharacterCreator}
      botLoadoutsByBotId={botLoadoutsByBotId}
      onClose={onClose}
    />
  );
}
