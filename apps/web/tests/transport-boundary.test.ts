import { readdirSync, readFileSync } from "node:fs";
import { dirname, extname, posix, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import ts from "typescript";
import { describe, expect, it } from "vitest";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const SOURCE_EXTENSIONS = [".js", ".jsx", ".ts", ".tsx"] as const;
const SOURCE_EXTENSION_SET: ReadonlySet<string> = new Set(SOURCE_EXTENSIONS);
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
      } else if (entry.isFile() && SOURCE_EXTENSION_SET.has(extname(entry.name))) {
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

function unwrapExpression(expression: ts.Expression): ts.Expression {
  if (
    ts.isParenthesizedExpression(expression) ||
    ts.isAsExpression(expression) ||
    ts.isTypeAssertionExpression(expression) ||
    ts.isNonNullExpression(expression)
  ) {
    return unwrapExpression(expression.expression);
  }
  return expression;
}

function transportReferenceKind(
  expression: ts.Expression,
  aliases: ReadonlyMap<string, string>,
  factoryNames: ReadonlySet<string>,
  clientMethods: ReadonlySet<string>,
): string | null {
  const unwrapped = unwrapExpression(expression);
  if (ts.isIdentifier(unwrapped)) {
    if (unwrapped.text === "fetch" || unwrapped.text === "EventSource") {
      return unwrapped.text;
    }
    if (factoryNames.has(unwrapped.text)) {
      return unwrapped.text;
    }
    return aliases.get(unwrapped.text) ?? null;
  }
  if (ts.isCallExpression(unwrapped)) {
    return transportReferenceKind(unwrapped.expression, aliases, factoryNames, clientMethods);
  }
  if (ts.isPropertyAccessExpression(unwrapped) || ts.isElementAccessExpression(unwrapped)) {
    const name = calledName(unwrapped);
    if (name === "fetch" || name === "EventSource" || (name && clientMethods.has(name))) {
      return name;
    }
    if (name === "bind" || name === "call" || name === "apply") {
      return transportReferenceKind(unwrapped.expression, aliases, factoryNames, clientMethods);
    }
  }
  return null;
}

function transportAliases(
  file: SourceFile,
  factoryNames: ReadonlySet<string>,
  clientMethods: ReadonlySet<string>,
): ReadonlyMap<string, string> {
  const source = parse(file);
  const aliases = new Map<string, string>();

  let changed = true;
  while (changed) {
    changed = false;

    function record(name: string, kind: string | null): void {
      if (kind && !aliases.has(name)) {
        aliases.set(name, kind);
        changed = true;
      }
    }

    function visit(node: ts.Node): void {
      if (ts.isVariableDeclaration(node) && node.initializer) {
        if (ts.isIdentifier(node.name)) {
          record(
            node.name.text,
            transportReferenceKind(node.initializer, aliases, factoryNames, clientMethods),
          );
        } else if (ts.isObjectBindingPattern(node.name)) {
          for (const element of node.name.elements) {
            const propertyName = element.propertyName && calledName(element.propertyName as ts.Expression);
            const localName = ts.isIdentifier(element.name) ? element.name.text : null;
            const kind = propertyName ?? localName;
            if (
              localName &&
              kind &&
              (kind === "fetch" || kind === "EventSource" || clientMethods.has(kind))
            ) {
              record(localName, kind);
            }
          }
        }
      } else if (
        ts.isBinaryExpression(node) &&
        node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
        ts.isIdentifier(node.left)
      ) {
        record(
          node.left.text,
          transportReferenceKind(node.right, aliases, factoryNames, clientMethods),
        );
      }
      ts.forEachChild(node, visit);
    }

    visit(source);
    if (!changed) {
      break;
    }
  }

  return aliases;
}

function ownedTransportUses(
  file: SourceFile,
  factoryNames: ReadonlySet<string>,
  clientMethods: ReadonlySet<string>,
): string[] {
  const uses = new Set<string>();
  const aliases = transportAliases(file, factoryNames, clientMethods);

  function visit(node: ts.Node): void {
    if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
      const kind = transportReferenceKind(node.expression, aliases, factoryNames, clientMethods);
      if (kind) {
        uses.add(kind);
      }
    }
    ts.forEachChild(node, visit);
  }

  visit(parse(file));
  return [...uses];
}

function componentOwnedTransportUses(file: SourceFile, clientMethods: ReadonlySet<string>): string[] {
  return ownedTransportUses(file, apiFactoryNames(file), clientMethods);
}

function browserTransportUses(file: SourceFile): string[] {
  return ownedTransportUses(file, new Set(), new Set()).filter(
    (kind) => kind === "fetch" || kind === "EventSource",
  );
}

function runtimeImportedModules(file: SourceFile): string[] {
  const modules: string[] = [];

  function addModule(node: ts.Expression | undefined): void {
    if (node && ts.isStringLiteral(node)) {
      modules.push(node.text.replaceAll("\\", "/"));
    }
  }

  function visit(node: ts.Node): void {
    if (ts.isImportDeclaration(node)) {
      const clause = node.importClause;
      const namedBindings = clause?.namedBindings;
      const onlyNamedTypes =
        !clause?.name &&
        namedBindings &&
        ts.isNamedImports(namedBindings) &&
        namedBindings.elements.length > 0 &&
        namedBindings.elements.every((element) => element.isTypeOnly);
      if (!clause?.isTypeOnly && !onlyNamedTypes) {
        addModule(node.moduleSpecifier);
      }
    } else if (ts.isExportDeclaration(node)) {
      if (!node.isTypeOnly) {
        addModule(node.moduleSpecifier);
      }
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

function localImportBase(fromPath: string, module: string): string | null {
  if (module.startsWith(".")) {
    return posix.normalize(posix.join(posix.dirname(fromPath), module));
  }
  if (module.startsWith("@/")) {
    return `src/${module.slice(2)}`;
  }
  if (/^(?:src|tests|e2e)\//.test(module)) {
    return posix.normalize(module);
  }
  return null;
}

function resolveLocalImport(
  fromPath: string,
  module: string,
  filesByPath: ReadonlyMap<string, SourceFile>,
): SourceFile | null {
  const base = localImportBase(fromPath, module);
  if (!base) {
    return null;
  }
  const extension = extname(base);
  const explicitTypeScriptCandidates =
    extension === ".js" || extension === ".jsx"
      ? [
          `${base.slice(0, -extension.length)}.ts`,
          `${base.slice(0, -extension.length)}.tsx`,
        ]
      : [];
  const candidates = extension
    ? [base, ...explicitTypeScriptCandidates]
    : [
        base,
        ...SOURCE_EXTENSIONS.map((extension) => `${base}${extension}`),
        ...SOURCE_EXTENSIONS.map((extension) => `${base}/index${extension}`),
      ];
  for (const candidate of candidates) {
    const file = filesByPath.get(candidate);
    if (file) {
      return file;
    }
  }
  return null;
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

function isRestrictedSupportPath(path: string): boolean {
  return path.startsWith("tests/") || path.startsWith("src/mocks/") || path.startsWith("src/dev/");
}

function isEndToEndPath(path: string): boolean {
  return path.startsWith("e2e/") || path.includes("playwright");
}

function isProductionConsumer(path: string): boolean {
  return (
    path.startsWith("src/") &&
    !path.startsWith("src/mocks/") &&
    !path.startsWith("src/dev/")
  );
}

function isTransportOwner(path: string): boolean {
  return path.startsWith("src/api/") || path.startsWith("src/hooks/");
}

function mswBoundaryViolation(file: SourceFile): string | null {
  const imports = runtimeImportedModules(file);
  const importsMsw = imports.some((module) => module === "msw" || module.startsWith("msw/"));
  const importsMockHelper = imports.some(isMockOrDevModule);
  const isUnitTest = file.path.startsWith("tests/");
  const isMockDefinition = file.path.startsWith("src/dev/") || file.path.startsWith("src/mocks/");
  const isProduction = file.path.startsWith("src/") && !isMockDefinition;
  const isEndToEnd = isEndToEndPath(file.path);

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

function importGraphViolation(
  root: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
): string | null {
  const production = isProductionConsumer(root.path);
  const endToEnd = isEndToEndPath(root.path);
  if (!production && !endToEnd) {
    return null;
  }

  const pending: Array<{
    file: SourceFile;
    chain: string[];
    allowOwnedTransport: boolean;
  }> = [{
    file: root,
    chain: [root.path],
    allowOwnedTransport: production && isTransportOwner(root.path),
  }];
  const visited = new Set<string>();

  while (pending.length > 0) {
    const current = pending.pop();
    if (!current || visited.has(current.file.path)) {
      continue;
    }
    visited.add(current.file.path);

    const browserUses = browserTransportUses(current.file);
    if (!current.allowOwnedTransport && browserUses.length > 0) {
      return `${root.path}: import chain ${current.chain.join(" -> ")} reaches ${browserUses.join(", ")}`;
    }

    for (const module of runtimeImportedModules(current.file)) {
      if (module === "msw" || module.startsWith("msw/")) {
        return `${root.path}: import chain ${current.chain.join(" -> ")} reaches ${module}`;
      }

      const unresolvedPath = localImportBase(current.file.path, module);
      const imported = resolveLocalImport(current.file.path, module, filesByPath);
      const importedPath = imported?.path ?? unresolvedPath;
      if (importedPath && isRestrictedSupportPath(importedPath)) {
        return `${root.path}: import chain ${[...current.chain, importedPath].join(" -> ")} enters test/dev code`;
      }
      if (!imported) {
        continue;
      }
      pending.push({
        file: imported,
        chain: [...current.chain, imported.path],
        allowOwnedTransport: production && isTransportOwner(imported.path),
      });
    }
  }

  return null;
}

function fileGraph(files: readonly SourceFile[]): ReadonlyMap<string, SourceFile> {
  return new Map(files.map((file) => [file.path, file]));
}

describe("browser transport boundaries", () => {
  const files = sourceFiles(WEB_ROOT);
  const filesByPath = fileGraph(files);
  const clientContract = filesByPath.get("src/api/client.ts");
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

  it("rejects components that invoke aliased browser transport", () => {
    const aliasedComponent = {
      path: "src/components/AliasedRoom.tsx",
      source: [
        "export function Room() {",
        "  const request = window.fetch.bind(window);",
        "  request('/api/v1/rooms');",
        "  return <main />;",
        "}",
      ].join("\n"),
    };

    expect(componentTransportViolation(aliasedComponent, clientMethods)).toContain("found fetch");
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

  it("keeps production and end-to-end import graphs isolated from mocks and transport helpers", () => {
    expect(files.map((file) => importGraphViolation(file, filesByPath)).filter(Boolean)).toEqual([]);
  });

  it("rejects production and end-to-end imports of test helper chains", () => {
    const productionEntry = {
      path: "src/main.tsx",
      source: "import '../tests/support/mockApi';",
    };
    const productionHelper = {
      path: "tests/support/mockApi.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const e2eEntry = {
      path: "e2e/rooms.spec.ts",
      source: "import '../tests/msw-helper';",
    };
    const e2eHelper = {
      path: "tests/msw-helper.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const graph = fileGraph([...files, productionEntry, productionHelper, e2eEntry, e2eHelper]);

    expect(importGraphViolation(productionEntry, graph)).toContain("tests/support/mockApi.ts");
    expect(importGraphViolation(e2eEntry, graph)).toContain("tests/msw-helper.ts");
  });

  it("rejects neutral helper chains that reach MSW or browser transport", () => {
    const productionEntry = {
      path: "src/main.tsx",
      source: "import './support/bootstrap';",
    };
    const productionBridge = {
      path: "src/support/bootstrap.ts",
      source: "import './mockApi';",
    };
    const productionTransport = {
      path: "src/support/mockApi.ts",
      source: "const request = window.fetch.bind(window); request('/api/v1/rooms');",
    };
    const e2eEntry = {
      path: "e2e/rooms.spec.ts",
      source: "import './support/mockApi';",
    };
    const e2eTransport = {
      path: "e2e/support/mockApi.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const graph = fileGraph([
      ...files,
      productionEntry,
      productionBridge,
      productionTransport,
      e2eEntry,
      e2eTransport,
    ]);

    expect(importGraphViolation(productionEntry, graph)).toContain("src/support/mockApi.ts");
    expect(importGraphViolation(e2eEntry, graph)).toContain("msw/node");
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
