import { readdirSync, readFileSync } from "node:fs";
import { dirname, extname, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import ts from "typescript";
import { describe, expect, it } from "vitest";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const SOURCE_EXTENSIONS = new Set([".js", ".jsx", ".ts", ".tsx"]);
const IGNORED_DIRECTORIES = new Set(["dist", "node_modules"]);

interface SourceFile {
  readonly path: string;
  readonly source: string;
}

function sourceFiles(root: string): SourceFile[] {
  const files: SourceFile[] = [];

  function visit(directory: string): void {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (entry.isDirectory() && !IGNORED_DIRECTORIES.has(entry.name)) {
        visit(resolve(directory, entry.name));
      } else if (entry.isFile() && SOURCE_EXTENSIONS.has(extname(entry.name))) {
        const path = resolve(directory, entry.name);
        files.push({ path: relative(WEB_ROOT, path).replaceAll("\\", "/"), source: readFileSync(path, "utf8") });
      }
    }
  }

  visit(root);
  return files;
}

function parse(file: SourceFile): ts.SourceFile {
  const scriptKind = file.path.endsWith("x") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
  return ts.createSourceFile(file.path, file.source, ts.ScriptTarget.Latest, true, scriptKind);
}

function calledName(expression: ts.Expression): string | null {
  if (ts.isIdentifier(expression)) {
    return expression.text;
  }
  if (ts.isPropertyAccessExpression(expression)) {
    return expression.name.text;
  }
  if (ts.isElementAccessExpression(expression) && ts.isStringLiteral(expression.argumentExpression)) {
    return expression.argumentExpression.text;
  }
  return null;
}

function directTransportUses(file: SourceFile): string[] {
  const uses = new Set<string>();

  function visit(node: ts.Node): void {
    if (ts.isCallExpression(node) && calledName(node.expression) === "fetch") {
      uses.add("fetch");
    }
    if (
      (ts.isCallExpression(node) || ts.isNewExpression(node)) &&
      calledName(node.expression) === "EventSource"
    ) {
      uses.add("EventSource");
    }
    ts.forEachChild(node, visit);
  }

  visit(parse(file));
  return [...uses];
}

function importedModules(file: SourceFile): string[] {
  const modules: string[] = [];

  function addModule(node: ts.Expression | undefined): void {
    if (node && ts.isStringLiteral(node)) {
      modules.push(node.text);
    }
  }

  function visit(node: ts.Node): void {
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) {
      addModule(node.moduleSpecifier);
    } else if (ts.isCallExpression(node) && node.arguments.length > 0) {
      const isDynamicImport = node.expression.kind === ts.SyntaxKind.ImportKeyword;
      const isRequire = ts.isIdentifier(node.expression) && node.expression.text === "require";
      if (isDynamicImport || isRequire) {
        addModule(node.arguments[0]);
      }
    }
    ts.forEachChild(node, visit);
  }

  visit(parse(file));
  return modules;
}

function componentTransportViolation(file: SourceFile): string | null {
  if (!file.path.startsWith("src/") || ![".jsx", ".tsx"].includes(extname(file.path))) {
    return null;
  }
  const uses = directTransportUses(file);
  return uses.length > 0
    ? `${file.path}: components must receive data through props or hooks, found ${uses.join(", ")}`
    : null;
}

function mswBoundaryViolation(file: SourceFile): string | null {
  const imports = importedModules(file);
  const importsMsw = imports.some((module) => module === "msw" || module.startsWith("msw/"));
  const allowedMockLocation =
    file.path.startsWith("tests/") || file.path.startsWith("src/dev/") || file.path.startsWith("src/mocks/");
  const isEndToEnd = file.path.startsWith("e2e/") || file.path.includes("playwright");
  const importsMockHelper = imports.some(
    (module) => /(?:^|\/)(?:tests|mocks|dev)(?:\/|$)/.test(module) || /src\/(?:dev|mocks)(?:\/|$)/.test(module),
  );

  if (importsMsw && !allowedMockLocation) {
    return `${file.path}: MSW is restricted to isolated tests and development mocks`;
  }
  if (isEndToEnd && (importsMsw || importsMockHelper)) {
    return `${file.path}: end-to-end qualification must use the real synthetic backend`;
  }
  return null;
}

describe("browser transport boundaries", () => {
  const files = sourceFiles(WEB_ROOT);

  it("keeps fetch and EventSource construction out of browser components", () => {
    expect(files.map(componentTransportViolation).filter(Boolean)).toEqual([]);
  });

  it("rejects components that own browser transport", () => {
    const leakyComponent = {
      path: "src/components/LeakyRoom.tsx",
      source: "export function LeakyRoom() { window['fetch']('/api/v1/rooms'); return new EventSource('/events'); }",
    };

    expect(componentTransportViolation(leakyComponent)).toContain("found fetch, EventSource");
  });

  it("limits MSW to isolated tests and development mocks", () => {
    expect(files.map(mswBoundaryViolation).filter(Boolean)).toEqual([]);
  });

  it("rejects MSW and mock helpers from end-to-end qualification", () => {
    const interceptedJourney = {
      path: "e2e/intercepted.spec.ts",
      source: "import { setupServer } from 'msw/node';",
    };
    const indirectMockJourney = {
      path: "playwright.config.ts",
      source: "import './src/mocks/browser';",
    };

    expect(mswBoundaryViolation(interceptedJourney)).toContain("MSW is restricted");
    expect(mswBoundaryViolation(indirectMockJourney)).toContain("real synthetic backend");
  });
});
