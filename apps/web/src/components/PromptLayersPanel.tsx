import type {
  BotAttributes,
  CatalogSkillRecord,
  EgressMode,
  PromptBudgetSummary,
  PromptLayerCategory,
  PromptLayerRecord,
} from "../api/botExtensionsTypes";

const DEFAULT_CONTEXT_WINDOW_TOKENS = 131_072;
const MIN_CONTEXT_WINDOW_TOKENS = 4_096;
const MAX_CONTEXT_WINDOW_TOKENS = 1_048_576;

const CONTEXT_PRESETS: readonly { readonly label: string; readonly tokens: number }[] = [
  { label: "32k", tokens: 32_768 },
  { label: "64k", tokens: 65_536 },
  { label: "131k", tokens: 131_072 },
  { label: "262k", tokens: 262_144 },
];

const LAYER_COLORS: Record<PromptLayerCategory, string> = {
  mandated: "#2E435A",
  platform: "#146A51",
  specialty: "#A6631B",
  user: "#734B8C",
};

const SKILL_ACCENT = "#3665A4";

function layerColor(layer: PromptLayerRecord): string {
  if (layer.id.startsWith("skill:")) {
    return SKILL_ACCENT;
  }
  return LAYER_COLORS[layer.category];
}

function estimateTokensConservative(text: string): number {
  if (!text) return 0;
  const bytes = new TextEncoder().encode(text);
  let quarterTokens = 0;
  for (const byte of bytes) {
    if (
      (byte >= 0x30 && byte <= 0x39) ||
      (byte >= 0x41 && byte <= 0x5a) ||
      (byte >= 0x61 && byte <= 0x7a) ||
      byte === 0x20 ||
      byte === 0x0a ||
      byte === 0x0d ||
      byte === 0x09
    ) {
      quarterTokens += 1;
    } else if (byte >= 0x80) {
      quarterTokens += 2;
    } else {
      quarterTokens += 3;
    }
  }
  return Math.ceil(quarterTokens / 4);
}

function utf8ByteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

function buildCalibrationPreview(
  attributes: BotAttributes,
  internetEnabled: boolean,
  egressMode: EgressMode,
  egressDomains: readonly string[],
): string | null {
  const directives: string[] = [];
  if (attributes.rigor >= 80) {
    directives.push(
      "High Rigor: Distinguish verified observations from interpretation; never guess prices, dates, or quotes.",
    );
  } else if (attributes.rigor <= 35) {
    directives.push(
      "Flexible Rigor: Prioritize fast brainstorming and conversational clarity while flagging estimates.",
    );
  }
  if (attributes.depth >= 80) {
    directives.push(
      "High Depth: Provide structured multi-factor analysis, second-order effects, and concrete catalysts.",
    );
  } else if (attributes.depth <= 35) {
    directives.push(
      "Concise Mode: Keep responses crisp, direct, and limited to the core takeaway.",
    );
  }
  if (attributes.skepticism >= 80) {
    directives.push(
      "High Skepticism: Actively stress-test assumptions, highlight tail risks, and surface counter-arguments.",
    );
  } else if (attributes.skepticism <= 35) {
    directives.push(
      "Constructive Posture: Focus on helpful synthesis and actionable paths forward.",
    );
  }
  if (internetEnabled) {
    directives.push(
      egressMode === "allowlist"
        ? `Internet Access enabled (allowlist: ${egressDomains.length ? egressDomains.join(", ") : "none configured"}).`
        : "Internet Access enabled (public web with SSRF guard).",
    );
  }
  if (!directives.length) return null;
  return `Calibration — Rigor ${attributes.rigor}/100, Depth ${attributes.depth}/100, Skepticism ${attributes.skepticism}/100, Tool Initiative ${attributes.tool_initiative}/100\n${directives.map((d) => `- ${d}`).join("\n")}`;
}

export interface PromptLayersPanelProps {
  readonly serverBudget?: PromptBudgetSummary | null;
  readonly contextWindowTokens: number;
  readonly onContextWindowTokensChange: (tokens: number) => void;
  readonly displayName: string;
  readonly role: string;
  readonly instructions: string;
  readonly attributes: BotAttributes;
  readonly internetEnabled: boolean;
  readonly egressMode: EgressMode;
  readonly egressDomains: readonly string[];
  readonly activeSkills: readonly CatalogSkillRecord[];
  readonly disabled?: boolean;
}

function deriveLiveBudgetPreview(props: PromptLayersPanelProps): {
  readonly budget: PromptBudgetSummary;
  readonly isDraftPreview: boolean;
} {
  const requested = Math.max(
    MIN_CONTEXT_WINDOW_TOKENS,
    Math.min(MAX_CONTEXT_WINDOW_TOKENS, Math.round(props.contextWindowTokens || DEFAULT_CONTEXT_WINDOW_TOKENS)),
  );
  const ceiling = props.serverBudget?.max_context_tokens ?? MAX_CONTEXT_WINDOW_TOKENS;

  const mandatedServer = props.serverBudget?.layers.find((l) => l.category === "mandated");
  const platformServer = props.serverBudget?.layers.find((l) => l.category === "platform");

  const mandatedContent =
    mandatedServer?.content ??
    "Server-enforced room grounding, untrusted-data fencing, strict JSON output contract, and disabled native tool calls. User instructions cannot override mandated policy or required output format.";
  const platformContent =
    platformServer?.content ??
    "TerminalQ rich Markdown formatting, semantic trend icons (:up:/:down:/:flat:), restrained emoji guidance, callout blocks, and anti-slop response hygiene.";

  const layers: PromptLayerRecord[] = [
    mandatedServer ?? {
      id: "mandated",
      category: "mandated",
      label: "Mandated policy & output contract",
      locked: true,
      padded: true,
      content: mandatedContent,
      bytes: utf8ByteLength(mandatedContent),
      estimated_tokens: estimateTokensConservative(mandatedContent),
    },
    platformServer ?? {
      id: "platform",
      category: "platform",
      label: "Platform formatting & anti-slop hygiene",
      locked: true,
      padded: true,
      content: platformContent,
      bytes: utf8ByteLength(platformContent),
      estimated_tokens: estimateTokensConservative(platformContent),
    },
  ];

  const cleanName = props.displayName.trim();
  const cleanRole = props.role.trim();
  if (cleanName || cleanRole) {
    const content =
      cleanName && cleanRole
        ? `You are ${cleanName}, ${cleanRole}.`
        : cleanName
          ? `You are ${cleanName}.`
          : `Role specialty: ${cleanRole}.`;
    layers.push({
      id: "role",
      category: "specialty",
      label: "Bot role & specialty",
      locked: false,
      padded: true,
      content,
      bytes: utf8ByteLength(content),
      estimated_tokens: estimateTokensConservative(content),
    });
  }

  const calText = buildCalibrationPreview(
    props.attributes,
    props.internetEnabled,
    props.egressMode,
    props.egressDomains,
  );
  if (calText) {
    layers.push({
      id: "calibration",
      category: "specialty",
      label: "Behavior calibration & access posture",
      locked: false,
      padded: true,
      content: calText,
      bytes: utf8ByteLength(calText),
      estimated_tokens: estimateTokensConservative(calText),
    });
  }

  for (const skill of props.activeSkills) {
    const body = skill.prompt_markdown.trim();
    if (!body) continue;
    layers.push({
      id: `skill:${skill.id}`,
      category: "specialty",
      label: `Skill · ${skill.name}`,
      locked: false,
      padded: true,
      content: body,
      bytes: utf8ByteLength(body),
      estimated_tokens: estimateTokensConservative(body),
    });
  }

  const cleanUser = props.instructions.trim();
  const userTokens = cleanUser ? estimateTokensConservative(cleanUser) : 0;
  if (cleanUser) {
    layers.push({
      id: "user_instructions",
      category: "user",
      label: "Your instructions",
      locked: false,
      padded: false,
      content: cleanUser,
      bytes: utf8ByteLength(cleanUser),
      estimated_tokens: userTokens,
    });
  }

  const serverMatchesDraft =
    Boolean(props.serverBudget) &&
    props.serverBudget!.requested_context_tokens === requested &&
    props.serverBudget!.layers.length === layers.length &&
    props.serverBudget!.layers.every(
      (layer, idx) =>
        layer.id === layers[idx]?.id && layer.content === layers[idx]?.content,
    );

  if (serverMatchesDraft && props.serverBudget) {
    return { budget: props.serverBudget, isDraftPreview: false };
  }

  const requiredLayerTokens = layers
    .filter((l) => l.padded)
    .reduce((sum, l) => sum + l.estimated_tokens, 0) + 42;
  const totalPromptTokens = requiredLayerTokens + userTokens;
  const rawPadded = requested + requiredLayerTokens;
  const clamped = rawPadded > ceiling;
  const effectiveContextTokens = Math.min(rawPadded, ceiling);
  const paddingTokensAdded = Math.max(0, effectiveContextTokens - requested);
  const availableWorkingTokens = Math.max(0, effectiveContextTokens - totalPromptTokens);

  return {
    budget: {
      requested_context_tokens: requested,
      required_layer_tokens: requiredLayerTokens,
      user_layer_tokens: userTokens,
      total_prompt_tokens: totalPromptTokens,
      padding_tokens_added: paddingTokensAdded,
      effective_context_tokens: effectiveContextTokens,
      available_working_tokens: availableWorkingTokens,
      max_context_tokens: ceiling,
      clamped,
      layers,
    },
    isDraftPreview: true,
  };
}

function layerBadgeText(layer: PromptLayerRecord): string {
  if (layer.locked) return "Locked · padded";
  if (layer.padded) return "Specialty · padded";
  return "Lower priority";
}

function formatPct(tokens: number, denom: number): string {
  if (denom <= 0 || tokens <= 0) return "0%";
  const pct = (100 * tokens) / denom;
  return pct < 0.1 ? "<0.1%" : `${pct.toFixed(1)}%`;
}

export function PromptLayersPanel(props: PromptLayersPanelProps) {
  const { budget, isDraftPreview } = deriveLiveBudgetPreview(props);
  const layerTokenSum = Math.max(
    1,
    budget.layers.reduce((sum, layer) => sum + Math.max(1, layer.estimated_tokens), 0),
  );
  const meterHeading = `Effective context ${budget.effective_context_tokens.toLocaleString()} tokens (${budget.requested_context_tokens.toLocaleString()} requested + ${budget.padding_tokens_added.toLocaleString()} required-layer padding)`;

  return (
    <section className="tq-prompt-layers-card" data-testid="prompt-layers-panel" aria-label="Prompt layers and context window">
      <div className="tq-prompt-layers-head">
        <div>
          <span className="tq-rpg-eyebrow">Prompt layers &amp; context padding</span>
          <p className="tq-rpg-muted" style={{ margin: "2px 0 0" }}>
            Required mandated, platform, role, and skill prompts are separated and automatically padded above your configured window.
          </p>
        </div>
        <span className="tq-prompt-effective-pill" data-testid="prompt-effective-context">
          {budget.effective_context_tokens.toLocaleString()} tok effective
        </span>
      </div>

      <div className="tq-prompt-context-row">
        <label className="tq-form-field tq-prompt-context-input-field">
          <span>Context window (tokens)</span>
          <input
            type="number"
            min={MIN_CONTEXT_WINDOW_TOKENS}
            max={MAX_CONTEXT_WINDOW_TOKENS}
            step={1024}
            data-testid="sheet-context-window"
            value={props.contextWindowTokens}
            disabled={props.disabled}
            onChange={(event) => {
              const parsed = Number(event.target.value);
              if (Number.isFinite(parsed)) {
                props.onContextWindowTokensChange(parsed);
              }
            }}
          />
        </label>
        <div className="tq-prompt-presets" role="group" aria-label="Context window presets">
          {CONTEXT_PRESETS.map((preset) => (
            <button
              key={preset.label}
              type="button"
              disabled={props.disabled}
              data-testid={`context-preset-${preset.label}`}
              className={`tq-rpg-quick-chip${props.contextWindowTokens === preset.tokens ? " is-selected" : ""}`}
              onClick={() => props.onContextWindowTokensChange(preset.tokens)}
            >
              {preset.label}
            </button>
          ))}
        </div>
      </div>

      <div className="tq-prompt-budget-math" data-testid="prompt-padding-summary">
        <span>
          <strong>{budget.requested_context_tokens.toLocaleString()}</strong> configured
        </span>
        <span aria-hidden="true">+</span>
        <span className="is-padded">
          <strong>{budget.padding_tokens_added.toLocaleString()}</strong> required-layer padding
        </span>
        <span aria-hidden="true">=</span>
        <span>
          <strong>{budget.effective_context_tokens.toLocaleString()}</strong> effective ({formatPct(budget.total_prompt_tokens, budget.effective_context_tokens)} prompt)
        </span>
        {budget.clamped ? (
          <span className="tq-prompt-clamped-note">
            Clamped at {budget.max_context_tokens.toLocaleString()} ceiling
          </span>
        ) : null}
      </div>

      <div className="tq-prompt-meter-stack" role="img" aria-label={meterHeading}>
        {budget.layers.map((layer) => (
          <span
            key={layer.id}
            title={`${layer.label} · ${layer.estimated_tokens.toLocaleString()} tok (${layer.bytes.toLocaleString()} B)`}
            style={{
              width: `${(100 * Math.max(1, layer.estimated_tokens)) / layerTokenSum}%`,
              backgroundColor: layerColor(layer),
            }}
          />
        ))}
      </div>

      <div className="tq-prompt-layer-list">
        {budget.layers.map((layer) => (
          <div key={layer.id} className="tq-prompt-layer-row" data-testid={`prompt-layer-row-${layer.id}`}>
            <span className="tq-prompt-layer-name">
              <i className="tq-prompt-swatch" style={{ backgroundColor: layerColor(layer) }} aria-hidden="true" />
              <span>{layer.label}</span>
              <span className={`tq-prompt-layer-tag is-${layer.category}`}>{layerBadgeText(layer)}</span>
            </span>
            <span className="tq-prompt-layer-metrics">
              {layer.estimated_tokens.toLocaleString()} tok · {layer.bytes.toLocaleString()} B
            </span>
          </div>
        ))}
      </div>

      <details className="tq-prompt-inspect-details" data-testid="prompt-layers-inspector">
        <summary>Inspect separated prompt layers ({budget.layers.length})</summary>
        <div className="tq-prompt-inspect-body">
          {budget.layers.map((layer) => (
            <div key={layer.id} className="tq-prompt-inspect-block" data-testid={`prompt-layer-preview-${layer.id}`}>
              <div className="tq-prompt-inspect-block-head">
                <strong>{layer.label}</strong>
                <span className={`tq-prompt-layer-tag is-${layer.category}`}>{layerBadgeText(layer)}</span>
              </div>
              <pre className="tq-prompt-inspect-pre">{layer.content}</pre>
            </div>
          ))}
        </div>
      </details>

      {isDraftPreview ? (
        <p className="tq-rpg-muted" style={{ margin: 0 }}>
          Live draft preview · exact server token counts lock in when you save.
        </p>
      ) : null}
    </section>
  );
}
