import type { CSSProperties } from "react";

import assistantAvatar from "../assets/avatars/assistant.webp";
import atlasAvatar from "../assets/avatars/atlas.webp";
import ledgerAvatar from "../assets/avatars/ledger.webp";
import maraAvatar from "../assets/avatars/mara.webp";
import quillAvatar from "../assets/avatars/quill.webp";
import vigilAvatar from "../assets/avatars/vigil.webp";

export type BotCharacterId =
  | "assistant"
  | "atlas"
  | "mara"
  | "vigil"
  | "quill"
  | "ledger";

export interface BotCharacterMeta {
  readonly id: BotCharacterId;
  readonly label: string;
  readonly archetype: string;
}

const BOT_CHARACTER_IDS: readonly BotCharacterId[] = [
  "assistant",
  "atlas",
  "mara",
  "vigil",
  "quill",
  "ledger",
];

const BOT_CHARACTER_CATALOG: readonly BotCharacterMeta[] = [
  { id: "assistant", label: "Owl Aide", archetype: "General desk helper" },
  { id: "atlas", label: "Captain Atlas", archetype: "Desk chief & coordinator" },
  { id: "mara", label: "Signal Fox", archetype: "Macro strategist" },
  { id: "vigil", label: "Sentinel", archetype: "Risk & drawdown guard" },
  { id: "quill", label: "Archivist", archetype: "Filings & primary sources" },
  { id: "ledger", label: "Auditor", archetype: "Evidence & reconciliation" },
];

const AVATAR_SRC_BY_CHARACTER: Readonly<Record<BotCharacterId, string>> = {
  assistant: assistantAvatar,
  atlas: atlasAvatar,
  mara: maraAvatar,
  vigil: vigilAvatar,
  quill: quillAvatar,
  ledger: ledgerAvatar,
};

function resolveDefaultBotCharacterId(
  identifier?: string | null,
  displayName?: string | null,
): BotCharacterId {
  const haystack = `${identifier ?? ""} ${displayName ?? ""}`.toLowerCase();
  if (haystack.includes("atlas")) {
    return "atlas";
  }
  if (haystack.includes("mara")) {
    return "mara";
  }
  if (haystack.includes("vigil")) {
    return "vigil";
  }
  if (haystack.includes("quill")) {
    return "quill";
  }
  if (haystack.includes("ledger")) {
    return "ledger";
  }
  if (haystack.includes("assistant") || haystack.includes("general")) {
    return "assistant";
  }

  let hash = 0;
  for (let idx = 0; idx < haystack.length; idx += 1) {
    hash = (hash * 31 + haystack.charCodeAt(idx)) >>> 0;
  }
  return BOT_CHARACTER_IDS[hash % BOT_CHARACTER_IDS.length] ?? "assistant";
}

export interface BotAvatarProps {
  readonly characterId?: BotCharacterId | null;
  readonly principalId?: string | null;
  readonly displayName?: string | null;
  readonly size?: number;
  readonly className?: string;
  readonly style?: CSSProperties;
  readonly decorative?: boolean;
}

export function BotAvatar({
  characterId = null,
  principalId = null,
  displayName = null,
  size = 24,
  className,
  style,
  decorative = true,
}: BotAvatarProps) {
  const resolvedId = characterId ?? resolveDefaultBotCharacterId(principalId, displayName);
  const src = AVATAR_SRC_BY_CHARACTER[resolvedId] ?? assistantAvatar;
  const label = displayName ? `${displayName} avatar` : `${resolvedId} bot avatar`;

  return (
    <img
      src={src}
      width={size}
      height={size}
      alt={decorative ? "" : label}
      aria-hidden={decorative || undefined}
      className={className ? `tq-bot-avatar ${className}` : "tq-bot-avatar"}
      data-bot-character={resolvedId}
      style={{
        width: `${size}px`,
        height: `${size}px`,
        flexShrink: 0,
        display: "block",
        objectFit: "cover",
        backgroundColor: "var(--nw-input-bg, #0e0c09)",
        border: "1px solid var(--nw-hairline-amber)",
        ...style,
      }}
    />
  );
}

export interface BotAvatarStripProps {
  readonly principalId: string;
  readonly displayName: string;
  readonly selectedCharacterId?: BotCharacterId | null;
  readonly onSelect: (characterId: BotCharacterId) => void;
}

export function BotAvatarStrip({
  principalId,
  displayName,
  selectedCharacterId = null,
  onSelect,
}: BotAvatarStripProps) {
  const currentCharacter =
    selectedCharacterId ?? resolveDefaultBotCharacterId(principalId, displayName);

  return (
    <div
      className="tq-avatar-strip"
      role="group"
      aria-label={`Character for ${displayName}`}
    >
      {BOT_CHARACTER_CATALOG.map((preset) => {
        const selected = currentCharacter === preset.id;
        return (
          <button
            key={preset.id}
            type="button"
            className={`tq-avatar-strip-btn${selected ? " is-selected" : ""}`}
            aria-label={`Use ${preset.label} character for ${displayName}`}
            aria-pressed={selected}
            title={`${preset.label} — ${preset.archetype}`}
            onClick={() => onSelect(preset.id)}
          >
            <BotAvatar characterId={preset.id} size={20} />
          </button>
        );
      })}
    </div>
  );
}

export interface BotAvatarPickerProps {
  readonly selectedCharacterId: BotCharacterId;
  readonly disabled?: boolean;
  readonly onSelect: (characterId: BotCharacterId) => void;
}

export function BotAvatarPicker({
  selectedCharacterId,
  disabled = false,
  onSelect,
}: BotAvatarPickerProps) {
  return (
    <div
      className="tq-avatar-picker-grid"
      role="radiogroup"
      aria-label="Choose bot character"
      data-testid="bot-character-picker"
      onKeyDown={(event) => {
        if (disabled) {
          return;
        }
        const currentIndex = BOT_CHARACTER_CATALOG.findIndex(
          (item) => item.id === selectedCharacterId,
        );
        const start = currentIndex >= 0 ? currentIndex : 0;
        let nextIndex: number | null = null;
        if (event.key === "ArrowRight" || event.key === "ArrowDown") {
          nextIndex = (start + 1) % BOT_CHARACTER_CATALOG.length;
        } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
          nextIndex = (start - 1 + BOT_CHARACTER_CATALOG.length) % BOT_CHARACTER_CATALOG.length;
        } else if (event.key === "Home") {
          nextIndex = 0;
        } else if (event.key === "End") {
          nextIndex = BOT_CHARACTER_CATALOG.length - 1;
        }
        if (nextIndex !== null) {
          event.preventDefault();
          const chosen = BOT_CHARACTER_CATALOG[nextIndex];
          if (chosen) {
            onSelect(chosen.id);
            const target = event.currentTarget.querySelector<HTMLButtonElement>(
              `button[data-character-option="${chosen.id}"]`,
            );
            target?.focus();
          }
        }
      }}
    >
      {BOT_CHARACTER_CATALOG.map((preset) => {
        const selected = selectedCharacterId === preset.id;
        return (
          <button
            key={preset.id}
            type="button"
            role="radio"
            aria-checked={selected}
            tabIndex={selected ? 0 : -1}
            className={`tq-avatar-picker-card${selected ? " is-selected" : ""}`}
            data-character-option={preset.id}
            disabled={disabled}
            onClick={() => onSelect(preset.id)}
          >
            <BotAvatar characterId={preset.id} size={36} />
            <span className="tq-avatar-picker-label">{preset.label}</span>
          </button>
        );
      })}
    </div>
  );
}
