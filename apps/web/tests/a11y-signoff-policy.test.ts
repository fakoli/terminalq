import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import playwrightConfig, {
  MAX_PERCEPTUAL_DIFF_PIXEL_RATIO,
  REFLOW_WIDTH_CSS_PX,
  RESPONSIVE_VISUAL_WIDTHS,
} from "../playwright.config";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const SIGNOFF_DOC_PATH = resolve(REPO_ROOT, "docs/qualification-signoff.md");
const SNAPSHOT_DIR = resolve(WEB_ROOT, "e2e/responsive-visual.spec.ts-snapshots");

const REQUIRED_SCREEN_READERS = ["macOS VoiceOver", "Linux Orca"] as const;
const REQUIRED_BROWSERS = ["Chromium", "Firefox"] as const;

function getRequiredBaselines(): ReadonlyArray<string> {
  const fromWidths = RESPONSIVE_VISUAL_WIDTHS.map((width) => `night-wire-${width}-chromium.png`);
  const committedPngs = existsSync(SNAPSHOT_DIR)
    ? readdirSync(SNAPSHOT_DIR)
        .filter((name) => name.endsWith(".png"))
        .sort()
    : [];
  return Array.from(new Set([...fromWidths, ...committedPngs]));
}

const PLACEHOLDER_TOKENS = new Set([
  "",
  "-",
  "--",
  "—",
  "n/a",
  "na",
  "none",
  "null",
  "pending",
  "pending manual sign-off",
  "placeholder",
  "tbd",
  "todo",
  "unassigned",
  "unknown",
]);

interface ScreenReaderSignoffRow {
  readonly screenReader: string;
  readonly browser: string;
  readonly status: string;
  readonly reviewer: string;
  readonly date: string;
  readonly notes: string;
}

interface BaselineApprovalRow {
  readonly baseline: string;
  readonly reason: string;
  readonly status: string;
  readonly approvingReviewer: string;
  readonly date: string;
  readonly automatedCheckRef: string;
}

interface ParsedSignoffDoc {
  readonly gateStatus: string | null;
  readonly screenReaderRows: ReadonlyArray<ScreenReaderSignoffRow>;
  readonly baselineRows: ReadonlyArray<BaselineApprovalRow>;
  readonly malformedTableRows: ReadonlyArray<string>;
}

interface SignoffValidationResult {
  readonly promotable: boolean;
  readonly errors: ReadonlyArray<string>;
  readonly parsed: ParsedSignoffDoc;
}

function stripInlineCode(value: string): string {
  const trimmed = value.trim();
  if (trimmed.startsWith("`") && trimmed.endsWith("`") && trimmed.length >= 2) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
}

function isPlaceholderIdentifier(value: string): boolean {
  const normalized = stripInlineCode(value).toLowerCase();
  if (PLACEHOLDER_TOKENS.has(normalized)) {
    return true;
  }
  if (/^<[^>]+>$/.test(normalized) || /^\[[^\]]+\]$/.test(normalized)) {
    return true;
  }
  return /\b(pending|tbd|todo|unassigned|placeholder)\b/.test(normalized);
}

function isPlaceholderReason(value: string): boolean {
  const normalized = stripInlineCode(value).toLowerCase();
  if (PLACEHOLDER_TOKENS.has(normalized) || normalized.length < 5) {
    return true;
  }
  if (/^<[^>]+>$/.test(normalized) || /^\[[^\]]+\]$/.test(normalized)) {
    return true;
  }
  return /\b(tbd|todo|unassigned|placeholder)\b/.test(normalized);
}

function isValidIsoDate(value: string): boolean {
  const trimmed = stripInlineCode(value);
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(trimmed);
  if (!match) {
    return false;
  }
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const parsed = new Date(Date.UTC(year, month - 1, day));
  return (
    parsed.getUTCFullYear() === year &&
    parsed.getUTCMonth() === month - 1 &&
    parsed.getUTCDate() === day
  );
}

function extractSection(markdown: string, heading: string): string {
  const lines = markdown.split(/\r?\n/);
  const startIndex = lines.findIndex((line) => line.trim() === `## ${heading}`);
  if (startIndex === -1) {
    return "";
  }
  const collected: string[] = [];
  for (let i = startIndex + 1; i < lines.length; i += 1) {
    const line = lines[i]!;
    if (/^##\s+/.test(line.trim())) {
      break;
    }
    collected.push(line);
  }
  return collected.join("\n");
}

function parseMarkdownTable(section: string): {
  rows: ReadonlyArray<Record<string, string>>;
  malformedRows: ReadonlyArray<string>;
} {
  const tableLines = section
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.startsWith("|") && line.endsWith("|"));

  if (tableLines.length < 2) {
    return { rows: [], malformedRows: [] };
  }

  const splitRow = (line: string): string[] =>
    line
      .slice(1, -1)
      .split("|")
      .map((cell) => cell.trim());

  const headers = splitRow(tableLines[0]!);
  const separator = splitRow(tableLines[1]!);
  const isSeparator =
    separator.length === headers.length && separator.every((cell) => /^:?-{3,}:?$/.test(cell));
  if (!isSeparator) {
    return { rows: [], malformedRows: [tableLines[1]!] };
  }

  const rows: Record<string, string>[] = [];
  const malformedRows: string[] = [];
  for (let i = 2; i < tableLines.length; i += 1) {
    const cells = splitRow(tableLines[i]!);
    if (cells.length !== headers.length) {
      malformedRows.push(tableLines[i]!);
      continue;
    }
    const record: Record<string, string> = {};
    for (let col = 0; col < headers.length; col += 1) {
      record[headers[col]!] = cells[col]!;
    }
    rows.push(record);
  }
  return { rows, malformedRows };
}

function parseSignoffDocument(markdown: string): ParsedSignoffDoc {
  const gateStatusMatch = /\*\*Current promotion gate status:\*\*\s*`([^`]+)`/i.exec(markdown);
  const gateStatus = gateStatusMatch ? gateStatusMatch[1]!.trim() : null;

  const srSection = extractSection(markdown, "Manual Screen-Reader Sign-Off Matrix");
  const srTable = parseMarkdownTable(srSection);
  const screenReaderRows: ScreenReaderSignoffRow[] = srTable.rows.map((row) => ({
    screenReader: stripInlineCode(row["Screen Reader"] ?? ""),
    browser: stripInlineCode(row["Browser"] ?? ""),
    status: stripInlineCode(row["Status"] ?? ""),
    reviewer: stripInlineCode(row["Reviewer"] ?? ""),
    date: stripInlineCode(row["Date"] ?? ""),
    notes: stripInlineCode(row["Notes"] ?? ""),
  }));

  const baselineSection = extractSection(markdown, "Visual Baseline Approval Log");
  const baselineTable = parseMarkdownTable(baselineSection);
  const baselineRows: BaselineApprovalRow[] = baselineTable.rows.map((row) => ({
    baseline: stripInlineCode(row["Baseline"] ?? ""),
    reason: stripInlineCode(row["Reason"] ?? ""),
    status: stripInlineCode(row["Status"] ?? ""),
    approvingReviewer: stripInlineCode(row["Approving Reviewer"] ?? ""),
    date: stripInlineCode(row["Date"] ?? ""),
    automatedCheckRef: stripInlineCode(row["Automated Check Reference"] ?? ""),
  }));

  return {
    gateStatus,
    screenReaderRows,
    baselineRows,
    malformedTableRows: [...srTable.malformedRows, ...baselineTable.malformedRows],
  };
}

export function evaluateSignoffDocument(markdown: string): SignoffValidationResult {
  const parsed = parseSignoffDocument(markdown);
  const errors: string[] = [];

  for (const malformed of parsed.malformedTableRows) {
    errors.push(`Malformed Markdown table row: ${malformed}`);
  }

  if (!markdown.includes("WCAG 2.2 AA")) {
    errors.push("Policy document must specify WCAG 2.2 AA as the formal release standard.");
  }
  if (!markdown.includes(`maxDiffPixelRatio: ${MAX_PERCEPTUAL_DIFF_PIXEL_RATIO}`)) {
    errors.push(
      `Policy document must reference maxDiffPixelRatio: ${MAX_PERCEPTUAL_DIFF_PIXEL_RATIO}.`,
    );
  }
  if (!markdown.includes('updateSnapshots: "none"')) {
    errors.push('Policy document must reference updateSnapshots: "none".');
  }
  if (!/fail-closed/i.test(markdown) || !/promotion remains blocked/i.test(markdown)) {
    errors.push("Policy document must state the fail-closed promotion blocking rule.");
  }

  if (!parsed.gateStatus) {
    errors.push("Missing current promotion gate status declaration.");
  } else if (parsed.gateStatus.toLowerCase() !== "approved") {
    errors.push(`Promotion gate status is not approved: "${parsed.gateStatus}".`);
  }

  const seenMatrixPairs = new Map<string, ScreenReaderSignoffRow>();
  for (const row of parsed.screenReaderRows) {
    const key = `${row.screenReader}::${row.browser}`;
    if (seenMatrixPairs.has(key)) {
      errors.push(`Duplicate screen-reader matrix row for ${row.screenReader} + ${row.browser}.`);
      continue;
    }
    seenMatrixPairs.set(key, row);
  }

  for (const screenReader of REQUIRED_SCREEN_READERS) {
    for (const browser of REQUIRED_BROWSERS) {
      const key = `${screenReader}::${browser}`;
      const row = seenMatrixPairs.get(key);
      if (!row) {
        errors.push(`Missing required manual screen-reader sign-off: ${screenReader} + ${browser}.`);
        continue;
      }
      if (row.status.toLowerCase() !== "approved") {
        errors.push(
          `Screen-reader sign-off not approved for ${screenReader} + ${browser} (status: "${row.status}").`,
        );
      }
      if (isPlaceholderIdentifier(row.reviewer)) {
        errors.push(
          `Missing or placeholder reviewer for ${screenReader} + ${browser} ("${row.reviewer}").`,
        );
      }
      if (!isValidIsoDate(row.date)) {
        errors.push(
          `Missing or invalid ISO approval date for ${screenReader} + ${browser} ("${row.date}").`,
        );
      }
    }
  }

  if (parsed.baselineRows.length === 0) {
    errors.push("Visual baseline approval log is empty.");
  }

  const approvedBaselines = new Set<string>();
  for (const row of parsed.baselineRows) {
    const label = row.baseline || "<unnamed-baseline>";
    if (isPlaceholderIdentifier(row.baseline)) {
      errors.push("Visual baseline approval entry is missing a concrete baseline filename.");
    }
    if (isPlaceholderReason(row.reason)) {
      errors.push(`Visual baseline ${label} is missing a concrete change reason.`);
    }
    if (row.status.toLowerCase() !== "approved") {
      errors.push(`Visual baseline ${label} is not approved (status: "${row.status}").`);
    }
    if (isPlaceholderIdentifier(row.approvingReviewer)) {
      errors.push(
        `Visual baseline ${label} is missing an approving reviewer ("${row.approvingReviewer}").`,
      );
    }
    if (!isValidIsoDate(row.date)) {
      errors.push(`Visual baseline ${label} has an invalid approval date ("${row.date}").`);
    }
    if (!row.automatedCheckRef.includes("T513")) {
      errors.push(
        `Visual baseline ${label} must reference automated T513 checks ("${row.automatedCheckRef}").`,
      );
    }
    if (
      row.status.toLowerCase() === "approved" &&
      !isPlaceholderIdentifier(row.approvingReviewer) &&
      isValidIsoDate(row.date) &&
      !isPlaceholderReason(row.reason) &&
      row.automatedCheckRef.includes("T513")
    ) {
      approvedBaselines.add(row.baseline);
    }
  }

  for (const requiredBaseline of getRequiredBaselines()) {
    if (!approvedBaselines.has(requiredBaseline)) {
      errors.push(`Missing valid visual baseline approval for ${requiredBaseline}.`);
    }
  }

  return {
    promotable: errors.length === 0,
    errors,
    parsed,
  };
}

const DEFAULT_BASELINE_REASONS: Readonly<Record<string, string>> = {
  "night-wire-1440-chromium.png": "Initial 1440px desktop three-column baseline reviewed",
  "night-wire-960-chromium.png": "Initial 960px compact three-column baseline reviewed",
  "night-wire-390-chromium.png": "Initial 390px mobile stacked baseline reviewed",
};

function buildCompleteSignoffFixture(templateMarkdown: string): string {
  const srSection = [
    "## Manual Screen-Reader Sign-Off Matrix",
    "",
    "| Screen Reader | Browser | Status | Reviewer | Date | Notes |",
    "| --- | --- | --- | --- | --- | --- |",
    "| macOS VoiceOver | Chromium | approved | reviewer-a | 2026-12-25 | Verified landmarks, keyboard focus, and live announcements |",
    "| macOS VoiceOver | Firefox | approved | reviewer-a | 2026-12-25 | Verified landmarks, keyboard focus, and live announcements |",
    "| Linux Orca | Chromium | approved | reviewer-b | 2026-12-25 | Verified landmarks, keyboard focus, and live announcements |",
    "| Linux Orca | Firefox | approved | reviewer-b | 2026-12-25 | Verified landmarks, keyboard focus, and live announcements |",
  ].join("\n");

  const baselineTableRows = getRequiredBaselines().map((baseline) => {
    const reason =
      DEFAULT_BASELINE_REASONS[baseline] ?? `Committed visual baseline ${baseline} reviewed`;
    return `| \`${baseline}\` | ${reason} | approved | reviewer-c | 2026-12-25 | T513 (\`apps/web/tests/screenshot-policy.test.ts\`, \`maxDiffPixelRatio: 0.005\`, \`updateSnapshots: "none"\`) |`;
  });

  const baselineSection = [
    "## Visual Baseline Approval Log",
    "",
    "| Baseline | Reason | Status | Approving Reviewer | Date | Automated Check Reference |",
    "| --- | --- | --- | --- | --- | --- |",
    ...baselineTableRows,
  ].join("\n");

  return templateMarkdown
    .replace(
      /\*\*Current promotion gate status:\*\*\s*`[^`]+`/,
      "**Current promotion gate status:** `approved`",
    )
    .replace(
      /## Manual Screen-Reader Sign-Off Matrix[\s\S]*?(?=## Visual Baseline Approval Log)/,
      `${srSection}\n\n`,
    )
    .replace(
      /## Visual Baseline Approval Log[\s\S]*?(?=## Verification)/,
      `${baselineSection}\n\n`,
    );
}

describe("manual accessibility sign-off and visual baseline approval policy (D005 / D007 / R015)", () => {
  it("parses the committed docs/qualification-signoff.md and enforces the fail-closed consistency invariant", () => {
    expect(existsSync(SIGNOFF_DOC_PATH), `Missing sign-off doc at ${SIGNOFF_DOC_PATH}`).toBe(true);
    const markdown = readFileSync(SIGNOFF_DOC_PATH, "utf8");

    // Cross-check automated T513 policy pins against Playwright config.
    expect(playwrightConfig.expect?.toHaveScreenshot?.maxDiffPixelRatio).toBe(0.005);
    expect(playwrightConfig.updateSnapshots).toBe("none");
    expect(markdown).toContain(`maxDiffPixelRatio: ${MAX_PERCEPTUAL_DIFF_PIXEL_RATIO}`);
    expect(markdown).toContain('updateSnapshots: "none"');
    expect(markdown).toContain(`${REFLOW_WIDTH_CSS_PX}`);

    const result = evaluateSignoffDocument(markdown);
    expect(result.parsed.malformedTableRows).toEqual([]);
    expect(result.parsed.gateStatus).not.toBeNull();

    // Structural completeness: every required (screenReader, browser) cell and
    // every committed visual baseline must be tracked in the document.
    const recordedPairs = new Set(
      result.parsed.screenReaderRows.map((row) => `${row.screenReader}::${row.browser}`),
    );
    for (const screenReader of REQUIRED_SCREEN_READERS) {
      for (const browser of REQUIRED_BROWSERS) {
        expect(
          recordedPairs.has(`${screenReader}::${browser}`),
          `Missing matrix row for ${screenReader} + ${browser}`,
        ).toBe(true);
      }
    }

    const recordedBaselines = new Set(result.parsed.baselineRows.map((row) => row.baseline));
    for (const requiredBaseline of getRequiredBaselines()) {
      expect(
        recordedBaselines.has(requiredBaseline),
        `Missing visual baseline approval entry for ${requiredBaseline}`,
      ).toBe(true);
    }

    // Fail-closed consistency invariant: declaring `approved` requires zero
    // validation errors, while any non-approved status blocks promotion.
    if (result.parsed.gateStatus?.toLowerCase() === "approved") {
      expect(result.errors).toEqual([]);
      expect(result.promotable).toBe(true);
    } else {
      expect(result.promotable).toBe(false);
      expect(
        result.errors.some((err) => err.includes("Promotion gate status is not approved")),
      ).toBe(true);
    }

    // Opt-in release-promotion gate: fails closed while sign-off is pending.
    if (process.env.TERMINALQ_ENFORCE_RELEASE_SIGNOFF === "1") {
      expect(
        result.promotable,
        `Release promotion blocked by missing manual sign-off:\n${result.errors.join("\n")}`,
      ).toBe(true);
    }
  });

  it("fails closed when the promotion gate banner claims approved while sign-off entries remain pending", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const claimedApprovedWithPendingCell = buildCompleteSignoffFixture(template).replace(
      "| macOS VoiceOver | Chromium | approved | reviewer-a | 2026-12-25 |",
      "| macOS VoiceOver | Chromium | pending manual sign-off | pending | pending |",
    );

    const result = evaluateSignoffDocument(claimedApprovedWithPendingCell);
    expect(result.promotable).toBe(false);
    expect(
      result.errors.some((err) =>
        err.includes("Screen-reader sign-off not approved for macOS VoiceOver + Chromium"),
      ),
    ).toBe(true);
  });

  it("rejects non-exact placeholder baseline reasons while allowing legitimate reasons containing 'pending'", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const placeholderDoc = buildCompleteSignoffFixture(template).replace(
      "Initial 1440px desktop three-column baseline reviewed",
      "TBD - explain change later",
    );
    const placeholderResult = evaluateSignoffDocument(placeholderDoc);
    expect(placeholderResult.promotable).toBe(false);
    expect(
      placeholderResult.errors.some((err) =>
        err.includes("night-wire-1440-chromium.png is missing a concrete change reason"),
      ),
    ).toBe(true);

    const validPendingWordDoc = buildCompleteSignoffFixture(template).replace(
      "Initial 1440px desktop three-column baseline reviewed",
      "Updated pending badge alignment at 1440px",
    );
    const validResult = evaluateSignoffDocument(validPendingWordDoc);
    expect(validResult.errors).toEqual([]);
    expect(validResult.promotable).toBe(true);
  });

  it("passes when all required screen-reader matrix cells and visual baseline approvals are complete", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const completeDoc = buildCompleteSignoffFixture(template);

    const result = evaluateSignoffDocument(completeDoc);
    expect(result.errors).toEqual([]);
    expect(result.promotable).toBe(true);
  });

  it("fails closed when macOS VoiceOver coverage is missing", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const doc = buildCompleteSignoffFixture(template).replace(
      /^\| macOS VoiceOver \|.*$/gm,
      "",
    );

    const result = evaluateSignoffDocument(doc);
    expect(result.promotable).toBe(false);
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: macOS VoiceOver + Chromium.",
    );
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: macOS VoiceOver + Firefox.",
    );
  });

  it("fails closed when Linux Orca coverage is missing", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const doc = buildCompleteSignoffFixture(template).replace(/^\| Linux Orca \|.*$/gm, "");

    const result = evaluateSignoffDocument(doc);
    expect(result.promotable).toBe(false);
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: Linux Orca + Chromium.",
    );
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: Linux Orca + Firefox.",
    );
  });

  it("fails closed when Chromium coverage is missing", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const doc = buildCompleteSignoffFixture(template).replace(/^\| [^|]+ \| Chromium \|.*$/gm, "");

    const result = evaluateSignoffDocument(doc);
    expect(result.promotable).toBe(false);
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: macOS VoiceOver + Chromium.",
    );
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: Linux Orca + Chromium.",
    );
  });

  it("fails closed when Firefox coverage is missing", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const doc = buildCompleteSignoffFixture(template).replace(/^\| [^|]+ \| Firefox \|.*$/gm, "");

    const result = evaluateSignoffDocument(doc);
    expect(result.promotable).toBe(false);
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: macOS VoiceOver + Firefox.",
    );
    expect(result.errors).toContain(
      "Missing required manual screen-reader sign-off: Linux Orca + Firefox.",
    );
  });

  it("fails closed when a visual baseline approval is missing its approving reviewer", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const doc = buildCompleteSignoffFixture(template).replace(
      "| `night-wire-960-chromium.png` | Initial 960px compact three-column baseline reviewed | approved | reviewer-c |",
      "| `night-wire-960-chromium.png` | Initial 960px compact three-column baseline reviewed | approved | TBD |",
    );

    const result = evaluateSignoffDocument(doc);
    expect(result.promotable).toBe(false);
    expect(
      result.errors.some((err) =>
        err.includes('Visual baseline night-wire-960-chromium.png is missing an approving reviewer ("TBD")'),
      ),
    ).toBe(true);
  });

  it("fails closed on pending/placeholder sign-off status, invalid dates, or missing T513 check references", () => {
    const template = readFileSync(SIGNOFF_DOC_PATH, "utf8");
    const doc = buildCompleteSignoffFixture(template)
      .replace(
        "| Linux Orca | Firefox | approved | reviewer-b | 2026-12-25 |",
        "| Linux Orca | Firefox | pending | <reviewer> | 2026-02-30 |",
      )
      .replace(
        "T513 (`apps/web/tests/screenshot-policy.test.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: \"none\"`)",
        "manual-only",
      );

    const result = evaluateSignoffDocument(doc);
    expect(result.promotable).toBe(false);
    expect(
      result.errors.some((err) =>
        err.includes('Screen-reader sign-off not approved for Linux Orca + Firefox (status: "pending")'),
      ),
    ).toBe(true);
    expect(
      result.errors.some((err) =>
        err.includes('Missing or placeholder reviewer for Linux Orca + Firefox ("<reviewer>")'),
      ),
    ).toBe(true);
    expect(
      result.errors.some((err) =>
        err.includes('Missing or invalid ISO approval date for Linux Orca + Firefox ("2026-02-30")'),
      ),
    ).toBe(true);
    expect(
      result.errors.some((err) =>
        err.includes("must reference automated T513 checks"),
      ),
    ).toBe(true);
  });
});
