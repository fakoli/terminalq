import type { BotCharacterId } from "../components/BotAvatar";

export type EgressMode = "allowlist" | "denylist" | "unrestricted";
export type McpTransport = "http" | "stdio";
export type PromptLayerCategory = "mandated" | "platform" | "specialty" | "user";

export interface PromptLayerRecord {
  readonly id: string;
  readonly category: PromptLayerCategory;
  readonly label: string;
  readonly locked: boolean;
  readonly padded: boolean;
  readonly content: string;
  readonly bytes: number;
  readonly estimated_tokens: number;
}

export interface PromptBudgetSummary {
  readonly requested_context_tokens: number;
  readonly required_layer_tokens: number;
  readonly user_layer_tokens: number;
  readonly total_prompt_tokens: number;
  readonly padding_tokens_added: number;
  readonly effective_context_tokens: number;
  readonly available_working_tokens: number;
  readonly max_context_tokens: number;
  readonly clamped: boolean;
  readonly layers: readonly PromptLayerRecord[];
}

export interface CatalogToolDescriptor {
  readonly id: string;
  readonly name: string;
  readonly category: string;
  readonly summary: string;
  readonly requires_internet: boolean;
  readonly builtin: boolean;
}

export interface CatalogSkillRecord {
  readonly id: string;
  readonly name: string;
  readonly category: string;
  readonly summary: string;
  readonly prompt_markdown: string;
  readonly tags: readonly string[];
  readonly builtin: boolean;
  readonly enabled: boolean;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface CatalogPluginRecord {
  readonly id: string;
  readonly name: string;
  readonly category: string;
  readonly summary: string;
  readonly tool_ids: readonly string[];
  readonly skill_ids: readonly string[];
  readonly mcp_ids: readonly string[];
  readonly default_domains: readonly string[];
  readonly builtin: boolean;
  readonly enabled: boolean;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface CatalogMcpRecord {
  readonly id: string;
  readonly name: string;
  readonly category: string;
  readonly summary: string;
  readonly transport: McpTransport;
  readonly endpoint_or_command: string;
  readonly args: readonly string[];
  readonly allowed_tools: readonly string[];
  readonly read_only: boolean;
  readonly allow_loopback: boolean;
  readonly timeout_ms: number;
  readonly builtin: boolean;
  readonly enabled: boolean;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface ExtensionsCatalogSnapshot {
  readonly tools: readonly CatalogToolDescriptor[];
  readonly skills: readonly CatalogSkillRecord[];
  readonly plugins: readonly CatalogPluginRecord[];
  readonly mcps: readonly CatalogMcpRecord[];
}

export interface BotAttributes {
  readonly rigor: number;
  readonly depth: number;
  readonly skepticism: number;
  readonly tool_initiative: number;
}

export interface BotHeartbeatConfig {
  readonly enabled: boolean;
  readonly interval_seconds: number;
  readonly prompt: string;
  readonly suppress_noop: boolean;
  readonly status: string;
  readonly last_checked_at: string | null;
  readonly last_fired_at: string | null;
  readonly last_outcome: string | null;
  readonly fire_count: number;
  readonly noop_count: number;
}

export interface BotLoadoutRecord {
  readonly bot_id: string;
  readonly avatar_character: BotCharacterId;
  readonly attributes: BotAttributes;
  readonly context_window_tokens?: number;
  readonly internet_enabled: boolean;
  readonly egress_mode: EgressMode;
  readonly egress_domains: readonly string[];
  readonly tool_ids: readonly string[];
  readonly skill_ids: readonly string[];
  readonly plugin_ids: readonly string[];
  readonly mcp_ids: readonly string[];
  readonly heartbeat: BotHeartbeatConfig;
  readonly updated_at: string;
}

export interface BotLoadoutFullResponse {
  readonly bot_id: string;
  readonly principal_id: string;
  readonly display_name: string;
  readonly role: string;
  readonly instructions: string;
  readonly model_id: string;
  readonly provider_alias: string;
  readonly current_version: number;
  readonly revision: number;
  readonly loadout: BotLoadoutRecord;
  readonly effective_tool_ids: readonly string[];
  readonly effective_skill_ids: readonly string[];
  readonly effective_mcp_ids: readonly string[];
  readonly prompt_budget?: PromptBudgetSummary;
}

export interface PutBotLoadoutPayload {
  readonly display_name?: string;
  readonly role?: string;
  readonly instructions?: string;
  readonly model_id?: string;
  readonly avatar_character?: BotCharacterId;
  readonly attributes?: BotAttributes;
  readonly context_window_tokens?: number;
  readonly internet_enabled?: boolean;
  readonly egress_mode?: EgressMode;
  readonly egress_domains?: readonly string[];
  readonly tool_ids?: readonly string[];
  readonly skill_ids?: readonly string[];
  readonly plugin_ids?: readonly string[];
  readonly mcp_ids?: readonly string[];
  readonly heartbeat?: {
    readonly enabled: boolean;
    readonly interval_seconds: number;
    readonly prompt: string;
    readonly suppress_noop: boolean;
    readonly status?: string;
  };
}

export interface McpDiscoverResponse {
  readonly mcp_id: string;
  readonly ok: boolean;
  readonly error?: string;
  readonly code?: string;
  readonly tools: readonly {
    readonly name: string;
    readonly description: string;
  }[];
}

export interface HeartbeatPulseResponse {
  readonly bot_id: string;
  readonly room_id: string | null;
  readonly actionable: boolean;
  readonly posted: boolean;
  readonly outcome: string;
  readonly message_id: string | null;
  readonly checked_at: string;
}

export interface UpsertSkillInput {
  readonly name: string;
  readonly category: string;
  readonly summary: string;
  readonly prompt_markdown: string;
  readonly tags: readonly string[];
  readonly enabled: boolean;
}

export interface UpsertPluginInput {
  readonly name: string;
  readonly category: string;
  readonly summary: string;
  readonly tool_ids: readonly string[];
  readonly skill_ids: readonly string[];
  readonly mcp_ids: readonly string[];
  readonly default_domains: readonly string[];
  readonly enabled: boolean;
}

export interface UpsertMcpInput {
  readonly name: string;
  readonly category: string;
  readonly summary: string;
  readonly transport: McpTransport;
  readonly endpoint_or_command: string;
  readonly args: readonly string[];
  readonly allowed_tools: readonly string[];
  readonly read_only: boolean;
  readonly allow_loopback: boolean;
  readonly timeout_ms: number;
  readonly enabled: boolean;
}
