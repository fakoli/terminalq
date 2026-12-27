import { useCallback, useEffect, useState } from "react";

import type {
  BotLoadoutFullResponse,
  BotLoadoutRecord,
  CatalogMcpRecord,
  CatalogPluginRecord,
  CatalogSkillRecord,
  ExtensionsCatalogSnapshot,
  HeartbeatPulseResponse,
  McpDiscoverResponse,
  PutBotLoadoutPayload,
  UpsertMcpInput,
  UpsertPluginInput,
  UpsertSkillInput,
} from "../api/botExtensionsTypes";

export type {
  BotAttributes,
  BotHeartbeatConfig,
  BotLoadoutFullResponse,
  BotLoadoutRecord,
  CatalogMcpRecord,
  CatalogPluginRecord,
  CatalogSkillRecord,
  CatalogToolDescriptor,
  EgressMode,
  ExtensionsCatalogSnapshot,
  HeartbeatPulseResponse,
  McpDiscoverResponse,
  McpTransport,
  PutBotLoadoutPayload,
  UpsertMcpInput,
  UpsertPluginInput,
  UpsertSkillInput,
} from "../api/botExtensionsTypes";

const EMPTY_CATALOG: ExtensionsCatalogSnapshot = {
  tools: [],
  skills: [],
  plugins: [],
  mcps: [],
};

async function apiJson<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, {
    credentials: "same-origin",
    headers: {
      "Content-Type": "application/json",
      ...(init?.headers ?? {}),
    },
    ...init,
  });
  const text = await response.text();
  let parsed: unknown = null;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {
    parsed = null;
  }
  if (!response.ok) {
    let errMsg = `Request failed (HTTP ${response.status})`;
    if (parsed && typeof parsed === "object") {
      const obj = parsed as {
        detail?: unknown;
        title?: unknown;
        error?: unknown;
        errors?: Array<{ message?: unknown }>;
      };
      if (Array.isArray(obj.errors) && typeof obj.errors[0]?.message === "string") {
        errMsg = obj.errors[0].message;
      } else if (typeof obj.detail === "string" && obj.detail.trim()) {
        errMsg = obj.detail;
      } else if (typeof obj.error === "string" && obj.error.trim()) {
        errMsg = obj.error;
      } else if (typeof obj.title === "string" && obj.title.trim()) {
        errMsg = obj.title;
      }
    }
    throw new Error(errMsg);
  }
  return parsed as T;
}

export interface UseBotExtensionsResult {
  readonly catalog: ExtensionsCatalogSnapshot;
  readonly loadoutsByBotId: Readonly<Record<string, BotLoadoutRecord>>;
  readonly loading: boolean;
  readonly error: string | null;
  readonly refresh: () => Promise<void>;
  readonly fetchBotLoadout: (botId: string) => Promise<BotLoadoutFullResponse>;
  readonly saveBotLoadout: (
    botId: string,
    payload: PutBotLoadoutPayload,
  ) => Promise<BotLoadoutFullResponse>;
  readonly pulseBotHeartbeat: (
    botId: string,
    roomId?: string | null,
  ) => Promise<HeartbeatPulseResponse>;
  readonly createSkill: (input: UpsertSkillInput) => Promise<CatalogSkillRecord>;
  readonly deleteSkill: (id: string) => Promise<void>;
  readonly createPlugin: (input: UpsertPluginInput) => Promise<CatalogPluginRecord>;
  readonly deletePlugin: (id: string) => Promise<void>;
  readonly createMcp: (input: UpsertMcpInput) => Promise<CatalogMcpRecord>;
  readonly deleteMcp: (id: string) => Promise<void>;
  readonly discoverMcpTools: (id: string) => Promise<McpDiscoverResponse>;
}

export function useBotExtensions(enabled = true): UseBotExtensionsResult {
  const [catalog, setCatalog] = useState<ExtensionsCatalogSnapshot>(EMPTY_CATALOG);
  const [loadoutsByBotId, setLoadoutsByBotId] = useState<Record<string, BotLoadoutRecord>>({});
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    if (!enabled) {
      return;
    }
    setLoading(true);
    try {
      const [cat, loadoutsResp] = await Promise.all([
        apiJson<ExtensionsCatalogSnapshot>("/api/v1/catalog"),
        apiJson<{ items: BotLoadoutRecord[] }>("/api/v1/bot-loadouts"),
      ]);
      setCatalog(cat);
      const map: Record<string, BotLoadoutRecord> = {};
      for (const item of loadoutsResp.items ?? []) {
        map[item.bot_id] = item;
      }
      setLoadoutsByBotId(map);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not load bot catalog.");
    } finally {
      setLoading(false);
    }
  }, [enabled]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const fetchBotLoadout = useCallback(async (botId: string) => {
    const resp = await apiJson<BotLoadoutFullResponse>(
      `/api/v1/bots/${encodeURIComponent(botId)}/loadout`,
    );
    setLoadoutsByBotId((prev) => ({ ...prev, [resp.bot_id]: resp.loadout }));
    return resp;
  }, []);

  const saveBotLoadout = useCallback(
    async (botId: string, payload: PutBotLoadoutPayload) => {
      const resp = await apiJson<BotLoadoutFullResponse>(
        `/api/v1/bots/${encodeURIComponent(botId)}/loadout`,
        {
          method: "PUT",
          body: JSON.stringify(payload),
        },
      );
      setLoadoutsByBotId((prev) => ({ ...prev, [resp.bot_id]: resp.loadout }));
      return resp;
    },
    [],
  );

  const pulseBotHeartbeat = useCallback(
    async (botId: string, roomId?: string | null) => {
      const resp = await apiJson<HeartbeatPulseResponse>(
        `/api/v1/bots/${encodeURIComponent(botId)}/heartbeat/pulse`,
        {
          method: "POST",
          body: JSON.stringify({ room_id: roomId ?? null }),
        },
      );
      void refresh();
      return resp;
    },
    [refresh],
  );

  const createSkill = useCallback(
    async (input: UpsertSkillInput) => {
      const saved = await apiJson<CatalogSkillRecord>("/api/v1/catalog/skills", {
        method: "POST",
        body: JSON.stringify(input),
      });
      await refresh();
      return saved;
    },
    [refresh],
  );

  const deleteSkill = useCallback(
    async (id: string) => {
      await apiJson(`/api/v1/catalog/skills/${encodeURIComponent(id)}`, { method: "DELETE" });
      await refresh();
    },
    [refresh],
  );

  const createPlugin = useCallback(
    async (input: UpsertPluginInput) => {
      const saved = await apiJson<CatalogPluginRecord>("/api/v1/catalog/plugins", {
        method: "POST",
        body: JSON.stringify(input),
      });
      await refresh();
      return saved;
    },
    [refresh],
  );

  const deletePlugin = useCallback(
    async (id: string) => {
      await apiJson(`/api/v1/catalog/plugins/${encodeURIComponent(id)}`, { method: "DELETE" });
      await refresh();
    },
    [refresh],
  );

  const createMcp = useCallback(
    async (input: UpsertMcpInput) => {
      const saved = await apiJson<CatalogMcpRecord>("/api/v1/catalog/mcps", {
        method: "POST",
        body: JSON.stringify(input),
      });
      await refresh();
      return saved;
    },
    [refresh],
  );

  const deleteMcp = useCallback(
    async (id: string) => {
      await apiJson(`/api/v1/catalog/mcps/${encodeURIComponent(id)}`, { method: "DELETE" });
      await refresh();
    },
    [refresh],
  );

  const discoverMcpTools = useCallback(async (id: string) => {
    return apiJson<McpDiscoverResponse>(
      `/api/v1/catalog/mcps/${encodeURIComponent(id)}/discover`,
      { method: "POST" },
    );
  }, []);

  return {
    catalog,
    loadoutsByBotId,
    loading,
    error,
    refresh,
    fetchBotLoadout,
    saveBotLoadout,
    pulseBotHeartbeat,
    createSkill,
    deleteSkill,
    createPlugin,
    deletePlugin,
    createMcp,
    deleteMcp,
    discoverMcpTools,
  };
}
