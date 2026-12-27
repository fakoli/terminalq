import { useCallback, useState } from "react";

import type { BotCharacterId } from "../components/BotAvatar";

const VALID_CHARACTER_IDS: ReadonlySet<string> = new Set<BotCharacterId>([
  "assistant",
  "atlas",
  "mara",
  "vigil",
  "quill",
  "ledger",
]);

const STORAGE_KEY = "terminalq.botAvatars.v1";

function isBotCharacterId(value: unknown): value is BotCharacterId {
  return typeof value === "string" && VALID_CHARACTER_IDS.has(value);
}

function loadStoredAvatars(): Readonly<Record<string, BotCharacterId>> {
  if (typeof window === "undefined") {
    return {};
  }
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return {};
    }
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      return {};
    }
    const clean: Record<string, BotCharacterId> = {};
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (key.length > 0 && isBotCharacterId(value)) {
        clean[key] = value;
      }
    }
    return clean;
  } catch {
    return {};
  }
}

function saveStoredAvatars(map: Readonly<Record<string, BotCharacterId>>): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(map));
  } catch {
    // Ignore private-mode / quota storage failures cleanly.
  }
}

export interface BotAvatarsState {
  readonly avatarByPrincipalId: Readonly<Record<string, BotCharacterId>>;
  readonly setBotAvatar: (principalId: string, characterId: BotCharacterId) => void;
}

export function useBotAvatars(): BotAvatarsState {
  const [avatarByPrincipalId, setAvatarByPrincipalId] =
    useState<Readonly<Record<string, BotCharacterId>>>(loadStoredAvatars);

  const setBotAvatar = useCallback((principalId: string, characterId: BotCharacterId) => {
    if (!principalId || !isBotCharacterId(characterId)) {
      return;
    }
    setAvatarByPrincipalId((current) => {
      if (current[principalId] === characterId) {
        return current;
      }
      const next = { ...current, [principalId]: characterId };
      saveStoredAvatars(next);
      return next;
    });
  }, []);

  return {
    avatarByPrincipalId,
    setBotAvatar,
  };
}
