import { createHash } from "node:crypto";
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
const BASELINE_DIRECTORIES = [
  resolve(WEB_ROOT, "e2e/responsive-visual.spec.ts-snapshots"),
  resolve(WEB_ROOT, "e2e/night-wire-baselines"),
];

const images = BASELINE_DIRECTORIES.flatMap((directory) =>
  readdirSync(directory)
    .filter((name) => name.endsWith(".png"))
    .map((name) => ({ name, path: resolve(directory, name) })),
);

function getRequiredBaselines(): ReadonlyArray<string> {
  const fromWidths = RESPONSIVE_VISUAL_WIDTHS.map((width) => `night-wire-${width}-chromium.png`);
  return Array.from(new Set([...fromWidths, ...images.map((image) => image.name)]));
}

// Match the exact filename-sorted sha256sum record approved by the reviewer.
function imageSetDigest(): string {
  const digest = createHash("sha256");
  for (const { name, path } of [...images].sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0)) {
    const hash = createHash("sha256").update(readFileSync(path)).digest("hex");
    digest.update(`${hash}  ${name}\n`);
  }
  return digest.digest("hex");
}

const currentImageSet = imageSetDigest();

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
  readonly approvedImageSet: string | null;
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
    approvedImageSet: /\*\*Approved image set\*\* `([a-f0-9]{64})`/.exec(baselineSection)?.[1] ?? null,
    baselineRows,
    malformedTableRows: baselineTable.malformedRows,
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

  if (parsed.approvedImageSet !== currentImageSet) {
    errors.push("Committed images do not match the approved image set.");
  }

  if (parsed.baselineRows.length === 0) {
    errors.push("Visual baseline approval log is empty.");
  }

  const seen = new Set<string>();
  const approvedBaselines = new Set<string>();
  for (const row of parsed.baselineRows) {
    const label = row.baseline || "<unnamed-baseline>";
    if (seen.has(row.baseline)) {
      errors.push(`Duplicate visual baseline approval for ${label}.`);
    }
    seen.add(row.baseline);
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
  const baselineTableRows = getRequiredBaselines().map((baseline) => {
    const reason =
      DEFAULT_BASELINE_REASONS[baseline] ?? `Committed visual baseline ${baseline} reviewed`;
    return `| \`${baseline}\` | ${reason} | approved | reviewer-c | 2026-12-25 | T513 (\`apps/web/tests/screenshot-policy.test.ts\`, \`maxDiffPixelRatio: 0.005\`, \`updateSnapshots: "none"\`) |`;
  });

  const baselineSection = [
    "## Visual Baseline Approval Log",
    `**Approved image set** \`${currentImageSet}\``,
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
      /## Visual Baseline Approval Log[\s\S]*?(?=## Verification)/,
      `${baselineSection}\n\n`,
    );
}

describe("automated accessibility and visual baseline approval policy (D005 / D007 / R015)", () => {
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

    // CI and the release command require approval of the actual images.
    if (process.env.TERMINALQ_ENFORCE_RELEASE_SIGNOFF === "1") {
      expect(
        result.promotable,
        `Release promotion blocked by the visual approval policy:\n${result.errors.join("\n")}`,
      ).toBe(true);
    }
  });

  it("allows a release with no screen-reader walkthroughs when visual approvals are complete", () => {
    const complete = buildCompleteSignoffFixture(readFileSync(SIGNOFF_DOC_PATH, "utf8"));
    const noWalkthroughs = complete.replace(
      /## Optional screen-reader coverage[\s\S]*?(?=## Visual Baseline Approval Log)/,
      "",
    );
    expect(evaluateSignoffDocument(noWalkthroughs).errors).toEqual([]);
    expect(evaluateSignoffDocument(noWalkthroughs).promotable).toBe(true);
  });

  it("requires approval for the Night Wire set as well as the responsive snapshots", () => {
    const complete = buildCompleteSignoffFixture(readFileSync(SIGNOFF_DOC_PATH, "utf8"));
    const missing = complete.replace(/^\| .*night-wire-1440x900-thread-expanded-chromium\.png.*$/m, "");
    expect(evaluateSignoffDocument(missing).errors).toContain(
      "Missing valid visual baseline approval for night-wire-1440x900-thread-expanded-chromium.png.",
    );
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

  it("does not turn an unverified walkthrough into a required approval", () => {
    const complete = buildCompleteSignoffFixture(readFileSync(SIGNOFF_DOC_PATH, "utf8"));
    expect(evaluateSignoffDocument(complete).errors).toEqual([]);
    expect(evaluateSignoffDocument(complete).promotable).toBe(true);
  });

  it("rejects a missing or stale image set approval", () => {
    const complete = buildCompleteSignoffFixture(readFileSync(SIGNOFF_DOC_PATH, "utf8"));
    for (const replacement of ["", "0".repeat(64)]) {
      const result = evaluateSignoffDocument(complete.replace(currentImageSet, replacement));
      expect(result.promotable).toBe(false);
      expect(result.errors).toContain("Committed images do not match the approved image set.");
    }
  });

  it("fails closed on a missing approval, duplicate entry or malformed table row", () => {
    const complete = buildCompleteSignoffFixture(readFileSync(SIGNOFF_DOC_PATH, "utf8"));
    const row = complete.split("\n").find((line) => line.startsWith("| `night-wire-960-chromium.png`"))!;
    for (const replacement of ["", `${row}\n${row}`, "| too | few | fields |"]) {
      expect(evaluateSignoffDocument(complete.replace(row, replacement)).promotable).toBe(false);
    }
  });

  it("blocks a missing or pending gate status even when the image log is valid", () => {
    const complete = buildCompleteSignoffFixture(readFileSync(SIGNOFF_DOC_PATH, "utf8"));
    for (const replacement of ["", "**Current promotion gate status:** `pending`"]) {
      const result = evaluateSignoffDocument(
        complete.replace("**Current promotion gate status:** `approved`", replacement),
      );
      expect(result.promotable).toBe(false);
    }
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

  it("rejects pending approvals, bad dates and missing T513 references", () => {
    const complete = buildCompleteSignoffFixture(readFileSync(SIGNOFF_DOC_PATH, "utf8"));
    const invalid = complete.replace(
      "| approved | reviewer-c | 2026-12-25 | T513",
      "| pending | reviewer-c | 2026-02-30 | manual-only",
    );
    const result = evaluateSignoffDocument(invalid);
    expect(result.promotable).toBe(false);
    expect(result.errors).toEqual(expect.arrayContaining([
      expect.stringContaining("is not approved"),
      expect.stringContaining("invalid approval date"),
      expect.stringContaining("must reference automated T513 checks"),
    ]));
  });
});
