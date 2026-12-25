import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import {
  createApiClient,
  type Artifact,
  type Health,
  type Preferences,
  type PreferencesUpdate,
  type Problem,
  type RoomList,
  type RoomProfile,
  type RoomRole,
  type RoomSnapshot,
  type RoomSummary,
  type Session,
  type SubmissionRequest,
  type SubmissionResult,
  type ValidationProblem,
} from "../src/api/client";
import type { components, operations, paths } from "../src/api/schema";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const OPENAPI_PATH = resolve(REPO_ROOT, "contracts/openapi.yaml");
const SCHEMA_PATH = resolve(WEB_ROOT, "src/api/schema.d.ts");
const PACKAGE_JSON_PATH = resolve(WEB_ROOT, "package.json");
const CI_WORKFLOW_PATH = resolve(REPO_ROOT, ".github/workflows/ci.yml");
const ROOMS_EXAMPLE_PATH = resolve(REPO_ROOT, "contracts/examples/rooms.json");
const OPENAPI_TS_CLI = resolve(WEB_ROOT, "node_modules/openapi-typescript/bin/cli.js");

type ExactKeys<Actual extends PropertyKey, Expected extends PropertyKey> =
  Exclude<Actual, Expected> extends never
    ? Exclude<Expected, Actual> extends never
      ? true
      : never
    : never;

type AssertTrue<Value extends true> = Value;

type ExactType<Actual, Expected> =
  (<T>() => T extends Actual ? 1 : 2) extends <T>() => T extends Expected ? 1 : 2 ? true : false;

type ExpectedOperationIds =
  | "healthGet"
  | "sessionBootstrap"
  | "sessionCurrent"
  | "roomsList"
  | "roomSnapshotGet"
  | "roomSubmissionCreate"
  | "roomEventsStream"
  | "preferencesGet"
  | "preferencesUpdate";

type ExpectedApiPaths =
  | "/api/v1/health"
  | "/api/v1/session/bootstrap"
  | "/api/v1/session"
  | "/api/v1/rooms"
  | "/api/v1/rooms/{room_id}/snapshot"
  | "/api/v1/rooms/{room_id}/submissions"
  | "/api/v1/rooms/{room_id}/events"
  | "/api/v1/preferences";

type _ContractTypeAssertions = [
  AssertTrue<ExactKeys<keyof operations, ExpectedOperationIds>>,
  AssertTrue<ExactKeys<keyof paths, ExpectedApiPaths>>,
  AssertTrue<ExactType<Health, components["schemas"]["Health"]>>,
  AssertTrue<ExactType<Session, components["schemas"]["Session"]>>,
  AssertTrue<ExactType<RoomSnapshot, components["schemas"]["RoomSnapshot"]>>,
  AssertTrue<ExactType<SubmissionRequest, components["schemas"]["SubmissionRequest"]>>,
  AssertTrue<ExactType<SubmissionResult, components["schemas"]["SubmissionResult"]>>,
  AssertTrue<ExactType<Preferences, components["schemas"]["Preferences"]>>,
  AssertTrue<ExactType<PreferencesUpdate, components["schemas"]["PreferencesUpdate"]>>,
  AssertTrue<ExactType<Problem, components["schemas"]["Problem"]>>,
  AssertTrue<ExactType<ValidationProblem, components["schemas"]["ValidationProblem"]>>,
  AssertTrue<ExactType<Artifact, components["schemas"]["Artifact"]>>,
  AssertTrue<ExactType<RoomProfile, components["schemas"]["RoomSummary"]["profile"]>>,
  AssertTrue<ExactType<RoomRole, components["schemas"]["RoomSummary"]["role"]>>,
  AssertTrue<ExactKeys<keyof RoomSummary, keyof components["schemas"]["RoomSummary"]>>,
  AssertTrue<ExactKeys<keyof RoomList, keyof components["schemas"]["RoomList"]>>,
];

const CONTRACT_TYPE_ASSERTIONS_OK: _ContractTypeAssertions[number] = true;
void CONTRACT_TYPE_ASSERTIONS_OK;

interface GeneratorRun {
  readonly status: number | null;
  readonly stdout: Buffer;
  readonly stderr: string;
}

function runOpenApiTypeScript(args: readonly string[], cwd: string): GeneratorRun {
  const result = spawnSync(process.execPath, [OPENAPI_TS_CLI, ...args], {
    cwd,
    encoding: "buffer",
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.error) {
    throw result.error;
  }
  return {
    status: result.status,
    stdout: result.stdout ?? Buffer.alloc(0),
    stderr: (result.stderr ?? Buffer.alloc(0)).toString("utf8"),
  };
}

function withTempDir<T>(callback: (dir: string) => T): T {
  const dir = mkdtempSync(join(tmpdir(), "terminalq-contract-drift-"));
  try {
    return callback(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe("OpenAPI browser type generation and contract drift gates", () => {
  it("matches fresh regeneration from contracts/openapi.yaml byte-for-byte", () => {
    const committed = readFileSync(SCHEMA_PATH);
    const first = runOpenApiTypeScript(["../../contracts/openapi.yaml"], WEB_ROOT);
    const second = runOpenApiTypeScript(["../../contracts/openapi.yaml"], WEB_ROOT);

    expect(first.status, first.stderr).toBe(0);
    expect(second.status, second.stderr).toBe(0);
    expect(Buffer.compare(first.stdout, second.stdout)).toBe(0);
    expect(first.stdout.toString("utf8")).toBe(committed.toString("utf8"));
    expect(Buffer.compare(first.stdout, committed)).toBe(0);
  });

  it("passes openapi-typescript --check for the committed schema.d.ts", () => {
    const check = runOpenApiTypeScript(
      ["../../contracts/openapi.yaml", "--output", "src/api/schema.d.ts", "--check"],
      WEB_ROOT,
    );

    expect(check.status, check.stderr).toBe(0);
  });

  it("fails closed when generated types drift from contracts/openapi.yaml", () => {
    withTempDir((dir) => {
      const openapiText = readFileSync(OPENAPI_PATH, "utf8");
      const committedSchema = readFileSync(SCHEMA_PATH, "utf8");
      writeFileSync(join(dir, "openapi.yaml"), openapiText, "utf8");

      const mutatedSchema = committedSchema.replace(
        "participant_count: number;",
        "participant_count: string;",
      );
      expect(mutatedSchema).not.toBe(committedSchema);
      writeFileSync(join(dir, "drifted-field.d.ts"), mutatedSchema, "utf8");

      const fieldDriftCheck = runOpenApiTypeScript(
        ["openapi.yaml", "--output", "drifted-field.d.ts", "--check"],
        dir,
      );
      expect(fieldDriftCheck.status).not.toBe(0);
      expect(fieldDriftCheck.stderr).toMatch(/not up-to-date/i);

      writeFileSync(join(dir, "drifted-comment.d.ts"), `${committedSchema}\n// stale drift\n`, "utf8");
      const commentDriftCheck = runOpenApiTypeScript(
        ["openapi.yaml", "--output", "drifted-comment.d.ts", "--check"],
        dir,
      );
      expect(commentDriftCheck.status).not.toBe(0);
    });
  });

  it("fails closed when contracts/openapi.yaml changes without regenerating schema.d.ts", () => {
    withTempDir((dir) => {
      const openapiText = readFileSync(OPENAPI_PATH, "utf8");
      const committedSchema = readFileSync(SCHEMA_PATH, "utf8");
      const targetLine = "        contribution_count:";
      expect(openapiText).toContain(targetLine);
      const mutatedOpenapi = openapiText.replace(
        targetLine,
        "        drift_probe_field:\n          type: string\n          description: Unregenerated drift probe.\n" +
          targetLine,
      );
      expect(mutatedOpenapi).not.toBe(openapiText);

      writeFileSync(join(dir, "openapi.yaml"), mutatedOpenapi, "utf8");
      writeFileSync(join(dir, "schema.d.ts"), committedSchema, "utf8");

      const staleCheck = runOpenApiTypeScript(
        ["openapi.yaml", "--output", "schema.d.ts", "--check"],
        dir,
      );
      expect(staleCheck.status).not.toBe(0);

      const regenerated = runOpenApiTypeScript(["openapi.yaml"], dir);
      expect(regenerated.status, regenerated.stderr).toBe(0);
      const regeneratedText = regenerated.stdout.toString("utf8");
      expect(regeneratedText).toContain("drift_probe_field?: string;");
      expect(regeneratedText).not.toBe(committedSchema);
    });
  });

  it("fails closed when given an invalid OpenAPI specification", () => {
    withTempDir((dir) => {
      writeFileSync(join(dir, "invalid-openapi.yaml"), "openapi: 3.1.0\npaths: [\n", "utf8");
      const invalidRun = runOpenApiTypeScript(["invalid-openapi.yaml"], dir);

      expect(invalidRun.status).not.toBe(0);
    });
  });

  it("parses the golden rooms.json contract fixture through the typed API client", async () => {
    const goldenRoomsJson = readFileSync(ROOMS_EXAMPLE_PATH, "utf8");
    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () =>
        new Response(goldenRoomsJson, {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
    });

    const parsed: RoomList = await client.listRooms();
    expect(parsed.rooms.length).toBeGreaterThan(0);
    expect(parsed.rooms[0]?.room_id).toBe("room_night_wire");
  });

  it("wires package scripts and CI workflow to reject contract, fixture, type, and traceability drift", () => {
    const packageManifest = JSON.parse(readFileSync(PACKAGE_JSON_PATH, "utf8")) as {
      scripts?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    const scripts = packageManifest.scripts ?? {};
    expect(packageManifest.devDependencies?.["openapi-typescript"]).toMatch(/^\d+\.\d+\.\d+$/);
    expect(scripts["pregenerate:types"]).toBe("npm run prepare:deps");
    expect(scripts["generate:types"]).toBe(
      "openapi-typescript ../../contracts/openapi.yaml --output src/api/schema.d.ts",
    );
    expect(scripts["precheck:types"]).toBe("npm run prepare:deps");
    expect(scripts["check:types"]).toBe(
      "openapi-typescript ../../contracts/openapi.yaml --output src/api/schema.d.ts --check",
    );

    const ciWorkflow = readFileSync(CI_WORKFLOW_PATH, "utf8");
    const activeLines = ciWorkflow
      .split(/\r?\n/u)
      .map((line) => line.replace(/#.*$/u, "").trim())
      .filter((line) => line.length > 0);
    const runCommands = activeLines
      .filter((line) => /^run:\s+/u.test(line))
      .map((line) => line.replace(/^run:\s+/u, "").trim());

    expect(activeLines.some((line) => /^continue-on-error:\s*true$/iu.test(line))).toBe(false);
    expect(runCommands).toContain("./scripts/validate-contracts");
    expect(runCommands).toContain("./scripts/check-traceability");
    expect(runCommands).toContain("./scripts/test-contract-tools");
    expect(runCommands).toContain("npm --prefix apps/web run check:types");
    expect(runCommands).toContain("npm --prefix apps/web run typecheck");
    expect(runCommands).toContain("npm --prefix apps/web test");
    expect(runCommands).toContain("npm --prefix apps/web run build");
    expect(runCommands).toContain("npm --prefix apps/web audit --audit-level=low");
  });
});
