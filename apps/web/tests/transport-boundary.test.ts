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
        files.push({
          path: relative(WEB_ROOT, path).replaceAll("\\", "/"),
          source: readFileSync(path, "utf8"),
        });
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

function interfaceMethodNames(file: SourceFile, interfaceNames: ReadonlySet<string>): ReadonlySet<string> {
  const methods = new Set<string>();

  function visit(node: ts.Node): void {
    if (ts.isInterfaceDeclaration(node) && interfaceNames.has(node.name.text)) {
      for (const member of node.members) {
        if (ts.isMethodSignature(member) && member.name) {
          if (ts.isIdentifier(member.name) || ts.isStringLiteral(member.name)) {
            methods.add(member.name.text);
          }
        }
      }
    }
    ts.forEachChild(node, visit);
  }

  visit(parse(file));
  return methods;
}

function apiFactoryNames(file: SourceFile): ReadonlySet<string> {
  const names = new Set(["createApiClient"]);

  for (const statement of parse(file).statements) {
    if (!ts.isImportDeclaration(statement) || !ts.isStringLiteral(statement.moduleSpecifier)) {
      continue;
    }
    if (!/(?:^|\/)api\/client$/.test(statement.moduleSpecifier.text)) {
      continue;
    }
    const bindings = statement.importClause?.namedBindings;
    if (!bindings || !ts.isNamedImports(bindings)) {
      continue;
    }
    for (const element of bindings.elements) {
      if ((element.propertyName?.text ?? element.name.text) === "createApiClient") {
        names.add(element.name.text);
      }
    }
  }

  return names;
}

function componentOwnedTransportUses(file: SourceFile, clientMethods: ReadonlySet<string>): string[] {
  const uses = new Set<string>();
  const factoryNames = apiFactoryNames(file);

  function visit(node: ts.Node): void {
    if (ts.isCallExpression(node)) {
      const name = calledName(node.expression);
      if (name === "fetch" || name === "EventSource" || factoryNames.has(name ?? "")) {
        uses.add(name ?? "browser transport");
      }
      if (name && clientMethods.has(name)) {
        uses.add(name);
      }
    }
    if (ts.isNewExpression(node) && calledName(node.expression) === "EventSource") {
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
      modules.push(node.text.replaceAll("\\", "/"));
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

function componentTransportViolation(file: SourceFile, clientMethods: ReadonlySet<string>): string | null {
  if (!file.path.startsWith("src/") || ![".jsx", ".tsx"].includes(extname(file.path))) {
    return null;
  }
  const uses = componentOwnedTransportUses(file, clientMethods);
  return uses.length > 0
    ? `${file.path}: components must receive data through props or hooks, found ${uses.join(", ")}`
    : null;
}

function isMockOrDevModule(module: string): boolean {
  return /(?:^|\/)(?:mocks|dev)(?:\/|$)/.test(module);
}

function mswBoundaryViolation(file: SourceFile): string | null {
  const imports = importedModules(file);
  const importsMsw = imports.some((module) => module === "msw" || module.startsWith("msw/"));
  const importsMockHelper = imports.some(isMockOrDevModule);
  const isUnitTest = file.path.startsWith("tests/");
  const isMockDefinition = file.path.startsWith("src/dev/") || file.path.startsWith("src/mocks/");
  const isProduction = file.path.startsWith("src/") && !isMockDefinition;
  const isEndToEnd = file.path.startsWith("e2e/") || file.path.includes("playwright");

  if (importsMsw && !isUnitTest && !isMockDefinition) {
    return `${file.path}: MSW is restricted to isolated tests and development mock definitions`;
  }
  if (isProduction && importsMockHelper) {
    return `${file.path}: production modules must not import development mocks`;
  }
  if (isEndToEnd && (importsMsw || importsMockHelper)) {
    return `${file.path}: end-to-end qualification must use the real synthetic backend`;
  }
  return null;
}

describe("browser transport boundaries", () => {
  const files = sourceFiles(WEB_ROOT);
  const clientContract = files.find(({ path }) => path === "src/api/client.ts");
  if (!clientContract) {
    throw new Error("API client contract is missing");
  }
  const clientMethods = interfaceMethodNames(
    clientContract,
    new Set(["ApiClient", "RoomStreamTransport"]),
  );

  it("keeps browser and API transport calls out of components", () => {
    expect(files.map((file) => componentTransportViolation(file, clientMethods)).filter(Boolean)).toEqual([]);
  });

  it("rejects components that call browser transport directly", () => {
    const leakyComponent = {
      path: "src/components/LeakyRoom.tsx",
      source: "export function LeakyRoom() { window['fetch']('/rooms'); return new EventSource('/events'); }",
    };

    expect(componentTransportViolation(leakyComponent, clientMethods)).toContain("found fetch, EventSource");
  });

  it("rejects components that subscribe through a transport prop", () => {
    const subscribingComponent = {
      path: "src/components/SubscribingRoom.tsx",
      source: "export function Room({ transport }) { transport.subscribe('room_one', {}); return <main />; }",
    };

    expect(componentTransportViolation(subscribingComponent, clientMethods)).toContain("found subscribe");
  });

  it("rejects components that construct or call an API client", () => {
    const clientOwnedComponent = {
      path: "src/components/ClientOwnedRoom.tsx",
      source: [
        "import { createApiClient as makeClient } from '../api/client';",
        "export function Room() { const client = makeClient(); client.listRooms(); return <main />; }",
      ].join("\n"),
    };

    const violation = componentTransportViolation(clientOwnedComponent, clientMethods);
    expect(violation).toContain("makeClient");
    expect(violation).toContain("listRooms");
  });

  it("limits MSW to isolated tests and development mock definitions", () => {
    expect(files.map(mswBoundaryViolation).filter(Boolean)).toEqual([]);
  });

  it("rejects production entrypoints that start development mocks", () => {
    const mockedEntrypoint = {
      path: "src/main.tsx",
      source: "import { worker } from './mocks/browser'; worker.start();",
    };
    const isolatedTest = {
      path: "tests/mock-browser.test.ts",
      source: "import { worker } from '../src/mocks/browser';",
    };

    expect(mswBoundaryViolation(mockedEntrypoint)).toContain("must not import development mocks");
    expect(mswBoundaryViolation(isolatedTest)).toBeNull();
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
