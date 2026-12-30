// @vitest-environment node
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { expect, it } from "vitest";

// Inspect only accessible names. React keys, DOM references and action payloads need IDs.
function internalIdLabels(path: string, source: string): string[] {
  const file = ts.createSourceFile(path, source, ts.ScriptTarget.Latest, false, ts.ScriptKind.TSX);
  const findings: string[] = [];
  function referencesId(node: ts.Node): boolean {
    if (ts.isIdentifier(node) || ts.isStringLiteral(node)) {
      return /^(run_id|turn_id|runId|turnId)$/.test(node.text);
    }
    return ts.forEachChild(node, referencesId) ?? false;
  }
  function visit(node: ts.Node) {
    if (ts.isJsxAttribute(node) && node.name.getText(file) === "aria-label" &&
        node.initializer && referencesId(node.initializer)) {
      const { line } = file.getLineAndCharacterOfPosition(node.getStart(file));
      findings.push(`${path}:${line + 1}`);
    }
    ts.forEachChild(node, visit);
  }
  visit(file);
  return findings;
}

it("detects raw run and turn IDs in JSX names without blocking technical references", () => {
  expect(internalIdLabels("example.tsx", `<>
    <button aria-label={\`Cancel \${run.run_id}\`} />
    <section aria-label={turn["turn_id"]} />
    <button data-turn-id={turnId} onClick={() => stop(run.run_id)} aria-label={bot.name} />
  </>`)).toEqual(["example.tsx:2", "example.tsx:3"]);
});

it("keeps internal run and turn IDs out of action and region names across the app", () => {
  const root = join(dirname(fileURLToPath(import.meta.url)), "../src");
  const files = readdirSync(root, { recursive: true, encoding: "utf8" })
    .filter(path => /\.[jt]sx$/.test(path));
  expect(files.length).toBeGreaterThan(0);
  expect(files.flatMap(path => internalIdLabels(path, readFileSync(join(root, path), "utf8"))))
    .toEqual([]);
});
