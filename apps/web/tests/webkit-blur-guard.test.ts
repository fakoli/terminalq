import { readdirSync, readFileSync } from "node:fs";
import { relative, resolve } from "node:path";
import ts from "typescript";
import { describe, expect, it } from "vitest";

const SRC_DIR = resolve(__dirname, "../src");

function collectTsFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = resolve(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectTsFiles(full));
    } else if (entry.isFile() && /\.(ts|tsx)$/.test(entry.name) && !entry.name.endsWith(".d.ts")) {
      out.push(full);
    }
  }
  return out;
}

/**
 * WebKit / iOS Safari does NOT focus `<button>` elements on tap/mousedown, so
 * tapping a button inside a container with an `onBlur` close handler emits
 * `blur` with `event.relatedTarget === null` BEFORE `click` fires.
 *
 * Any inline `onBlur` handler that inspects `relatedTarget` via `.contains(event.relatedTarget)`
 * MUST guard `event.relatedTarget` for non-null first so WebKit taps do not
 * unmount menus/popovers before `onClick` can execute.
 */
function findUnsafeWebKitOnBlurHandlers(filePath: string, sourceText: string): string[] {
  const sourceFile = ts.createSourceFile(
    filePath,
    sourceText,
    ts.ScriptTarget.Latest,
    true,
    filePath.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS,
  );
  const violations: string[] = [];

  const visit = (node: ts.Node) => {
    if (
      ts.isJsxAttribute(node) &&
      ts.isIdentifier(node.name) &&
      node.name.text === "onBlur" &&
      node.initializer &&
      ts.isJsxExpression(node.initializer) &&
      node.initializer.expression &&
      (ts.isArrowFunction(node.initializer.expression) ||
        ts.isFunctionExpression(node.initializer.expression))
    ) {
      const fnText = node.initializer.expression.getText(sourceFile);
      if (fnText.includes(".contains(") && fnText.includes("relatedTarget")) {
        const guardsNullRelatedTarget =
          /\brelatedTarget\s*&&/.test(fnText) ||
          /\brelatedTarget\s*!==\s*null/.test(fnText) ||
          /\brelatedTarget\s*!=\s*null/.test(fnText) ||
          /\brelatedTarget\s+instanceof\s+Node/.test(fnText) ||
          /!\s*\w+\.relatedTarget\b/.test(fnText);
        if (!guardsNullRelatedTarget) {
          const line =
            sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
          violations.push(
            `${relative(SRC_DIR, filePath)}:${line}: onBlur calls .contains(relatedTarget) without guarding relatedTarget !== null (breaks iOS Safari / WebKit button taps)`,
          );
        }
      }
    }
    ts.forEachChild(node, visit);
  };

  visit(sourceFile);
  return violations;
}

describe("WebKit / iOS Safari onBlur focus-trap guard", () => {
  it("requires every inline onBlur container-contains check in src/ to guard relatedTarget !== null", () => {
    const violations: string[] = [];
    for (const file of collectTsFiles(SRC_DIR)) {
      const text = readFileSync(file, "utf8");
      violations.push(...findUnsafeWebKitOnBlurHandlers(file, text));
    }
    expect(violations).toEqual([]);
  });

  it("catches an unguarded onBlur contains(relatedTarget) handler (regression proof)", () => {
    const badSource = `
      export function BadMenu({ onClose }: { onClose: () => void }) {
        return (
          <nav onBlur={(event) => {
            if (!event.currentTarget.contains(event.relatedTarget)) {
              onClose();
            }
          }}>
            <button type="button">Rooms</button>
          </nav>
        );
      }
    `;
    const found = findUnsafeWebKitOnBlurHandlers("BadMenu.tsx", badSource);
    expect(found).toHaveLength(1);
    expect(found[0]).toContain("breaks iOS Safari / WebKit button taps");
  });
});
