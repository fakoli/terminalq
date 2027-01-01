import { ModalFrame } from "./ModalFrame";
import { useEffect, useId, useState } from "react";
import type { FormEvent, KeyboardEvent } from "react";

import { BotAvatar, type BotCharacterId } from "./BotAvatar";
import { PromptLayersPanel } from "./PromptLayersPanel";

const DEFAULT_CONTEXT_WINDOW_TOKENS = 131_072;
import {
  CloseIcon,
  GlobeIcon,
  ClockIcon,
  LockIcon,
  ChevronIcon,
  PlusIcon,
} from "./Icons";
import type {
  BotAttributes,
  BotLoadoutFullResponse,
  CatalogMcpRecord,
  CatalogPluginRecord,
  CatalogSkillRecord,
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

export interface CreateCharacterBotPayload {
  readonly display_name: string;
  readonly role: string;
  readonly instructions: string;
  readonly model_id: string;
  readonly add_to_room: boolean;
  readonly avatar_character: BotCharacterId;
  readonly loadout: PutBotLoadoutPayload;
}

export interface BotCharacterSheetModalProps {
  readonly open: boolean;
  readonly mode: "create" | "edit";
  readonly roomTitle: string;
  readonly activeRoomId: string | null;
  readonly defaultModelId: string;
  readonly initialBot: BotLoadoutFullResponse | null;
  readonly catalog: ExtensionsCatalogSnapshot;
  readonly loadingInitial?: boolean;
  readonly submitting?: boolean;
  readonly error?: string | null;
  readonly onClose: () => void;
  readonly onCreateBot: (payload: CreateCharacterBotPayload) => Promise<void>;
  readonly onSaveBot: (botId: string, payload: PutBotLoadoutPayload) => Promise<void>;
  readonly onApplyInternet?: (botId: string, payload: PutBotLoadoutPayload) => Promise<BotLoadoutFullResponse>;
  readonly onPulseHeartbeat?: (botId: string, roomId: string | null) => Promise<HeartbeatPulseResponse>;
  readonly onCreateSkill?: (input: UpsertSkillInput) => Promise<CatalogSkillRecord>;
  readonly onDeleteSkill?: (id: string) => Promise<void>;
  readonly onCreatePlugin?: (input: UpsertPluginInput) => Promise<CatalogPluginRecord>;
  readonly onDeletePlugin?: (id: string) => Promise<void>;
  readonly onCreateMcp?: (input: UpsertMcpInput) => Promise<CatalogMcpRecord>;
  readonly onDeleteMcp?: (id: string) => Promise<void>;
  readonly onDiscoverMcp?: (id: string) => Promise<McpDiscoverResponse>;
}

type SheetTab = "identity" | "internet" | "loadout" | "plugins" | "heartbeat" | "catalog";

const WEBSITE_RULES = {
  allowlist: "Selected sites only",
  denylist: "Block selected sites",
  unrestricted: "All public sites",
} as const;

interface ArchetypePreset {
  readonly id: string;
  readonly label: string;
  readonly avatar: BotCharacterId;
  readonly role: string;
  readonly instructions: string;
  readonly attributes: BotAttributes;
  readonly internet_enabled: boolean;
  readonly egress_mode: EgressMode;
  readonly egress_domains: readonly string[];
  readonly tool_ids: readonly string[];
  readonly skill_ids: readonly string[];
  readonly plugin_ids: readonly string[];
  readonly heartbeat_enabled: boolean;
  readonly heartbeat_interval: number;
}

const ARCHETYPE_PRESETS: readonly ArchetypePreset[] = [
  {
    id: "macro_scout",
    label: "Macro Scout",
    avatar: "mara",
    role: "Live macro & rates strategist",
    instructions:
      "Track Treasury yields, central bank policy, inflation prints, and cross-asset market structure. Verify live figures with equipped web and FRED tools before answering, and cite source URLs and observation dates clearly.",
    attributes: { rigor: 80, depth: 82, skepticism: 72, tool_initiative: 88 },
    internet_enabled: true,
    egress_mode: "denylist",
    egress_domains: [],
    tool_ids: ["web_search", "web_fetch", "fred_macro", "market_quotes", "deterministic_calculate"],
    skill_ids: ["skill_macro_regime", "skill_web_verification"],
    plugin_ids: ["plugin_macro_live_web"],
    heartbeat_enabled: false,
    heartbeat_interval: 900,
  },
  {
    id: "web_researcher",
    label: "Web Scout",
    avatar: "assistant",
    role: "Open-web intelligence researcher",
    instructions:
      "Search the live web, read primary pages, and synthesize concise, source-cited answers. Separate confirmed facts from speculation and call out conflicting reports directly.",
    attributes: { rigor: 76, depth: 70, skepticism: 64, tool_initiative: 92 },
    internet_enabled: true,
    egress_mode: "denylist",
    egress_domains: [],
    tool_ids: ["web_search", "web_fetch", "deterministic_calculate"],
    skill_ids: ["skill_web_verification"],
    plugin_ids: ["plugin_open_web_scout"],
    heartbeat_enabled: false,
    heartbeat_interval: 900,
  },
  {
    id: "filings_archivist",
    label: "Filings Archivist",
    avatar: "quill",
    role: "SEC filings & fundamentals specialist",
    instructions:
      "Examine company filings (10-K, 10-Q, 8-K), margins, cash-flow conversion, and capital allocation. Anchor claims in primary SEC EDGAR disclosures and flag accounting nuances.",
    attributes: { rigor: 92, depth: 86, skepticism: 78, tool_initiative: 82 },
    internet_enabled: true,
    egress_mode: "allowlist",
    egress_domains: ["sec.gov", "data.sec.gov", "www.sec.gov"],
    tool_ids: ["sec_edgar", "web_fetch", "document_retrieve"],
    skill_ids: ["skill_sec_filings"],
    plugin_ids: ["plugin_sec_research"],
    heartbeat_enabled: false,
    heartbeat_interval: 1800,
  },
  {
    id: "risk_sentinel",
    label: "Risk Sentinel",
    avatar: "vigil",
    role: "Tail-risk & portfolio stress tester",
    instructions:
      "Stress-test concentration risk, factor overlap, and downside scenarios. Challenge consensus views with deterministic math and local portfolio context.",
    attributes: { rigor: 90, depth: 76, skepticism: 95, tool_initiative: 68 },
    internet_enabled: false,
    egress_mode: "denylist",
    egress_domains: [],
    tool_ids: ["portfolio_inspect", "deterministic_calculate", "document_retrieve"],
    skill_ids: ["skill_risk_stress"],
    plugin_ids: ["plugin_quant_desk"],
    heartbeat_enabled: false,
    heartbeat_interval: 1800,
  },
  {
    id: "desk_aide",
    label: "Desk Aide",
    avatar: "atlas",
    role: "Proactive room coordinator & assistant",
    instructions:
      "Answer clearly and concisely, keep room threads organized, and proactively surface unresolved follow-ups on heartbeat checks only when genuinely useful.",
    attributes: { rigor: 72, depth: 64, skepticism: 52, tool_initiative: 58 },
    internet_enabled: false,
    egress_mode: "denylist",
    egress_domains: [],
    tool_ids: ["document_retrieve", "deterministic_calculate"],
    skill_ids: ["skill_desk_synthesis"],
    plugin_ids: [],
    heartbeat_enabled: true,
    heartbeat_interval: 900,
  },
];

const CHARACTER_CHOICES: readonly { readonly id: BotCharacterId; readonly label: string }[] = [
  { id: "assistant", label: "Owl Aide" },
  { id: "atlas", label: "Captain Atlas" },
  { id: "mara", label: "Signal Fox" },
  { id: "vigil", label: "Sentinel" },
  { id: "quill", label: "Archivist" },
  { id: "ledger", label: "Auditor" },
];

const QUICK_DOMAINS: readonly string[] = [
  "sec.gov",
  "fred.stlouisfed.org",
  "federalreserve.gov",
  "finance.yahoo.com",
  "reuters.com",
  "en.wikipedia.org",
  "bls.gov",
  "treasury.gov",
];

const HEARTBEAT_INTERVAL_PRESETS: readonly { readonly label: string; readonly seconds: number }[] = [
  { label: "1m", seconds: 60 },
  { label: "5m", seconds: 300 },
  { label: "15m", seconds: 900 },
  { label: "30m", seconds: 1800 },
  { label: "1h", seconds: 3600 },
  { label: "4h", seconds: 14400 },
];

function moveChoice(event: KeyboardEvent<HTMLElement>) {
  const choices = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:enabled"));
  const current = choices.indexOf(event.target as HTMLButtonElement);
  if (current < 0) return;
  let next = current;
  switch (event.key) {
    case "Home": next = 0; break;
    case "End": next = choices.length - 1; break;
    case "ArrowLeft":
    case "ArrowUp": next = (current + choices.length - 1) % choices.length; break;
    case "ArrowRight":
    case "ArrowDown": next = (current + 1) % choices.length; break;
    default: return;
  }
  event.preventDefault();
  choices[next]?.focus();
  choices[next]?.click();
}

const ATTRIBUTES = [
  ["rigor", "Rigor"],
  ["depth", "Analytical depth"],
  ["skepticism", "Skepticism"],
  ["tool_initiative", "Tool initiative"],
] as const;

function describeAttribute(key: keyof BotAttributes, value: number): string {
  switch (key) {
    case "rigor":
      return value >= 80
        ? "Cites sources and refuses guesswork."
        : value >= 45
          ? "Flags estimates and explains uncertainty."
          : "Explores ideas conversationally.";
    case "depth":
      return value >= 80
        ? "Examines multiple factors and indirect effects."
        : value >= 45
          ? "Focuses on the key catalysts."
          : "Starts with the bottom line.";
    case "skepticism":
      return value >= 80
        ? "Stress-tests assumptions and tail risks."
        : value >= 45
          ? "Weighs potential gains against risks."
          : "Looks for agreement and next steps.";
    case "tool_initiative":
      return value >= 75
        ? "Uses permitted tools to verify facts automatically."
        : value >= 40
          ? "Runs tools when live data adds value."
          : "Uses tools only when asked.";
  }
}

function formatIntervalLabel(seconds: number): string {
  if (seconds % 3600 === 0) return `${seconds / 3600}h`;
  if (seconds % 60 === 0) return `${seconds / 60}m`;
  return `${seconds}s`;
}

function toggleItem(list: readonly string[], id: string): string[] {
  return list.includes(id) ? list.filter((item) => item !== id) : [...list, id];
}

function computeEffectiveSummary(
  toolIds: readonly string[],
  skillIds: readonly string[],
  pluginIds: readonly string[],
  mcpIds: readonly string[],
  plugins: readonly CatalogPluginRecord[],
  attributes: BotAttributes,
) {
  const tools = new Set(toolIds);
  const skills = new Set(skillIds);
  const mcps = new Set(mcpIds);
  for (const plugin of plugins) {
    if (plugin.enabled && pluginIds.includes(plugin.id)) {
      for (const t of plugin.tool_ids) tools.add(t);
      for (const s of plugin.skill_ids) skills.add(s);
      for (const m of plugin.mcp_ids) mcps.add(m);
    }
  }
  return {
    tools,
    toolCount: tools.size,
    skillCount: skills.size,
    pluginCount: pluginIds.length,
    mcpCount: mcps.size,
    totalPoints:
      attributes.rigor + attributes.depth + attributes.skepticism + attributes.tool_initiative,
  };
}

function CatalogDeleteAction({ name, disabled, onDelete }: {
  readonly name: string;
  readonly disabled: boolean;
  readonly onDelete: () => void;
}) {
  return (
    <details className="tq-catalog-delete">
      <summary>Delete<span className="nw-sr-only"> {name}</span></summary>
      <p>Remove {name} from the catalog now? Canceling bot edits won’t restore it.</p>
      <button type="button" className="tq-button" disabled={disabled} onClick={onDelete}>
        Delete from catalog
      </button>
    </details>
  );
}

export interface BotCharacterSheetModalViewProps {
  readonly open: boolean;
  readonly titleId: string;
  readonly mode: "create" | "edit";
  readonly roomTitle: string;
  readonly defaultModelId: string;
  readonly initialBot: BotLoadoutFullResponse | null;
  readonly catalog: ExtensionsCatalogSnapshot;
  readonly loadingInitial: boolean;
  readonly submitting: boolean;
  readonly visibleError: string | null;
  readonly statusNote: string | null;
  readonly activeTab: SheetTab;
  readonly previewExpanded: boolean;
  readonly onTogglePreview: () => void;
  readonly displayName: string;
  readonly role: string;
  readonly modelId: string;
  readonly instructions: string;
  readonly contextWindowTokens: number;
  readonly avatarCharacter: BotCharacterId;
  readonly addToRoom: boolean;
  readonly attributes: BotAttributes;
  readonly internetEnabled: boolean;
  readonly egressMode: EgressMode;
  readonly egressDomains: readonly string[];
  readonly domainDraft: string;
  readonly toolIds: readonly string[];
  readonly skillIds: readonly string[];
  readonly pluginIds: readonly string[];
  readonly mcpIds: readonly string[];
  readonly heartbeatEnabled: boolean;
  readonly heartbeatInterval: number;
  readonly heartbeatPrompt: string;
  readonly heartbeatSuppressNoop: boolean;
  readonly heartbeatStatus: string;
  readonly pulsing: boolean;
  readonly lastPulseResult: HeartbeatPulseResponse | null;
  readonly discoveringMcpId: string | null;
  readonly discoveredByMcpId: Readonly<Record<string, McpDiscoverResponse>>;
  readonly catalogKind: "skills" | "plugins" | "mcps";
  readonly newSkillName: string;
  readonly newSkillCategory: string;
  readonly newSkillSummary: string;
  readonly newSkillPrompt: string;
  readonly newPluginName: string;
  readonly newPluginSummary: string;
  readonly newPluginTools: readonly string[];
  readonly newPluginSkills: readonly string[];
  readonly newPluginDomains: string;
  readonly newMcpName: string;
  readonly newMcpSummary: string;
  readonly newMcpTransport: McpTransport;
  readonly newMcpEndpoint: string;
  readonly newMcpArgs: string;
  readonly newMcpAllowedTools: string;
  readonly newMcpReadOnly: boolean;
  readonly newMcpAllowLoopback: boolean;
  readonly catalogBusy: boolean;
  readonly effectiveSummary: {
    readonly tools: ReadonlySet<string>;
    readonly toolCount: number;
    readonly skillCount: number;
    readonly pluginCount: number;
    readonly mcpCount: number;
    readonly totalPoints: number;
  };
  readonly applySwitchImmediately: boolean;
  readonly hasPulseHandler: boolean;
  readonly hasDiscoverHandler: boolean;
  readonly hasDeleteSkill: boolean;
  readonly hasDeletePlugin: boolean;
  readonly hasDeleteMcp: boolean;
  readonly onClose: () => void;
  readonly onSubmit: () => void;
  readonly onSelectTab: (tab: SheetTab) => void;
  readonly onDisplayNameChange: (value: string) => void;
  readonly onRoleChange: (value: string) => void;
  readonly onModelIdChange: (value: string) => void;
  readonly onInstructionsChange: (value: string) => void;
  readonly onContextWindowTokensChange: (tokens: number) => void;
  readonly onAvatarCharacterChange: (character: BotCharacterId) => void;
  readonly onAddToRoomChange: (value: boolean) => void;
  readonly onAttributeChange: (key: keyof BotAttributes, value: number) => void;
  readonly onInternetEnabledChange: (value: boolean) => void;
  readonly onEgressModeChange: (mode: EgressMode) => void;
  readonly onDomainDraftChange: (value: string) => void;
  readonly onAddDomain: (raw?: string) => void;
  readonly onRemoveDomain: (domain: string) => void;
  readonly onToggleTool: (toolId: string, requiresInternet: boolean) => void;
  readonly onToggleSkill: (skillId: string) => void;
  readonly onTogglePlugin: (pluginId: string) => void;
  readonly onApplyPluginDomains: (plugin: CatalogPluginRecord) => void;
  readonly onToggleMcp: (mcpId: string) => void;
  readonly onHeartbeatEnabledChange: (enabled: boolean) => void;
  readonly onHeartbeatIntervalChange: (seconds: number) => void;
  readonly onHeartbeatPromptChange: (value: string) => void;
  readonly onHeartbeatSuppressNoopChange: (value: boolean) => void;
  readonly onHeartbeatStatusChange: (status: string) => void;
  readonly onPulseNow: () => void;
  readonly onDiscoverMcp: (mcpId: string) => void;
  readonly onApplyArchetype: (preset: ArchetypePreset) => void;
  readonly onSelectCatalogKind: (kind: "skills" | "plugins" | "mcps") => void;
  readonly onNewSkillNameChange: (value: string) => void;
  readonly onNewSkillCategoryChange: (value: string) => void;
  readonly onNewSkillSummaryChange: (value: string) => void;
  readonly onNewSkillPromptChange: (value: string) => void;
  readonly onAddSkill: () => void;
  readonly onDeleteSkillClick: (id: string) => void;
  readonly onNewPluginNameChange: (value: string) => void;
  readonly onNewPluginSummaryChange: (value: string) => void;
  readonly onToggleNewPluginTool: (id: string) => void;
  readonly onToggleNewPluginSkill: (id: string) => void;
  readonly onNewPluginDomainsChange: (value: string) => void;
  readonly onAddPlugin: () => void;
  readonly onDeletePluginClick: (id: string) => void;
  readonly onNewMcpNameChange: (value: string) => void;
  readonly onNewMcpSummaryChange: (value: string) => void;
  readonly onNewMcpTransportChange: (transport: McpTransport) => void;
  readonly onNewMcpEndpointChange: (value: string) => void;
  readonly onNewMcpArgsChange: (value: string) => void;
  readonly onNewMcpAllowedToolsChange: (value: string) => void;
  readonly onNewMcpReadOnlyChange: (value: boolean) => void;
  readonly onNewMcpAllowLoopbackChange: (value: boolean) => void;
  readonly onAddMcp: () => void;
  readonly onDeleteMcpClick: (id: string) => void;
}

export function BotCharacterSheetModalView({
  open,
  titleId,
  mode,
  roomTitle,
  defaultModelId,
  initialBot,
  catalog,
  loadingInitial,
  submitting,
  visibleError,
  statusNote,
  activeTab,
  previewExpanded,
  onTogglePreview,
  displayName,
  role,
  modelId,
  instructions,
  contextWindowTokens,
  avatarCharacter,
  addToRoom,
  attributes,
  internetEnabled,
  egressMode,
  egressDomains,
  domainDraft,
  toolIds,
  skillIds,
  pluginIds,
  mcpIds,
  heartbeatEnabled,
  heartbeatInterval,
  heartbeatPrompt,
  heartbeatSuppressNoop,
  heartbeatStatus,
  pulsing,
  lastPulseResult,
  discoveringMcpId,
  discoveredByMcpId,
  catalogKind,
  newSkillName,
  newSkillCategory,
  newSkillSummary,
  newSkillPrompt,
  newPluginName,
  newPluginSummary,
  newPluginTools,
  newPluginSkills,
  newPluginDomains,
  newMcpName,
  newMcpSummary,
  newMcpTransport,
  newMcpEndpoint,
  newMcpArgs,
  newMcpAllowedTools,
  newMcpReadOnly,
  newMcpAllowLoopback,
  catalogBusy,
  effectiveSummary,
  applySwitchImmediately,
  hasPulseHandler,
  hasDiscoverHandler,
  hasDeleteSkill,
  hasDeletePlugin,
  hasDeleteMcp,
  onClose,
  onSubmit,
  onSelectTab,
  onDisplayNameChange,
  onRoleChange,
  onModelIdChange,
  onInstructionsChange,
  onContextWindowTokensChange,
  onAvatarCharacterChange,
  onAddToRoomChange,
  onAttributeChange,
  onInternetEnabledChange,
  onEgressModeChange,
  onDomainDraftChange,
  onAddDomain,
  onRemoveDomain,
  onToggleTool,
  onToggleSkill,
  onTogglePlugin,
  onApplyPluginDomains,
  onToggleMcp,
  onHeartbeatEnabledChange,
  onHeartbeatIntervalChange,
  onHeartbeatPromptChange,
  onHeartbeatSuppressNoopChange,
  onHeartbeatStatusChange,
  onPulseNow,
  onDiscoverMcp,
  onApplyArchetype,
  onSelectCatalogKind,
  onNewSkillNameChange,
  onNewSkillCategoryChange,
  onNewSkillSummaryChange,
  onNewSkillPromptChange,
  onAddSkill,
  onDeleteSkillClick,
  onNewPluginNameChange,
  onNewPluginSummaryChange,
  onToggleNewPluginTool,
  onToggleNewPluginSkill,
  onNewPluginDomainsChange,
  onAddPlugin,
  onDeletePluginClick,
  onNewMcpNameChange,
  onNewMcpSummaryChange,
  onNewMcpTransportChange,
  onNewMcpEndpointChange,
  onNewMcpArgsChange,
  onNewMcpAllowedToolsChange,
  onNewMcpReadOnlyChange,
  onNewMcpAllowLoopbackChange,
  onAddMcp,
  onDeleteMcpClick,
}: BotCharacterSheetModalViewProps) {
  if (!open) {
    return null;
  }

  const webTools = catalog.tools.filter(tool => tool.requires_internet && effectiveSummary.tools.has(tool.id));
  const noAllowedSites = egressMode === "allowlist" && egressDomains.length === 0;
  const activeSkills = catalog.skills.filter((skill) => {
    if (!skill.enabled) return false;
    if (skillIds.includes(skill.id)) return true;
    return catalog.plugins.some(
      (plugin) => plugin.enabled && pluginIds.includes(plugin.id) && plugin.skill_ids.includes(skill.id),
    );
  });

  return (
    <ModalFrame
      titleId={titleId}
      backdropId="bot-character-sheet-backdrop"
      onDismiss={submitting ? undefined : onClose}
      dismissOnBackdrop
    >
      <div
        className="tq-modal tq-rpg-sheet-modal"
        data-testid="bot-character-sheet-modal"
      >
        <div className="tq-modal-header">
          <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
            <h2 id={titleId} className="tq-modal-title">
              {mode === "create"
                ? "Create bot"
                : `Configure ${displayName || initialBot?.display_name || "Bot"}`}
            </h2>
            {mode === "edit" && initialBot ? (
              <span className="tq-rpg-version-pill">v{initialBot.current_version}</span>
            ) : null}
          </div>
          <button
            type="button"
            className="tq-icon-btn"
            aria-label="Close bot settings"
            title="Close"
            disabled={submitting}
            onClick={onClose}
          >
            <CloseIcon size={20} />
          </button>
        </div>

        {loadingInitial ? (
          <div className="tq-rpg-loading">Loading bot settings…</div>
        ) : (
          <form
            className="tq-rpg-sheet-form"
            onSubmit={(event: FormEvent<HTMLFormElement>) => {
              event.preventDefault();
              onSubmit();
            }}
          >
            <div className="tq-rpg-layout">
              <aside className="tq-rpg-character-card" aria-label="Bot profile">
                <div className="tq-rpg-portrait-frame">
                  <BotAvatar characterId={avatarCharacter} displayName={displayName || "Bot"} size={62} />
                  <div className="tq-rpg-portrait-meta">
                    <strong className="tq-rpg-char-name">
                      {displayName.trim() || "New bot"}
                    </strong>
                    <span className="tq-rpg-char-role">
                      {role.trim() || "Choose a role preset or enter a role"}
                    </span>
                  </div>
                </div>

                <button
                  type="button"
                  className="tq-profile-toggle"
                  aria-controls={`${titleId}-profile`}
                  aria-expanded={previewExpanded}
                  onClick={onTogglePreview}
                >
                  Portrait, attributes and presets <ChevronIcon direction={previewExpanded ? "up" : "down"} />
                </button>
                <div className="tq-profile-details" id={`${titleId}-profile`} data-expanded={previewExpanded}>
                  <div className="tq-rpg-avatar-row" role="radiogroup" aria-label="Bot portrait" onKeyDown={moveChoice}>
                    {CHARACTER_CHOICES.map((char) => {
                      const selected = avatarCharacter === char.id;
                      return (
                        <button
                          key={char.id}
                          type="button"
                          role="radio"
                          aria-checked={selected}
                          aria-label={char.label}
                          tabIndex={selected ? 0 : -1}
                          className={`tq-rpg-avatar-chip${selected ? " is-selected" : ""}`}
                          data-character-option={char.id}
                          title={char.label}
                          onClick={() => onAvatarCharacterChange(char.id)}
                        >
                          <BotAvatar characterId={char.id} size={33} style={{ borderRadius: "5px" }} />
                        </button>
                      );
                    })}
                  </div>

                  <div className="tq-rpg-stat-block" data-testid="rpg-stat-summary">
                    <div className="tq-rpg-stat-head">
                      <span className="tq-rpg-eyebrow">Attributes</span>
                      <span className="tq-rpg-points-badge">{effectiveSummary.totalPoints} points</span>
                    </div>
                    {ATTRIBUTES.map(([key, label]) => (
                      <div key={key} className="tq-rpg-stat-meter">
                        <span>{label}</span>
                        <div className="tq-rpg-stat-track" aria-hidden="true">
                          <div className="tq-rpg-stat-fill" style={{ width: `${attributes[key]}%` }} />
                        </div>
                        <span>{attributes[key]}</span>
                      </div>
                    ))}
                  </div>

                  <div className="tq-rpg-loadout-summary">
                    <div className={`tq-rpg-status-chip${internetEnabled ? " is-on" : ""}`}>
                      {internetEnabled ? <GlobeIcon /> : <LockIcon />}
                      <span>
                        {internetEnabled
                          ? noAllowedSites ? "No websites allowed" : webTools.length === 0 ? "No web tools selected" : WEBSITE_RULES[egressMode]
                          : "Local only, no web access"}
                      </span>
                    </div>
                    <div className={`tq-rpg-status-chip${heartbeatEnabled ? " is-heartbeat" : ""}`}>
                      <ClockIcon />
                      <span>
                        {heartbeatEnabled
                          ? `Scheduled checks · ${formatIntervalLabel(heartbeatInterval)} · ${heartbeatStatus}`
                          : "Scheduled checks off"}
                      </span>
                    </div>
                    <div className="tq-rpg-counts-grid">
                      {effectiveSummary.toolCount} {effectiveSummary.toolCount === 1 ? "tool" : "tools"},{" "}
                      {effectiveSummary.skillCount} {effectiveSummary.skillCount === 1 ? "skill" : "skills"},{" "}
                      {effectiveSummary.pluginCount} {effectiveSummary.pluginCount === 1 ? "plugin" : "plugins"},{" "}
                      {effectiveSummary.mcpCount} MCP {effectiveSummary.mcpCount === 1 ? "server" : "servers"}
                    </div>
                  </div>

                  <div className="tq-rpg-archetypes">
                    <span className="tq-rpg-eyebrow">Role presets</span>
                    <p className="tq-rpg-muted">
                      Replaces the draft’s profile, instructions, tools, access and schedule.
                    </p>
                    <div className="tq-rpg-archetype-grid">
                      {ARCHETYPE_PRESETS.map((preset) => (
                        <button
                          key={preset.id}
                          type="button"
                          className="tq-rpg-archetype-btn"
                          data-testid={`archetype-${preset.id}`}
                          onClick={() => onApplyArchetype(preset)}
                        >
                          {preset.label}
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
              </aside>

              <div className="tq-rpg-config-pane">
                <div className="tq-rpg-tabs" role="tablist" aria-label="Bot configuration sections" onKeyDown={moveChoice}>
                  {(
                    [
                      ["identity", "Profile"],
                      ["internet", "Internet"],
                      ["loadout", `Tools & skills (${effectiveSummary.toolCount + effectiveSummary.skillCount})`],
                      ["plugins", `Plugins & MCP (${effectiveSummary.pluginCount + effectiveSummary.mcpCount})`],
                      ["heartbeat", "Schedule"],
                      ["catalog", "Catalog"],
                    ] as const
                  ).map(([tabId, label]) => (
                    <button
                      key={tabId}
                      type="button"
                      role="tab"
                      aria-selected={activeTab === tabId}
                      id={`${titleId}-tab-${tabId}`}
                      aria-controls={`${titleId}-panel`}
                      tabIndex={activeTab === tabId ? 0 : -1}
                      data-testid={`sheet-tab-${tabId}`}
                      className={`tq-rpg-tab${activeTab === tabId ? " is-active" : ""}`}
                      onClick={() => onSelectTab(tabId)}
                    >
                      {label}
                    </button>
                  ))}
                </div>

                {visibleError ? (
                  <div className="tq-modal-error" role="alert">
                    {visibleError}
                  </div>
                ) : null}
                {statusNote ? (
                  <div className="tq-rpg-notice" role="status">
                    {statusNote}
                  </div>
                ) : null}

                <div
                  className="tq-rpg-tab-body"
                  role="tabpanel"
                  id={`${titleId}-panel`}
                  aria-labelledby={`${titleId}-tab-${activeTab}`}
                  key={activeTab}
                >
                  {activeTab === "identity" ? (
                    <div className="tq-rpg-section">
                      <div className="tq-rpg-two-col tq-rpg-identity-fields">
                        <label className="tq-form-field">
                          <span>Name</span>
                          <input
                            type="text"
                            data-testid="sheet-bot-name"
                            value={displayName}
                            placeholder="e.g. Macro Scout"
                            maxLength={64}
                            disabled={submitting}
                            onChange={(e) => onDisplayNameChange(e.target.value)}
                          />
                        </label>
                        <label className="tq-form-field">
                          <span>Role</span>
                          <input
                            type="text"
                            data-testid="sheet-bot-role"
                            value={role}
                            placeholder="e.g. Live macro & rates strategist"
                            maxLength={96}
                            disabled={submitting}
                            onChange={(e) => onRoleChange(e.target.value)}
                          />
                        </label>
                      </div>

                      <div className="tq-rpg-sliders-grid">
                        {ATTRIBUTES.map(([key, label]) => (
                          <label key={key} className="tq-rpg-slider-card">
                            <div className="tq-rpg-slider-head">
                              <span>{label}</span>
                              <span><strong>{attributes[key]}</strong> / 100</span>
                            </div>
                            <input
                              type="range"
                              aria-label={label}
                              min={0}
                              max={100}
                              step={1}
                              data-testid={`attr-slider-${key}`}
                              value={attributes[key]}
                              disabled={submitting}
                              onChange={(e) => onAttributeChange(key, Number(e.target.value))}
                            />
                            <span className="tq-rpg-slider-hint">
                              {describeAttribute(key, attributes[key])}
                            </span>
                          </label>
                        ))}
                      </div>

                      <label className="tq-form-field">
                        <span>Your instructions (lower priority) <small>{instructions.length} / 16000</small></span>
                        <textarea
                          rows={3}
                          data-testid="sheet-system-prompt"
                          className="tq-rpg-prompt-textarea"
                          value={instructions}
                          placeholder="Tone, domain focus, or reporting preferences. Cannot override mandated policy or platform formatting."
                          maxLength={16000}
                          disabled={submitting}
                          onChange={(e) => onInstructionsChange(e.target.value)}
                        />
                      </label>

                      <PromptLayersPanel
                        serverBudget={initialBot?.prompt_budget ?? null}
                        contextWindowTokens={contextWindowTokens}
                        onContextWindowTokensChange={onContextWindowTokensChange}
                        displayName={displayName}
                        role={role}
                        instructions={instructions}
                        attributes={attributes}
                        internetEnabled={internetEnabled}
                        egressMode={egressMode}
                        egressDomains={egressDomains}
                        activeSkills={activeSkills}
                        disabled={submitting}
                      />

                      <div className="tq-rpg-two-col">
                        <label className="tq-form-field">
                          <span>Local model</span>
                          <input
                            type="text"
                            data-testid="sheet-model-id"
                            value={modelId}
                            placeholder={defaultModelId}
                            maxLength={128}
                            disabled={submitting}
                            onChange={(e) => onModelIdChange(e.target.value)}
                          />
                        </label>
                        {mode === "create" ? (
                          <label className="tq-form-checkbox" style={{ alignSelf: "end", paddingBottom: "8px" }}>
                            <input
                              type="checkbox"
                              checked={addToRoom}
                              disabled={submitting}
                              onChange={(e) => onAddToRoomChange(e.target.checked)}
                            />
                            <span>Add to {roomTitle} immediately</span>
                          </label>
                        ) : null}
                      </div>
                    </div>
                  ) : null}

                  {activeTab === "internet" ? (
                    <div className="tq-rpg-section">
                      <label className="tq-rpg-toggle-banner">
                        <input
                          type="checkbox"
                          data-testid="sheet-internet-toggle"
                          checked={internetEnabled}
                          disabled={submitting}
                          onChange={(e) => onInternetEnabledChange(e.target.checked)}
                        />
                        <div>
                          <strong>Allow internet access</strong>
                          <p>
                            {applySwitchImmediately
                              ? "This switch saves immediately for new messages in every room. Closing won’t undo it."
                              : mode === "create" ? "Applies when you create the bot."
                              : "Save changes to apply your website and tool choices together."}
                            {!internetEnabled && webTools.length === 0 &&
                              " Turning it on adds Web Search and Web Page Reader."}
                          </p>
                        </div>
                      </label>

                      <div className="tq-rpg-field-group">
                        {internetEnabled && <>
                          <p className="tq-rpg-web-tools">
                            {noAllowedSites ? "No websites are allowed yet."
                              : attributes.tool_initiative === 0 ? "Tools are off. Increase tool initiative in Profile."
                              : webTools.length ? webTools.map(tool => tool.name).join(" · ")
                              : "No web tools selected."}
                          </p>
                          {!effectiveSummary.tools.has("market_quotes") && (
                            <button type="button" className="tq-rpg-inline-link" onClick={() => onSelectTab("loadout")}>
                              For stock prices, select Market quotes in Tools &amp; skills
                            </button>
                          )}
                        </>}
                        <span className="tq-rpg-eyebrow">Website access</span>
                        {internetEnabled && <span className="tq-rpg-muted">Save changes to apply website rules. Requests already sent can’t be recalled.</span>}
                        {!internetEnabled && <span className="tq-rpg-muted">These rules apply only when internet access is on.</span>}
                        <div className="tq-rpg-segmented" role="radiogroup" aria-label="Domain access" onKeyDown={moveChoice}>
                          {(
                            [
                              ["allowlist", WEBSITE_RULES.allowlist, "Only reach domains listed below"],
                              ["denylist", WEBSITE_RULES.denylist, "Public web except domains below"],
                              ["unrestricted", WEBSITE_RULES.unrestricted, "All public HTTPS domains"],
                            ] as const
                          ).map(([val, title, desc]) => (
                            <button
                              key={val}
                              type="button"
                              role="radio"
                              aria-checked={egressMode === val}
                              tabIndex={egressMode === val ? 0 : -1}
                              data-testid={`egress-mode-${val}`}
                              disabled={!internetEnabled || submitting}
                              className={`tq-rpg-segment-btn${egressMode === val ? " is-selected" : ""}`}
                              onClick={() => onEgressModeChange(val)}
                            >
                              <strong>{title}</strong>
                              <span>{desc}</span>
                            </button>
                          ))}
                        </div>
                      </div>

                      {egressMode !== "unrestricted" ? (
                        <div className="tq-rpg-field-group">
                          <span className="tq-rpg-eyebrow">
                            {egressMode === "allowlist"
                              ? "Allowed domains and subdomains"
                              : "Blocked domains and subdomains"}
                          </span>
                          <div className="tq-rpg-domain-input-row">
                            <input
                              type="text"
                              data-testid="egress-domain-input"
                              aria-label="Domain"
                              value={domainDraft}
                              placeholder="e.g. sec.gov"
                              disabled={!internetEnabled || submitting}
                              onChange={(e) => onDomainDraftChange(e.target.value)}
                              onKeyDown={(e) => {
                                if (e.key === "Enter") {
                                  e.preventDefault();
                                  onAddDomain();
                                }
                              }}
                            />
                            <button
                              type="button"
                              className="tq-button"
                              data-testid="egress-domain-add"
                              disabled={!internetEnabled || submitting || !domainDraft.trim()}
                              onClick={() => onAddDomain()}
                            >
                              Add domain
                            </button>
                          </div>

                          <div className="tq-rpg-chip-wrap">
                            {egressDomains.length === 0 ? (
                              <span className="tq-rpg-muted">
                                {egressMode === "allowlist"
                                  ? "No sites allowed. Add a domain to allow access."
                                  : "No sites blocked."}
                              </span>
                            ) : (
                              egressDomains.map((dom) => (
                                <span key={dom} className="tq-rpg-domain-chip">
                                  <span>{dom}</span>
                                  <button
                                    type="button"
                                    aria-label={`Remove ${dom}`}
                                    onClick={() => onRemoveDomain(dom)}
                                  >
                                    <CloseIcon />
                                  </button>
                                </span>
                              ))
                            )}
                          </div>

                          <div className="tq-rpg-quick-domains">
                            <span className="tq-rpg-muted">{egressMode === "allowlist" ? "Allow a site" : "Block a site"}</span>
                            {QUICK_DOMAINS.map((dom) => (
                              <button
                                key={dom}
                                type="button"
                                className="tq-rpg-quick-chip"
                                disabled={!internetEnabled || egressDomains.includes(dom)}
                                onClick={() => onAddDomain(dom)}
                              >
                                {dom}
                              </button>
                            ))}
                          </div>
                        </div>
                      ) : null}

                      <details className="tq-rpg-muted">
                        <summary>Network limits</summary>
                        Public web tools block private networks, local addresses, Tailscale, cloud metadata addresses and DNS rebinding.
                      </details>
                    </div>
                  ) : null}

                  {activeTab === "loadout" ? (
                    <div className="tq-rpg-section">
                      <div className="tq-rpg-field-group">
                        <div className="tq-rpg-section-head">
                          <span className="tq-rpg-eyebrow">
                            Tools
                          </span>
                          {!internetEnabled ? (
                            <button
                              type="button"
                              className="tq-rpg-inline-link"
                              onClick={() => onInternetEnabledChange(true)}
                            >
                              Enable internet access
                            </button>
                          ) : null}
                        </div>
                        {!internetEnabled && (
                          <span className="tq-rpg-muted" id={`${titleId}-web-tool-note`}>
                            Selecting a web tool turns on internet access in this draft.
                          </span>
                        )}
                        <div className="tq-rpg-card-grid">
                          {catalog.tools.map((tool) => {
                            const equipped = toolIds.includes(tool.id);
                            const needsWeb = tool.requires_internet && !internetEnabled;
                            return (
                              <label
                                key={tool.id}
                                className={`tq-rpg-equip-card${equipped ? " is-equipped" : ""}`}
                                data-testid={`tool-card-${tool.id}`}
                              >
                                <input
                                  type="checkbox"
                                  checked={equipped}
                                  disabled={submitting}
                                  aria-describedby={needsWeb && !equipped ? `${titleId}-web-tool-note` : undefined}
                                  onChange={() => onToggleTool(tool.id, tool.requires_internet)}
                                />
                                <div className="tq-rpg-equip-content">
                                  <div className="tq-rpg-equip-head">
                                    <strong>{tool.name}</strong>
                                    {tool.requires_internet ? (
                                      <span className="tq-rpg-mini-badge">Web</span>
                                    ) : (
                                      <span className="tq-rpg-mini-badge">Local</span>
                                    )}
                                  </div>
                                  <p>{tool.summary}</p>
                                </div>
                              </label>
                            );
                          })}
                        </div>
                      </div>

                      <div className="tq-rpg-field-group">
                        <div className="tq-rpg-section-head">
                          <span className="tq-rpg-eyebrow">
                            Skills ({catalog.skills.length} available)
                          </span>
                          <button
                            type="button"
                            className="tq-rpg-inline-link"
                            onClick={() => {
                              onSelectCatalogKind("skills");
                              onSelectTab("catalog");
                            }}
                          >
                            <PlusIcon /> Add skill
                          </button>
                        </div>
                        <div className="tq-rpg-card-grid">
                          {catalog.skills.map((skill) => {
                            const equipped = skillIds.includes(skill.id);
                            return (
                              <label
                                key={skill.id}
                                className={`tq-rpg-equip-card${equipped ? " is-equipped" : ""}`}
                                data-testid={`skill-card-${skill.id}`}
                              >
                                <input
                                  type="checkbox"
                                  checked={equipped}
                                  disabled={submitting}
                                  onChange={() => onToggleSkill(skill.id)}
                                />
                                <div className="tq-rpg-equip-content">
                                  <div className="tq-rpg-equip-head">
                                    <strong>{skill.name}</strong>
                                    <span className="tq-rpg-mini-badge">{skill.category}</span>
                                  </div>
                                  <p>{skill.summary}</p>
                                </div>
                              </label>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  ) : null}

                  {activeTab === "plugins" ? (
                    <div className="tq-rpg-section">
                      <div className="tq-rpg-field-group">
                        <div className="tq-rpg-section-head">
                          <span className="tq-rpg-eyebrow">
                            Plugins
                          </span>
                          <button
                            type="button"
                            className="tq-rpg-inline-link"
                            onClick={() => {
                              onSelectCatalogKind("plugins");
                              onSelectTab("catalog");
                            }}
                          >
                            <PlusIcon /> Create plugin
                          </button>
                        </div>
                        <div className="tq-rpg-card-grid">
                          {catalog.plugins.map((plugin) => {
                            const equipped = pluginIds.includes(plugin.id);
                            return (
                              <div
                                key={plugin.id}
                                className={`tq-rpg-equip-card${equipped ? " is-equipped" : ""}`}
                                data-testid={`plugin-card-${plugin.id}`}
                              >
                                <input
                                  type="checkbox"
                                  id={`${titleId}-plugin-${plugin.id}`}
                                  checked={equipped}
                                  disabled={submitting}
                                  onChange={() => onTogglePlugin(plugin.id)}
                                />
                                <div className="tq-rpg-equip-content">
                                  <div className="tq-rpg-equip-head">
                                    <label htmlFor={`${titleId}-plugin-${plugin.id}`}><strong>{plugin.name}</strong></label>
                                    <span className="tq-rpg-mini-badge">{plugin.category}</span>
                                  </div>
                                  <p>{plugin.summary}</p>
                                  <div className="tq-rpg-equip-tags">
                                    {plugin.tool_ids.length > 0 ? (
                                      <span>{plugin.tool_ids.length} {plugin.tool_ids.length === 1 ? "tool" : "tools"}</span>
                                    ) : null}
                                    {plugin.skill_ids.length > 0 ? (
                                      <span>{plugin.skill_ids.length} {plugin.skill_ids.length === 1 ? "skill" : "skills"}</span>
                                    ) : null}
                                    {plugin.default_domains.length > 0 ? (
                                      <details className="tq-plugin-domains">
                                        <summary>Review sites<span className="nw-sr-only"> for {plugin.name}</span></summary>
                                        <p>{plugin.default_domains.join(", ")}</p>
                                        <p>
                                          {!internetEnabled && "This turns on internet access in the draft. "}
                                          {egressMode === "unrestricted"
                                            ? "This list has no effect while all public sites are allowed."
                                            : "The rule includes subdomains."}
                                        </p>
                                        <button
                                          type="button"
                                          className="tq-rpg-inline-link"
                                          disabled={submitting}
                                          onClick={() => onApplyPluginDomains(plugin)}
                                        >
                                          {egressMode === "denylist" ? "Block these sites"
                                            : egressMode === "allowlist" ? "Allow these sites" : "Add to site list"}
                                        </button>
                                      </details>
                                    ) : null}
                                  </div>
                                </div>
                              </div>
                            );
                          })}
                        </div>
                      </div>

                      <div className="tq-rpg-field-group">
                        <div className="tq-rpg-section-head">
                          <span className="tq-rpg-eyebrow">MCP servers</span>
                          <button
                            type="button"
                            className="tq-rpg-inline-link"
                            onClick={() => {
                              onSelectCatalogKind("mcps");
                              onSelectTab("catalog");
                            }}
                          >
                            <PlusIcon /> Register server
                          </button>
                        </div>
                        <div className="tq-rpg-mcp-list">
                          {catalog.mcps.map((mcp) => {
                            const equipped = mcpIds.includes(mcp.id);
                            const disc = discoveredByMcpId[mcp.id];
                            return (
                              <div
                                key={mcp.id}
                                className={`tq-rpg-equip-card${equipped ? " is-equipped" : ""}`}
                                data-testid={`mcp-card-${mcp.id}`}
                              >
                                <input
                                  type="checkbox"
                                  id={`${titleId}-mcp-${mcp.id}`}
                                  checked={equipped}
                                  disabled={submitting}
                                  onChange={() => onToggleMcp(mcp.id)}
                                />
                                <div className="tq-rpg-equip-content">
                                  <div className="tq-rpg-equip-head">
                                    <label htmlFor={`${titleId}-mcp-${mcp.id}`}><strong>{mcp.name}</strong></label>
                                    <span className="tq-rpg-mini-badge">
                                      {mcp.transport.toUpperCase()}
                                    </span>
                                    {mcp.read_only ? (
                                      <span className="tq-rpg-mini-badge">Read-only</span>
                                    ) : null}
                                  </div>
                                  <p>{mcp.summary}</p>
                                  <code className="tq-rpg-code-line">
                                    {mcp.endpoint_or_command}
                                    {mcp.args.length > 0 ? ` ${mcp.args.join(" ")}` : ""}
                                  </code>
                                  <div className="tq-rpg-equip-tags">
                                    {hasDiscoverHandler ? (
                                      <button
                                        type="button"
                                        className="tq-button"
                                        disabled={discoveringMcpId === mcp.id}
                                        onClick={() => onDiscoverMcp(mcp.id)}
                                      >
                                        {discoveringMcpId === mcp.id
                                          ? "Checking…"
                                          : "Discover tools"}
                                      </button>
                                    ) : null}
                                    {disc ? (
                                      <span className={disc.ok ? "tq-rpg-ok" : "tq-rpg-warn"}>
                                        {disc.ok
                                          ? `${disc.tools.length} tool(s): ${disc.tools.map((t) => t.name).join(", ") || "none"}`
                                          : disc.error || "Check failed"}
                                      </span>
                                    ) : null}
                                  </div>
                                </div>
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  ) : null}

                  {activeTab === "heartbeat" ? (
                    <div className="tq-rpg-section">
                      <label className="tq-rpg-toggle-banner">
                        <input
                          type="checkbox"
                          data-testid="sheet-heartbeat-toggle"
                          checked={heartbeatEnabled}
                          disabled={submitting}
                          onChange={(e) => onHeartbeatEnabledChange(e.target.checked)}
                        />
                        <div>
                          <strong>Schedule checks</strong>
                          <p>
                            Check for open questions or updates while the room is idle. New messages take priority.
                          </p>
                        </div>
                      </label>

                      <div className="tq-rpg-field-group">
                        <span className="tq-rpg-eyebrow">Check interval</span>
                        <div className="tq-rpg-quick-domains">
                          {HEARTBEAT_INTERVAL_PRESETS.map((preset) => (
                            <button
                              key={preset.seconds}
                              type="button"
                              aria-pressed={heartbeatInterval === preset.seconds}
                              className={`tq-rpg-quick-chip${heartbeatInterval === preset.seconds ? " is-selected" : ""}`}
                              disabled={!heartbeatEnabled || submitting}
                              onClick={() => onHeartbeatIntervalChange(preset.seconds)}
                            >
                              Every {preset.label}
                            </button>
                          ))}
                        </div>
                        <div className="tq-rpg-two-col" style={{ marginTop: "8px" }}>
                          <label className="tq-form-field">
                            <span>Interval (seconds, ≥ 60)</span>
                            <input
                              type="number"
                              min={60}
                              max={86400}
                              data-testid="sheet-heartbeat-interval"
                              value={heartbeatInterval}
                              disabled={!heartbeatEnabled || submitting}
                              onChange={(e) =>
                                onHeartbeatIntervalChange(Math.max(60, Number(e.target.value) || 60))
                              }
                            />
                          </label>
                          <label className="tq-form-field">
                            <span>State</span>
                            <select
                              value={heartbeatEnabled ? heartbeatStatus : "off"}
                              disabled={!heartbeatEnabled || submitting}
                              onChange={(e) => onHeartbeatStatusChange(e.target.value)}
                            >
                              {!heartbeatEnabled && <option value="off">Off</option>}
                              <option value="active">Active</option>
                              <option value="paused">Paused</option>
                            </select>
                          </label>
                        </div>
                      </div>

                      <label className="tq-form-field">
                        <span>Instructions for each check</span>
                        <textarea
                          rows={4}
                          data-testid="sheet-heartbeat-prompt"
                          value={heartbeatPrompt}
                          disabled={!heartbeatEnabled || submitting}
                          onChange={(e) => onHeartbeatPromptChange(e.target.value)}
                          placeholder="What should the bot check?"
                        />
                      </label>

                      <label className="tq-form-checkbox">
                        <input
                          type="checkbox"
                          checked={heartbeatSuppressNoop}
                          disabled={!heartbeatEnabled || submitting}
                          onChange={(e) => onHeartbeatSuppressNoopChange(e.target.checked)}
                        />
                        <span>
                          Stay silent when nothing changes
                        </span>
                      </label>

                      {mode === "edit" && initialBot ? (
                        <div className="tq-rpg-telemetry-box">
                          <div>
                            <strong>Recent checks</strong>
                            {hasPulseHandler && <p>Checking now may post a message to this room.</p>}
                            <p className="tq-rpg-muted">
                              Posted: {initialBot.loadout.heartbeat.fire_count} · Quiet checks:{" "}
                              {initialBot.loadout.heartbeat.noop_count} · Last outcome:{" "}
                              {lastPulseResult?.outcome ??
                                initialBot.loadout.heartbeat.last_outcome ??
                                "never run"}
                            </p>
                          </div>
                          {hasPulseHandler ? (
                            <button
                              type="button"
                              className="tq-button"
                              data-testid="heartbeat-pulse-now"
                              disabled={pulsing || submitting}
                              onClick={onPulseNow}
                            >
                              {pulsing ? "Checking…" : "Check now"}
                            </button>
                          ) : null}
                        </div>
                      ) : null}
                    </div>
                  ) : null}

                  {activeTab === "catalog" ? (
                    <div className="tq-rpg-section">
                      <span className="tq-rpg-muted">
                        Catalog changes take effect immediately. Save the bot separately to use your selections.
                      </span>
                      <div className="tq-rpg-quick-domains">
                        {(["skills", "plugins", "mcps"] as const).map((kind) => (
                          <button
                            key={kind}
                            type="button"
                            data-testid={`catalog-subtab-${kind}`}
                            aria-pressed={catalogKind === kind}
                            className={`tq-rpg-quick-chip${catalogKind === kind ? " is-selected" : ""}`}
                            onClick={() => onSelectCatalogKind(kind)}
                          >
                            {kind === "skills"
                              ? `Skills (${catalog.skills.length})`
                              : kind === "plugins"
                                ? `Plugins (${catalog.plugins.length})`
                                : `MCP servers (${catalog.mcps.length})`}
                          </button>
                        ))}
                      </div>

                      {catalogKind === "skills" ? (
                        <div className="tq-rpg-catalog-form">
                          <span className="tq-rpg-eyebrow">New skill</span>
                          <div className="tq-rpg-two-col">
                            <label className="tq-form-field">
                              <span>Skill name</span>
                              <input
                                type="text"
                                data-testid="catalog-skill-name"
                                placeholder="Skill name (e.g. Earnings Call Q&A)"
                                value={newSkillName}
                                onChange={(e) => onNewSkillNameChange(e.target.value)}
                              />
                            </label>
                            <label className="tq-form-field">
                              <span>Category</span>
                              <input
                                type="text"
                                placeholder="Category (e.g. research)"
                                value={newSkillCategory}
                                onChange={(e) => onNewSkillCategoryChange(e.target.value)}
                              />
                            </label>
                          </div>
                          <label className="tq-form-field">
                            <span>Summary</span>
                            <input
                              type="text"
                              placeholder="One-line summary"
                              value={newSkillSummary}
                              onChange={(e) => onNewSkillSummaryChange(e.target.value)}
                            />
                          </label>
                          <label className="tq-form-field">
                            <span>Instructions</span>
                            <textarea
                              rows={3}
                              data-testid="catalog-skill-prompt"
                              placeholder="Explain when and how the bot should use this skill."
                              value={newSkillPrompt}
                              onChange={(e) => onNewSkillPromptChange(e.target.value)}
                            />
                          </label>
                          <div>
                            <button
                              type="button"
                              className="tq-button tq-button-primary"
                              data-testid="catalog-skill-submit"
                              disabled={submitting || catalogBusy || !newSkillName.trim() || !newSkillPrompt.trim()}
                              onClick={onAddSkill}
                            >
                              {catalogBusy ? "Saving…" : "Add and enable skill"}
                            </button>
                          </div>
                          <ul className="tq-rpg-catalog-list">
                            {catalog.skills.map((s) => (
                              <li key={s.id}>
                                <div>
                                  <strong>{s.name}</strong> <span className="tq-rpg-mini-badge">{s.category}</span>
                                  <p>{s.summary}</p>
                                </div>
                                {!s.builtin && hasDeleteSkill ? (
                                  <CatalogDeleteAction
                                    name={s.name}
                                    disabled={catalogBusy || submitting}
                                    onDelete={() => onDeleteSkillClick(s.id)}
                                  />
                                ) : null}
                              </li>
                            ))}
                          </ul>
                        </div>
                      ) : null}

                      {catalogKind === "plugins" ? (
                        <div className="tq-rpg-catalog-form">
                          <span className="tq-rpg-eyebrow">New plugin</span>
                          <label className="tq-form-field">
                            <span>Plugin name</span>
                            <input
                              type="text"
                              data-testid="catalog-plugin-name"
                              placeholder="Plugin name (e.g. Earnings & News Pack)"
                              value={newPluginName}
                              onChange={(e) => onNewPluginNameChange(e.target.value)}
                            />
                          </label>
                          <label className="tq-form-field">
                            <span>Summary</span>
                            <input
                              type="text"
                              placeholder="Summary"
                              value={newPluginSummary}
                              onChange={(e) => onNewPluginSummaryChange(e.target.value)}
                            />
                          </label>
                          <strong>Tools</strong>
                          <div className="tq-rpg-quick-domains">
                            {catalog.tools.map((t) => (
                              <button
                                key={t.id}
                                type="button"
                                aria-pressed={newPluginTools.includes(t.id)}
                                className={`tq-rpg-quick-chip${newPluginTools.includes(t.id) ? " is-selected" : ""}`}
                                onClick={() => onToggleNewPluginTool(t.id)}
                              >
                                {t.name}
                              </button>
                            ))}
                          </div>
                          <strong>Skills</strong>
                          <div className="tq-rpg-quick-domains">
                            {catalog.skills.map((s) => (
                              <button
                                key={s.id}
                                type="button"
                                aria-pressed={newPluginSkills.includes(s.id)}
                                className={`tq-rpg-quick-chip${newPluginSkills.includes(s.id) ? " is-selected" : ""}`}
                                onClick={() => onToggleNewPluginSkill(s.id)}
                              >
                                {s.name}
                              </button>
                            ))}
                          </div>
                          <label className="tq-form-field">
                            <span>Suggested domains (comma-separated)</span>
                            <input
                              type="text"
                              placeholder="Suggested domains (comma-separated, e.g. sec.gov, reuters.com)"
                              value={newPluginDomains}
                              onChange={(e) => onNewPluginDomainsChange(e.target.value)}
                            />
                          </label>
                          <div>
                            <button
                              type="button"
                              className="tq-button tq-button-primary"
                              data-testid="catalog-plugin-submit"
                              disabled={submitting || catalogBusy || !newPluginName.trim()}
                              onClick={onAddPlugin}
                            >
                              {catalogBusy ? "Saving…" : "Add and enable plugin"}
                            </button>
                          </div>
                          <ul className="tq-rpg-catalog-list">
                            {catalog.plugins.map((p) => (
                              <li key={p.id}>
                                <div>
                                  <strong>{p.name}</strong>
                                  <p>{p.summary}</p>
                                </div>
                                {!p.builtin && hasDeletePlugin ? (
                                  <CatalogDeleteAction
                                    name={p.name}
                                    disabled={catalogBusy || submitting}
                                    onDelete={() => onDeletePluginClick(p.id)}
                                  />
                                ) : null}
                              </li>
                            ))}
                          </ul>
                        </div>
                      ) : null}

                      {catalogKind === "mcps" ? (
                        <div className="tq-rpg-catalog-form">
                          <span className="tq-rpg-eyebrow">Register MCP server</span>
                          <div className="tq-rpg-two-col">
                            <label className="tq-form-field">
                              <span>Server name</span>
                              <input
                                type="text"
                                data-testid="catalog-mcp-name"
                                placeholder="MCP name (e.g. Local Research MCP)"
                                value={newMcpName}
                                onChange={(e) => onNewMcpNameChange(e.target.value)}
                              />
                            </label>
                            <label className="tq-form-field">
                              <span>Connection</span>
                              <select
                                value={newMcpTransport}
                                onChange={(e) => onNewMcpTransportChange(e.target.value as McpTransport)}
                              >
                                <option value="http">HTTP / Streamable HTTP</option>
                                <option value="stdio">Local Stdio Process</option>
                              </select>
                            </label>
                          </div>
                          <label className="tq-form-field">
                            <span>Server URL or command</span>
                            <input
                              type="text"
                              data-testid="catalog-mcp-endpoint"
                              placeholder={
                                newMcpTransport === "http"
                                  ? "https://... or http://127.0.0.1:8787/mcp"
                                  : "Executable (e.g. python3 or uvx)"
                              }
                              value={newMcpEndpoint}
                              onChange={(e) => onNewMcpEndpointChange(e.target.value)}
                            />
                          </label>
                          {newMcpTransport === "stdio" ? (
                            <label className="tq-form-field">
                              <span>Arguments (space-separated)</span>
                              <input
                                type="text"
                                placeholder="Space-separated arguments (e.g. -m my_mcp_server)"
                                value={newMcpArgs}
                                onChange={(e) => onNewMcpArgsChange(e.target.value)}
                              />
                            </label>
                          ) : null}
                          <label className="tq-form-field">
                            <span>Allowed tools (blank allows all read-only tools)</span>
                            <input
                              type="text"
                              placeholder="Allowed tool names (optional, comma-separated; blank = all read-only)"
                              value={newMcpAllowedTools}
                              onChange={(e) => onNewMcpAllowedToolsChange(e.target.value)}
                            />
                          </label>
                          <label className="tq-form-field">
                            <span>Description</span>
                            <input
                              type="text"
                              placeholder="Short description"
                              value={newMcpSummary}
                              onChange={(e) => onNewMcpSummaryChange(e.target.value)}
                            />
                          </label>
                          <div className="tq-rpg-two-col">
                            <label className="tq-form-checkbox">
                              <input
                                type="checkbox"
                                checked={newMcpReadOnly}
                                onChange={(e) => onNewMcpReadOnlyChange(e.target.checked)}
                              />
                              <span>Enforce read-only tool annotations</span>
                            </label>
                            <label className="tq-form-checkbox">
                              <input
                                type="checkbox"
                                checked={newMcpAllowLoopback}
                                onChange={(e) => onNewMcpAllowLoopbackChange(e.target.checked)}
                              />
                              <span>Allow loopback 127.0.0.1</span>
                            </label>
                          </div>
                          <div>
                            <button
                              type="button"
                              className="tq-button tq-button-primary"
                              data-testid="catalog-mcp-submit"
                              disabled={submitting || catalogBusy || !newMcpName.trim() || !newMcpEndpoint.trim()}
                              onClick={onAddMcp}
                            >
                              {catalogBusy ? "Saving…" : "Register and enable server"}
                            </button>
                          </div>
                          <ul className="tq-rpg-catalog-list">
                            {catalog.mcps.map((m) => (
                              <li key={m.id}>
                                <div>
                                  <strong>{m.name}</strong>{" "}
                                  <span className="tq-rpg-mini-badge">{m.transport.toUpperCase()}</span>
                                  <p>{m.endpoint_or_command}</p>
                                </div>
                                {!m.builtin && hasDeleteMcp ? (
                                  <CatalogDeleteAction
                                    name={m.name}
                                    disabled={catalogBusy || submitting}
                                    onDelete={() => onDeleteMcpClick(m.id)}
                                  />
                                ) : null}
                              </li>
                            ))}
                          </ul>
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              </div>
            </div>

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
                data-testid="sheet-save-button"
                disabled={submitting || catalogBusy}
              >
                {submitting
                  ? mode === "create"
                    ? "Creating…"
                    : "Saving…"
                  : mode === "create"
                    ? "Create bot"
                    : "Save changes"}
              </button>
            </div>
          </form>
        )}
      </div>
    </ModalFrame>
  );
}

function buildLoadoutPayload(
  displayName: string,
  role: string,
  instructions: string,
  modelId: string,
  avatarCharacter: BotCharacterId,
  attributes: BotAttributes,
  contextWindowTokens: number,
  internetEnabled: boolean,
  egressMode: EgressMode,
  egressDomains: string[],
  toolIds: string[],
  skillIds: string[],
  pluginIds: string[],
  mcpIds: string[],
  heartbeatEnabled: boolean,
  heartbeatInterval: number,
  heartbeatPrompt: string,
  heartbeatSuppressNoop: boolean,
  heartbeatStatus: string,
): PutBotLoadoutPayload {
  return {
    display_name: displayName,
    role,
    instructions,
    model_id: modelId,
    avatar_character: avatarCharacter,
    attributes,
    context_window_tokens: Math.max(4096, Math.min(1048576, Math.round(contextWindowTokens || DEFAULT_CONTEXT_WINDOW_TOKENS))),
    internet_enabled: internetEnabled,
    egress_mode: egressMode,
    egress_domains: egressDomains,
    tool_ids: toolIds,
    skill_ids: skillIds,
    plugin_ids: pluginIds,
    mcp_ids: mcpIds,
    heartbeat: {
      enabled: heartbeatEnabled,
      interval_seconds: Math.max(60, Math.round(heartbeatInterval)),
      prompt: heartbeatPrompt.trim() || "Check for useful follow-ups or stay quiet.",
      suppress_noop: heartbeatSuppressNoop,
      status: heartbeatEnabled ? (heartbeatStatus === "paused" ? "paused" : "active") : "off",
    },
  };
}

function buildCreateCharacterPayload(
  displayName: string,
  role: string,
  instructions: string,
  modelId: string,
  addToRoom: boolean,
  avatarCharacter: BotCharacterId,
  loadout: PutBotLoadoutPayload,
): CreateCharacterBotPayload {
  return {
    display_name: displayName,
    role,
    instructions,
    model_id: modelId,
    add_to_room: addToRoom,
    avatar_character: avatarCharacter,
    loadout,
  };
}

function buildFailedMcpDiscovery(mcpId: string, err: unknown): McpDiscoverResponse {
  return {
    mcp_id: mcpId,
    ok: false,
    error: err instanceof Error ? err.message : "Discovery failed.",
    tools: [],
  };
}

export function BotCharacterSheetModal({
  open,
  mode,
  roomTitle,
  activeRoomId,
  defaultModelId,
  initialBot,
  catalog,
  loadingInitial = false,
  submitting = false,
  error = null,
  onClose,
  onCreateBot,
  onSaveBot,
  onApplyInternet,
  onPulseHeartbeat,
  onCreateSkill,
  onDeleteSkill,
  onCreatePlugin,
  onDeletePlugin,
  onCreateMcp,
  onDeleteMcp,
  onDiscoverMcp,
}: BotCharacterSheetModalProps) {
  const titleId = useId();
  const [previewExpanded, setPreviewExpanded] = useState(false);
  const [activeTab, setActiveTab] = useState<SheetTab>("identity");
  const [localError, setLocalError] = useState<string | null>(null);
  const [statusNote, setStatusNote] = useState<string | null>(null);

  // Core identity & prompt
  const [displayName, setDisplayName] = useState("");
  const [role, setRole] = useState("");
  const [modelId, setModelId] = useState(defaultModelId);
  const [instructions, setInstructions] = useState("");
  const [contextWindowTokens, setContextWindowTokens] = useState(DEFAULT_CONTEXT_WINDOW_TOKENS);
  const [avatarCharacter, setAvatarCharacter] = useState<BotCharacterId>("assistant");
  const [addToRoom, setAddToRoom] = useState(true);

  // RPG attributes
  const [attributes, setAttributes] = useState<BotAttributes>({
    rigor: 75,
    depth: 70,
    skepticism: 60,
    tool_initiative: 70,
  });

  // Internet & egress policy
  const [internetEnabled, setInternetEnabled] = useState(false);
  const [applyingInternet, setApplyingInternet] = useState(false);
  const [savedInternet, setSavedInternet] = useState(initialBot?.loadout);
  const [egressMode, setEgressMode] = useState<EgressMode>("denylist");
  const [egressDomains, setEgressDomains] = useState<string[]>([]);
  const [domainDraft, setDomainDraft] = useState("");

  // Loadout equipment
  const [toolIds, setToolIds] = useState<string[]>(["document_retrieve", "deterministic_calculate"]);
  const [skillIds, setSkillIds] = useState<string[]>([]);
  const [pluginIds, setPluginIds] = useState<string[]>([]);
  const [mcpIds, setMcpIds] = useState<string[]>([]);

  // Heartbeat loop
  const [heartbeatEnabled, setHeartbeatEnabled] = useState(false);
  const [heartbeatInterval, setHeartbeatInterval] = useState(900);
  const [heartbeatPrompt, setHeartbeatPrompt] = useState(
    "Review recent room messages for unanswered questions, unresolved follow-ups, or useful synthesis. Only speak up if you can add concrete value; otherwise stay quiet and do not invent work.",
  );
  const [heartbeatSuppressNoop, setHeartbeatSuppressNoop] = useState(true);
  const [heartbeatStatus, setHeartbeatStatus] = useState<string>("active");
  const [pulsing, setPulsing] = useState(false);
  const [lastPulseResult, setLastPulseResult] = useState<HeartbeatPulseResponse | null>(null);

  // MCP live discovery state
  const [discoveringMcpId, setDiscoveringMcpId] = useState<string | null>(null);
  const [discoveredByMcpId, setDiscoveredByMcpId] = useState<Record<string, McpDiscoverResponse>>({});

  // Catalog Manager sub-forms
  const [catalogKind, setCatalogKind] = useState<"skills" | "plugins" | "mcps">("skills");
  const [newSkillName, setNewSkillName] = useState("");
  const [newSkillCategory, setNewSkillCategory] = useState("research");
  const [newSkillSummary, setNewSkillSummary] = useState("");
  const [newSkillPrompt, setNewSkillPrompt] = useState("");

  const [newPluginName, setNewPluginName] = useState("");
  const [newPluginSummary, setNewPluginSummary] = useState("");
  const [newPluginTools, setNewPluginTools] = useState<string[]>(["web_search", "web_fetch"]);
  const [newPluginSkills, setNewPluginSkills] = useState<string[]>([]);
  const [newPluginDomains, setNewPluginDomains] = useState("");

  const [newMcpName, setNewMcpName] = useState("");
  const [newMcpSummary, setNewMcpSummary] = useState("");
  const [newMcpTransport, setNewMcpTransport] = useState<McpTransport>("http");
  const [newMcpEndpoint, setNewMcpEndpoint] = useState("http://127.0.0.1:8787/mcp");
  const [newMcpArgs, setNewMcpArgs] = useState("");
  const [newMcpAllowedTools, setNewMcpAllowedTools] = useState("");
  const [newMcpReadOnly, setNewMcpReadOnly] = useState(true);
  const [newMcpAllowLoopback, setNewMcpAllowLoopback] = useState(false);
  const [catalogBusy, setCatalogBusy] = useState(false);

  // Hydrate modal whenever opened or initialBot changes
  useEffect(() => {
    if (!open) {
      return;
    }
    setLocalError(null);
    setStatusNote(null);
    setLastPulseResult(null);
    setSavedInternet(initialBot?.loadout);
    setPreviewExpanded(false);
    setActiveTab("identity");

    if (mode === "edit" && initialBot) {
      setDisplayName(initialBot.display_name);
      setRole(initialBot.role);
      setModelId(initialBot.model_id || defaultModelId);
      setInstructions(initialBot.instructions);
      setContextWindowTokens(
        initialBot.loadout.context_window_tokens ?? DEFAULT_CONTEXT_WINDOW_TOKENS,
      );
      setAvatarCharacter(initialBot.loadout.avatar_character || "assistant");
      setAttributes(initialBot.loadout.attributes);
      setInternetEnabled(initialBot.loadout.internet_enabled);
      setEgressMode(initialBot.loadout.egress_mode);
      setEgressDomains([...initialBot.loadout.egress_domains]);
      setToolIds([...initialBot.loadout.tool_ids]);
      setSkillIds([...initialBot.loadout.skill_ids]);
      setPluginIds([...initialBot.loadout.plugin_ids]);
      setMcpIds([...initialBot.loadout.mcp_ids]);
      setHeartbeatEnabled(initialBot.loadout.heartbeat.enabled);
      setHeartbeatInterval(initialBot.loadout.heartbeat.interval_seconds || 900);
      setHeartbeatPrompt(initialBot.loadout.heartbeat.prompt);
      setHeartbeatSuppressNoop(initialBot.loadout.heartbeat.suppress_noop);
      setHeartbeatStatus(initialBot.loadout.heartbeat.status || "active");
    } else if (mode === "create") {
      setDisplayName("");
      setRole("");
      setModelId(defaultModelId);
      setInstructions(
        "Answer clearly, concisely, and directly using visible room context and any equipped tools. Distinguish verified facts from interpretation and cite sources.",
      );
      setContextWindowTokens(DEFAULT_CONTEXT_WINDOW_TOKENS);
      setAvatarCharacter("mara");
      setAddToRoom(true);
      setAttributes({ rigor: 75, depth: 70, skepticism: 60, tool_initiative: 75 });
      setInternetEnabled(false);
      setEgressMode("denylist");
      setEgressDomains([]);
      setToolIds(["document_retrieve", "deterministic_calculate"]);
      setSkillIds([]);
      setPluginIds([]);
      setMcpIds([]);
      setHeartbeatEnabled(false);
      setHeartbeatInterval(900);
      setHeartbeatPrompt(
        "Review recent room messages for unanswered questions, unresolved follow-ups, or useful synthesis. Only speak up if you can add concrete value; otherwise stay quiet and do not invent work.",
      );
      setHeartbeatSuppressNoop(true);
      setHeartbeatStatus("active");
    }
  }, [open, mode, initialBot, defaultModelId]);

  if (!open) {
    return null;
  }

  const applyArchetype = (preset: ArchetypePreset) => {
    setAvatarCharacter(preset.avatar);
    if (!displayName.trim() && mode === "create") {
      setDisplayName(preset.label);
    }
    setRole(preset.role);
    setInstructions(preset.instructions);
    setAttributes(preset.attributes);
    setInternetEnabled(preset.internet_enabled);
    setEgressMode(preset.egress_mode);
    setEgressDomains([...preset.egress_domains]);
    setToolIds([...preset.tool_ids]);
    setSkillIds([...preset.skill_ids]);
    setPluginIds([...preset.plugin_ids]);
    setHeartbeatEnabled(preset.heartbeat_enabled);
    setHeartbeatInterval(preset.heartbeat_interval);
    setStatusNote(`${preset.label} applied to this draft.`);
  };

  const handleAddDomain = (raw?: string) => {
    const candidate = (raw ?? domainDraft)
      .trim()
      .toLowerCase()
      .replace(/^https?:\/\//, "")
      .replace(/\/.*$/, "")
      .replace(/^\*\./, "");
    if (!candidate || !candidate.includes(".")) {
      return;
    }
    if (!egressDomains.includes(candidate)) {
      setEgressDomains((prev) => [...prev, candidate]);
    }
    if (raw === undefined) {
      setDomainDraft("");
    }
  };

  const handleSubmit = async () => {
    if (submitting || catalogBusy) return;
    const cleanName = displayName.trim();
    const cleanRole = role.trim();
    const cleanPrompt = instructions.trim();
    const cleanModel = (modelId.trim() || defaultModelId).trim();

    if (!cleanName) {
      setLocalError("Enter a name for this bot.");
      setActiveTab("identity");
      return;
    }
    if (!cleanRole) {
      setLocalError("Enter a role or specialty for this bot.");
      setActiveTab("identity");
      return;
    }
    if (!cleanPrompt) {
      setLocalError("Enter instructions for this bot.");
      setActiveTab("identity");
      return;
    }
    setLocalError(null);

    const loadoutPayload = buildLoadoutPayload(
      cleanName,
      cleanRole,
      cleanPrompt,
      cleanModel,
      avatarCharacter,
      attributes,
      contextWindowTokens,
      internetEnabled,
      egressMode,
      egressDomains,
      toolIds,
      skillIds,
      pluginIds,
      mcpIds,
      heartbeatEnabled,
      heartbeatInterval,
      heartbeatPrompt,
      heartbeatSuppressNoop,
      heartbeatStatus,
    );

    try {
      if (mode === "create") {
        await onCreateBot(
          buildCreateCharacterPayload(
            cleanName,
            cleanRole,
            cleanPrompt,
            cleanModel,
            addToRoom,
            avatarCharacter,
            loadoutPayload,
          ),
        );
      } else if (initialBot) {
        await onSaveBot(initialBot.bot_id, loadoutPayload);
      }
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Could not save bot configuration.");
    }
  };

  const handlePulseNow = async () => {
    if (!initialBot || !onPulseHeartbeat) return;
    setPulsing(true);
    setLocalError(null);
    try {
      const res = await onPulseHeartbeat(initialBot.bot_id, activeRoomId);
      setLastPulseResult(res);
      setStatusNote(
        res.posted
          ? `Posted to the room · ${res.outcome}`
          : `Checked without posting · ${res.outcome}`,
      );
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Could not run the check.");
    } finally {
      setPulsing(false);
    }
  };

  const handleDiscoverMcp = async (mcpId: string) => {
    if (!onDiscoverMcp) return;
    setDiscoveringMcpId(mcpId);
    try {
      const res = await onDiscoverMcp(mcpId);
      setDiscoveredByMcpId((prev) => ({ ...prev, [mcpId]: res }));
    } catch (err) {
      setDiscoveredByMcpId((prev) => ({
        ...prev,
        [mcpId]: buildFailedMcpDiscovery(mcpId, err),
      }));
    } finally {
      setDiscoveringMcpId(null);
    }
  };

  const handleAddSkill = async () => {
    if (!onCreateSkill || !newSkillName.trim() || !newSkillPrompt.trim()) {
      setLocalError("Skill name and prompt instructions are required.");
      return;
    }
    setCatalogBusy(true);
    setLocalError(null);
    try {
      const saved = await onCreateSkill({
        name: newSkillName.trim(),
        category: newSkillCategory.trim() || "custom",
        summary: newSkillSummary.trim() || newSkillPrompt.trim().slice(0, 120),
        prompt_markdown: newSkillPrompt.trim(),
        tags: [],
        enabled: true,
      });
      setSkillIds((prev) => (prev.includes(saved.id) ? prev : [...prev, saved.id]));
      setNewSkillName("");
      setNewSkillSummary("");
      setNewSkillPrompt("");
      setStatusNote(`Added ${saved.name} to the catalog and selected it in this draft.`);
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Could not create skill.");
    } finally {
      setCatalogBusy(false);
    }
  };

  const handleAddPlugin = async () => {
    if (!onCreatePlugin || !newPluginName.trim()) {
      setLocalError("Plugin name is required.");
      return;
    }
    setCatalogBusy(true);
    setLocalError(null);
    try {
      const domains = newPluginDomains
        .split(/[,\s]+/)
        .map((d) => d.trim())
        .filter(Boolean);
      const saved = await onCreatePlugin({
        name: newPluginName.trim(),
        category: "custom",
        summary: newPluginSummary.trim() || "Custom capability bundle",
        tool_ids: newPluginTools,
        skill_ids: newPluginSkills,
        mcp_ids: [],
        default_domains: domains,
        enabled: true,
      });
      setPluginIds((prev) => (prev.includes(saved.id) ? prev : [...prev, saved.id]));
      setNewPluginName("");
      setNewPluginSummary("");
      setNewPluginDomains("");
      setStatusNote(`Added ${saved.name} to the catalog and selected it in this draft.`);
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Could not create plugin.");
    } finally {
      setCatalogBusy(false);
    }
  };

  const handleAddMcp = async () => {
    if (!onCreateMcp || !newMcpName.trim() || !newMcpEndpoint.trim()) {
      setLocalError("MCP server name and endpoint or command are required.");
      return;
    }
    setCatalogBusy(true);
    setLocalError(null);
    try {
      const args = newMcpArgs
        .split(/\s+/)
        .map((s) => s.trim())
        .filter(Boolean);
      const allowed = newMcpAllowedTools
        .split(/[,\s]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      const saved = await onCreateMcp({
        name: newMcpName.trim(),
        category: "mcp",
        summary: newMcpSummary.trim() || `${newMcpTransport.toUpperCase()} MCP server`,
        transport: newMcpTransport,
        endpoint_or_command: newMcpEndpoint.trim(),
        args,
        allowed_tools: allowed,
        read_only: newMcpReadOnly,
        allow_loopback: newMcpAllowLoopback,
        timeout_ms: 10000,
        enabled: true,
      });
      setMcpIds((prev) => (prev.includes(saved.id) ? prev : [...prev, saved.id]));
      setNewMcpName("");
      setNewMcpSummary("");
      setNewMcpArgs("");
      setNewMcpAllowedTools("");
      setStatusNote(`Registered ${saved.name} and selected it in this draft.`);
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : "Could not register MCP server.");
    } finally {
      setCatalogBusy(false);
    }
  };

  const handleAttributeChange = (key: keyof BotAttributes, value: number) => {
    setAttributes((prev) => ({
      ...prev,
      [key]: value,
    }));
  };

  const handleRemoveDomain = (dom: string) => {
    setEgressDomains((prev) => prev.filter((d) => d !== dom));
  };

  const summarizeTools = () => computeEffectiveSummary(
    toolIds, skillIds, pluginIds, mcpIds, catalog.plugins, attributes,
  );
  // Don't publish unsaved site limits, tool changes or presets when a single
  // switch is clicked. These stay together until the owner saves the form.
  const canApplySwitch = () => Boolean(mode === "edit" && onApplyInternet && savedInternet &&
    egressMode === savedInternet.egress_mode && !domainDraft.trim() &&
    JSON.stringify([egressDomains, toolIds, pluginIds]) === JSON.stringify([
      savedInternet.egress_domains, savedInternet.tool_ids, savedInternet.plugin_ids,
    ]));
  const changeInternet = async (enabled: boolean) => {
    if (applyingInternet || submitting) return;
    const effectiveSummary = summarizeTools();
    const hasWebTool = catalog.tools.some(tool =>
      tool.requires_internet && effectiveSummary.tools.has(tool.id));
    const defaults = enabled && !hasWebTool
      ? catalog.tools.filter(tool => ["web_search", "web_fetch"].includes(tool.id)).map(tool => tool.id)
      : [];
    const nextTools = [...toolIds, ...defaults];
    if (!canApplySwitch() || !initialBot || !onApplyInternet) {
      setInternetEnabled(enabled);
      setToolIds(nextTools);
      return;
    }
    setApplyingInternet(true);
    setLocalError(null);
    setStatusNote(null);
    try {
      const { loadout } = await onApplyInternet(initialBot.bot_id, {
        internet_enabled: enabled,
        ...(defaults.length ? { tool_ids: nextTools } : {}),
      });
      setSavedInternet(loadout);
      setInternetEnabled(loadout.internet_enabled);
      setToolIds([...loadout.tool_ids]);
      setStatusNote(enabled
        ? "Internet access saved. New messages use the saved tools and site rules."
        : "Internet access is off for new requests in every room.");
    } catch {
      setLocalError("Couldn’t confirm internet access. Reopen settings to check the saved state.");
    } finally {
      setApplyingInternet(false);
    }
  };

  const handleToggleTool = (toolId: string, requiresInternet: boolean) => {
    const equipped = toolIds.includes(toolId);
    setToolIds((prev) => toggleItem(prev, toolId));
    if (!equipped && requiresInternet && !internetEnabled) {
      setInternetEnabled(true);
    }
  };

  const handleToggleSkill = (id: string) => {
    setSkillIds((prev) => toggleItem(prev, id));
  };

  const handleTogglePlugin = (id: string) => {
    setPluginIds((prev) => toggleItem(prev, id));
  };

  const handleApplyPluginDomains = (plugin: CatalogPluginRecord) => {
    setInternetEnabled(true);
    setEgressDomains((prev) => [...new Set([...prev, ...plugin.default_domains])]);
    setStatusNote(`Added sites from ${plugin.name} to this draft. Review the current rule under Internet.`);
  };

  const handleToggleMcp = (id: string) => {
    setMcpIds((prev) => toggleItem(prev, id));
  };

  const handleHeartbeatEnabledChange = (checked: boolean) => {
    setHeartbeatEnabled(checked);
    if (checked && heartbeatStatus === "off") {
      setHeartbeatStatus("active");
    }
  };

  const handleSubmitClick = () => {
    void handleSubmit();
  };

  const handlePulseClick = () => {
    void handlePulseNow();
  };

  const handleDiscoverClick = (id: string) => {
    void handleDiscoverMcp(id);
  };

  const handleAddSkillClick = () => {
    void handleAddSkill();
  };

  const deleteCatalogItem = async (kind: typeof catalogKind, id: string) => {
    const remove = { skills: onDeleteSkill, plugins: onDeletePlugin, mcps: onDeleteMcp }[kind];
    if (!remove || submitting || catalogBusy) return;
    setCatalogBusy(true);
    setLocalError(null);
    setStatusNote(null);
    try {
      await remove(id);
      const withoutDeletedItem = (ids: string[]) => ids.filter(selected => selected !== id);
      if (kind === "skills") {
        setSkillIds(withoutDeletedItem);
        setNewPluginSkills(withoutDeletedItem);
      } else if (kind === "plugins") {
        setPluginIds(withoutDeletedItem);
      } else {
        setMcpIds(withoutDeletedItem);
      }
      setStatusNote("Removed from the catalog.");
    } catch (error) {
      setLocalError(error instanceof Error ? error.message : "Could not remove this catalog item. Try again.");
    } finally {
      setCatalogBusy(false);
    }
  };

  const handleToggleNewPluginTool = (id: string) => {
    setNewPluginTools((prev) => toggleItem(prev, id));
  };

  const handleToggleNewPluginSkill = (id: string) => {
    setNewPluginSkills((prev) => toggleItem(prev, id));
  };

  const handleAddPluginClick = () => {
    void handleAddPlugin();
  };

  const handleAddMcpClick = () => {
    void handleAddMcp();
  };

  return (
    <BotCharacterSheetModalView
      open={open}
      titleId={titleId}
      mode={mode}
      roomTitle={roomTitle}
      defaultModelId={defaultModelId}
      initialBot={initialBot}
      catalog={catalog}
      loadingInitial={loadingInitial}
      submitting={submitting || applyingInternet}
      visibleError={localError ?? error}
      statusNote={applyingInternet ? "Saving internet access…" : statusNote}
      activeTab={activeTab}
      previewExpanded={previewExpanded}
      onTogglePreview={() => setPreviewExpanded((current) => !current)}
      displayName={displayName}
      role={role}
      modelId={modelId}
      instructions={instructions}
      contextWindowTokens={contextWindowTokens}
      avatarCharacter={avatarCharacter}
      addToRoom={addToRoom}
      attributes={attributes}
      internetEnabled={internetEnabled}
      egressMode={egressMode}
      egressDomains={egressDomains}
      domainDraft={domainDraft}
      toolIds={toolIds}
      skillIds={skillIds}
      pluginIds={pluginIds}
      mcpIds={mcpIds}
      heartbeatEnabled={heartbeatEnabled}
      heartbeatInterval={heartbeatInterval}
      heartbeatPrompt={heartbeatPrompt}
      heartbeatSuppressNoop={heartbeatSuppressNoop}
      heartbeatStatus={heartbeatStatus}
      pulsing={pulsing}
      lastPulseResult={lastPulseResult}
      discoveringMcpId={discoveringMcpId}
      discoveredByMcpId={discoveredByMcpId}
      catalogKind={catalogKind}
      newSkillName={newSkillName}
      newSkillCategory={newSkillCategory}
      newSkillSummary={newSkillSummary}
      newSkillPrompt={newSkillPrompt}
      newPluginName={newPluginName}
      newPluginSummary={newPluginSummary}
      newPluginTools={newPluginTools}
      newPluginSkills={newPluginSkills}
      newPluginDomains={newPluginDomains}
      newMcpName={newMcpName}
      newMcpSummary={newMcpSummary}
      newMcpTransport={newMcpTransport}
      newMcpEndpoint={newMcpEndpoint}
      newMcpArgs={newMcpArgs}
      newMcpAllowedTools={newMcpAllowedTools}
      newMcpReadOnly={newMcpReadOnly}
      newMcpAllowLoopback={newMcpAllowLoopback}
      catalogBusy={catalogBusy}
      effectiveSummary={summarizeTools()}
      applySwitchImmediately={canApplySwitch()}
      hasPulseHandler={Boolean(onPulseHeartbeat)}
      hasDiscoverHandler={Boolean(onDiscoverMcp)}
      hasDeleteSkill={Boolean(onDeleteSkill)}
      hasDeletePlugin={Boolean(onDeletePlugin)}
      hasDeleteMcp={Boolean(onDeleteMcp)}
      onClose={onClose}
      onSubmit={handleSubmitClick}
      onSelectTab={setActiveTab}
      onDisplayNameChange={setDisplayName}
      onRoleChange={setRole}
      onModelIdChange={setModelId}
      onInstructionsChange={setInstructions}
      onContextWindowTokensChange={setContextWindowTokens}
      onAvatarCharacterChange={setAvatarCharacter}
      onAddToRoomChange={setAddToRoom}
      onAttributeChange={handleAttributeChange}
      onInternetEnabledChange={changeInternet}
      onEgressModeChange={setEgressMode}
      onDomainDraftChange={setDomainDraft}
      onAddDomain={handleAddDomain}
      onRemoveDomain={handleRemoveDomain}
      onToggleTool={handleToggleTool}
      onToggleSkill={handleToggleSkill}
      onTogglePlugin={handleTogglePlugin}
      onApplyPluginDomains={handleApplyPluginDomains}
      onToggleMcp={handleToggleMcp}
      onHeartbeatEnabledChange={handleHeartbeatEnabledChange}
      onHeartbeatIntervalChange={setHeartbeatInterval}
      onHeartbeatPromptChange={setHeartbeatPrompt}
      onHeartbeatSuppressNoopChange={setHeartbeatSuppressNoop}
      onHeartbeatStatusChange={setHeartbeatStatus}
      onPulseNow={handlePulseClick}
      onDiscoverMcp={handleDiscoverClick}
      onApplyArchetype={applyArchetype}
      onSelectCatalogKind={setCatalogKind}
      onNewSkillNameChange={setNewSkillName}
      onNewSkillCategoryChange={setNewSkillCategory}
      onNewSkillSummaryChange={setNewSkillSummary}
      onNewSkillPromptChange={setNewSkillPrompt}
      onAddSkill={handleAddSkillClick}
      onDeleteSkillClick={(id) => void deleteCatalogItem("skills", id)}
      onNewPluginNameChange={setNewPluginName}
      onNewPluginSummaryChange={setNewPluginSummary}
      onToggleNewPluginTool={handleToggleNewPluginTool}
      onToggleNewPluginSkill={handleToggleNewPluginSkill}
      onNewPluginDomainsChange={setNewPluginDomains}
      onAddPlugin={handleAddPluginClick}
      onDeletePluginClick={(id) => void deleteCatalogItem("plugins", id)}
      onNewMcpNameChange={setNewMcpName}
      onNewMcpSummaryChange={setNewMcpSummary}
      onNewMcpTransportChange={setNewMcpTransport}
      onNewMcpEndpointChange={setNewMcpEndpoint}
      onNewMcpArgsChange={setNewMcpArgs}
      onNewMcpAllowedToolsChange={setNewMcpAllowedTools}
      onNewMcpReadOnlyChange={setNewMcpReadOnly}
      onNewMcpAllowLoopbackChange={setNewMcpAllowLoopback}
      onAddMcp={handleAddMcpClick}
      onDeleteMcpClick={(id) => void deleteCatalogItem("mcps", id)}
    />
  );
}
