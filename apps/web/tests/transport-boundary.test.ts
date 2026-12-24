import { readdirSync, readFileSync } from "node:fs";
import { dirname, extname, posix, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import ts from "typescript";
import { describe, expect, it } from "vitest";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const SOURCE_EXTENSIONS = [
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".ts",
  ".tsx",
  ".mts",
  ".cts",
] as const;
const SOURCE_EXTENSION_SET: ReadonlySet<string> = new Set(SOURCE_EXTENSIONS);
const IGNORED_DIRECTORIES = new Set(["dist", "node_modules"]);
const SAFE_COMPONENT_EXTERNAL_MODULES = ["react", "react-dom"] as const;
const SAFE_ENVIRONMENT_EXTERNAL_MODULES = ["react", "react-dom", "@playwright/test"] as const;
const SAFE_TEST_EXTERNAL_MODULES = [
  "node:",
  "react",
  "react-dom",
  "@testing-library/react",
  "typescript",
  "vitest",
] as const;
const TRANSPORT_BINDING = /(?:client|transport)$|^(?:request|eventSource)$/i;

interface SourceFile {
  readonly path: string;
  readonly source: string;
}

interface RuntimeImport {
  readonly specifier: string | null;
  readonly dynamic: boolean;
  readonly expression: string | null;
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
  const extension = extname(file.path);
  const scriptKind =
    extension === ".jsx"
      ? ts.ScriptKind.JSX
      : extension === ".js" || extension === ".mjs" || extension === ".cjs"
        ? ts.ScriptKind.JS
        : extension === ".tsx"
          ? ts.ScriptKind.TSX
          : ts.ScriptKind.TS;
  return ts.createSourceFile(file.path, file.source, ts.ScriptTarget.Latest, true, scriptKind);
}

function literalText(node: ts.Node | undefined): string | null {
  if (node && (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node))) {
    return node.text.replaceAll("\\", "/");
  }
  return null;
}

function propertyName(node: ts.Node | undefined): string | null {
  if (node && ts.isIdentifier(node)) {
    return node.text;
  }
  return literalText(node);
}

function interfaceMethodNames(file: SourceFile, interfaceNames: ReadonlySet<string>): ReadonlySet<string> {
  const methods = new Set<string>();

  function visit(node: ts.Node): void {
    if (ts.isInterfaceDeclaration(node) && interfaceNames.has(node.name.text)) {
      for (const member of node.members) {
        if (ts.isMethodSignature(member)) {
          const name = propertyName(member.name);
          if (name) {
            methods.add(name);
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

function isNamePosition(node: ts.Identifier): boolean {
  const parent = node.parent;
  return (
    (ts.isPropertyAccessExpression(parent) && parent.name === node) ||
    ((ts.isPropertyAssignment(parent) || ts.isMethodDeclaration(parent) || ts.isMethodSignature(parent)) &&
      parent.name === node) ||
    ((ts.isVariableDeclaration(parent) || ts.isParameter(parent) || ts.isBindingElement(parent)) &&
      parent.name === node) ||
    ts.isImportSpecifier(parent) ||
    ts.isExportSpecifier(parent) ||
    ts.isTypeReferenceNode(parent) ||
    ts.isInterfaceDeclaration(parent) ||
    ts.isTypeAliasDeclaration(parent)
  );
}

function rootIdentifier(expression: ts.Expression): string | null {
  let current = expression;
  while (
    ts.isPropertyAccessExpression(current) ||
    ts.isElementAccessExpression(current) ||
    ts.isParenthesizedExpression(current) ||
    ts.isAsExpression(current) ||
    ts.isNonNullExpression(current)
  ) {
    current = current.expression;
  }
  return ts.isIdentifier(current) ? current.text : null;
}

function browserGlobalAliases(file: SourceFile): ReadonlySet<string> {
  const aliases = new Set(["window", "globalThis", "self"]);
  const source = parse(file);
  let changed = true;

  while (changed) {
    changed = false;

    function record(name: ts.BindingName, initializer: ts.Expression | undefined): void {
      const initializerRoot = initializer ? rootIdentifier(initializer) : null;
      if (
        ts.isIdentifier(name) &&
        initializerRoot &&
        aliases.has(initializerRoot) &&
        !aliases.has(name.text)
      ) {
        aliases.add(name.text);
        changed = true;
      }
    }

    function visit(node: ts.Node): void {
      if (ts.isVariableDeclaration(node)) {
        record(node.name, node.initializer);
      } else if (
        ts.isBinaryExpression(node) &&
        node.operatorToken.kind === ts.SyntaxKind.EqualsToken &&
        ts.isIdentifier(node.left) &&
        aliases.has(rootIdentifier(node.right) ?? "") &&
        !aliases.has(node.left.text)
      ) {
        aliases.add(node.left.text);
        changed = true;
      }
      ts.forEachChild(node, visit);
    }

    visit(source);
  }

  return aliases;
}

function transportReferences(file: SourceFile, clientMethods: ReadonlySet<string>): string[] {
  const references = new Set<string>();
  const factoryNames = apiFactoryNames(file);
  const browserAliases = browserGlobalAliases(file);
  const forbiddenProperties = new Set([
    "fetch",
    "EventSource",
    "request",
    "subscribe",
    ...clientMethods,
    ...factoryNames,
  ]);

  function recordBinding(name: ts.BindingName): void {
    if (ts.isIdentifier(name)) {
      if (TRANSPORT_BINDING.test(name.text)) {
        references.add(`unresolved binding ${name.text}`);
      }
      return;
    }
    for (const element of name.elements) {
      if (ts.isOmittedExpression(element)) {
        continue;
      }
      const importedName = propertyName(element.propertyName) ?? propertyName(element.name);
      if (importedName && forbiddenProperties.has(importedName)) {
        references.add(importedName);
      }
      recordBinding(element.name);
    }
  }

  function visit(node: ts.Node): void {
    if (ts.isPropertyAccessExpression(node)) {
      if (forbiddenProperties.has(node.name.text)) {
        references.add(node.name.text);
      }
    } else if (ts.isElementAccessExpression(node)) {
      const name = literalText(node.argumentExpression);
      if (name && forbiddenProperties.has(name)) {
        references.add(name);
      } else if (!name && browserAliases.has(rootIdentifier(node.expression) ?? "")) {
        references.add("unresolved browser transport reference");
      }
    } else if (ts.isCallExpression(node)) {
      const referencesBrowserGlobal = node.arguments.some((argument) =>
        browserAliases.has(rootIdentifier(argument) ?? ""),
      );
      const referencedProperty = node.arguments
        .map((argument) => literalText(argument))
        .find((name) => name !== null && forbiddenProperties.has(name));
      if (referencesBrowserGlobal && referencedProperty) {
        references.add(referencedProperty);
      }
    } else if (ts.isIdentifier(node) && !isNamePosition(node)) {
      if (node.text === "fetch" || node.text === "EventSource" || factoryNames.has(node.text)) {
        references.add(node.text);
      }
    } else if (ts.isVariableDeclaration(node) || ts.isParameter(node)) {
      recordBinding(node.name);
    } else if (ts.isBindingElement(node)) {
      const name = propertyName(node.propertyName);
      if (name && forbiddenProperties.has(name)) {
        references.add(name);
      }
    } else if (
      ts.isPropertyAssignment(node) ||
      ts.isShorthandPropertyAssignment(node) ||
      ts.isMethodDeclaration(node)
    ) {
      const name = propertyName(node.name);
      if (name && forbiddenProperties.has(name)) {
        references.add(name);
      }
    } else if (ts.isTypeReferenceNode(node)) {
      const name = node.typeName.getText();
      if (name === "ApiClient" || name.endsWith("Transport")) {
        references.add(name);
      }
    }
    ts.forEachChild(node, visit);
  }

  visit(parse(file));
  return [...references];
}

function runtimeImports(file: SourceFile): RuntimeImport[] {
  const source = parse(file);
  const imports: RuntimeImport[] = [];

  function addStatic(node: ts.Expression | undefined): void {
    const specifier = literalText(node);
    if (specifier) {
      imports.push({ specifier, dynamic: false, expression: null });
    }
  }

  function addDynamic(node: ts.Expression | undefined): void {
    imports.push({
      specifier: literalText(node),
      dynamic: true,
      expression: node ? node.getText(source) : "<missing>",
    });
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
        addStatic(node.moduleSpecifier);
      }
    } else if (ts.isExportDeclaration(node)) {
      if (!node.isTypeOnly) {
        addStatic(node.moduleSpecifier);
      }
    } else if (ts.isCallExpression(node)) {
      const isDynamicImport = node.expression.kind === ts.SyntaxKind.ImportKeyword;
      const isRequire = ts.isIdentifier(node.expression) && node.expression.text === "require";
      if (isDynamicImport || isRequire) {
        addDynamic(node.arguments[0]);
      }
    }
    ts.forEachChild(node, visit);
  }

  visit(source);
  return imports;
}

function localImportBase(fromPath: string, module: string): string | null {
  if (module.startsWith(".")) {
    return posix.normalize(posix.join(posix.dirname(fromPath), module));
  }
  if (module.startsWith("@/")) {
    return posix.normalize(`src/${module.slice(2)}`);
  }
  if (/^\/(?:src|tests|e2e)\//.test(module)) {
    return posix.normalize(module.slice(1));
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
      : extension === ".mjs"
        ? [`${base.slice(0, -extension.length)}.mts`]
        : extension === ".cjs"
          ? [`${base.slice(0, -extension.length)}.cts`]
          : [];
  const candidates = extension
    ? [base, ...explicitTypeScriptCandidates]
    : [
        base,
        ...SOURCE_EXTENSIONS.map((candidateExtension) => `${base}${candidateExtension}`),
        ...SOURCE_EXTENSIONS.map((candidateExtension) => `${base}/index${candidateExtension}`),
      ];
  for (const candidate of candidates) {
    const file = filesByPath.get(candidate);
    if (file) {
      return file;
    }
  }
  return null;
}

function isMsw(module: string): boolean {
  return module === "msw" || module.startsWith("msw/");
}

function isRestrictedSupportPath(path: string): boolean {
  return path.startsWith("tests/") || path.startsWith("src/mocks/") || path.startsWith("src/dev/");
}

function isEndToEndPath(path: string): boolean {
  return path.startsWith("e2e/") || path.includes("playwright");
}

function isProductionPath(path: string): boolean {
  return path.startsWith("src/") && !path.startsWith("src/mocks/") && !path.startsWith("src/dev/");
}

function isTransportOwner(path: string): boolean {
  return path.startsWith("src/api/") || path.startsWith("src/hooks/");
}

function isHook(path: string): boolean {
  return path.startsWith("src/hooks/");
}

function isComponentSource(path: string): boolean {
  const componentLike =
    path.startsWith("src/components/") ||
    [".jsx", ".tsx"].includes(extname(path)) ||
    /(?:^|\/)(?:App|main)\.[cm]?[jt]s$/.test(path);
  return (
    path.startsWith("src/") &&
    componentLike &&
    !isHook(path) &&
    !path.startsWith("src/api/") &&
    !path.startsWith("src/mocks/") &&
    !path.startsWith("src/dev/")
  );
}

function isAllowedExternal(module: string, allowedModules: readonly string[]): boolean {
  return allowedModules.some(
    (allowed) =>
      module === allowed ||
      module.startsWith(`${allowed}/`) ||
      (allowed.endsWith(":") && module.startsWith(allowed)),
  );
}

function isSafeComponentExternal(module: string): boolean {
  return isAllowedExternal(module, SAFE_COMPONENT_EXTERNAL_MODULES);
}

function isCodeLikeLocalImport(module: string): boolean {
  const extension = extname(module);
  return extension === "" || SOURCE_EXTENSION_SET.has(extension);
}

function componentTransportViolation(file: SourceFile, clientMethods: ReadonlySet<string>): string | null {
  if (!isComponentSource(file.path)) {
    return null;
  }
  const references = transportReferences(file, clientMethods);
  return references.length > 0
    ? `${file.path}: components must receive data through props or hooks, found ${references.join(", ")}`
    : null;
}

function componentOwnershipViolation(
  root: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  clientMethods: ReadonlySet<string>,
): string | null {
  if (!isComponentSource(root.path)) {
    return null;
  }

  const pending: Array<{ file: SourceFile; chain: string[] }> = [{ file: root, chain: [root.path] }];
  const visited = new Set<string>();

  while (pending.length > 0) {
    const current = pending.pop();
    if (!current || visited.has(current.file.path)) {
      continue;
    }
    visited.add(current.file.path);

    const references = transportReferences(current.file, clientMethods);
    if (references.length > 0) {
      return `${root.path}: non-hook chain ${current.chain.join(" -> ")} owns ${references.join(", ")}`;
    }

    for (const importedModule of runtimeImports(current.file)) {
      const module = importedModule.specifier;
      if (!module) {
        return `${root.path}: unresolved runtime import ${importedModule.expression ?? "<unknown>"}`;
      }
      if (isMsw(module)) {
        return `${root.path}: component chain reaches ${module}`;
      }

      const base = localImportBase(current.file.path, module);
      const imported = resolveLocalImport(current.file.path, module, filesByPath);
      if (base === ".." || base?.startsWith("../")) {
        return `${root.path}: local import escapes the browser package (${module})`;
      }
      if (!base) {
        if (!isSafeComponentExternal(module)) {
          return `${root.path}: unaudited external runtime import ${module}`;
        }
        continue;
      }
      if (isRestrictedSupportPath(imported?.path ?? base)) {
        return `${root.path}: component chain enters test/dev code at ${imported?.path ?? base}`;
      }
      if (!imported) {
        if (importedModule.dynamic && isCodeLikeLocalImport(module)) {
          return `${root.path}: unresolved local runtime import ${module}`;
        }
        continue;
      }
      if (imported.path.startsWith("src/api/")) {
        return `${root.path}: components must not import API modules (${imported.path})`;
      }
      if (isHook(imported.path)) {
        continue;
      }
      pending.push({ file: imported, chain: [...current.chain, imported.path] });
    }
  }

  return null;
}

function environmentImportViolation(
  root: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  clientMethods: ReadonlySet<string>,
): string | null {
  const production = isProductionPath(root.path);
  const endToEnd = isEndToEndPath(root.path);
  if (!production && !endToEnd) {
    return null;
  }

  const pending: Array<{ file: SourceFile; chain: string[] }> = [{ file: root, chain: [root.path] }];
  const visited = new Set<string>();

  while (pending.length > 0) {
    const current = pending.pop();
    if (!current || visited.has(current.file.path)) {
      continue;
    }
    visited.add(current.file.path);

    const references = transportReferences(current.file, clientMethods);
    const ownsTransport = isTransportOwner(current.file.path);
    if (references.length > 0 && (endToEnd || !ownsTransport)) {
      return `${root.path}: import chain ${current.chain.join(" -> ")} reaches ${references.join(", ")}`;
    }

    for (const importedModule of runtimeImports(current.file)) {
      const module = importedModule.specifier;
      if (!module) {
        return `${root.path}: unresolved runtime import ${importedModule.expression ?? "<unknown>"}`;
      }
      if (isMsw(module)) {
        return `${root.path}: import chain ${current.chain.join(" -> ")} reaches ${module}`;
      }

      const base = localImportBase(current.file.path, module);
      const imported = resolveLocalImport(current.file.path, module, filesByPath);
      if (base === ".." || base?.startsWith("../")) {
        return `${root.path}: local import escapes the browser package (${module})`;
      }
      if (!base) {
        if (!isAllowedExternal(module, SAFE_ENVIRONMENT_EXTERNAL_MODULES)) {
          return `${root.path}: unaudited external runtime import ${module}`;
        }
        continue;
      }
      const importedPath = imported?.path ?? base;
      if (importedPath && isRestrictedSupportPath(importedPath)) {
        return `${root.path}: import chain ${[...current.chain, importedPath].join(" -> ")} enters test/dev code`;
      }
      if (!imported) {
        if (importedModule.dynamic && base && isCodeLikeLocalImport(module)) {
          return `${root.path}: unresolved local runtime import ${module}`;
        }
        continue;
      }
      pending.push({ file: imported, chain: [...current.chain, imported.path] });
    }
  }

  return null;
}

function componentRenderAliases(file: SourceFile): ReadonlySet<string> {
  const aliases = new Set<string>();
  for (const statement of parse(file).statements) {
    if (
      !ts.isImportDeclaration(statement) ||
      literalText(statement.moduleSpecifier) !== "@testing-library/react"
    ) {
      continue;
    }
    const bindings = statement.importClause?.namedBindings;
    if (!bindings || !ts.isNamedImports(bindings)) {
      continue;
    }
    for (const element of bindings.elements) {
      if ((element.propertyName?.text ?? element.name.text) === "render") {
        aliases.add(element.name.text);
      }
    }
  }
  return aliases;
}

function isIsolatedComponentTest(file: SourceFile): boolean {
  if (!/^tests\/.*\.(?:test|spec)\.tsx$/.test(file.path)) {
    return false;
  }
  const renderAliases = componentRenderAliases(file);
  let rendersComponent = false;

  function visit(node: ts.Node): void {
    if (
      ts.isCallExpression(node) &&
      ts.isIdentifier(node.expression) &&
      renderAliases.has(node.expression.text)
    ) {
      const rendered = node.arguments[0];
      if (
        rendered &&
        (ts.isJsxElement(rendered) ||
          ts.isJsxSelfClosingElement(rendered) ||
          ts.isJsxFragment(rendered))
      ) {
        rendersComponent = true;
      }
    }
    ts.forEachChild(node, visit);
  }

  visit(parse(file));
  return rendersComponent;
}

function directMswViolation(file: SourceFile): string | null {
  const importsMsw = runtimeImports(file).some(
    ({ specifier }) => specifier !== null && isMsw(specifier),
  );
  if (importsMsw && !isIsolatedComponentTest(file)) {
    return `${file.path}: MSW is allowed only inside isolated component tests that call render()`;
  }
  return null;
}

function testMswReachabilityViolation(
  root: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
): string | null {
  if (!root.path.startsWith("tests/")) {
    return null;
  }
  const componentTest = isIsolatedComponentTest(root);
  const pending: Array<{ file: SourceFile; chain: string[] }> = [{ file: root, chain: [root.path] }];
  const visited = new Set<string>();

  while (pending.length > 0) {
    const current = pending.pop();
    if (!current || visited.has(current.file.path)) {
      continue;
    }
    visited.add(current.file.path);

    for (const importedModule of runtimeImports(current.file)) {
      const module = importedModule.specifier;
      if (!module) {
        return `${root.path}: unresolved runtime import ${importedModule.expression ?? "<unknown>"}`;
      }
      if (isMsw(module)) {
        if (componentTest && current.file.path === root.path) {
          continue;
        }
        return `${root.path}: test import chain ${current.chain.join(" -> ")} reaches ${module}`;
      }
      const base = localImportBase(current.file.path, module);
      const imported = resolveLocalImport(current.file.path, module, filesByPath);
      if (!base) {
        if (!isAllowedExternal(module, SAFE_TEST_EXTERNAL_MODULES)) {
          return `${root.path}: unaudited test helper runtime import ${module}`;
        }
        continue;
      }
      if (base === ".." || base?.startsWith("../")) {
        return `${root.path}: test helper import escapes the browser package (${module})`;
      }
      if (base && !imported && isCodeLikeLocalImport(module)) {
        return `${root.path}: unresolved test helper import ${module}`;
      }
      if (imported) {
        pending.push({ file: imported, chain: [...current.chain, imported.path] });
      }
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

  it("keeps components transport-free and limits ownership to hooks/API modules", () => {
    expect(files.map((file) => componentTransportViolation(file, clientMethods)).filter(Boolean)).toEqual([]);
    expect(
      files.map((file) => componentOwnershipViolation(file, filesByPath, clientMethods)).filter(Boolean),
    ).toEqual([]);
    expect(
      files.map((file) => environmentImportViolation(file, filesByPath, clientMethods)).filter(Boolean),
    ).toEqual([]);
  });

  it("rejects direct, aliased, object-property and unresolved component transport references", () => {
    const mutations: SourceFile[] = [
      {
        path: "src/components/DirectRoom.tsx",
        source: "export function Room() { window.fetch('/rooms'); return new EventSource('/events'); }",
      },
      {
        path: "src/components/AliasedRoom.tsx",
        source: "export function Room() { const request = window.fetch.bind(window); request('/rooms'); return <main />; }",
      },
      {
        path: "src/components/ObjectRoom.tsx",
        source: "export function Room() { const transport = { request: window.fetch }; transport.request('/rooms'); return <main />; }",
      },
      {
        path: "src/components/ComputedRoom.tsx",
        source: "export function Room({ keyName }) { const request = window[keyName]; request('/rooms'); return <main />; }",
      },
      {
        path: "src/components/GlobalAliasRoom.tsx",
        source: "export function Room({ keyName }) { const browser = window; const invoke = browser[keyName]; invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/ReflectRoom.tsx",
        source: "export function Room() { const invoke = Reflect.get(window, 'fetch'); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/SubscribingRoom.tsx",
        source: "export function Room({ transport }) { transport.subscribe('room_one', {}); return <main />; }",
      },
    ];

    for (const mutation of mutations) {
      expect(componentTransportViolation(mutation, clientMethods), mutation.path).not.toBeNull();
    }
  });

  it("rejects direct and wrapped API ownership outside hooks", () => {
    const directComponent = {
      path: "src/components/DirectApiRoom.tsx",
      source: "import { createApiClient } from '../api/client'; export function Room() { return <main />; }",
    };
    const wrappedComponent = {
      path: "src/components/WrappedApiRoom.tsx",
      source: "import { loadRooms } from '../data/roomGateway'; export function Room() { loadRooms(); return <main />; }",
    };
    const wrapper = {
      path: "src/data/roomGateway.ts",
      source: "import { createApiClient } from '../api/client'; export const loadRooms = () => createApiClient().listRooms();",
    };
    const graph = fileGraph([...files, directComponent, wrappedComponent, wrapper]);

    expect(componentOwnershipViolation(directComponent, graph, clientMethods)).toContain("src/api/client.ts");
    expect(componentOwnershipViolation(wrappedComponent, graph, clientMethods)).toContain("roomGateway.ts");
  });

  it("allows components to cross the transport boundary only through hooks", () => {
    const component = {
      path: "src/components/HookRoom.tsx",
      source: "import { useRooms } from '../hooks/useRooms'; export function Room() { useRooms(); return <main />; }",
    };
    const hook = {
      path: "src/hooks/useRooms.ts",
      source: "import { createApiClient } from '../api/client'; export const useRooms = () => createApiClient().listRooms();",
    };
    const graph = fileGraph([...files, component, hook]);

    expect(componentOwnershipViolation(component, graph, clientMethods)).toBeNull();
  });

  it("rejects production and e2e test/dev/mock chains and transport helpers", () => {
    const productionEntry = {
      path: "src/main.tsx",
      source: "import '../tests/support/mockApi';",
    };
    const testHelper = {
      path: "tests/support/mockApi.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const e2eEntry = {
      path: "e2e/rooms.spec.ts",
      source: "import './support/transport';",
    };
    const e2eHelper = {
      path: "e2e/support/transport.ts",
      source: "const request = window.fetch.bind(window); request('/rooms');",
    };
    const externalWrapper = {
      path: "e2e/external-wrapper.spec.ts",
      source: "import 'unreviewed-mock-wrapper';",
    };
    const graph = fileGraph([
      ...files,
      productionEntry,
      testHelper,
      e2eEntry,
      e2eHelper,
      externalWrapper,
    ]);

    expect(environmentImportViolation(productionEntry, graph, clientMethods)).toContain("tests/support");
    expect(environmentImportViolation(e2eEntry, graph, clientMethods)).toContain("fetch");
    expect(environmentImportViolation(externalWrapper, graph, clientMethods)).toContain(
      "unaudited external runtime import",
    );
  });

  it("handles template dynamic imports and fails closed on unresolved runtime imports", () => {
    const staticTemplate = {
      path: "src/main.tsx",
      source: "void import(`../tests/msw-helper`);",
    };
    const interpolatedTemplate = {
      path: "src/main.tsx",
      source: "const name = 'msw-helper'; void import(`../tests/${name}`);",
    };
    const identifierImport = {
      path: "e2e/rooms.spec.ts",
      source: "const target = '../tests/msw-helper'; void import(target);",
    };
    const helper = {
      path: "tests/msw-helper.ts",
      source: "void import(`msw/node`);",
    };
    const directDynamicMsw = {
      path: "e2e/dynamic-msw.spec.ts",
      source: "void import(`msw/node`);",
    };
    const dynamicMock = {
      path: "src/main.tsx",
      source: "void import(`./mocks/browser`);",
    };
    const dynamicDev = {
      path: "e2e/dev-helper.spec.ts",
      source: "void import(`../src/dev/mockApi`);",
    };
    const graph = fileGraph([
      ...files,
      staticTemplate,
      interpolatedTemplate,
      identifierImport,
      helper,
      directDynamicMsw,
      dynamicMock,
      dynamicDev,
    ]);

    expect(environmentImportViolation(staticTemplate, graph, clientMethods)).toContain("tests/msw-helper.ts");
    expect(environmentImportViolation(directDynamicMsw, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(dynamicMock, graph, clientMethods)).toContain("src/mocks/browser");
    expect(environmentImportViolation(dynamicDev, graph, clientMethods)).toContain("src/dev/mockApi");
    expect(environmentImportViolation(interpolatedTemplate, graph, clientMethods)).toContain(
      "unresolved runtime import",
    );
    expect(environmentImportViolation(identifierImport, graph, clientMethods)).toContain(
      "unresolved runtime import",
    );
  });

  it("allows MSW only in component tests that render components", () => {
    expect(files.map(directMswViolation).filter(Boolean)).toEqual([]);
    expect(
      files.map((file) => testMswReachabilityViolation(file, filesByPath)).filter(Boolean),
    ).toEqual([]);

    const allowedComponentTest = {
      path: "tests/room.test.tsx",
      source: "import { render } from '@testing-library/react'; import { setupServer } from 'msw/node'; render(<main />); setupServer();",
    };
    const nonComponentTest = {
      path: "tests/transport.test.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const noRenderTest = {
      path: "tests/room.test.tsx",
      source: "import { setupServer } from 'msw/node'; const fixture = <main />; setupServer();",
    };

    expect(directMswViolation(allowedComponentTest)).toBeNull();
    expect(directMswViolation(nonComponentTest)).toContain("isolated component tests");
    expect(directMswViolation(noRenderTest)).toContain("isolated component tests");
  });

  it("rejects component and non-component test helpers that transitively reach MSW", () => {
    const componentTest = {
      path: "tests/room.test.tsx",
      source: "import { render } from '@testing-library/react'; import './support/msw-helper'; render(<main />);",
    };
    const nonComponentTest = {
      path: "tests/transport.test.ts",
      source: "import './support/msw-helper';",
    };
    const helper = {
      path: "tests/support/msw-helper.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const graph = fileGraph([...files, componentTest, nonComponentTest, helper]);

    expect(testMswReachabilityViolation(componentTest, graph)).toContain("msw/node");
    expect(testMswReachabilityViolation(nonComponentTest, graph)).toContain("msw/node");
    expect(directMswViolation(helper)).toContain("isolated component tests");
  });
});
