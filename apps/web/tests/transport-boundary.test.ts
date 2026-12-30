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
  ".d.ts", // Type-only imports include the generated OpenAPI schema.
] as const;
const SOURCE_EXTENSION_SET: ReadonlySet<string> = new Set(SOURCE_EXTENSIONS);
const IGNORED_DIRECTORIES = new Set(["dist", "node_modules"]);
// The pinned Marked lexer is local and has no dependencies. MessageBody
// renders a closed set of React elements, never parser-generated HTML.
const SAFE_COMPONENT_EXTERNAL_MODULES = ["react", "react-dom", "marked"] as const;
const SAFE_PRODUCTION_EXTERNAL_MODULES = SAFE_COMPONENT_EXTERNAL_MODULES;
const SAFE_END_TO_END_EXTERNAL_MODULES = [
  "@playwright/test",
  "@axe-core/playwright",
  "node:child_process",
  "node:fs",
  "node:path",
  // Read the Rust fixture’s private stdin pipe and cancel its bounded wait.
  "node:readline",
  "node:timers/promises",
] as const;
const SAFE_VITE_CONFIG_EXTERNAL_MODULES = ["vite", "@vitejs/plugin-react"] as const;
const SAFE_TEST_EXTERNAL_MODULES = [
  "node:",
  ...SAFE_COMPONENT_EXTERNAL_MODULES,
  "@testing-library/react",
  "typescript",
  "vitest",
] as const;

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
      } else if (
        entry.isFile() &&
        (SOURCE_EXTENSION_SET.has(extname(entry.name)) || entry.name === "index.html")
      ) {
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

const parsedSourceCache = new WeakMap<
  SourceFile,
  { readonly path: string; readonly source: string; readonly ast: ts.SourceFile }
>();

function parse(file: SourceFile): ts.SourceFile {
  const cached = parsedSourceCache.get(file);
  if (cached && cached.path === file.path && cached.source === file.source) {
    return cached.ast;
  }
  const extension = extname(file.path);
  const scriptKind =
    extension === ".jsx"
      ? ts.ScriptKind.JSX
      : extension === ".js" || extension === ".mjs" || extension === ".cjs"
        ? ts.ScriptKind.JS
        : extension === ".tsx"
          ? ts.ScriptKind.TSX
          : ts.ScriptKind.TS;
  const ast = ts.createSourceFile(file.path, file.source, ts.ScriptTarget.Latest, true, scriptKind);
  parsedSourceCache.set(file, { path: file.path, source: file.source, ast });
  return ast;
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

function bindingIdentifiers(name: ts.BindingName): string[] {
  if (ts.isIdentifier(name)) {
    return [name.text];
  }
  const identifiers: string[] = [];
  for (const element of name.elements) {
    if (!ts.isOmittedExpression(element)) {
      identifiers.push(...bindingIdentifiers(element.name));
    }
  }
  return identifiers;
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

function directReturnExpressions(body: ts.Block): readonly ts.Expression[] {
  const expressions: ts.Expression[] = [];

  function visit(node: ts.Node): void {
    if (node !== body && ts.isFunctionLike(node)) {
      return;
    }
    if (ts.isReturnStatement(node) && node.expression) {
      expressions.push(node.expression);
      return;
    }
    ts.forEachChild(node, visit);
  }

  visit(body);
  return expressions;
}

function browserGlobalAliases(file: SourceFile): ReadonlySet<string> {
  const aliases = new Set([
    "window",
    "globalThis",
    "self",
    "navigator",
    "document",
    "top",
    "parent",
    "frames",
    "opener",
  ]);
  const factories = new Set<string>();
  const identityFactories = new Set<string>();
  const source = parse(file);
  let changed = true;

  function producesBrowserGlobal(expression: ts.Expression): boolean {
    const unwrapped = unwrapExpression(expression);
    const accessPath = loaderAccessPath(unwrapped);
    let currentPath = accessPath;
    while (currentPath) {
      if (aliases.has(currentPath)) {
        return true;
      }
      const separator = currentPath.lastIndexOf(".");
      currentPath = separator < 0 ? null : currentPath.slice(0, separator);
    }
    if (ts.isNewExpression(unwrapped)) {
      const constructorName = loaderAccessPath(unwrapped.expression)?.split(".").at(-1);
      if (
        ((constructorName === "Set" || constructorName === "WeakSet") &&
          (unwrapped.arguments ?? []).some((argument) =>
            nodeReferencesBrowserAlias(argument, aliases),
          )) ||
        (constructorName === "Proxy" &&
          Boolean(
            unwrapped.arguments?.[0] &&
              nodeReferencesBrowserAlias(unwrapped.arguments[0], aliases),
          ))
      ) {
        return true;
      }
    }
    if (ts.isPropertyAccessExpression(unwrapped) || ts.isElementAccessExpression(unwrapped)) {
      const name = ts.isPropertyAccessExpression(unwrapped)
        ? unwrapped.name.text
        : literalText(unwrapped.argumentExpression);
      return (
        (name === "defaultView" &&
          expressionReferencesBrowserAlias(unwrapped.expression, aliases)) ||
        expressionReferencesBrowserAlias(unwrapped.expression, aliases)
      );
    }
    if (ts.isCallExpression(unwrapped)) {
      const calleeExpression = unwrapExpression(unwrapped.expression);
      if (ts.isPropertyAccessExpression(calleeExpression) || ts.isElementAccessExpression(calleeExpression)) {
        const object = unwrapExpression(calleeExpression.expression);
        const memberName = ts.isPropertyAccessExpression(calleeExpression)
          ? calleeExpression.name.text
          : literalText(calleeExpression.argumentExpression);
        if (
          memberName &&
          ts.isObjectLiteralExpression(object) &&
          objectMethodReturnsBrowserGlobal(object, memberName)
        ) {
          return true;
        }
      }
      const callee = loaderAccessPath(unwrapped.expression);
      if (callee && factories.has(callee)) {
        return true;
      }
      if (
        callee &&
        identityFactories.has(callee) &&
        unwrapped.arguments.some((argument) => nodeReferencesBrowserAlias(argument, aliases))
      ) {
        return true;
      }
      return (
        ((callee === "Object" || callee === "Object.assign" || callee === "Object.create") &&
          unwrapped.arguments.some((argument) =>
            nodeReferencesBrowserAlias(argument, aliases),
          )) ||
        (callee === "Proxy.revocable" &&
          Boolean(
            unwrapped.arguments[0] && nodeReferencesBrowserAlias(unwrapped.arguments[0], aliases),
          ))
      );
    }
    return false;
  }

  function functionReturnsBrowserGlobal(
    declaration:
      | ts.FunctionDeclaration
      | ts.FunctionExpression
      | ts.ArrowFunction
      | ts.MethodDeclaration,
  ): boolean {
    if (!declaration.body) {
      return false;
    }
    if (ts.isArrowFunction(declaration) && !ts.isBlock(declaration.body)) {
      return producesBrowserGlobal(declaration.body);
    }
    let found = false;
    function visit(node: ts.Node): void {
      if (found) {
        return;
      }
      if (node !== declaration && ts.isFunctionLike(node)) {
        return;
      }
      if (ts.isReturnStatement(node) && node.expression && producesBrowserGlobal(node.expression)) {
        found = true;
        return;
      }
      ts.forEachChild(node, visit);
    }
    visit(declaration);
    return found;
  }

  function functionReturnsParameter(
    declaration:
      | ts.FunctionDeclaration
      | ts.FunctionExpression
      | ts.ArrowFunction
      | ts.MethodDeclaration,
  ): boolean {
    const parameterNames = new Set(
      declaration.parameters.flatMap((parameter) => bindingIdentifiers(parameter.name)),
    );
    if (parameterNames.size === 0 || !declaration.body) {
      return false;
    }
    const returnsParameter = (expression: ts.Expression): boolean => {
      const value = unwrapExpression(expression);
      return ts.isIdentifier(value) && parameterNames.has(value.text);
    };
    if (ts.isArrowFunction(declaration) && !ts.isBlock(declaration.body)) {
      return returnsParameter(declaration.body);
    }
    if (!ts.isBlock(declaration.body)) {
      return false;
    }
    return directReturnExpressions(declaration.body).some(returnsParameter);
  }

  function objectMethodReturnsBrowserGlobal(
    object: ts.ObjectLiteralExpression,
    memberName: string,
  ): boolean {
    for (const property of object.properties) {
      if (propertyName(property.name) !== memberName) {
        continue;
      }
      if (ts.isMethodDeclaration(property) && functionReturnsBrowserGlobal(property)) {
        return true;
      }
      if (ts.isPropertyAssignment(property)) {
        const value = unwrapExpression(property.initializer);
        if (
          (ts.isFunctionExpression(value) || ts.isArrowFunction(value)) &&
          functionReturnsBrowserGlobal(value)
        ) {
          return true;
        }
      }
    }
    return false;
  }

  while (changed) {
    changed = false;

    function addAlias(alias: string | null): void {
      if (alias && !aliases.has(alias)) {
        aliases.add(alias);
        changed = true;
      }
    }

    function addFactory(factory: string | null): void {
      if (factory && !factories.has(factory)) {
        factories.add(factory);
        aliases.add(`${factory}()`);
        changed = true;
      }
    }

    function addIdentityFactory(factory: string | null): void {
      if (factory && !identityFactories.has(factory)) {
        identityFactories.add(factory);
        changed = true;
      }
    }

    function recordArray(prefix: string, array: ts.ArrayLiteralExpression): void {
      for (const [index, element] of array.elements.entries()) {
        if (ts.isOmittedExpression(element)) {
          continue;
        }
        if (ts.isSpreadElement(element)) {
          if (nodeReferencesBrowserAlias(element.expression, aliases)) {
            addAlias(prefix);
          }
          continue;
        }
        const elementPath = `${prefix}.${index}`;
        const value = unwrapExpression(element);
        if (producesBrowserGlobal(value)) {
          addAlias(elementPath);
        }
        if (ts.isObjectLiteralExpression(value)) {
          recordObject(elementPath, value);
        } else if (ts.isArrayLiteralExpression(value)) {
          recordArray(elementPath, value);
        }
      }
    }

    function recordObject(prefix: string, object: ts.ObjectLiteralExpression): void {
      for (const property of object.properties) {
        if (ts.isPropertyAssignment(property)) {
          const key = propertyName(property.name);
          if (!key) {
            if (nodeReferencesBrowserAlias(property.initializer, aliases)) {
              addAlias(prefix);
            }
            continue;
          }
          const propertyPath = `${prefix}.${key}`;
          const initializer = unwrapExpression(property.initializer);
          if (producesBrowserGlobal(initializer)) {
            addAlias(propertyPath);
          }
          if (
            (ts.isFunctionExpression(initializer) || ts.isArrowFunction(initializer)) &&
            functionReturnsBrowserGlobal(initializer)
          ) {
            addFactory(propertyPath);
          }
          if (ts.isObjectLiteralExpression(initializer)) {
            recordObject(propertyPath, initializer);
          } else if (ts.isArrayLiteralExpression(initializer)) {
            recordArray(propertyPath, initializer);
          }
        } else if (ts.isMethodDeclaration(property) && property.body) {
          const key = propertyName(property.name);
          if (!key) {
            if (functionReturnsBrowserGlobal(property)) {
              addAlias(prefix);
            }
            continue;
          }
          if (functionReturnsBrowserGlobal(property)) {
            addFactory(`${prefix}.${key}`);
          }
        } else if (ts.isGetAccessorDeclaration(property) && property.body) {
          const key = propertyName(property.name);
          const returned = directReturnExpressions(property.body);
          if (!key) {
            if (returned.some((expression) => producesBrowserGlobal(expression))) {
              addAlias(prefix);
            }
            continue;
          }
          const propertyPath = `${prefix}.${key}`;
          for (const expression of returned) {
            const value = unwrapExpression(expression);
            if (producesBrowserGlobal(value)) {
              addAlias(propertyPath);
            }
            if (ts.isObjectLiteralExpression(value)) {
              recordObject(propertyPath, value);
            } else if (ts.isArrayLiteralExpression(value)) {
              recordArray(propertyPath, value);
            }
          }
        } else if (ts.isShorthandPropertyAssignment(property)) {
          if (aliases.has(property.name.text)) {
            addAlias(`${prefix}.${property.name.text}`);
          }
        } else if (
          ts.isSpreadAssignment(property) &&
          nodeReferencesBrowserAlias(property.expression, aliases)
        ) {
          addAlias(prefix);
        }
      }
    }

    function recordBinding(
      name: ts.BindingName,
      sourcePath: string | null,
      sourceIsBrowser: boolean,
    ): void {
      if (ts.isIdentifier(name)) {
        if (sourceIsBrowser) {
          addAlias(name.text);
        }
        return;
      }
      if (ts.isArrayBindingPattern(name)) {
        for (const [index, element] of name.elements.entries()) {
          if (ts.isOmittedExpression(element)) {
            continue;
          }
          const childPath = sourcePath ? `${sourcePath}.${index}` : null;
          const childIsBrowser =
            element.dotDotDotToken !== undefined
              ? sourceIsBrowser
              : childPath !== null && aliases.has(childPath);
          recordBinding(element.name, childPath, childIsBrowser);
        }
        return;
      }
      for (const element of name.elements) {
        const computed = element.propertyName && ts.isComputedPropertyName(element.propertyName);
        if (element.dotDotDotToken || computed) {
          recordBinding(element.name, null, sourceIsBrowser);
          continue;
        }
        const key = propertyName(element.propertyName) ?? propertyName(element.name);
        if (!key) {
          recordBinding(element.name, null, sourceIsBrowser);
          continue;
        }
        const childPath = sourcePath ? `${sourcePath}.${key}` : null;
        const childIsBrowser =
          (childPath !== null && aliases.has(childPath)) ||
          (sourceIsBrowser && key === "defaultView");
        recordBinding(element.name, childPath, childIsBrowser);
      }
    }

    function record(name: ts.BindingName, initializer: ts.Expression | undefined): void {
      if (!initializer) {
        return;
      }
      const unwrappedInitializer = unwrapExpression(initializer);
      if (ts.isArrayBindingPattern(name) && ts.isArrayLiteralExpression(unwrappedInitializer)) {
        for (const [index, element] of name.elements.entries()) {
          if (ts.isOmittedExpression(element)) {
            continue;
          }
          if (element.dotDotDotToken) {
            const remainingReferencesBrowser = unwrappedInitializer.elements
              .slice(index)
              .some(
                (value) =>
                  !ts.isOmittedExpression(value) &&
                  nodeReferencesBrowserAlias(
                    ts.isSpreadElement(value) ? value.expression : value,
                    aliases,
                  ),
              );
            recordBinding(element.name, null, remainingReferencesBrowser);
            continue;
          }
          const value = unwrappedInitializer.elements[index];
          if (!value || ts.isOmittedExpression(value)) {
            continue;
          }
          record(element.name, ts.isSpreadElement(value) ? value.expression : value);
        }
        return;
      }
      const initializerPath = loaderAccessPath(unwrappedInitializer);
      const initializerIsBrowser = producesBrowserGlobal(unwrappedInitializer);
      if (ts.isIdentifier(name)) {
        if (initializerIsBrowser) {
          addAlias(name.text);
        }
        if (initializerPath && factories.has(initializerPath)) {
          addFactory(name.text);
        }
        if (initializerPath && identityFactories.has(initializerPath)) {
          addIdentityFactory(name.text);
        }
        if (ts.isObjectLiteralExpression(unwrappedInitializer)) {
          recordObject(name.text, unwrappedInitializer);
        } else if (ts.isArrayLiteralExpression(unwrappedInitializer)) {
          recordArray(name.text, unwrappedInitializer);
        }
        return;
      }
      recordBinding(name, initializerPath, initializerIsBrowser);
    }

    function visit(node: ts.Node): void {
      if (ts.isFunctionDeclaration(node) && node.name) {
        if (functionReturnsBrowserGlobal(node)) {
          addFactory(node.name.text);
        }
        if (functionReturnsParameter(node)) {
          addIdentityFactory(node.name.text);
        }
      } else if (ts.isVariableDeclaration(node)) {
        const initializer = node.initializer ? unwrapExpression(node.initializer) : undefined;
        if (
          ts.isIdentifier(node.name) &&
          initializer &&
          (ts.isFunctionExpression(initializer) || ts.isArrowFunction(initializer))
        ) {
          if (functionReturnsBrowserGlobal(initializer)) {
            addFactory(node.name.text);
          }
          if (functionReturnsParameter(initializer)) {
            addIdentityFactory(node.name.text);
          }
        }
        record(node.name, node.initializer);
      } else if (
        ts.isBinaryExpression(node) &&
        node.operatorToken.kind === ts.SyntaxKind.EqualsToken
      ) {
        const leftPath =
          ts.isIdentifier(node.left) ||
          ts.isPropertyAccessExpression(node.left) ||
          ts.isElementAccessExpression(node.left)
            ? loaderAccessPath(node.left)
            : null;
        const right = unwrapExpression(node.right);
        if (leftPath && producesBrowserGlobal(right)) {
          addAlias(leftPath);
        }
        if (leftPath && ts.isObjectLiteralExpression(right)) {
          recordObject(leftPath, right);
        }
      }
      ts.forEachChild(node, visit);
    }

    visit(source);
  }

  return aliases;
}

function expressionReferencesBrowserAlias(
  expression: ts.Expression,
  aliases: ReadonlySet<string>,
): boolean {
  const unwrapped = unwrapExpression(expression);
  if (ts.isElementAccessExpression(unwrapped)) {
    const collection = unwrapExpression(unwrapped.expression);
    if (ts.isArrayLiteralExpression(collection)) {
      const index = unwrapExpression(unwrapped.argumentExpression);
      if (ts.isNumericLiteral(index)) {
        const selected = collection.elements[Number(index.text)];
        return Boolean(
          selected &&
            !ts.isOmittedExpression(selected) &&
            !ts.isSpreadElement(selected) &&
            expressionReferencesBrowserAlias(selected, aliases),
        );
      }
      return collection.elements.some(
        (element) =>
          !ts.isOmittedExpression(element) &&
          (ts.isSpreadElement(element)
            ? nodeReferencesBrowserAlias(element.expression, aliases)
            : expressionReferencesBrowserAlias(element, aliases)),
      );
    }
    if (literalText(unwrapped.argumentExpression) === null) {
      const collectionPath = loaderAccessPath(collection);
      if (
        collectionPath &&
        [...aliases].some((alias) => alias.startsWith(`${collectionPath}.`))
      ) {
        return true;
      }
    }
  }
  if (ts.isArrayLiteralExpression(unwrapped)) {
    return unwrapped.elements.some(
      (element) =>
        !ts.isOmittedExpression(element) &&
        (ts.isSpreadElement(element)
          ? nodeReferencesBrowserAlias(element.expression, aliases)
          : expressionReferencesBrowserAlias(element, aliases)),
    );
  }
  if (ts.isCallExpression(unwrapped)) {
    const calleeExpression = unwrapExpression(unwrapped.expression);
    if (
      (ts.isPropertyAccessExpression(calleeExpression) ||
        ts.isElementAccessExpression(calleeExpression)) &&
      expressionReferencesBrowserAlias(calleeExpression.expression, aliases)
    ) {
      return true;
    }
    if (ts.isPropertyAccessExpression(calleeExpression) || ts.isElementAccessExpression(calleeExpression)) {
      const object = unwrapExpression(calleeExpression.expression);
      const memberName = ts.isPropertyAccessExpression(calleeExpression)
        ? calleeExpression.name.text
        : literalText(calleeExpression.argumentExpression);
      if (memberName && ts.isObjectLiteralExpression(object)) {
        for (const property of object.properties) {
          if (propertyName(property.name) !== memberName) {
            continue;
          }
          if (
            ts.isMethodDeclaration(property) &&
            property.body &&
            nodeReferencesBrowserAlias(property.body, aliases)
          ) {
            return true;
          }
          if (
            ts.isPropertyAssignment(property) &&
            nodeReferencesBrowserAlias(property.initializer, aliases)
          ) {
            return true;
          }
        }
      }
    }
    const calleePath = loaderAccessPath(unwrapped.expression);
    if (calleePath && aliases.has(`${calleePath}()`)) {
      return true;
    }
    const callee = loaderAccessPath(unwrapped.expression);
    if (
      (callee === "Object" ||
        callee === "Object.assign" ||
        callee === "Object.create" ||
        callee === "Proxy.revocable") &&
      unwrapped.arguments.some((argument) => nodeReferencesBrowserAlias(argument, aliases))
    ) {
      return true;
    }
  }
  let path = loaderAccessPath(unwrapped);
  while (path) {
    if (aliases.has(path)) {
      return true;
    }
    const separator = path.lastIndexOf(".");
    path = separator < 0 ? null : path.slice(0, separator);
  }
  return false;
}

function nodeReferencesBrowserAlias(node: ts.Node, aliases: ReadonlySet<string>): boolean {
  let found = false;
  function visit(current: ts.Node): void {
    if (
      (ts.isIdentifier(current) ||
        ts.isPropertyAccessExpression(current) ||
        ts.isElementAccessExpression(current)) &&
      expressionReferencesBrowserAlias(current, aliases)
    ) {
      found = true;
      return;
    }
    if (!found) {
      ts.forEachChild(current, visit);
    }
  }
  visit(node);
  return found;
}

function isReflectGetExpression(
  expression: ts.Expression,
  aliases: ReadonlySet<string>,
): boolean {
  const unwrapped = unwrapExpression(expression);
  if (ts.isIdentifier(unwrapped)) {
    return aliases.has(unwrapped.text);
  }
  if (ts.isPropertyAccessExpression(unwrapped) || ts.isElementAccessExpression(unwrapped)) {
    const accessPath = loaderAccessPath(unwrapped);
    if (accessPath && aliases.has(accessPath)) {
      return true;
    }
    const name = ts.isPropertyAccessExpression(unwrapped)
      ? unwrapped.name.text
      : literalText(unwrapped.argumentExpression);
    if (name === "bind" || name === "call" || name === "apply") {
      return isReflectGetExpression(unwrapped.expression, aliases);
    }
    return name === "get" && rootIdentifier(unwrapped.expression) === "Reflect";
  }
  if (ts.isCallExpression(unwrapped)) {
    return isReflectGetExpression(unwrapped.expression, aliases);
  }
  return false;
}

function reflectGetAliases(file: SourceFile): ReadonlySet<string> {
  const aliases = new Set<string>();
  const source = parse(file);
  let changed = true;

  while (changed) {
    changed = false;
    function record(name: ts.Node, initializer: ts.Expression | undefined): void {
      if (!initializer) {
        return;
      }
      if (ts.isIdentifier(name)) {
        const unwrappedInitializer = unwrapExpression(initializer);
        if (ts.isObjectLiteralExpression(unwrappedInitializer)) {
          for (const property of unwrappedInitializer.properties) {
            if (
              ts.isPropertyAssignment(property) &&
              isReflectGetExpression(property.initializer, aliases)
            ) {
              const propertyKey = propertyName(property.name);
              if (propertyKey && !aliases.has(`${name.text}.${propertyKey}`)) {
                aliases.add(`${name.text}.${propertyKey}`);
                changed = true;
              }
            }
          }
        }
        if (isReflectGetExpression(initializer, aliases) && !aliases.has(name.text)) {
          aliases.add(name.text);
          changed = true;
        }
        return;
      }
      if (ts.isObjectBindingPattern(name)) {
        const initializerPath = loaderAccessPath(initializer);
        for (const element of name.elements) {
          if (!initializerPath || !ts.isIdentifier(element.name)) {
            continue;
          }
          const importedName = propertyName(element.propertyName) ?? element.name.text;
          if (
            aliases.has(`${initializerPath}.${importedName}`) &&
            !aliases.has(element.name.text)
          ) {
            aliases.add(element.name.text);
            changed = true;
          }
        }
        return;
      }
      if (ts.isPropertyAccessExpression(name) || ts.isElementAccessExpression(name)) {
        const accessPath = loaderAccessPath(name);
        if (accessPath && isReflectGetExpression(initializer, aliases) && !aliases.has(accessPath)) {
          aliases.add(accessPath);
          changed = true;
        }
      }
    }
    function visit(node: ts.Node): void {
      if (ts.isVariableDeclaration(node)) {
        record(node.name, node.initializer);
      } else if (
        ts.isBinaryExpression(node) &&
        node.operatorToken.kind === ts.SyntaxKind.EqualsToken
      ) {
        record(node.left, node.right);
      }
      ts.forEachChild(node, visit);
    }
    visit(source);
  }

  return aliases;
}

function hookLifecycleFunctionNodes(file: SourceFile): ReadonlySet<string> {
  const source = parse(file);
  const exportedHooks = actualReactHookNames(file);
  if (exportedHooks.size === 0) {
    return new Set();
  }

  const bindings = new Map<string, ts.Node[]>();
  const reachableFunctions = new Set<string>();
  const pendingFunctions: ts.Node[] = [];
  const processedBindings = new Set<string>();

  function addBinding(name: string, node: ts.Node): void {
    const entries = bindings.get(name) ?? [];
    entries.push(node);
    bindings.set(name, entries);
  }

  for (const statement of source.statements) {
    if (
      (ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) &&
      statement.name
    ) {
      addBinding(statement.name.text, statement);
    } else if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        for (const identifier of bindingIdentifiers(declaration.name)) {
          addBinding(identifier, declaration);
        }
      }
    }
  }

  function addFunctionNode(node: ts.Node): void {
    if (!ts.isFunctionLike(node)) {
      return;
    }
    const key = `${node.pos}:${node.end}`;
    if (reachableFunctions.has(key)) {
      return;
    }
    reachableFunctions.add(key);
    pendingFunctions.push(node);
  }

  function addClassFunctions(node: ts.ClassDeclaration | ts.ClassExpression): void {
    for (const member of node.members) {
      if (
        (ts.isMethodDeclaration(member) ||
          ts.isConstructorDeclaration(member) ||
          ts.isGetAccessorDeclaration(member) ||
          ts.isSetAccessorDeclaration(member)) &&
        member.body
      ) {
        addFunctionNode(member);
      } else if (ts.isPropertyDeclaration(member) && member.initializer) {
        resolveInitializer(member.initializer);
      }
    }
  }

  function resolveInitializer(expression: ts.Expression | undefined): void {
    if (!expression) {
      return;
    }
    const value = unwrapExpression(expression);
    if (ts.isArrowFunction(value) || ts.isFunctionExpression(value)) {
      addFunctionNode(value);
      return;
    }
    if (ts.isIdentifier(value)) {
      resolveBindingName(value.text);
      return;
    }
    if (ts.isPropertyAccessExpression(value) || ts.isElementAccessExpression(value)) {
      resolveInitializer(value.expression);
      return;
    }
    if (ts.isCallExpression(value)) {
      const callee = unwrapExpression(value.expression);
      if (ts.isPropertyAccessExpression(callee) || ts.isElementAccessExpression(callee)) {
        const name = ts.isPropertyAccessExpression(callee)
          ? callee.name.text
          : literalText(callee.argumentExpression);
        if (name && ["bind", "call", "apply"].includes(name)) {
          resolveInitializer(callee.expression);
          return;
        }
      }
      resolveIdentifiers(value);
      return;
    }
    if (ts.isObjectLiteralExpression(value)) {
      for (const property of value.properties) {
        if (ts.isPropertyAssignment(property)) {
          resolveInitializer(property.initializer);
        } else if (
          (ts.isMethodDeclaration(property) || ts.isGetAccessorDeclaration(property)) &&
          property.body
        ) {
          addFunctionNode(property);
        } else if (ts.isShorthandPropertyAssignment(property)) {
          resolveBindingName(property.name.text);
        } else if (ts.isSpreadAssignment(property)) {
          resolveInitializer(property.expression);
        }
      }
      return;
    }
    if (ts.isArrayLiteralExpression(value)) {
      for (const element of value.elements) {
        if (ts.isOmittedExpression(element)) {
          continue;
        }
        resolveInitializer(ts.isSpreadElement(element) ? element.expression : element);
      }
      return;
    }
    if (ts.isClassExpression(value)) {
      addClassFunctions(value);
      return;
    }
    resolveIdentifiers(value);
  }

  function resolveIdentifiers(node: ts.Node): void {
    function visit(current: ts.Node): void {
      if (ts.isIdentifier(current) && !isNamePosition(current)) {
        if (bindings.has(current.text)) {
          resolveBindingName(current.text);
        }
      }
      ts.forEachChild(current, visit);
    }
    visit(node);
  }

  function resolveBindingName(name: string): void {
    if (processedBindings.has(name)) {
      return;
    }
    const entries = bindings.get(name);
    if (!entries) {
      return;
    }
    processedBindings.add(name);
    for (const entry of entries) {
      if (ts.isFunctionDeclaration(entry)) {
        addFunctionNode(entry);
      } else if (ts.isClassDeclaration(entry)) {
        addClassFunctions(entry);
      } else if (ts.isVariableDeclaration(entry)) {
        resolveInitializer(entry.initializer);
      }
    }
  }

  for (const statement of source.statements) {
    if (
      ts.isFunctionDeclaration(statement) &&
      statement.name &&
      exportedHooks.has(statement.name.text)
    ) {
      addFunctionNode(statement);
      continue;
    }
    if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        if (
          ts.isIdentifier(declaration.name) &&
          exportedHooks.has(declaration.name.text) &&
          declaration.initializer
        ) {
          resolveInitializer(declaration.initializer);
        }
      }
      continue;
    }
    if (ts.isExportAssignment(statement)) {
      resolveInitializer(statement.expression);
    }
  }

  while (pendingFunctions.length > 0) {
    const current = pendingFunctions.pop();
    if (!current) {
      continue;
    }
    resolveIdentifiers(current);
  }

  return reachableFunctions;
}

interface TransportReferenceOptions {
  readonly skipExportedHookBodies?: boolean;
  readonly skipNodeRanges?: ReadonlySet<string>;
}

function hookModuleBoundaryViolation(
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  clientMethods: ReadonlySet<string>,
  visited: Set<string> = new Set(),
): string | null {
  if (visited.has(file.path)) {
    return null;
  }
  visited.add(file.path);
  const ownReferences = transportReferences(file, clientMethods, {
    skipNodeRanges: hookLifecycleFunctionNodes(file),
  });
  if (ownReferences.length > 0) {
    return `hook module ${file.path} owns ${ownReferences.join(", ")} outside exported hook lifecycle`;
  }
  for (const importedModule of runtimeImports(file)) {
    const module = importedModule.specifier;
    if (!module) {
      return `${file.path}: unresolved hook module runtime import ${importedModule.expression ?? "<unknown>"}`;
    }
    if (isMsw(module)) {
      return `${file.path}: hook module reaches ${module}`;
    }
    const base = localImportBase(file.path, module);
    if (!base) {
      if (!isAllowedExternal(module, SAFE_PRODUCTION_EXTERNAL_MODULES)) {
        return `${file.path}: unaudited hook module external runtime import ${module}`;
      }
      continue;
    }
    const imported = resolveLocalImport(file.path, module, filesByPath);
    const importedPath = imported?.path ?? base;
    if (base === ".." || base.startsWith("../")) {
      return `${file.path}: hook module import escapes the browser package (${module})`;
    }
    if (isRestrictedSupportPath(importedPath)) {
      return `${file.path}: hook module import enters test/dev code (${importedPath})`;
    }
    if (!imported) {
      if (isCodeLikeLocalImport(module)) {
        return `${file.path}: unresolved hook module local import ${module}`;
      }
      continue;
    }
    if (isTransportOwner(imported.path)) {
      continue;
    }
    if (actualReactHookNames(imported, filesByPath).size > 0) {
      const nested = hookModuleBoundaryViolation(imported, filesByPath, clientMethods, visited);
      if (nested) {
        return nested;
      }
      continue;
    }
    const nestedReferences = transportReferences(imported, clientMethods);
    if (nestedReferences.length > 0) {
      return `${file.path}: hook module import ${module} reaches ${imported.path} owning ${nestedReferences.join(", ")}`;
    }
  }
  return null;
}

function transportObjectAliases(
  file: SourceFile,
  factoryNames: ReadonlySet<string>,
): ReadonlySet<string> {
  const aliases = new Set(["client", "transport"]);
  const source = parse(file);
  let changed = true;

  function isKnownTransportPath(path: string | null): boolean {
    return path !== null && (aliases.has(path) || /(?:^|\.)(?:client|transport)$/iu.test(path));
  }

  function isKnownTransport(expression: ts.Expression): boolean {
    const unwrapped = unwrapExpression(expression);
    if (isKnownTransportPath(loaderAccessPath(unwrapped))) {
      return true;
    }
    return (
      ts.isCallExpression(unwrapped) &&
      ts.isIdentifier(unwrapped.expression) &&
      factoryNames.has(unwrapped.expression.text)
    );
  }

  while (changed) {
    changed = false;
    function add(name: string): void {
      if (!aliases.has(name)) {
        aliases.add(name);
        changed = true;
      }
    }

    function recordObjectProperties(prefix: string, expression: ts.Expression): void {
      const value = unwrapExpression(expression);
      if (!ts.isObjectLiteralExpression(value)) {
        return;
      }
      for (const property of value.properties) {
        if (ts.isPropertyAssignment(property)) {
          const key = propertyName(property.name);
          if (!key) {
            continue;
          }
          const propertyPath = `${prefix}.${key}`;
          if (isKnownTransport(property.initializer)) {
            add(propertyPath);
          }
          recordObjectProperties(propertyPath, property.initializer);
        } else if (ts.isShorthandPropertyAssignment(property)) {
          if (isKnownTransport(property.name)) {
            add(`${prefix}.${property.name.text}`);
          }
        } else if (ts.isSpreadAssignment(property) && isKnownTransport(property.expression)) {
          add(prefix);
        }
      }
    }

    function recordBinding(name: ts.BindingName, sourcePath: string): void {
      if (ts.isIdentifier(name)) {
        if (isKnownTransportPath(sourcePath)) {
          add(name.text);
        }
        return;
      }
      if (ts.isArrayBindingPattern(name)) {
        for (const [index, element] of name.elements.entries()) {
          if (!ts.isOmittedExpression(element)) {
            recordBinding(element.name, `${sourcePath}.${index}`);
          }
        }
        return;
      }
      for (const element of name.elements) {
        const key = propertyName(element.propertyName) ?? propertyName(element.name);
        if (!key || element.dotDotDotToken) {
          continue;
        }
        recordBinding(element.name, `${sourcePath}.${key}`);
      }
    }

    function record(name: ts.BindingName | ts.Expression, initializer: ts.Expression | undefined): void {
      if (!initializer) {
        return;
      }
      const initializerPath = loaderAccessPath(unwrapExpression(initializer));
      if (ts.isIdentifier(name)) {
        if (isKnownTransport(initializer)) {
          add(name.text);
        }
        recordObjectProperties(name.text, initializer);
        return;
      }
      if (ts.isObjectBindingPattern(name) || ts.isArrayBindingPattern(name)) {
        if (initializerPath) {
          recordBinding(name, initializerPath);
        }
        return;
      }
      if (ts.isPropertyAccessExpression(name) || ts.isElementAccessExpression(name)) {
        const targetPath = loaderAccessPath(name);
        if (!targetPath) {
          return;
        }
        if (isKnownTransport(initializer)) {
          add(targetPath);
        }
        recordObjectProperties(targetPath, initializer);
      }
    }

    function visit(node: ts.Node): void {
      if (ts.isVariableDeclaration(node)) {
        record(node.name, node.initializer);
      } else if (
        ts.isBinaryExpression(node) &&
        node.operatorToken.kind === ts.SyntaxKind.EqualsToken
      ) {
        record(node.left, node.right);
      }
      ts.forEachChild(node, visit);
    }
    visit(source);
  }

  return aliases;
}

function transportReferences(
  file: SourceFile,
  clientMethods: ReadonlySet<string>,
  options: TransportReferenceOptions = {},
): string[] {
  const references = new Set<string>();
  const factoryNames = apiFactoryNames(file);
  const transportAliases = transportObjectAliases(file, factoryNames);
  const browserAliases = browserGlobalAliases(file);
  const reflectiveGetAliases = reflectGetAliases(file);
  const exportedHookNames = options.skipExportedHookBodies
    ? actualReactHookNames(file)
    : new Set<string>();
  const nativeTransportNames = new Set([
    "fetch",
    "EventSource",
    "WebSocket",
    "XMLHttpRequest",
    "WebTransport",
    "RTCPeerConnection",
    "BroadcastChannel",
  ]);
  const browserTransportProperties = new Set([...nativeTransportNames, "sendBeacon", "eval"]);
  const transportMethods = new Set(["subscribe", ...clientMethods]);

  function pathReferencesBrowserAlias(path: string): boolean {
    let current: string | null = path;
    while (current) {
      if (browserAliases.has(current)) {
        return true;
      }
      const separator = current.lastIndexOf(".");
      current = separator < 0 ? null : current.slice(0, separator);
    }
    return false;
  }

  function bindingHasUnresolvedBrowserAccess(name: ts.BindingName, sourcePath: string): boolean {
    if (ts.isIdentifier(name)) {
      return false;
    }
    if (ts.isArrayBindingPattern(name)) {
      return pathReferencesBrowserAlias(sourcePath);
    }
    for (const element of name.elements) {
      if (ts.isOmittedExpression(element)) {
        continue;
      }
      if (element.dotDotDotToken) {
        if (pathReferencesBrowserAlias(sourcePath)) {
          return true;
        }
        continue;
      }
      if (element.propertyName && ts.isComputedPropertyName(element.propertyName)) {
        if (pathReferencesBrowserAlias(sourcePath)) {
          return true;
        }
        continue;
      }
      const key = propertyName(element.propertyName) ?? propertyName(element.name);
      if (!key) {
        if (pathReferencesBrowserAlias(sourcePath)) {
          return true;
        }
        continue;
      }
      if (pathReferencesBrowserAlias(sourcePath) && browserTransportProperties.has(key)) {
        return true;
      }
      if (!ts.isIdentifier(element.name) && bindingHasUnresolvedBrowserAccess(element.name, `${sourcePath}.${key}`)) {
        return true;
      }
    }
    return false;
  }

  function isKnownTransportPath(path: string | null): boolean {
    return path !== null && (
      transportAliases.has(path) || /(?:^|\.)(?:client|transport)$/iu.test(path)
    );
  }

  function bindingHasTransportExtraction(
    name: ts.BindingName,
    sourcePath: string | null,
    sourceIsTransport: boolean,
  ): boolean {
    if (ts.isIdentifier(name)) {
      return false;
    }
    if (ts.isArrayBindingPattern(name)) {
      return sourceIsTransport;
    }
    for (const element of name.elements) {
      if (element.dotDotDotToken || (element.propertyName && ts.isComputedPropertyName(element.propertyName))) {
        if (sourceIsTransport) {
          return true;
        }
        continue;
      }
      const key = propertyName(element.propertyName) ?? propertyName(element.name);
      if (!key) {
        if (sourceIsTransport) {
          return true;
        }
        continue;
      }
      if (sourceIsTransport && transportMethods.has(key)) {
        return true;
      }
      const propertyPath = sourcePath ? `${sourcePath}.${key}` : key;
      const childIsTransport =
        isKnownTransportPath(propertyPath) ||
        (!sourcePath && /^(?:client|transport)$/iu.test(key));
      if (!ts.isIdentifier(element.name) && bindingHasTransportExtraction(
        element.name,
        propertyPath,
        childIsTransport,
      )) {
        return true;
      }
    }
    return false;
  }

  function visit(node: ts.Node): void {
    if (options.skipExportedHookBodies && isExportedReactHookDeclaration(node, exportedHookNames)) {
      return;
    }
    if (options.skipNodeRanges?.has(`${node.pos}:${node.end}`)) {
      return;
    }
    if (ts.isPropertyAccessExpression(node)) {
      if (node.name.text === "Reflect") {
        references.add("Reflect property access");
      } else if (transportMethods.has(node.name.text)) {
        references.add(node.name.text);
      } else if (
        browserTransportProperties.has(node.name.text) &&
        expressionReferencesBrowserAlias(node.expression, browserAliases)
      ) {
        references.add(node.name.text);
      }
    } else if (ts.isElementAccessExpression(node)) {
      const name = literalText(node.argumentExpression);
      if (name === "Reflect") {
        references.add("Reflect property access");
      } else if (name && transportMethods.has(name)) {
        references.add(name);
      } else if (
        name &&
        browserTransportProperties.has(name) &&
        expressionReferencesBrowserAlias(node.expression, browserAliases)
      ) {
        references.add(name);
      } else if (!name && expressionReferencesBrowserAlias(node.expression, browserAliases)) {
        references.add("unresolved browser transport reference");
      }
    } else if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
      const callExpression = node.expression;
      const method =
        ts.isPropertyAccessExpression(callExpression)
          ? callExpression.name.text
          : ts.isElementAccessExpression(callExpression)
            ? literalText(callExpression.argumentExpression)
            : null;
      if (method && transportMethods.has(method)) {
        references.add(method);
      }
      const argumentsList = node.arguments ?? [];
      const referencesBrowserGlobal = argumentsList.some((argument) =>
        nodeReferencesBrowserAlias(argument, browserAliases),
      );
      const referencedProperty = argumentsList
        .map((argument) => literalText(argument))
        .find((name) => name !== null && browserTransportProperties.has(name));
      if (referencesBrowserGlobal && isReflectGetExpression(callExpression, reflectiveGetAliases)) {
        references.add("reflective browser transport reference");
      }
      if (referencesBrowserGlobal && referencedProperty) {
        references.add(referencedProperty);
      }
    } else if (ts.isIdentifier(node) && !isNamePosition(node)) {
      if (node.text === "Reflect") {
        references.add("Reflect namespace access");
      } else if (nativeTransportNames.has(node.text) || factoryNames.has(node.text)) {
        references.add(node.text);
      }
    } else if (ts.isVariableDeclaration(node) && node.initializer) {
      const initializer = unwrapExpression(node.initializer);
      const initializerPath = loaderAccessPath(initializer);
      if (initializerPath && bindingHasUnresolvedBrowserAccess(node.name, initializerPath)) {
        references.add("unresolved browser destructuring");
      }
      const knownTransportObject =
        isKnownTransportPath(initializerPath) ||
        (ts.isCallExpression(initializer) &&
          ts.isIdentifier(initializer.expression) &&
          factoryNames.has(initializer.expression.text));
      if (bindingHasTransportExtraction(node.name, initializerPath, knownTransportObject)) {
        references.add("unmodeled transport extraction");
      }
    } else if (
      ts.isParameter(node) &&
      bindingHasTransportExtraction(node.name, null, false)
    ) {
      references.add("parameter transport extraction");
    }
    ts.forEachChild(node, visit);
  }

  visit(parse(file));
  return [...references];
}

function hasReflectAccess(file: SourceFile): boolean {
  if (extname(file.path) === ".html") {
    return false;
  }
  const browserAliases = browserGlobalAliases(file);
  let found = false;
  function visit(node: ts.Node): void {
    if (found) {
      return;
    }
    if (ts.isIdentifier(node) && node.text === "Reflect") {
      found = true;
      return;
    }
    if (ts.isElementAccessExpression(node)) {
      const name = literalText(node.argumentExpression);
      if (
        name === "Reflect" ||
        (!name && expressionReferencesBrowserAlias(node.expression, browserAliases))
      ) {
        found = true;
        return;
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(parse(file));
  return found;
}

type RuntimeLoaderKind = "require" | "requireFactory" | "glob" | "unmodeled";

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

function isImportMeta(expression: ts.Expression): boolean {
  const unwrapped = unwrapExpression(expression);
  return (
    ts.isMetaProperty(unwrapped) &&
    unwrapped.keywordToken === ts.SyntaxKind.ImportKeyword &&
    unwrapped.name.text === "meta"
  );
}

function loaderAccessPath(expression: ts.Expression): string | null {
  const unwrapped = unwrapExpression(expression);
  if (ts.isIdentifier(unwrapped)) {
    return unwrapped.text;
  }
  if (ts.isPropertyAccessExpression(unwrapped) || ts.isElementAccessExpression(unwrapped)) {
    const parent = loaderAccessPath(unwrapped.expression);
    const argument = ts.isElementAccessExpression(unwrapped)
      ? unwrapExpression(unwrapped.argumentExpression)
      : null;
    const name = ts.isPropertyAccessExpression(unwrapped)
      ? unwrapped.name.text
      : literalText(unwrapped.argumentExpression) ??
        (argument && ts.isNumericLiteral(argument) ? argument.text : null);
    return parent && name ? `${parent}.${name}` : null;
  }
  return null;
}

function runtimeLoaderKind(
  expression: ts.Expression,
  aliases: ReadonlyMap<string, RuntimeLoaderKind>,
): RuntimeLoaderKind | null {
  const unwrapped = unwrapExpression(expression);

  if (unwrapped.kind === ts.SyntaxKind.ImportKeyword) {
    return "require";
  }
  if (ts.isArrowFunction(unwrapped) || ts.isFunctionExpression(unwrapped)) {
    const returnedExpressions = ts.isBlock(unwrapped.body)
      ? directReturnExpressions(unwrapped.body)
      : [unwrapped.body];
    const returnedKinds = returnedExpressions
      .map((returned) => runtimeLoaderKind(returned, aliases))
      .filter((kind): kind is RuntimeLoaderKind => kind !== null);
    return returnedKinds.length > 0 ? mergeKinds(returnedKinds) : null;
  }

  function mergeKinds(kinds: readonly RuntimeLoaderKind[]): RuntimeLoaderKind | null {
    let merged: RuntimeLoaderKind | undefined;
    for (const kind of kinds) {
      merged = mergeLoaderKind(merged, kind);
    }
    return merged ?? null;
  }

  function collectionKinds(value: ts.Expression): readonly RuntimeLoaderKind[] {
    const candidate = unwrapExpression(value);
    if (ts.isArrayLiteralExpression(candidate)) {
      return candidate.elements.flatMap((element) => {
        if (ts.isOmittedExpression(element)) {
          return [];
        }
        const kind = runtimeLoaderKind(
          ts.isSpreadElement(element) ? element.expression : element,
          aliases,
        );
        return kind ? [kind] : [];
      });
    }
    const kind = runtimeLoaderKind(candidate, aliases);
    return kind ? [kind] : [];
  }

  if (ts.isNewExpression(unwrapped)) {
    const constructorName = loaderAccessPath(unwrapped.expression)?.split(".").at(-1);
    if (constructorName === "Set" || constructorName === "WeakSet") {
      return mergeKinds((unwrapped.arguments ?? []).flatMap(collectionKinds));
    }
  }
  if (ts.isCallExpression(unwrapped)) {
    const callee = unwrapExpression(unwrapped.expression);
    if (ts.isPropertyAccessExpression(callee) || ts.isElementAccessExpression(callee)) {
      const object = unwrapExpression(callee.expression);
      const memberName = ts.isPropertyAccessExpression(callee)
        ? callee.name.text
        : literalText(callee.argumentExpression);
      if (memberName && ts.isObjectLiteralExpression(object)) {
        for (const property of object.properties) {
          if (propertyName(property.name) !== memberName) {
            continue;
          }
          if (
            (ts.isMethodDeclaration(property) || ts.isGetAccessorDeclaration(property)) &&
            property.body
          ) {
            let returnedKind: RuntimeLoaderKind | null = null;
            for (const returned of directReturnExpressions(property.body)) {
              const kind = runtimeLoaderKind(returned, aliases);
              if (kind) {
                returnedKind = mergeLoaderKind(returnedKind ?? undefined, kind);
              }
            }
            if (returnedKind) {
              return returnedKind;
            }
          }
          if (ts.isPropertyAssignment(property)) {
            const kind = runtimeLoaderKind(property.initializer, aliases);
            if (kind) {
              return kind;
            }
          }
        }
      }
    }
    const calleeKind = runtimeLoaderKind(unwrapped.expression, aliases);
    return calleeKind === "requireFactory" ? "require" : calleeKind;
  }
  if (ts.isIdentifier(unwrapped)) {
    if (unwrapped.text === "require") {
      return "require";
    }
    if (unwrapped.text === "createRequire") {
      return "requireFactory";
    }
    if (unwrapped.text === "eval" || unwrapped.text === "Function" || unwrapped.text === "importScripts") {
      return "unmodeled";
    }
    return aliases.get(unwrapped.text) ?? null;
  }
  if (ts.isPropertyAccessExpression(unwrapped) || ts.isElementAccessExpression(unwrapped)) {
    const object = unwrapExpression(unwrapped.expression);
    if (ts.isArrayLiteralExpression(object) && ts.isElementAccessExpression(unwrapped)) {
      const index = unwrapExpression(unwrapped.argumentExpression);
      if (ts.isNumericLiteral(index)) {
        const selected = object.elements[Number(index.text)];
        if (selected && !ts.isOmittedExpression(selected)) {
          return runtimeLoaderKind(
            ts.isSpreadElement(selected) ? selected.expression : selected,
            aliases,
          );
        }
      } else if (
        object.elements.some(
          (element) =>
            !ts.isOmittedExpression(element) &&
            runtimeLoaderKind(ts.isSpreadElement(element) ? element.expression : element, aliases) !==
              null,
        )
      ) {
        return "unmodeled";
      }
    }
    const accessPath = loaderAccessPath(unwrapped);
    const aliasedKind = aliases.get(accessPath ?? "");
    if (aliasedKind) {
      return aliasedKind;
    }
    if (ts.isElementAccessExpression(unwrapped) && literalText(unwrapped.argumentExpression) === null) {
      const collectionPath = loaderAccessPath(unwrapped.expression);
      if (collectionPath) {
        const descendantKinds = [...aliases.entries()]
          .filter(([path]) => path.startsWith(`${collectionPath}.`))
          .map(([, kind]) => kind);
        const descendantKind = mergeKinds(descendantKinds);
        if (descendantKind) {
          return descendantKind;
        }
      }
    }
    const name = ts.isPropertyAccessExpression(unwrapped)
      ? unwrapped.name.text
      : literalText(unwrapped.argumentExpression);
    if (name === "eval" || name === "Function" || name === "importScripts") {
      return "unmodeled";
    }
    if (name === "bind" || name === "call" || name === "apply") {
      return runtimeLoaderKind(unwrapped.expression, aliases);
    }
    if (["entries", "keys", "next", "value", "values"].includes(name ?? "")) {
      const collectionKind = runtimeLoaderKind(unwrapped.expression, aliases);
      if (collectionKind) {
        return collectionKind;
      }
    }
    if (isImportMeta(unwrapped.expression)) {
      return name === "glob" || name === "globEager" ? "glob" : "unmodeled";
    }
    const root = rootIdentifier(unwrapped.expression);
    if (root === "module" && name === "require") {
      return "require";
    }
    if (root === "require") {
      return name === "context" ? "glob" : "unmodeled";
    }
    const rootKind = root ? aliases.get(root) : null;
    if (rootKind) {
      return name === "context" && rootKind === "require" ? "glob" : rootKind;
    }
    if (name === "importActual") {
      return "require";
    }
    if (name === "createRequire") {
      return "requireFactory";
    }
    if (name === "require") {
      return "require";
    }
    if (name && ["glob", "globEager", "import", "loadModule", "loadRuntime"].includes(name)) {
      return "unmodeled";
    }
  }
  return null;
}

const LOADER_ANALYSIS_FAILURE = "__loader_analysis_failure__";

function mergeLoaderKind(
  current: RuntimeLoaderKind | undefined,
  incoming: RuntimeLoaderKind,
): RuntimeLoaderKind {
  if (!current || current === incoming) {
    return incoming;
  }
  return "unmodeled";
}

function runtimeLoaderAliases(file: SourceFile): ReadonlyMap<string, RuntimeLoaderKind> {
  const aliases = new Map<string, RuntimeLoaderKind>();
  const source = parse(file);
  let changed = false;
  let nodeCount = 0;
  function countNodes(node: ts.Node): void {
    nodeCount += 1;
    ts.forEachChild(node, countNodes);
  }
  countNodes(source);

  function recordAlias(key: string, incoming: RuntimeLoaderKind): void {
    const current = aliases.get(key);
    const merged = mergeLoaderKind(current, incoming);
    if (current !== merged) {
      aliases.set(key, merged);
      changed = true;
    }
  }

  function recordArray(prefix: string, array: ts.ArrayLiteralExpression): void {
    for (const [index, element] of array.elements.entries()) {
      if (ts.isOmittedExpression(element)) {
        continue;
      }
      const elementPath = `${prefix}.${index}`;
      const value = unwrapExpression(ts.isSpreadElement(element) ? element.expression : element);
      if (ts.isSpreadElement(element)) {
        const kind = runtimeLoaderKind(value, aliases);
        if (kind) {
          recordAlias(prefix, "unmodeled");
        }
        continue;
      }
      if (ts.isObjectLiteralExpression(value)) {
        recordObject(elementPath, value);
      } else if (ts.isArrayLiteralExpression(value)) {
        recordArray(elementPath, value);
      }
      const kind = runtimeLoaderKind(value, aliases);
      if (kind) {
        recordAlias(elementPath, kind);
      }
    }
  }

  function recordObject(prefix: string, object: ts.ObjectLiteralExpression): void {
    for (const property of object.properties) {
      if (ts.isPropertyAssignment(property)) {
        const propertyKey = propertyName(property.name);
        if (!propertyKey) {
          recordAlias(prefix, "unmodeled");
          continue;
        }
        const propertyPath = `${prefix}.${propertyKey}`;
        const initializer = unwrapExpression(property.initializer);
        if (ts.isObjectLiteralExpression(initializer)) {
          recordObject(propertyPath, initializer);
        } else if (ts.isArrayLiteralExpression(initializer)) {
          recordArray(propertyPath, initializer);
        }
        const propertyKind = runtimeLoaderKind(initializer, aliases);
        if (propertyKind) {
          recordAlias(propertyPath, propertyKind);
        }
      } else if (
        (ts.isMethodDeclaration(property) || ts.isGetAccessorDeclaration(property)) &&
        property.body
      ) {
        const propertyKey = propertyName(property.name);
        const returnedKinds = directReturnExpressions(property.body)
          .map((expression) => runtimeLoaderKind(expression, aliases))
          .filter((kind): kind is RuntimeLoaderKind => kind !== null);
        if (!propertyKey) {
          if (returnedKinds.length > 0) {
            recordAlias(prefix, "unmodeled");
          }
          continue;
        }
        const propertyPath = `${prefix}.${propertyKey}`;
        for (const kind of returnedKinds) {
          recordAlias(propertyPath, kind);
        }
      } else if (ts.isSpreadAssignment(property)) {
        const spreadKind = runtimeLoaderKind(property.expression, aliases);
        if (spreadKind) {
          recordAlias(prefix, "unmodeled");
        }
      }
    }
  }

  function record(name: ts.BindingName, initializer: ts.Expression | undefined): void {
    if (!initializer) {
      return;
    }
    const unwrappedInitializer = unwrapExpression(initializer);
    if (ts.isArrayBindingPattern(name) && ts.isArrayLiteralExpression(unwrappedInitializer)) {
      for (const [index, element] of name.elements.entries()) {
        if (ts.isOmittedExpression(element)) {
          continue;
        }
        if (element.dotDotDotToken) {
          const remainingKinds = unwrappedInitializer.elements
            .slice(index)
            .map((value) =>
              ts.isOmittedExpression(value)
                ? null
                : runtimeLoaderKind(
                    ts.isSpreadElement(value) ? value.expression : value,
                    aliases,
                  ),
            )
            .filter((kind): kind is RuntimeLoaderKind => kind !== null);
          for (const identifier of bindingIdentifiers(element.name)) {
            for (const kind of remainingKinds) {
              recordAlias(identifier, kind);
            }
          }
          continue;
        }
        const value = unwrappedInitializer.elements[index];
        if (!value || ts.isOmittedExpression(value)) {
          continue;
        }
        record(element.name, ts.isSpreadElement(value) ? value.expression : value);
      }
      return;
    }
    if (ts.isIdentifier(name)) {
      if (ts.isObjectLiteralExpression(unwrappedInitializer)) {
        recordObject(name.text, unwrappedInitializer);
      } else if (ts.isArrayLiteralExpression(unwrappedInitializer)) {
        recordArray(name.text, unwrappedInitializer);
      }
      const kind = runtimeLoaderKind(initializer, aliases);
      if (kind) {
        recordAlias(name.text, kind);
      }
      return;
    }

    const initializerPath = loaderAccessPath(unwrappedInitializer);

    function recordPattern(binding: ts.BindingName, sourcePath: string | null): void {
      if (ts.isIdentifier(binding)) {
        const kind = sourcePath ? (aliases.get(sourcePath) ?? null) : null;
        if (kind) {
          recordAlias(binding.text, kind);
        }
        return;
      }
      if (ts.isArrayBindingPattern(binding)) {
        const sourceKind = sourcePath ? (aliases.get(sourcePath) ?? null) : null;
        if (!sourceKind) {
          return;
        }
        for (const element of binding.elements) {
          if (!ts.isOmittedExpression(element)) {
            for (const identifier of bindingIdentifiers(element.name)) {
              recordAlias(identifier, sourceKind);
            }
          }
        }
        return;
      }
      for (const element of binding.elements) {
        const importedName = propertyName(element.propertyName) ?? propertyName(element.name);
        if (!importedName) {
          const hasLoaderDescendant =
            sourcePath !== null &&
            [...aliases.keys()].some((aliasPath) => aliasPath === sourcePath || aliasPath.startsWith(`${sourcePath}.`));
          if (hasLoaderDescendant) {
            for (const identifier of bindingIdentifiers(element.name)) {
              recordAlias(identifier, "unmodeled");
            }
          }
          continue;
        }
        let propertyPath = sourcePath ? `${sourcePath}.${importedName}` : null;
        let kind: RuntimeLoaderKind | null = propertyPath ? (aliases.get(propertyPath) ?? null) : null;
        if (isImportMeta(unwrappedInitializer)) {
          kind = importedName === "glob" || importedName === "globEager" ? "glob" : "unmodeled";
          propertyPath = null;
        } else if (ts.isIdentifier(unwrappedInitializer) && unwrappedInitializer.text === "module") {
          kind = importedName === "require" ? "require" : "unmodeled";
          propertyPath = null;
        }
        if (ts.isIdentifier(element.name)) {
          if (kind) {
            recordAlias(element.name.text, kind);
          }
        } else {
          recordPattern(element.name, propertyPath);
        }
      }
    }

    recordPattern(name, initializerPath);
  }

  const maxPasses = Math.max(1, nodeCount + 1);
  for (let pass = 0; pass < maxPasses; pass += 1) {
    changed = false;
    function visit(node: ts.Node): void {
      if (ts.isImportDeclaration(node) && literalText(node.moduleSpecifier) === "node:module") {
        const bindings = node.importClause?.namedBindings;
        if (bindings && ts.isNamedImports(bindings)) {
          for (const element of bindings.elements) {
            if ((element.propertyName?.text ?? element.name.text) === "createRequire") {
              recordAlias(element.name.text, "requireFactory");
            }
          }
        }
      } else if (ts.isFunctionDeclaration(node) && node.name && node.body) {
        for (const returned of directReturnExpressions(node.body)) {
          const kind = runtimeLoaderKind(returned, aliases);
          if (kind) {
            recordAlias(node.name.text, kind);
          }
        }
      } else if (ts.isVariableDeclaration(node)) {
        record(node.name, node.initializer);
      } else if (
        ts.isBinaryExpression(node) &&
        node.operatorToken.kind === ts.SyntaxKind.EqualsToken
      ) {
        if (ts.isIdentifier(node.left)) {
          record(node.left, node.right);
        } else if (ts.isPropertyAccessExpression(node.left) || ts.isElementAccessExpression(node.left)) {
          const aliasKey = loaderAccessPath(node.left);
          const kind = runtimeLoaderKind(node.right, aliases);
          if (aliasKey && kind) {
            recordAlias(aliasKey, kind);
          }
        }
      }
      ts.forEachChild(node, visit);
    }
    visit(source);
    if (!changed) {
      return aliases;
    }
  }

  aliases.set(LOADER_ANALYSIS_FAILURE, "unmodeled");
  return aliases;
}

function inlineHtmlRuntimeImports(code: string, expression: string): RuntimeImport[] {
  const imports: RuntimeImport[] = [];
  const seen = new Set<string>();
  const patterns = [
    /\bimport\s*\(\s*(["'`])([^"'`$]+)\1\s*\)/giu,
    /\b(?:import|export)\s+(?:[^"'`]*?\s+from\s*)?(["'])([^"']+)\1/giu,
  ];
  for (const pattern of patterns) {
    for (const match of code.matchAll(pattern)) {
      const specifier = (match[2] ?? "").replaceAll("\\", "/");
      if (specifier && !seen.has(specifier)) {
        seen.add(specifier);
        imports.push({ specifier, dynamic: true, expression });
      }
    }
  }
  if (imports.length === 0 && code.trim()) {
    imports.push({ specifier: null, dynamic: true, expression });
  }
  return imports;
}

function htmlAttributes(source: string): ReadonlyMap<string, string> {
  const attributes = new Map<string, string>();
  const pattern = /([^\s=/>]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/gu;
  for (const match of source.matchAll(pattern)) {
    attributes.set((match[1] ?? "").toLowerCase(), match[2] ?? match[3] ?? match[4] ?? "");
  }
  return attributes;
}

function decodeHtmlAttributeValue(value: string): string {
  const namedEntities: Readonly<Record<string, string>> = {
    amp: "&",
    apos: "'",
    colon: ":",
    gt: ">",
    lt: "<",
    newline: "\n",
    quot: '"',
    tab: "\t",
  };
  return value
    .replace(/&#x([\da-f]+);?/giu, (_match, digits: string) =>
      String.fromCodePoint(Number.parseInt(digits, 16)),
    )
    .replace(/&#(\d+);?/gu, (_match, digits: string) =>
      String.fromCodePoint(Number.parseInt(digits, 10)),
    )
    .replace(/&([a-z]+);/giu, (match, name: string) => namedEntities[name.toLowerCase()] ?? match);
}

function htmlRuntimeImports(file: SourceFile, depth = 0): RuntimeImport[] {
  const imports: RuntimeImport[] = [];
  if (depth > 8) {
    return [{ specifier: null, dynamic: true, expression: "nested srcdoc depth exceeds limit" }];
  }
  const source = file.source;
  const lowerSource = source.toLowerCase();
  let cursor = 0;

  while (cursor < source.length) {
    const tagStart = source.indexOf("<", cursor);
    if (tagStart < 0) {
      break;
    }
    if (source.startsWith("<!--", tagStart)) {
      const commentEnd = source.indexOf("-->", tagStart + 4);
      cursor = commentEnd < 0 ? source.length : commentEnd + 3;
      continue;
    }

    let nameStart = tagStart + 1;
    while (/\s/u.test(source[nameStart] ?? "")) {
      nameStart += 1;
    }
    if (["/", "!", "?"].includes(source[nameStart] ?? "")) {
      cursor = tagStart + 1;
      continue;
    }
    const nameMatch = /^[A-Za-z][\w:-]*/u.exec(source.slice(nameStart));
    if (!nameMatch) {
      cursor = tagStart + 1;
      continue;
    }
    const tagName = nameMatch[0].toLowerCase();
    const attributesStart = nameStart + nameMatch[0].length;
    let tagEnd = attributesStart;
    let quote: string | null = null;
    for (; tagEnd < source.length; tagEnd += 1) {
      const character = source[tagEnd];
      if (quote) {
        if (character === quote) {
          quote = null;
        }
      } else if (character === '"' || character === "'") {
        quote = character;
      } else if (character === ">") {
        break;
      }
    }
    if (tagEnd >= source.length) {
      imports.push({ specifier: null, dynamic: true, expression: `unterminated <${tagName}> tag` });
      break;
    }

    const attributeSource = source.slice(attributesStart, tagEnd);
    const attributes = htmlAttributes(attributeSource);
    for (const [name, rawValue] of attributes) {
      const value = decodeHtmlAttributeValue(rawValue).trim();
      const executableUrl = value.replace(/[\u0000-\u001f\u007f]/gu, "");
      if (name === "srcdoc") {
        imports.push(
          ...htmlRuntimeImports(
            { path: `${file.path}#srcdoc-${depth + 1}`, source: value },
            depth + 1,
          ),
        );
      } else if (name.startsWith("on") && name.length > 2) {
        imports.push(...inlineHtmlRuntimeImports(value, `inline ${name} handler in index.html`));
      } else if (/^javascript\s*:/iu.test(executableUrl)) {
        imports.push(
          ...inlineHtmlRuntimeImports(
            executableUrl.replace(/^javascript\s*:/iu, ""),
            `javascript URL in ${name} attribute in index.html`,
          ),
        );
      }
    }

    if (tagName !== "script") {
      cursor = tagEnd + 1;
      continue;
    }

    const specifier = (attributes.get("src") ?? "").replaceAll("\\", "/");
    const closeStart = lowerSource.indexOf("</script", tagEnd + 1);
    const contentEnd = closeStart < 0 ? source.length : closeStart;
    if (specifier) {
      imports.push({ specifier, dynamic: false, expression: source.slice(tagStart, tagEnd + 1) });
    } else {
      imports.push(
        ...inlineHtmlRuntimeImports(
          source.slice(tagEnd + 1, contentEnd),
          "inline script in index.html",
        ),
      );
    }
    if (closeStart < 0) {
      cursor = source.length;
    } else {
      const closeEnd = source.indexOf(">", closeStart + 2);
      cursor = closeEnd < 0 ? source.length : closeEnd + 1;
    }
  }

  return imports;
}

function isImportMetaUrl(expression: ts.Expression): boolean {
  const unwrapped = unwrapExpression(expression);
  if (!ts.isPropertyAccessExpression(unwrapped) && !ts.isElementAccessExpression(unwrapped)) {
    return false;
  }
  const name = ts.isPropertyAccessExpression(unwrapped)
    ? unwrapped.name.text
    : literalText(unwrapped.argumentExpression);
  return name === "url" && isImportMeta(unwrapped.expression);
}

function importMetaUrlTarget(expression: ts.Expression): ts.Expression | null {
  const unwrapped = unwrapExpression(expression);
  if (!ts.isNewExpression(unwrapped) && !ts.isCallExpression(unwrapped)) {
    return null;
  }
  const constructorName = loaderAccessPath(unwrapped.expression)?.split(".").at(-1);
  const base = unwrapped.arguments?.[1];
  if (constructorName !== "URL" || !base || !isImportMetaUrl(base)) {
    return null;
  }
  return unwrapped.arguments?.[0] ?? null;
}

const PLAYWRIGHT_BUILTIN_REPORTERS = new Set(["blob", "dot", "github", "html", "json", "junit", "line", "list", "null"]);
const PLAYWRIGHT_EXECUTABLE_CONFIG_KEYS = new Set(["globalSetup", "globalTeardown"]);
const PLAYWRIGHT_DEFAULT_TEST_DIRS = new Set(["e2e", "./e2e"]);

function playwrightConfigRuntimeImports(
  file: SourceFile,
  source: ts.SourceFile,
): RuntimeImport[] {
  if (!/(?:^|\/)playwright\.config\.[cm]?[jt]s$/u.test(file.path)) {
    return [];
  }

  const imports: RuntimeImport[] = [];
  function addExecutableValue(value: ts.Expression | undefined, label: string): void {
    imports.push({
      specifier: literalText(value),
      dynamic: true,
      expression: value ? `Playwright ${label}: ${value.getText(source)}` : `Playwright ${label}`,
    });
  }

  function addReporterValue(value: ts.Expression | undefined): void {
    if (!value) {
      addExecutableValue(undefined, "reporter");
      return;
    }
    const unwrapped = unwrapExpression(value);
    if (ts.isArrayLiteralExpression(unwrapped)) {
      for (const element of unwrapped.elements) {
        if (ts.isSpreadElement(element)) {
          addExecutableValue(undefined, "reporter");
          continue;
        }
        const reporter = ts.isArrayLiteralExpression(element)
          ? element.elements[0]
          : element;
        const specifier = reporter && !ts.isSpreadElement(reporter) ? literalText(reporter) : null;
        if (specifier && PLAYWRIGHT_BUILTIN_REPORTERS.has(specifier)) {
          continue;
        }
        addExecutableValue(reporter && !ts.isSpreadElement(reporter) ? reporter : undefined, "reporter");
      }
      return;
    }
    const specifier = literalText(unwrapped);
    if (!specifier || !PLAYWRIGHT_BUILTIN_REPORTERS.has(specifier)) {
      addExecutableValue(unwrapped, "reporter");
    }
  }

  function inspectConfigArray(array: ts.ArrayLiteralExpression): void {
    for (const element of array.elements) {
      if (ts.isSpreadElement(element)) {
        addExecutableValue(undefined, "spread configuration");
        continue;
      }
      const value = unwrapExpression(element);
      if (ts.isObjectLiteralExpression(value)) {
        inspectConfigObject(value);
      } else if (ts.isArrayLiteralExpression(value)) {
        inspectConfigArray(value);
      } else if (ts.isCallExpression(value) || ts.isNewExpression(value)) {
        inspectConfigValue(value);
      } else {
        addExecutableValue(undefined, "configuration element");
      }
    }
  }

  function inspectConfigProperty(name: string, value: ts.Expression | undefined): void {
    if (PLAYWRIGHT_EXECUTABLE_CONFIG_KEYS.has(name)) {
      addExecutableValue(value, name);
    } else if (name === "testDir") {
      const testDir = literalText(value);
      if (!testDir || !PLAYWRIGHT_DEFAULT_TEST_DIRS.has(testDir)) {
        addExecutableValue(undefined, `testDir ${testDir ?? "<dynamic>"}`);
      }
    } else if (name === "testMatch") {
      addExecutableValue(undefined, "testMatch custom qualification discovery");
    } else if (name === "reporter") {
      addReporterValue(value);
    } else if (name === "webServer") {
      addExecutableValue(undefined, "webServer command");
    } else if (value) {
      const nested = unwrapExpression(value);
      if (ts.isObjectLiteralExpression(nested)) {
        inspectConfigObject(nested);
      } else if (ts.isArrayLiteralExpression(nested)) {
        inspectConfigArray(nested);
      } else if (ts.isCallExpression(nested) || ts.isNewExpression(nested)) {
        inspectConfigValue(nested);
      }
    }
  }

  function inspectConfigObject(object: ts.ObjectLiteralExpression): void {
    for (const property of object.properties) {
      if (ts.isSpreadAssignment(property)) {
        addExecutableValue(undefined, "spread configuration");
        continue;
      }
      const name = propertyName(property.name);
      if (!name) {
        addExecutableValue(undefined, "computed configuration");
        continue;
      }
      const value = ts.isPropertyAssignment(property)
        ? property.initializer
        : ts.isShorthandPropertyAssignment(property)
          ? property.name
          : undefined;
      inspectConfigProperty(name, value);
    }
  }

  function inspectConfigValue(expression: ts.Expression): void {
    const config = unwrapExpression(expression);
    if (ts.isObjectLiteralExpression(config)) {
      inspectConfigObject(config);
      return;
    }
    if (ts.isArrayLiteralExpression(config)) {
      inspectConfigArray(config);
      return;
    }
    if (ts.isCallExpression(config)) {
      if (config.arguments.length === 0) {
        addExecutableValue(undefined, "configuration value");
        return;
      }
      for (const argument of config.arguments) {
        if (ts.isSpreadElement(argument)) {
          addExecutableValue(undefined, "configuration value");
          continue;
        }
        const argumentValue = unwrapExpression(argument);
        const argumentPath = loaderAccessPath(argumentValue);
        if (
          argumentPath === "module.exports" ||
          argumentPath === "exports" ||
          argumentPath === "exports.default"
        ) {
          continue;
        }
        if (ts.isObjectLiteralExpression(argumentValue)) {
          inspectConfigObject(argumentValue);
        } else if (ts.isArrayLiteralExpression(argumentValue)) {
          inspectConfigArray(argumentValue);
        } else if (ts.isCallExpression(argumentValue)) {
          inspectConfigValue(argumentValue);
        } else {
          addExecutableValue(undefined, "configuration value");
        }
      }
      return;
    }
    addExecutableValue(undefined, "configuration value");
  }

  function nodeReferencesCommonJsExport(node: ts.Node): boolean {
    let found = false;
    function visit(current: ts.Node): void {
      if (found) {
        return;
      }
      if (ts.isPropertyAccessExpression(current) || ts.isElementAccessExpression(current)) {
        const path = loaderAccessPath(current);
        if (
          path &&
          (path === "module.exports" ||
            path === "exports" ||
            path === "exports.default" ||
            path.startsWith("module.exports.") ||
            path.startsWith("exports."))
        ) {
          found = true;
          return;
        }
      }
      if (!found) {
        ts.forEachChild(current, visit);
      }
    }
    visit(node);
    return found;
  }

  function isCommonJsExportPath(path: string | null): boolean {
    return (
      path === "module.exports" ||
      path === "exports" ||
      path === "exports.default" ||
      Boolean(path && (path.startsWith("module.exports.") || path.startsWith("exports.")))
    );
  }

  function inspectCommonJsExportProperty(exportPath: string, value: ts.Expression): void {
    const prefix = exportPath.startsWith("exports.") ? "exports." : "module.exports.";
    let propertyKey = exportPath.slice(prefix.length);
    if (exportPath === "exports.default") {
      propertyKey = "default";
    }
    if (!propertyKey || propertyKey.includes(".")) {
      addExecutableValue(undefined, "unmodeled nested CommonJS export mutation");
      return;
    }
    inspectConfigProperty(propertyKey, value);
  }

  for (const statement of source.statements) {
    if (ts.isExportAssignment(statement)) {
      inspectConfigValue(statement.expression);
      continue;
    }
    if (ts.isImportDeclaration(statement) || ts.isExportDeclaration(statement)) {
      continue;
    }
    if (!ts.isExpressionStatement(statement)) {
      if (nodeReferencesCommonJsExport(statement)) {
        addExecutableValue(undefined, "unmodeled CommonJS export usage");
      }
      continue;
    }
    const expression = statement.expression;
    if (
      ts.isBinaryExpression(expression) &&
      expression.operatorToken.kind === ts.SyntaxKind.EqualsToken
    ) {
      const exportPath = loaderAccessPath(expression.left);
      if (
        exportPath === "module.exports" ||
        exportPath === "exports" ||
        exportPath === "exports.default"
      ) {
        inspectConfigValue(expression.right);
        continue;
      }
      if (isCommonJsExportPath(exportPath)) {
        inspectCommonJsExportProperty(exportPath ?? "", expression.right);
        continue;
      }
      if (nodeReferencesCommonJsExport(expression)) {
        addExecutableValue(undefined, "unmodeled CommonJS export mutation");
      }
      continue;
    }
    if (ts.isCallExpression(expression)) {
      const calleePath = loaderAccessPath(expression.expression);
      if (calleePath === "Object.assign" && expression.arguments.length > 0) {
        const target = expression.arguments[0];
        const targetPath = target && !ts.isSpreadElement(target)
          ? loaderAccessPath(unwrapExpression(target))
          : null;
        if (
          targetPath === "module.exports" ||
          targetPath === "exports" ||
          targetPath === "exports.default"
        ) {
          for (const sourceArgument of expression.arguments.slice(1)) {
            if (ts.isSpreadElement(sourceArgument)) {
              addExecutableValue(undefined, "configuration value");
              continue;
            }
            inspectConfigValue(sourceArgument);
          }
          continue;
        }
        if (isCommonJsExportPath(targetPath)) {
          addExecutableValue(undefined, "unmodeled nested CommonJS export mutation");
          continue;
        }
      }
    }
    if (nodeReferencesCommonJsExport(expression)) {
      addExecutableValue(undefined, "unmodeled CommonJS export mutation");
    }
  }
  return imports;
}

// Many entry points share dependencies. parse() replaces the AST on path or source changes.
const importsByAst = new WeakMap<ts.SourceFile, readonly RuntimeImport[]>();

function runtimeImports(file: SourceFile): readonly RuntimeImport[] {
  if (extname(file.path) === ".html") {
    return htmlRuntimeImports(file);
  }
  const source = parse(file);
  const cached = importsByAst.get(source);
  if (cached) {
    return cached;
  }
  const imports: RuntimeImport[] = [...playwrightConfigRuntimeImports(file, source)];
  const loaderAliases = runtimeLoaderAliases(file);
  if (loaderAliases.has(LOADER_ANALYSIS_FAILURE)) {
    imports.push({
      specifier: null,
      dynamic: true,
      expression: "loader alias analysis did not converge",
    });
  }

  function addStatic(node: ts.Expression | undefined): void {
    const specifier = literalText(node);
    if (specifier) {
      imports.push({ specifier, dynamic: false, expression: null });
    }
  }

  function addDynamic(node: ts.Expression | undefined, expression: ts.Node): void {
    imports.push({
      specifier: literalText(node),
      dynamic: true,
      expression: expression.getText(source),
    });
  }

  function addLoaderArguments(node: ts.CallExpression, kind: RuntimeLoaderKind): void {
    if (kind === "unmodeled") {
      addDynamic(undefined, node);
      return;
    }
    const target = node.arguments[0];
    if (kind === "glob" && target && ts.isArrayLiteralExpression(target)) {
      if (target.elements.length === 0) {
        addDynamic(undefined, node);
      }
      for (const element of target.elements) {
        addDynamic(ts.isSpreadElement(element) ? undefined : element, node);
      }
      return;
    }
    addDynamic(target, node);
  }

  function isForwardedDynamicImport(node: ts.CallExpression): boolean {
    const firstArgument = node.arguments[0];
    if (!firstArgument) {
      return false;
    }
    const argument = unwrapExpression(firstArgument);
    if (!ts.isIdentifier(argument)) {
      return false;
    }
    let current: ts.Node | undefined = node.parent;
    while (current && !ts.isSourceFile(current)) {
      if (
        ts.isArrowFunction(current) ||
        ts.isFunctionExpression(current) ||
        ts.isFunctionDeclaration(current)
      ) {
        return current.parameters.some((parameter) =>
          bindingIdentifiers(parameter.name).includes(argument.text),
        );
      }
      current = current.parent;
    }
    return false;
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
    } else if (ts.isNewExpression(node)) {
      const constructorName = loaderAccessPath(node.expression)?.split(".").at(-1);
      const importMetaTarget = importMetaUrlTarget(node);
      const hasImportMetaBase = Boolean(node.arguments?.[1] && isImportMetaUrl(node.arguments[1]));
      if (hasImportMetaBase) {
        addDynamic(constructorName === "URL" ? (importMetaTarget ?? undefined) : undefined, node);
      } else if (constructorName === "Worker" || constructorName === "SharedWorker") {
        const workerSource = node.arguments?.[0];
        addDynamic(
          workerSource ? (importMetaUrlTarget(workerSource) ?? workerSource) : undefined,
          node,
        );
      }
    } else if (ts.isCallExpression(node)) {
      if (node.expression.kind === ts.SyntaxKind.ImportKeyword) {
        if (!isForwardedDynamicImport(node)) {
          addDynamic(node.arguments[0], node);
        }
      } else if (node.arguments[1] && isImportMetaUrl(node.arguments[1])) {
        const constructorName = loaderAccessPath(node.expression)?.split(".").at(-1);
        addDynamic(constructorName === "URL" ? node.arguments[0] : undefined, node);
      } else {
        const loaderKind = runtimeLoaderKind(node.expression, loaderAliases);
        const loaderMember =
          ts.isPropertyAccessExpression(node.expression) || ts.isElementAccessExpression(node.expression)
            ? propertyName(
                ts.isPropertyAccessExpression(node.expression)
                  ? node.expression.name
                  : node.expression.argumentExpression,
              )
            : null;
        if (
          loaderKind &&
          loaderKind !== "requireFactory" &&
          !["bind", "entries", "keys", "next", "values"].includes(loaderMember ?? "")
        ) {
          addLoaderArguments(node, loaderKind);
        }
      }
    }
    ts.forEachChild(node, visit);
  }

  visit(source);
  importsByAst.set(source, imports);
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
  return path.startsWith("tests/") || isDevelopmentMockPath(path);
}

function isFixtureDataSupportPath(path: string): boolean {
  return (
    /(?:^|\/)(?:data|fixtures?|__fixtures__)(?:\/|$)/iu.test(path) ||
    /(?:fixture|seed|sample|demoData|mock)/iu.test(posix.basename(path))
  );
}

function hasBrowserGlobalAccess(file: SourceFile): boolean {
  if (extname(file.path) === ".html") {
    return false;
  }
  let found = false;
  function visit(node: ts.Node): void {
    if (
      ts.isIdentifier(node) &&
      [
        "window",
        "globalThis",
        "self",
        "document",
        "navigator",
        "top",
        "parent",
        "frames",
        "opener",
      ].includes(node.text) &&
      !isNamePosition(node)
    ) {
      found = true;
      return;
    }
    if (!found) {
      ts.forEachChild(node, visit);
    }
  }
  visit(parse(file));
  return found;
}

function isDevelopmentMockPath(path: string): boolean {
  return (
    path === "src/mocks" ||
    path.startsWith("src/mocks/") ||
    path === "src/dev" ||
    path.startsWith("src/dev/")
  );
}

function isEndToEndPath(path: string): boolean {
  return path.startsWith("e2e/") || path.includes("playwright");
}

function isProductionPath(path: string): boolean {
  return path.startsWith("src/") && !path.startsWith("src/mocks/") && !path.startsWith("src/dev/");
}

function isViteConfigPath(path: string): boolean {
  return /(?:^|\/)vite\.config\.[cm]?[jt]s$/u.test(path);
}

function viteConfigViolation(file: SourceFile): string | null {
  if (!isViteConfigPath(file.path)) {
    return null;
  }

  const source = parse(file);
  const defineConfigNames = new Set<string>();
  const reviewedPluginFactories = new Set<string>();

  for (const statement of source.statements) {
    if (!ts.isImportDeclaration(statement)) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    const clause = statement.importClause;
    if (!module || !clause || clause.isTypeOnly) {
      continue;
    }
    if (module === "vite") {
      const bindings = clause.namedBindings;
      if (bindings && ts.isNamedImports(bindings)) {
        for (const element of bindings.elements) {
          if ((element.propertyName?.text ?? element.name.text) === "defineConfig") {
            defineConfigNames.add(element.name.text);
          }
        }
      }
    }
    if (module === "@vitejs/plugin-react") {
      if (clause.name) {
        reviewedPluginFactories.add(clause.name.text);
      }
      const bindings = clause.namedBindings;
      if (bindings && ts.isNamedImports(bindings)) {
        for (const element of bindings.elements) {
          reviewedPluginFactories.add(element.name.text);
        }
      }
    }
  }

  for (const imported of runtimeImports(file)) {
    if (!imported.specifier) {
      return `${file.path}: unmodeled config import ${imported.expression ?? "<unknown>"}`;
    }
    const base = localImportBase(file.path, imported.specifier);
    if (base) {
      if (isRestrictedSupportPath(base)) {
        return `${file.path}: config import reaches ${base}`;
      }
      return `${file.path}: unreviewed config import ${imported.specifier}`;
    }
    if (!(SAFE_VITE_CONFIG_EXTERNAL_MODULES as readonly string[]).includes(imported.specifier)) {
      return `${file.path}: unaudited config runtime import ${imported.specifier}`;
    }
  }

  const exportAssignment = source.statements.find(ts.isExportAssignment);
  const exported = exportAssignment ? unwrapExpression(exportAssignment.expression) : null;
  if (
    !exported ||
    !ts.isCallExpression(exported) ||
    !ts.isIdentifier(exported.expression) ||
    !defineConfigNames.has(exported.expression.text)
  ) {
    return `${file.path}: config must use the reviewed defineConfig entry`;
  }
  const configArgument = exported.arguments[0];
  if (!configArgument || !ts.isObjectLiteralExpression(unwrapExpression(configArgument))) {
    return `${file.path}: unmodeled config factory`;
  }
  const config = unwrapExpression(configArgument) as ts.ObjectLiteralExpression;

  function exactProperties(
    object: ts.ObjectLiteralExpression,
    expected: ReadonlySet<string>,
    label: string,
  ): { readonly properties: ReadonlyMap<string, ts.Expression> } | { readonly error: string } {
    const properties = new Map<string, ts.Expression>();
    for (const property of object.properties) {
      if (ts.isSpreadAssignment(property)) {
        return { error: `${file.path}: unmodeled config spread in ${label}` };
      }
      const name = propertyName(property.name);
      if (!ts.isPropertyAssignment(property) || !name || properties.has(name)) {
        return { error: `${file.path}: ${label} is not in the reviewed exact config` };
      }
      if (!expected.has(name)) {
        if (name === "alias" || name === "resolve") {
          return { error: `${file.path}: config alias is not in the reviewed positive allowlist` };
        }
        return { error: `${file.path}: ${label}.${name} is not in the reviewed exact config` };
      }
      properties.set(name, unwrapExpression(property.initializer));
    }
    return { properties };
  }

  const topLevel = exactProperties(
    config,
    new Set(["plugins", "build", "server", "preview"]),
    "config",
  );
  if ("error" in topLevel) {
    return topLevel.error;
  }

  const plugins = topLevel.properties.get("plugins");
  if (!plugins || !ts.isArrayLiteralExpression(plugins) || plugins.elements.length !== 1) {
    return `${file.path}: config plugin is not in the reviewed positive allowlist`;
  }
  const plugin = plugins.elements[0];
  const pluginExpression = plugin && !ts.isSpreadElement(plugin) ? unwrapExpression(plugin) : null;
  if (
    !pluginExpression ||
    !ts.isCallExpression(pluginExpression) ||
    !ts.isIdentifier(pluginExpression.expression) ||
    !reviewedPluginFactories.has(pluginExpression.expression.text) ||
    pluginExpression.arguments.length !== 0
  ) {
    return `${file.path}: config plugin is not in the reviewed positive allowlist`;
  }

  const build = topLevel.properties.get("build");
  if (!build || !ts.isObjectLiteralExpression(build)) {
    return `${file.path}: config.build is not in the reviewed exact config`;
  }
  const exactBuild = exactProperties(
    build,
    new Set(["outDir", "emptyOutDir", "rollupOptions"]),
    "config.build",
  );
  if ("error" in exactBuild) {
    return exactBuild.error;
  }
  const outDir = exactBuild.properties.get("outDir");
  const emptyOutDir = exactBuild.properties.get("emptyOutDir");
  const rollupOptions = exactBuild.properties.get("rollupOptions");
  if (
    !outDir ||
    !ts.isStringLiteralLike(outDir) ||
    outDir.text !== "../../crates/terminalq-api/assets/web" ||
    emptyOutDir?.kind !== ts.SyntaxKind.TrueKeyword ||
    !rollupOptions ||
    !ts.isObjectLiteralExpression(rollupOptions)
  ) {
    return `${file.path}: config.build is not in the reviewed exact config`;
  }
  const exactRollup = exactProperties(
    rollupOptions,
    new Set(["output"]),
    "config.build.rollupOptions",
  );
  if ("error" in exactRollup) {
    return exactRollup.error;
  }
  const output = exactRollup.properties.get("output");
  if (!output || !ts.isObjectLiteralExpression(output)) {
    return `${file.path}: config.build.rollupOptions.output is not in the reviewed exact config`;
  }
  const exactOutput = exactProperties(
    output,
    new Set(["entryFileNames", "chunkFileNames", "assetFileNames"]),
    "config.build.rollupOptions.output",
  );
  if ("error" in exactOutput) {
    return exactOutput.error;
  }
  const expectedOutputNames = new Map([
    ["entryFileNames", "assets/app.js"],
    ["chunkFileNames", "assets/[name].js"],
    ["assetFileNames", "assets/[name][extname]"],
  ]);
  for (const [name, expected] of expectedOutputNames) {
    const value = exactOutput.properties.get(name);
    if (!value || !ts.isStringLiteralLike(value) || value.text !== expected) {
      return `${file.path}: config.build.rollupOptions.output is not in the reviewed exact config`;
    }
  }

  for (const sectionName of ["server", "preview"] as const) {
    const section = topLevel.properties.get(sectionName);
    if (!section || !ts.isObjectLiteralExpression(section)) {
      return `${file.path}: config.${sectionName} is not in the reviewed exact config`;
    }
    const exactSection = exactProperties(
      section,
      new Set(["host", "strictPort", "proxy"]),
      `config.${sectionName}`,
    );
    if ("error" in exactSection) {
      return exactSection.error;
    }
    const host = exactSection.properties.get("host");
    const strictPort = exactSection.properties.get("strictPort");
    const proxy = exactSection.properties.get("proxy");
    if (
      !host ||
      !ts.isStringLiteralLike(host) ||
      host.text !== "127.0.0.1" ||
      strictPort?.kind !== ts.SyntaxKind.TrueKeyword ||
      !proxy ||
      !ts.isIdentifier(proxy) ||
      proxy.text !== "apiProxy"
    ) {
      return `${file.path}: config.${sectionName} is not in the reviewed exact config`;
    }
  }

  const supportStatements = source.statements.filter(ts.isVariableStatement);
  const apiProxyStatement = supportStatements[0];
  if (
    supportStatements.length !== 1 ||
    !apiProxyStatement ||
    (apiProxyStatement.declarationList.flags & ts.NodeFlags.Const) === 0 ||
    apiProxyStatement.declarationList.declarations.length !== 1
  ) {
    return `${file.path}: config proxy is not in the reviewed exact config`;
  }
  const proxyDeclaration = apiProxyStatement.declarationList.declarations[0];
  const proxyInitializer = proxyDeclaration?.initializer
    ? unwrapExpression(proxyDeclaration.initializer)
    : null;
  if (
    !proxyDeclaration ||
    !ts.isIdentifier(proxyDeclaration.name) ||
    proxyDeclaration.name.text !== "apiProxy" ||
    !proxyInitializer ||
    !ts.isObjectLiteralExpression(proxyInitializer)
  ) {
    return `${file.path}: config proxy is not in the reviewed exact config`;
  }
  const exactProxy = exactProperties(proxyInitializer, new Set(["/api"]), "config proxy");
  if ("error" in exactProxy) {
    return exactProxy.error;
  }
  const apiProxy = exactProxy.properties.get("/api");
  if (!apiProxy || !ts.isObjectLiteralExpression(apiProxy)) {
    return `${file.path}: config proxy is not in the reviewed exact config`;
  }
  const exactApiProxy = exactProperties(apiProxy, new Set(["target"]), "config proxy./api");
  if ("error" in exactApiProxy) {
    return exactApiProxy.error;
  }
  const proxyTarget = exactApiProxy.properties.get("target");
  if (
    !proxyTarget ||
    !ts.isStringLiteralLike(proxyTarget) ||
    proxyTarget.text !== "http://127.0.0.1:7313"
  ) {
    return `${file.path}: config proxy is not in the reviewed exact config`;
  }

  if (
    defineConfigNames.size !== 1 ||
    !defineConfigNames.has("defineConfig") ||
    reviewedPluginFactories.size !== 1 ||
    !reviewedPluginFactories.has("react") ||
    exported.arguments.length !== 1 ||
    source.statements.some(
      (statement) =>
        !ts.isImportDeclaration(statement) &&
        statement !== exportAssignment &&
        statement !== apiProxyStatement,
    )
  ) {
    return `${file.path}: config module is not in the reviewed exact config`;
  }

  return null;
}

function isTransportOwner(path: string): boolean {
  return path.startsWith("src/api/");
}

function isActualHookTransportOwner(file: SourceFile): boolean {
  const hooks = actualReactHookNames(file);
  if (hooks.size === 0) {
    return false;
  }

  for (const statement of parse(file).statements) {
    if (ts.isFunctionDeclaration(statement) && hasExportModifier(statement)) {
      if (!statement.name || !hooks.has(statement.name.text)) {
        return false;
      }
      continue;
    }
    if (ts.isVariableStatement(statement) && hasExportModifier(statement)) {
      if (
        statement.declarationList.declarations.some(
          (declaration) => !ts.isIdentifier(declaration.name) || !hooks.has(declaration.name.text),
        )
      ) {
        return false;
      }
      continue;
    }
    if (ts.isClassDeclaration(statement) && hasExportModifier(statement)) {
      return false;
    }
    if (ts.isExportAssignment(statement)) {
      const exported = unwrapExpression(statement.expression);
      if (!ts.isIdentifier(exported) || !hooks.has(exported.text)) {
        return false;
      }
      continue;
    }
    if (
      ts.isExportDeclaration(statement) &&
      !statement.isTypeOnly &&
      statement.exportClause &&
      ts.isNamedExports(statement.exportClause)
    ) {
      for (const element of statement.exportClause.elements) {
        if (!element.isTypeOnly && !hooks.has(element.name.text)) {
          return false;
        }
      }
    }
  }

  return true;
}

function isComponentSource(file: SourceFile): boolean {
  const path = file.path;
  const componentLike =
    path.startsWith("src/components/") ||
    [".jsx", ".tsx"].includes(extname(path)) ||
    productionComponents(file).length > 0 ||
    /(?:^|\/)(?:App|main)\.[cm]?[jt]s$/.test(path);
  return (
    path.startsWith("src/") &&
    componentLike &&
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

const COMPONENT_ASSET_EXTENSIONS = new Set([
  ".avif",
  ".bmp",
  ".css",
  ".eot",
  ".gif",
  ".ico",
  ".jpeg",
  ".jpg",
  ".less",
  ".mp3",
  ".mp4",
  ".otf",
  ".pdf",
  ".png",
  ".sass",
  ".scss",
  ".svg",
  ".ttf",
  ".wav",
  ".webm",
  ".webp",
  ".woff",
  ".woff2",
]);

function isAllowedComponentAssetImport(module: string): boolean {
  const path = module.split(/[?#]/u, 1)[0]?.toLowerCase() ?? "";
  return COMPONENT_ASSET_EXTENSIONS.has(extname(path));
}

type ComponentFunction = ts.FunctionDeclaration | ts.FunctionExpression | ts.ArrowFunction;
type ComponentClass = ts.ClassDeclaration | ts.ClassExpression;
type ComponentDeclaration = ComponentFunction | ComponentClass | ts.CallExpression;

interface ProductionComponent {
  readonly name: string;
  readonly declaration: ComponentDeclaration;
  readonly contextualType?: ts.TypeNode;
  readonly unrecognizedHoc?: boolean;
  readonly unresolvedValue?: boolean;
  readonly ownerFile?: SourceFile;
}

function nestedComponentFunctions(expression: ts.Expression): readonly ComponentFunction[] {
  const unwrapped = unwrapExpression(expression);
  if (ts.isArrowFunction(unwrapped) || ts.isFunctionExpression(unwrapped)) {
    return [unwrapped];
  }
  if (ts.isCallExpression(unwrapped)) {
    return unwrapped.arguments.flatMap((argument) =>
      ts.isSpreadElement(argument) ? [] : nestedComponentFunctions(argument),
    );
  }
  return [];
}

function hasDefaultModifier(node: ts.Node & { readonly modifiers?: ts.NodeArray<ts.ModifierLike> }): boolean {
  return node.modifiers?.some((modifier) => modifier.kind === ts.SyntaxKind.DefaultKeyword) ?? false;
}

function hasExportModifier(node: ts.Node & { readonly modifiers?: ts.NodeArray<ts.ModifierLike> }): boolean {
  return node.modifiers?.some((modifier) => modifier.kind === ts.SyntaxKind.ExportKeyword) ?? false;
}

function isReactHookName(name: string): boolean {
  return /^use[A-Z]/.test(name);
}

function actualReactHookNames(
  file: SourceFile,
  filesByPath?: ReadonlyMap<string, SourceFile>,
  visiting: ReadonlySet<string> = new Set(),
): ReadonlySet<string> {
  if (visiting.has(file.path)) {
    return new Set();
  }
  const nextVisiting = new Set(visiting);
  nextVisiting.add(file.path);
  const source = parse(file);
  const localHooks = new Set<string>();
  const names = new Set<string>();

  for (const statement of source.statements) {
    if (
      ts.isFunctionDeclaration(statement) &&
      statement.name &&
      isReactHookName(statement.name.text)
    ) {
      localHooks.add(statement.name.text);
      if (hasExportModifier(statement)) {
        names.add(statement.name.text);
        if (hasDefaultModifier(statement)) {
          names.add("default");
        }
      }
      continue;
    }
    if (!ts.isVariableStatement(statement)) {
      continue;
    }
    for (const declaration of statement.declarationList.declarations) {
      if (
        ts.isIdentifier(declaration.name) &&
        isReactHookName(declaration.name.text) &&
        declaration.initializer &&
        (ts.isArrowFunction(unwrapExpression(declaration.initializer)) ||
          ts.isFunctionExpression(unwrapExpression(declaration.initializer)))
      ) {
        localHooks.add(declaration.name.text);
        if (hasExportModifier(statement)) {
          names.add(declaration.name.text);
        }
      }
    }
  }

  for (const statement of source.statements) {
    if (ts.isExportAssignment(statement) && ts.isIdentifier(statement.expression)) {
      if (localHooks.has(statement.expression.text)) {
        names.add(statement.expression.text);
        names.add("default");
      }
      continue;
    }
    if (!ts.isExportDeclaration(statement) || !statement.exportClause || !ts.isNamedExports(statement.exportClause)) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    if (!module) {
      for (const element of statement.exportClause.elements) {
        const localName = element.propertyName?.text ?? element.name.text;
        if (localHooks.has(localName)) {
          names.add(localName);
          names.add(element.name.text);
        }
      }
      continue;
    }
    if (!filesByPath) {
      continue;
    }
    const imported = resolveLocalImport(file.path, module, filesByPath);
    if (!imported) {
      continue;
    }
    const importedHooks = actualReactHookNames(imported, filesByPath, nextVisiting);
    for (const element of statement.exportClause.elements) {
      const importedName = element.propertyName?.text ?? element.name.text;
      if (importedHooks.has(importedName)) {
        names.add(element.name.text);
      }
    }
  }

  for (const statement of source.statements) {
    if (
      ts.isExportDeclaration(statement) &&
      !statement.exportClause &&
      filesByPath
    ) {
      const module = literalText(statement.moduleSpecifier);
      const imported = module ? resolveLocalImport(file.path, module, filesByPath) : null;
      if (imported) {
        for (const name of actualReactHookNames(imported, filesByPath, nextVisiting)) {
          if (name !== "default") {
            names.add(name);
          }
        }
      }
    }
  }

  return names;
}

function isExportedReactHookDeclaration(
  node: ts.Node,
  exportedHookNames: ReadonlySet<string>,
): boolean {
  if (
    ts.isFunctionDeclaration(node) &&
    node.name &&
    isReactHookName(node.name.text) &&
    exportedHookNames.has(node.name.text)
  ) {
    return true;
  }
  if (
    !ts.isVariableDeclaration(node) ||
    !ts.isIdentifier(node.name) ||
    !isReactHookName(node.name.text) ||
    !exportedHookNames.has(node.name.text)
  ) {
    return false;
  }
  return (
    node.initializer !== undefined &&
    (ts.isArrowFunction(unwrapExpression(node.initializer)) ||
      ts.isFunctionExpression(unwrapExpression(node.initializer)))
  );
}

function isComponentName(name: string): boolean {
  return name === "default" || /^[A-Z]/.test(name);
}

function productionComponents(file: SourceFile): readonly ProductionComponent[] {
  if (
    !isProductionPath(file.path) ||
    ![".tsx", ".ts", ".jsx", ".js"].includes(extname(file.path))
  ) {
    return [];
  }

  const source = parse(file);
  const components: ProductionComponent[] = [];
  const resolvingLocalAliases = new Set<string>();

  function addExpressionComponents(
    name: string,
    expression: ts.Expression,
    contextualType?: ts.TypeNode,
  ): void {
    const nested = nestedComponentFunctions(expression);
    if (nested.length > 0) {
      for (const declaration of nested) {
        components.push({ name, declaration, contextualType });
      }
      return;
    }
    const unwrapped = unwrapExpression(expression);
    if (ts.isIdentifier(unwrapped)) {
      const key = `${name}:${unwrapped.text}`;
      if (!resolvingLocalAliases.has(key)) {
        resolvingLocalAliases.add(key);
        addLocalDeclaration(unwrapped.text, name);
        resolvingLocalAliases.delete(key);
      }
      return;
    }
    if (ts.isClassExpression(unwrapped)) {
      const extendsReactComponent = unwrapped.heritageClauses?.some((clause) =>
        clause.types.some((type) =>
          ["Component", "PureComponent"].includes(type.expression.getText().split(".").at(-1) ?? ""),
        ),
      );
      if (extendsReactComponent) {
        components.push({ name, declaration: unwrapped, contextualType });
      }
      return;
    }
    if (ts.isCallExpression(unwrapped)) {
      components.push({
        name,
        declaration: unwrapped,
        contextualType,
        unrecognizedHoc: true,
      });
    }
  }

  function addLocalDeclaration(localName: string, exportedName: string): void {
    for (const statement of source.statements) {
      if (
        ts.isFunctionDeclaration(statement) &&
        statement.body &&
        statement.name?.text === localName
      ) {
        components.push({ name: exportedName, declaration: statement });
        return;
      }
      if (ts.isClassDeclaration(statement) && statement.name?.text === localName) {
        const extendsReactComponent = statement.heritageClauses?.some((clause) =>
          clause.types.some((type) =>
            ["Component", "PureComponent"].includes(type.expression.getText().split(".").at(-1) ?? ""),
          ),
        );
        if (extendsReactComponent) {
          components.push({ name: exportedName, declaration: statement });
        }
        return;
      }
      if (!ts.isVariableStatement(statement)) {
        continue;
      }
      const declaration = statement.declarationList.declarations.find(
        (candidate) => ts.isIdentifier(candidate.name) && candidate.name.text === localName,
      );
      if (declaration?.initializer) {
        addExpressionComponents(exportedName, declaration.initializer, declaration.type);
        return;
      }
    }
  }

  for (const statement of source.statements) {
    if (ts.isClassDeclaration(statement)) {
      const isDefault = hasDefaultModifier(statement);
      const name = isDefault ? "default" : (statement.name?.text ?? "");
      if (isDefault || isComponentName(name)) {
        const extendsReactComponent = statement.heritageClauses?.some((clause) =>
          clause.types.some((type) =>
            ["Component", "PureComponent"].includes(type.expression.getText().split(".").at(-1) ?? ""),
          ),
        );
        if (extendsReactComponent) {
          components.push({ name, declaration: statement });
        }
      }
      continue;
    }
    if (ts.isFunctionDeclaration(statement) && statement.body) {
      const isDefault = hasDefaultModifier(statement);
      const name = isDefault ? "default" : (statement.name?.text ?? "");
      if (isDefault || isComponentName(name)) {
        components.push({ name, declaration: statement });
      }
      continue;
    }
    if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        if (!ts.isIdentifier(declaration.name) || !isComponentName(declaration.name.text) || !declaration.initializer) {
          continue;
        }
        addExpressionComponents(declaration.name.text, declaration.initializer, declaration.type);
      }
      continue;
    }
    if (ts.isExportDeclaration(statement) && !statement.moduleSpecifier) {
      const clause = statement.exportClause;
      if (clause && ts.isNamedExports(clause)) {
        for (const element of clause.elements) {
          const exportedName = element.name.text;
          if (isComponentName(exportedName)) {
            addLocalDeclaration(element.propertyName?.text ?? element.name.text, exportedName);
          }
        }
      }
      continue;
    }
    if (ts.isExportAssignment(statement) && !statement.isExportEquals) {
      const expression = unwrapExpression(statement.expression);
      if (ts.isIdentifier(expression)) {
        addLocalDeclaration(expression.text, "default");
      } else {
        addExpressionComponents("default", statement.expression);
      }
    }
  }

  function collectNestedComponents(node: ts.Node): void {
    if (ts.isFunctionDeclaration(node) && node.body && node.name && isComponentName(node.name.text)) {
      components.push({ name: node.name.text, declaration: node });
    } else if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && isComponentName(node.name.text) && node.initializer) {
      addExpressionComponents(node.name.text, node.initializer, node.type);
    } else if (ts.isClassDeclaration(node) && node.name && isComponentName(node.name.text)) {
      const extendsReactComponent = node.heritageClauses?.some((clause) =>
        clause.types.some((type) =>
          ["Component", "PureComponent"].includes(type.expression.getText().split(".").at(-1) ?? ""),
        ),
      );
      if (extendsReactComponent) {
        components.push({ name: node.name.text, declaration: node });
      }
    }
    ts.forEachChild(node, collectNestedComponents);
  }
  collectNestedComponents(source);

  const unique = new Map<string, ProductionComponent>();
  for (const component of components) {
    const key = `${component.name}:${component.declaration.pos}:${component.declaration.end}`;
    unique.set(key, component);
  }
  return [...unique.values()];
}

function localComponentsForExport(
  file: SourceFile,
  localName: string,
  exportedName: string,
): readonly ProductionComponent[] {
  const source = parse(file);
  const components: ProductionComponent[] = [];
  const resolvingAliases = new Set<string>();

  function addExpression(expression: ts.Expression, contextualType?: ts.TypeNode): void {
    const nested = nestedComponentFunctions(expression);
    if (nested.length > 0) {
      for (const declaration of nested) {
        components.push({ name: exportedName, declaration, contextualType, ownerFile: file });
      }
      return;
    }
    const unwrapped = unwrapExpression(expression);
    if (ts.isIdentifier(unwrapped)) {
      addLocal(unwrapped.text);
    } else if (ts.isClassExpression(unwrapped)) {
      components.push({ name: exportedName, declaration: unwrapped, contextualType, ownerFile: file });
    } else if (ts.isCallExpression(unwrapped)) {
      components.push({
        name: exportedName,
        declaration: unwrapped,
        contextualType,
        unrecognizedHoc: true,
        ownerFile: file,
      });
    }
  }

  function addLocal(name: string): void {
    if (resolvingAliases.has(name)) {
      return;
    }
    resolvingAliases.add(name);
    for (const statement of source.statements) {
      if (
        ts.isFunctionDeclaration(statement) &&
        statement.body &&
        statement.name?.text === name
      ) {
        components.push({ name: exportedName, declaration: statement, ownerFile: file });
        break;
      }
      if (ts.isClassDeclaration(statement) && statement.name?.text === name) {
        components.push({ name: exportedName, declaration: statement, ownerFile: file });
        break;
      }
      if (ts.isVariableStatement(statement)) {
        const declaration = statement.declarationList.declarations.find(
          (candidate) => ts.isIdentifier(candidate.name) && candidate.name.text === name,
        );
        if (declaration?.initializer) {
          addExpression(declaration.initializer, declaration.type);
          break;
        }
      }
    }
    resolvingAliases.delete(name);
  }

  addLocal(localName);
  return components;
}

interface ImportedComponentBinding {
  readonly file: SourceFile;
  readonly exportName: string;
}

function importedComponentBinding(
  file: SourceFile,
  localName: string,
  filesByPath: ReadonlyMap<string, SourceFile>,
): ImportedComponentBinding | null {
  for (const statement of parse(file).statements) {
    if (!ts.isImportDeclaration(statement) || statement.importClause?.isTypeOnly) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    const target = module ? resolveLocalImport(file.path, module, filesByPath) : null;
    if (!target) {
      continue;
    }
    const clause = statement.importClause;
    if (clause?.name?.text === localName) {
      return { file: target, exportName: "default" };
    }
    const bindings = clause?.namedBindings;
    if (bindings && ts.isNamedImports(bindings)) {
      const imported = bindings.elements.find((element) => element.name.text === localName);
      if (imported && !imported.isTypeOnly) {
        return {
          file: target,
          exportName: imported.propertyName?.text ?? imported.name.text,
        };
      }
    }
  }
  return null;
}

function resolveExportedComponents(
  file: SourceFile,
  exportName: string,
  filesByPath: ReadonlyMap<string, SourceFile>,
  visiting: ReadonlySet<string> = new Set(),
): readonly ProductionComponent[] {
  const key = `${file.path}:${exportName}`;
  if (visiting.has(key)) {
    return [];
  }
  const nextVisiting = new Set(visiting);
  nextVisiting.add(key);

  const local = localComponentsForExport(file, exportName, exportName);
  if (local.length > 0) {
    return local;
  }
  const importedBinding = importedComponentBinding(file, exportName, filesByPath);
  if (importedBinding) {
    return resolveExportedComponents(
      importedBinding.file,
      importedBinding.exportName,
      filesByPath,
      nextVisiting,
    );
  }

  for (const statement of parse(file).statements) {
    if (!ts.isExportDeclaration(statement)) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    const target = module ? resolveLocalImport(file.path, module, filesByPath) : null;
    const clause = statement.exportClause;
    if (clause && ts.isNamedExports(clause)) {
      const exported = clause.elements.find((element) => element.name.text === exportName);
      if (!exported) {
        continue;
      }
      const originalName = exported.propertyName?.text ?? exported.name.text;
      if (target) {
        return resolveExportedComponents(target, originalName, filesByPath, nextVisiting);
      }
      const importedOriginal = importedComponentBinding(file, originalName, filesByPath);
      if (importedOriginal) {
        return resolveExportedComponents(
          importedOriginal.file,
          importedOriginal.exportName,
          filesByPath,
          nextVisiting,
        );
      }
      return localComponentsForExport(file, originalName, exportName);
    }
    if (!clause && target) {
      const resolved = resolveExportedComponents(target, exportName, filesByPath, nextVisiting);
      if (resolved.length > 0) {
        return resolved;
      }
    }
  }
  return [];
}

function productionComponentsWithReExports(
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
): readonly ProductionComponent[] {
  const components = [...productionComponents(file)];
  for (const statement of parse(file).statements) {
    if (!ts.isExportDeclaration(statement)) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    const target = module ? resolveLocalImport(file.path, module, filesByPath) : null;
    const clause = statement.exportClause;
    if (!clause || !ts.isNamedExports(clause) || (module !== null && !target)) {
      continue;
    }
    for (const element of clause.elements) {
      if (!isComponentName(element.name.text)) {
        continue;
      }
      const originalName = element.propertyName?.text ?? element.name.text;
      const resolvedComponents = target
        ? resolveExportedComponents(target, originalName, filesByPath)
        : resolveExportedComponents(file, element.name.text, filesByPath);
      for (const resolved of resolvedComponents) {
        components.push({ ...resolved, name: element.name.text });
      }
    }
  }

  const source = parse(file);

  interface ComponentBindingResolution {
    readonly binding: ImportedComponentBinding | null;
    readonly local: boolean;
    readonly unresolved: boolean;
  }

  const unresolvedResolution: ComponentBindingResolution = {
    binding: null,
    local: false,
    unresolved: true,
  };
  const localResolution: ComponentBindingResolution = {
    binding: null,
    local: true,
    unresolved: false,
  };

  function namespaceImportedComponentBinding(
    namespaceName: string,
    exportName: string,
  ): ImportedComponentBinding | null {
    for (const statement of source.statements) {
      if (!ts.isImportDeclaration(statement) || statement.importClause?.isTypeOnly) {
        continue;
      }
      const bindings = statement.importClause?.namedBindings;
      if (!bindings || !ts.isNamespaceImport(bindings) || bindings.name.text !== namespaceName) {
        continue;
      }
      const module = literalText(statement.moduleSpecifier);
      const target = module ? resolveLocalImport(file.path, module, filesByPath) : null;
      return target ? { file: target, exportName } : null;
    }
    return null;
  }

  function declarationsBindingName(name: ts.BindingName, target: string): boolean {
    return bindingIdentifiers(name).includes(target);
  }

  function variableDeclarationsFor(target: string): readonly ts.VariableDeclaration[] {
    const declarations: ts.VariableDeclaration[] = [];
    function visit(node: ts.Node): void {
      if (ts.isVariableDeclaration(node) && declarationsBindingName(node.name, target)) {
        declarations.push(node);
      }
      ts.forEachChild(node, visit);
    }
    visit(source);
    return declarations;
  }

  function localDeclarationExists(name: string): boolean {
    let exists = false;
    function visit(node: ts.Node): void {
      if (
        (ts.isFunctionDeclaration(node) || ts.isClassDeclaration(node)) &&
        node.name?.text === name
      ) {
        exists = true;
        return;
      }
      ts.forEachChild(node, visit);
    }
    visit(source);
    return exists;
  }

  function componentBindingFromMember(
    objectExpression: ts.Expression,
    memberName: string,
    visiting: ReadonlySet<string>,
  ): ComponentBindingResolution {
    const object = unwrapExpression(objectExpression);
    if (ts.isIdentifier(object)) {
      const namespaceBinding = namespaceImportedComponentBinding(object.text, memberName);
      if (namespaceBinding) {
        return { binding: namespaceBinding, local: false, unresolved: false };
      }
      for (const declaration of variableDeclarationsFor(object.text)) {
        if (ts.isIdentifier(declaration.name) && declaration.initializer) {
          const resolved = componentBindingFromMember(declaration.initializer, memberName, visiting);
          if (!resolved.unresolved) {
            return resolved;
          }
        }
      }
      return unresolvedResolution;
    }
    if (ts.isObjectLiteralExpression(object)) {
      for (const property of object.properties) {
        if (propertyName(property.name) !== memberName) {
          continue;
        }
        if (ts.isPropertyAssignment(property)) {
          return componentBindingFromExpression(property.initializer, visiting);
        }
        if (ts.isShorthandPropertyAssignment(property)) {
          return componentBindingFromExpression(property.name, visiting);
        }
        return unresolvedResolution;
      }
      return unresolvedResolution;
    }
    if (ts.isArrayLiteralExpression(object)) {
      const index = Number(memberName);
      const selected = Number.isInteger(index) ? object.elements[index] : undefined;
      if (selected && !ts.isOmittedExpression(selected)) {
        return componentBindingFromExpression(
          ts.isSpreadElement(selected) ? selected.expression : selected,
          visiting,
        );
      }
      return unresolvedResolution;
    }
    return unresolvedResolution;
  }

  function bindingPatternResolution(
    declaration: ts.VariableDeclaration,
    target: string,
    visiting: ReadonlySet<string>,
  ): ComponentBindingResolution {
    if (!declaration.initializer) {
      return unresolvedResolution;
    }
    if (ts.isIdentifier(declaration.name)) {
      return componentBindingFromExpression(declaration.initializer, visiting);
    }
    if (ts.isObjectBindingPattern(declaration.name)) {
      for (const element of declaration.name.elements) {
        if (!declarationsBindingName(element.name, target)) {
          continue;
        }
        const memberName = propertyName(element.propertyName) ??
          (ts.isIdentifier(element.name) ? element.name.text : null);
        return memberName
          ? componentBindingFromMember(declaration.initializer, memberName, visiting)
          : unresolvedResolution;
      }
      return unresolvedResolution;
    }
    for (const [index, element] of declaration.name.elements.entries()) {
      if (!ts.isOmittedExpression(element) && declarationsBindingName(element.name, target)) {
        return componentBindingFromMember(declaration.initializer, String(index), visiting);
      }
    }
    return unresolvedResolution;
  }

  function componentBindingFromExpression(
    expression: ts.Expression,
    visiting: ReadonlySet<string> = new Set(),
  ): ComponentBindingResolution {
    const candidate = unwrapExpression(expression);
    if (ts.isIdentifier(candidate)) {
      if (["Fragment", "StrictMode", "Suspense"].includes(candidate.text)) {
        return localResolution;
      }
      const imported = importedComponentBinding(file, candidate.text, filesByPath);
      if (imported) {
        return { binding: imported, local: false, unresolved: false };
      }
      if (visiting.has(candidate.text)) {
        return unresolvedResolution;
      }
      const nextVisiting = new Set(visiting);
      nextVisiting.add(candidate.text);
      for (const declaration of variableDeclarationsFor(candidate.text)) {
        const resolved = bindingPatternResolution(declaration, candidate.text, nextVisiting);
        if (!resolved.unresolved) {
          return resolved;
        }
      }
      return localDeclarationExists(candidate.text) ? localResolution : unresolvedResolution;
    }
    if (ts.isPropertyAccessExpression(candidate) || ts.isElementAccessExpression(candidate)) {
      const memberName = ts.isPropertyAccessExpression(candidate)
        ? candidate.name.text
        : literalText(candidate.argumentExpression) ??
          (ts.isNumericLiteral(unwrapExpression(candidate.argumentExpression))
            ? unwrapExpression(candidate.argumentExpression).getText()
            : null);
      return memberName
        ? componentBindingFromMember(candidate.expression, memberName, visiting)
        : unresolvedResolution;
    }
    if (ts.isArrayLiteralExpression(candidate)) {
      const resolutions = candidate.elements
        .filter((element): element is ts.Expression => !ts.isOmittedExpression(element))
        .map((element) =>
          componentBindingFromExpression(
            ts.isSpreadElement(element) ? element.expression : element,
            visiting,
          ),
        );
      return resolutions.length === 1 ? (resolutions[0] ?? unresolvedResolution) : unresolvedResolution;
    }
    return unresolvedResolution;
  }

  const importedComponentUsages: Array<{
    readonly displayName: string;
    readonly binding: ImportedComponentBinding;
  }> = [];
  let unresolvedComponentUsage: string | null = null;

  function recordComponentUsage(displayName: string, expression: ts.Expression): void {
    const resolution = componentBindingFromExpression(expression);
    if (resolution.binding) {
      importedComponentUsages.push({ displayName, binding: resolution.binding });
    } else if (!resolution.local) {
      unresolvedComponentUsage ??= displayName;
    }
  }

  function isCreateElementCall(node: ts.CallExpression): boolean {
    const expression = unwrapExpression(node.expression);
    if (ts.isIdentifier(expression)) {
      return ["createElement", "jsx", "jsxs", "_jsx", "_jsxs"].includes(expression.text);
    }
    if (ts.isPropertyAccessExpression(expression) || ts.isElementAccessExpression(expression)) {
      const name = ts.isPropertyAccessExpression(expression)
        ? expression.name.text
        : literalText(expression.argumentExpression);
      return ["createElement", "jsx", "jsxs", "_jsx", "_jsxs"].includes(name ?? "");
    }
    return false;
  }

  function collectComponentUsages(node: ts.Node): void {
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      if (ts.isIdentifier(node.tagName) && isComponentName(node.tagName.text)) {
        recordComponentUsage(node.tagName.text, node.tagName);
      } else if (ts.isPropertyAccessExpression(node.tagName)) {
        recordComponentUsage(node.tagName.getText(), node.tagName);
      }
    } else if (ts.isCallExpression(node) && isCreateElementCall(node)) {
      const component = node.arguments[0];
      if (component && !ts.isSpreadElement(component)) {
        const candidate = unwrapExpression(component);
        if (!ts.isStringLiteralLike(candidate)) {
          recordComponentUsage(candidate.getText(source), candidate);
        }
      }
    }
    ts.forEachChild(node, collectComponentUsages);
  }
  collectComponentUsages(source);

  for (const { displayName, binding } of importedComponentUsages) {
    const resolvedComponents = resolveExportedComponents(
      binding.file,
      binding.exportName,
      filesByPath,
    );
    if (resolvedComponents.length === 0) {
      unresolvedComponentUsage ??= displayName;
      continue;
    }
    for (const resolved of resolvedComponents) {
      components.push({ ...resolved, name: displayName });
    }
  }

  if (unresolvedComponentUsage) {
    const declaration = components[0]?.declaration;
    if (declaration) {
      components.push({
        name: unresolvedComponentUsage,
        declaration,
        unresolvedValue: true,
      });
    }
  }

  const unique = new Map<string, ProductionComponent>();
  for (const component of components) {
    const owner = component.ownerFile?.path ?? file.path;
    const key = `${owner}:${component.name}:${component.declaration.pos}:${component.declaration.end}`;
    unique.set(key, component);
  }
  return [...unique.values()];
}

function contextualPropsType(type: ts.TypeNode | undefined): ts.TypeNode | undefined {
  if (!type) {
    return undefined;
  }
  if (ts.isFunctionTypeNode(type)) {
    return type.parameters[0]?.type;
  }
  if (ts.isTypeReferenceNode(type)) {
    const wrapper = type.typeName.getText().split(".").at(-1);
    if (["FC", "FunctionComponent", "ComponentType"].includes(wrapper ?? "")) {
      return type.typeArguments?.[0];
    }
  }
  return undefined;
}

interface ResolvedTypeDeclaration {
  readonly file: SourceFile;
  readonly source: ts.SourceFile;
  readonly declaration: ts.TypeAliasDeclaration | ts.InterfaceDeclaration;
}

function localTypeDeclaration(
  source: ts.SourceFile,
  name: string,
): ts.TypeAliasDeclaration | ts.InterfaceDeclaration | null {
  for (const statement of source.statements) {
    if (
      (ts.isTypeAliasDeclaration(statement) || ts.isInterfaceDeclaration(statement)) &&
      statement.name.text === name
    ) {
      return statement;
    }
  }
  return null;
}

function resolveExportedTypeDeclaration(
  name: string,
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  seen: Set<string>,
): ResolvedTypeDeclaration | null {
  const key = `${file.path}:${name}`;
  if (seen.has(key)) {
    return null;
  }
  seen.add(key);
  const source = parse(file);

  const local = localTypeDeclaration(source, name);
  if (local) {
    return { file, source, declaration: local };
  }
  if (name === "default") {
    const declaration = source.statements.find(
      (candidate): candidate is ts.TypeAliasDeclaration | ts.InterfaceDeclaration =>
        (ts.isTypeAliasDeclaration(candidate) || ts.isInterfaceDeclaration(candidate)) &&
        hasDefaultModifier(candidate),
    );
    if (declaration) {
      return { file, source, declaration };
    }
  }

  for (const statement of source.statements) {
    if (!ts.isExportDeclaration(statement)) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    const target = module ? resolveLocalImport(file.path, module, filesByPath) : null;
    const clause = statement.exportClause;
    if (clause && ts.isNamedExports(clause)) {
      const exported = clause.elements.find((element) => element.name.text === name);
      if (!exported) {
        continue;
      }
      const originalName = exported.propertyName?.text ?? exported.name.text;
      if (target) {
        return resolveExportedTypeDeclaration(originalName, target, filesByPath, seen);
      }
      const declaration = localTypeDeclaration(source, originalName);
      return declaration ? { file, source, declaration } : null;
    }
    if (!clause && target) {
      const resolved = resolveExportedTypeDeclaration(name, target, filesByPath, seen);
      if (resolved) {
        return resolved;
      }
    }
  }
  return null;
}

function resolveNamedTypeDeclaration(
  name: string,
  file: SourceFile,
  source: ts.SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  seen: Set<string> = new Set(),
): ResolvedTypeDeclaration | null {
  const local = localTypeDeclaration(source, name);
  if (local) {
    return { file, source, declaration: local };
  }

  for (const statement of source.statements) {
    if (!ts.isImportDeclaration(statement)) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    if (!module) {
      continue;
    }
    const target = resolveLocalImport(file.path, module, filesByPath);
    if (!target) {
      continue;
    }
    const clause = statement.importClause;
    if (clause?.name?.text === name) {
      return resolveExportedTypeDeclaration("default", target, filesByPath, seen);
    }
    const bindings = clause?.namedBindings;
    if (!bindings || !ts.isNamedImports(bindings)) {
      continue;
    }
    const imported = bindings.elements.find((element) => element.name.text === name);
    if (imported) {
      return resolveExportedTypeDeclaration(
        imported.propertyName?.text ?? imported.name.text,
        target,
        filesByPath,
        seen,
      );
    }
  }
  return null;
}

function resolveTypeReferenceDeclaration(
  type: ts.TypeReferenceNode,
  file: SourceFile,
  source: ts.SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
): ResolvedTypeDeclaration | null {
  if (ts.isIdentifier(type.typeName)) {
    return resolveNamedTypeDeclaration(type.typeName.text, file, source, filesByPath);
  }
  if (!ts.isIdentifier(type.typeName.left)) {
    return null;
  }

  for (const statement of source.statements) {
    if (!ts.isImportDeclaration(statement)) {
      continue;
    }
    const bindings = statement.importClause?.namedBindings;
    if (
      !bindings ||
      !ts.isNamespaceImport(bindings) ||
      bindings.name.text !== type.typeName.left.text
    ) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    const target = module ? resolveLocalImport(file.path, module, filesByPath) : null;
    if (!target) {
      return null;
    }
    return resolveExportedTypeDeclaration(type.typeName.right.text, target, filesByPath, new Set());
  }
  return null;
}

function resolveHeritageTypeDeclaration(
  type: ts.ExpressionWithTypeArguments,
  file: SourceFile,
  source: ts.SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
): ResolvedTypeDeclaration | null {
  if (ts.isIdentifier(type.expression)) {
    return resolveNamedTypeDeclaration(type.expression.text, file, source, filesByPath);
  }
  if (
    !ts.isPropertyAccessExpression(type.expression) ||
    !ts.isIdentifier(type.expression.expression)
  ) {
    return null;
  }
  const namespace = type.expression.expression.text;
  for (const statement of source.statements) {
    if (!ts.isImportDeclaration(statement)) {
      continue;
    }
    const bindings = statement.importClause?.namedBindings;
    if (!bindings || !ts.isNamespaceImport(bindings) || bindings.name.text !== namespace) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    const target = module ? resolveLocalImport(file.path, module, filesByPath) : null;
    if (!target) {
      return null;
    }
    return resolveExportedTypeDeclaration(type.expression.name.text, target, filesByPath, new Set());
  }
  return null;
}

function typeUsesExplicitAny(
  type: ts.TypeNode,
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  seenTypes: Set<string> = new Set(),
): boolean {
  const source = parse(file);

  function declarationUsesAny(resolved: ResolvedTypeDeclaration): boolean {
    const key = `${resolved.file.path}:${resolved.declaration.name.text}`;
    if (seenTypes.has(key)) {
      return false;
    }
    seenTypes.add(key);
    if (ts.isTypeAliasDeclaration(resolved.declaration)) {
      return visit(resolved.declaration.type, resolved.file, resolved.source);
    }
    return (
      resolved.declaration.members.some((member) => {
        if (
          ts.isPropertySignature(member) ||
          ts.isMethodSignature(member) ||
          ts.isCallSignatureDeclaration(member) ||
          ts.isConstructSignatureDeclaration(member) ||
          ts.isIndexSignatureDeclaration(member)
        ) {
          return member.type ? visit(member.type, resolved.file, resolved.source) : false;
        }
        return false;
      }) ||
      (resolved.declaration.heritageClauses ?? []).some((clause) =>
        clause.types.some((baseType) => {
          if (
            (baseType.typeArguments ?? []).some((argument) =>
              visit(argument, resolved.file, resolved.source),
            )
          ) {
            return true;
          }
          const inherited = resolveHeritageTypeDeclaration(
            baseType,
            resolved.file,
            resolved.source,
            filesByPath,
          );
          return inherited ? declarationUsesAny(inherited) : false;
        }),
      )
    );
  }

  function visit(node: ts.Node, ownerFile: SourceFile, ownerSource: ts.SourceFile): boolean {
    if (node.kind === ts.SyntaxKind.AnyKeyword) {
      return true;
    }
    if (ts.isTypeReferenceNode(node)) {
      if (
        (node.typeArguments ?? []).some((argument) => visit(argument, ownerFile, ownerSource))
      ) {
        return true;
      }
      const resolved = resolveTypeReferenceDeclaration(
        node,
        ownerFile,
        ownerSource,
        filesByPath,
      );
      if (resolved && declarationUsesAny(resolved)) {
        return true;
      }
    }

    let found = false;
    node.forEachChild((child) => {
      if (!found && visit(child, ownerFile, ownerSource)) {
        found = true;
      }
    });
    return found;
  }

  return visit(type, file, source);
}

const SAFE_INTRINSIC_TYPES = new Set([
  "Array",
  "ReadonlyArray",
  "Readonly",
  "Partial",
  "Required",
  "Pick",
  "Omit",
  "Record",
  "Exclude",
  "Extract",
  "NonNullable",
  "Promise",
  "Date",
  "Map",
  "ReadonlyMap",
  "Set",
  "ReadonlySet",
  "ReactNode",
  "ReactElement",
  "JSX.Element",
  "CSSProperties",
  "MouseEventHandler",
  "KeyboardEventHandler",
  "ChangeEventHandler",
  "FocusEventHandler",
  "FormEventHandler",
  "PointerEventHandler",
  "TouchEventHandler",
  "WheelEventHandler",
  "HTMLButtonElement",
  "HTMLInputElement",
  "HTMLTextAreaElement",
  "HTMLElement",
  "Element",
  "MouseEvent",
  "KeyboardEvent",
  "FocusEvent",
  "Event",
]);

function typeHasUnresolvedReferences(
  type: ts.TypeNode,
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  visiting: Set<string> = new Set(),
): boolean {
  const source = parse(file);

  function declarationIsUnresolved(resolved: ResolvedTypeDeclaration): boolean {
    const key = `${resolved.file.path}:${resolved.declaration.name.text}`;
    if (visiting.has(key)) {
      return false;
    }
    const nextVisiting = new Set(visiting);
    nextVisiting.add(key);
    if (ts.isTypeAliasDeclaration(resolved.declaration)) {
      return typeHasUnresolvedReferences(resolved.declaration.type, resolved.file, filesByPath, nextVisiting);
    }
    return (
      resolved.declaration.members.some((member) => {
        if (
          ts.isPropertySignature(member) ||
          ts.isMethodSignature(member) ||
          ts.isCallSignatureDeclaration(member) ||
          ts.isConstructSignatureDeclaration(member) ||
          ts.isIndexSignatureDeclaration(member)
        ) {
          return member.type
            ? typeHasUnresolvedReferences(member.type, resolved.file, filesByPath, nextVisiting)
            : false;
        }
        return false;
      }) ||
      (resolved.declaration.heritageClauses ?? []).some((clause) =>
        clause.types.some((baseType) => {
          if (
            (baseType.typeArguments ?? []).some((argument) =>
              typeHasUnresolvedReferences(argument, resolved.file, filesByPath, nextVisiting),
            )
          ) {
            return true;
          }
          const inherited = resolveHeritageTypeDeclaration(
            baseType,
            resolved.file,
            resolved.source,
            filesByPath,
          );
          return inherited ? declarationIsUnresolved(inherited) : true;
        }),
      )
    );
  }

  function visit(node: ts.Node, ownerFile: SourceFile, ownerSource: ts.SourceFile): boolean {
    if (ts.isTypeReferenceNode(node)) {
      const name = node.typeName.getText();
      if ((node.typeArguments ?? []).some((argument) => visit(argument, ownerFile, ownerSource))) {
        return true;
      }
      if (!SAFE_INTRINSIC_TYPES.has(name) && !SAFE_INTRINSIC_TYPES.has(name.split(".").at(-1) ?? "")) {
        const resolved = resolveTypeReferenceDeclaration(node, ownerFile, ownerSource, filesByPath);
        if (!resolved || declarationIsUnresolved(resolved)) {
          return true;
        }
      }
      return false;
    }
    let unresolved = false;
    node.forEachChild((child) => {
      if (!unresolved && visit(child, ownerFile, ownerSource)) {
        unresolved = true;
      }
    });
    return unresolved;
  }

  return visit(type, file, source);
}

function fixtureObjectShape(node: ts.ObjectLiteralExpression): boolean {
  const names = new Set<string>();
  for (const property of node.properties) {
    if (!ts.isPropertyAssignment(property) && !ts.isShorthandPropertyAssignment(property)) {
      continue;
    }
    const name = propertyName(property.name);
    if (name) {
      names.add(name);
    }
  }
  return (
    [...names].some((name) => name.endsWith("_id") || ["rooms", "events", "contributions"].includes(name)) ||
    (names.has("id") && names.has("title"))
  );
}

function embedsFixtureData(component: ComponentDeclaration): boolean {
  let embedded = false;
  function visit(node: ts.Node): void {
    if (ts.isVariableDeclaration(node) && node.initializer) {
      const name = ts.isIdentifier(node.name) ? node.name.text : "";
      if (
        /(?:fixture|mock|sample|demoData)/i.test(name) &&
        (ts.isObjectLiteralExpression(node.initializer) || ts.isArrayLiteralExpression(node.initializer))
      ) {
        embedded = true;
        return;
      }
    }
    if (ts.isObjectLiteralExpression(node) && fixtureObjectShape(node)) {
      embedded = true;
      return;
    }
    if (!embedded) {
      ts.forEachChild(node, visit);
    }
  }
  visit(component);
  return embedded;
}

// React 19 contexts can be rendered directly. Recognize only a top-level
// createContext<T>(null) from React and audit T like any other component input.
function reactContextValue(component: ProductionComponent): ts.TypeNode | undefined {
  const call = component.declaration;
  if (!ts.isCallExpression(call) || !ts.isIdentifier(call.expression) ||
      call.expression.text !== "createContext" || call.typeArguments?.length !== 1 ||
      call.arguments.length !== 1 || call.arguments[0].kind !== ts.SyntaxKind.NullKeyword ||
      !ts.isVariableDeclaration(call.parent) ||
      !ts.isVariableDeclarationList(call.parent.parent) ||
      !(call.parent.parent.flags & ts.NodeFlags.Const) ||
      !ts.isSourceFile(call.parent.parent.parent.parent)) return;
  for (const statement of call.getSourceFile().statements) {
    if (!ts.isImportDeclaration(statement) || literalText(statement.moduleSpecifier) !== "react" ||
        statement.importClause?.isTypeOnly) continue;
    const imports = statement.importClause?.namedBindings;
    if (imports && ts.isNamedImports(imports) && imports.elements.some((binding) =>
      !binding.isTypeOnly && binding.name.text === "createContext" && !binding.propertyName)) {
      return call.typeArguments[0];
    }
  }
}

function declaredPropsType(component: ProductionComponent): ts.TypeNode | undefined {
  if (ts.isClassDeclaration(component.declaration) || ts.isClassExpression(component.declaration)) {
    for (const clause of component.declaration.heritageClauses ?? []) {
      for (const type of clause.types) {
        const baseName = type.expression.getText().split(".").at(-1);
        if (baseName === "Component" || baseName === "PureComponent") {
          return type.typeArguments?.[0];
        }
      }
    }
    return undefined;
  }
  if (ts.isCallExpression(component.declaration)) {
    return reactContextValue(component) ?? contextualPropsType(component.contextualType);
  }
  return component.declaration.parameters[0]?.type ?? contextualPropsType(component.contextualType);
}

function fixtureDataImport(file: SourceFile): string | null {
  for (const statement of parse(file).statements) {
    if (!ts.isImportDeclaration(statement) && !ts.isExportDeclaration(statement)) {
      continue;
    }
    const module = literalText(statement.moduleSpecifier);
    if (
      module &&
      (/(?:^|\/)(?:data|fixtures?|__fixtures__)(?:\/|$)/i.test(module) ||
        /(?:^|\/)[^/]*(?:fixture|sample|demoData)[^/]*$/i.test(module))
    ) {
      return module;
    }
  }
  return null;
}

function propsTypeAllowsNoData(
  type: ts.TypeNode,
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  visiting: ReadonlySet<string> = new Set(),
): boolean {
  if (ts.isParenthesizedTypeNode(type)) {
    return propsTypeAllowsNoData(type.type, file, filesByPath, visiting);
  }
  if (ts.isTypeLiteralNode(type)) {
    return type.members.length === 0;
  }
  if (ts.isIntersectionTypeNode(type)) {
    return type.types.every((member) => propsTypeAllowsNoData(member, file, filesByPath, visiting));
  }
  if (ts.isUnionTypeNode(type)) {
    return type.types.some((member) => propsTypeAllowsNoData(member, file, filesByPath, visiting));
  }
  if (!ts.isTypeReferenceNode(type)) {
    return false;
  }

  const source = parse(file);
  const resolved = resolveTypeReferenceDeclaration(type, file, source, filesByPath);
  if (!resolved) {
    return false;
  }
  const key = `${resolved.file.path}:${resolved.declaration.name.text}`;
  if (visiting.has(key)) {
    return false;
  }
  const nextVisiting = new Set(visiting);
  nextVisiting.add(key);
  if (ts.isTypeAliasDeclaration(resolved.declaration)) {
    return propsTypeAllowsNoData(resolved.declaration.type, resolved.file, filesByPath, nextVisiting);
  }
  if (resolved.declaration.members.length > 0) {
    return false;
  }
  const inherited = (resolved.declaration.heritageClauses ?? []).flatMap((clause) =>
    clause.types.map((baseType) =>
      resolveHeritageTypeDeclaration(
        baseType,
        resolved.file,
        resolved.source,
        filesByPath,
      ),
    ),
  );
  return (
    inherited.length === 0 ||
    inherited.every((base) => {
      if (!base) {
        return false;
      }
      const baseReference = ts.factory.createTypeReferenceNode(base.declaration.name.text);
      return propsTypeAllowsNoData(baseReference, base.file, filesByPath, nextVisiting);
    })
  );
}

function componentRendersHookData(component: ComponentDeclaration): boolean {
  if (
    ts.isClassDeclaration(component) ||
    ts.isClassExpression(component) ||
    ts.isCallExpression(component)
  ) {
    return false;
  }

  const hookValues = new Set<string>();
  const hookCallablePaths = new Set<string>();

  function isHookCallablePath(path: string | null): boolean {
    if (!path) {
      return false;
    }
    let current: string | null = path;
    while (current) {
      if (hookCallablePaths.has(current)) {
        return true;
      }
      current = current.split(".").at(-1) ?? null;
      if (current && current === path) {
        break;
      }
      if (!current || !current.includes(".")) {
        break;
      }
    }
    const leaf = path.split(".").at(-1) ?? "";
    return isReactHookName(leaf);
  }

  function isHookCallableExpression(expression: ts.Expression): boolean {
    const value = unwrapExpression(expression);
    if (ts.isIdentifier(value)) {
      return isReactHookName(value.text) || hookCallablePaths.has(value.text);
    }
    if (ts.isPropertyAccessExpression(value) || ts.isElementAccessExpression(value)) {
      const name = ts.isPropertyAccessExpression(value)
        ? value.name.text
        : literalText(value.argumentExpression);
      if (name && ["bind", "call", "apply"].includes(name)) {
        return isHookCallableExpression(value.expression);
      }
      const path = loaderAccessPath(value);
      if (path && isHookCallablePath(path)) {
        return true;
      }
      return isHookCallableExpression(value.expression);
    }
    if (ts.isCallExpression(value)) {
      const callee = unwrapExpression(value.expression);
      if (ts.isPropertyAccessExpression(callee) || ts.isElementAccessExpression(callee)) {
        const name = ts.isPropertyAccessExpression(callee)
          ? callee.name.text
          : literalText(callee.argumentExpression);
        if (name && ["bind", "call", "apply"].includes(name)) {
          return isHookCallableExpression(callee.expression);
        }
      }
      return false;
    }
    return false;
  }

  function recordHookCallablePaths(prefix: string, expression: ts.Expression): void {
    const value = unwrapExpression(expression);
    if (isHookCallableExpression(value)) {
      hookCallablePaths.add(prefix);
      return;
    }
    if (ts.isObjectLiteralExpression(value)) {
      for (const property of value.properties) {
        if (ts.isSpreadAssignment(property)) {
          if (isHookCallableExpression(property.expression)) {
            hookCallablePaths.add(prefix);
          }
          continue;
        }
        const key = propertyName(property.name);
        if (!key) {
          continue;
        }
        if (ts.isPropertyAssignment(property)) {
          recordHookCallablePaths(`${prefix}.${key}`, property.initializer);
        } else if (ts.isShorthandPropertyAssignment(property)) {
          recordHookCallablePaths(`${prefix}.${key}`, property.name);
        }
      }
      return;
    }
    if (ts.isArrayLiteralExpression(value)) {
      for (const [index, element] of value.elements.entries()) {
        if (ts.isOmittedExpression(element)) {
          continue;
        }
        if (ts.isSpreadElement(element)) {
          if (isHookCallableExpression(element.expression)) {
            hookCallablePaths.add(prefix);
          }
          continue;
        }
        recordHookCallablePaths(`${prefix}.${index}`, element);
      }
    }
  }

  let callableChanged = true;
  while (callableChanged) {
    callableChanged = false;
    function recordCallableBinding(
      name: ts.BindingName,
      initializer: ts.Expression | undefined,
    ): void {
      if (!initializer) {
        return;
      }
      const unwrappedInitializer = unwrapExpression(initializer);
      const initializerPath = loaderAccessPath(unwrappedInitializer);
      if (ts.isIdentifier(name)) {
        if (isHookCallableExpression(unwrappedInitializer)) {
          if (!hookCallablePaths.has(name.text)) {
            hookCallablePaths.add(name.text);
            callableChanged = true;
          }
        }
        recordHookCallablePaths(name.text, unwrappedInitializer);
        return;
      }
      if (ts.isObjectBindingPattern(name)) {
        for (const element of name.elements) {
          if (element.dotDotDotToken) {
            continue;
          }
          const key = propertyName(element.propertyName) ?? propertyName(element.name);
          if (!key) {
            continue;
          }
          const sourcePath = initializerPath ? `${initializerPath}.${key}` : null;
          if (
            sourcePath &&
            hookCallablePaths.has(sourcePath) &&
            ts.isIdentifier(element.name) &&
            !hookCallablePaths.has(element.name.text)
          ) {
            hookCallablePaths.add(element.name.text);
            callableChanged = true;
          }
        }
        return;
      }
      if (ts.isArrayBindingPattern(name)) {
        for (const [index, element] of name.elements.entries()) {
          if (ts.isOmittedExpression(element) || element.dotDotDotToken) {
            continue;
          }
          const sourcePath = initializerPath ? `${initializerPath}.${index}` : null;
          if (
            sourcePath &&
            hookCallablePaths.has(sourcePath) &&
            ts.isIdentifier(element.name) &&
            !hookCallablePaths.has(element.name.text)
          ) {
            hookCallablePaths.add(element.name.text);
            callableChanged = true;
          }
        }
      }
    }

    function recordCallables(node: ts.Node): void {
      if (node !== component && ts.isFunctionLike(node)) {
        return;
      }
      if (ts.isVariableDeclaration(node)) {
        recordCallableBinding(node.name, node.initializer);
      } else if (
        ts.isBinaryExpression(node) &&
        node.operatorToken.kind === ts.SyntaxKind.EqualsToken
      ) {
        if (ts.isIdentifier(node.left)) {
          recordCallableBinding(node.left, node.right);
        } else if (ts.isPropertyAccessExpression(node.left) || ts.isElementAccessExpression(node.left)) {
          const leftPath = loaderAccessPath(node.left);
          if (leftPath && isHookCallableExpression(node.right) && !hookCallablePaths.has(leftPath)) {
            hookCallablePaths.add(leftPath);
            callableChanged = true;
          }
        }
      }
      ts.forEachChild(node, recordCallables);
    }
    recordCallables(component);
  }

  function hookCall(expression: ts.Expression | undefined): boolean {
    if (!expression) {
      return false;
    }
    const value = unwrapExpression(expression);
    if (!ts.isCallExpression(value)) {
      return false;
    }
    const calleeExpression = unwrapExpression(value.expression);
    if (isHookCallableExpression(calleeExpression)) {
      return true;
    }
    const callee = loaderAccessPath(value.expression)?.split(".").at(-1) ?? "";
    return isReactHookName(callee);
  }

  function expressionContainsHookData(expression: ts.Expression): boolean {
    const value = unwrapExpression(expression);
    if (hookCall(value)) {
      return true;
    }
    if (ts.isIdentifier(value) && hookValues.has(value.text)) {
      return true;
    }
    let containsHookData = false;
    function visit(node: ts.Node): void {
      if (containsHookData || (node !== value && ts.isFunctionLike(node))) {
        return;
      }
      if (
        node !== value &&
        ts.isExpression(node) &&
        (hookCall(node) || (ts.isIdentifier(node) && hookValues.has(node.text)))
      ) {
        containsHookData = true;
        return;
      }
      ts.forEachChild(node, visit);
    }
    visit(value);
    return containsHookData;
  }

  let changed = true;
  while (changed) {
    changed = false;
    function collect(node: ts.Node): void {
      if (node !== component && ts.isFunctionLike(node)) {
        return;
      }
      if (ts.isVariableDeclaration(node) && node.initializer) {
        const aliasesHook = expressionContainsHookData(node.initializer);
        if (aliasesHook) {
          for (const name of bindingIdentifiers(node.name)) {
            if (!hookValues.has(name)) {
              hookValues.add(name);
              changed = true;
            }
          }
        }
      }
      ts.forEachChild(node, collect);
    }
    collect(component);
  }
  function isNonValueName(node: ts.Identifier): boolean {
    return (
      isNamePosition(node) ||
      (ts.isJsxAttribute(node.parent) && node.parent.name === node)
    );
  }

  function isTypedPresentationProp(node: ts.Node): boolean {
    let current = node;
    while (current.parent) {
      const parent = current.parent;
      if (ts.isJsxExpression(parent) && parent.expression === current) {
        if (!ts.isJsxAttribute(parent.parent)) {
          return false;
        }
        const attributes = parent.parent.parent;
        const opening = attributes.parent;
        const tagName =
          ts.isJsxOpeningElement(opening) || ts.isJsxSelfClosingElement(opening)
            ? opening.tagName.getText()
            : "";
        return /^[A-Z]/u.test(tagName);
      }
      if (!ts.isExpression(parent)) {
        return false;
      }
      current = parent;
    }
    return false;
  }

  function isInsideVariableInitializer(node: ts.Node): boolean {
    let current: ts.Node = node;
    while (current !== component && current.parent) {
      if (ts.isVariableDeclaration(current.parent) && current.parent.initializer === current) {
        return true;
      }
      if (current !== node && ts.isFunctionLike(current)) {
        return false;
      }
      current = current.parent;
    }
    return false;
  }

  function isBareHookStatement(node: ts.Node): boolean {
    let current: ts.Node = node;
    while (current.parent && ts.isExpression(current.parent)) {
      current = current.parent;
    }
    return ts.isExpressionStatement(current.parent);
  }

  let rendersHookData = false;
  function findUsage(node: ts.Node): void {
    if (rendersHookData || (node !== component && ts.isFunctionLike(node))) {
      return;
    }
    if (
      ts.isCallExpression(node) &&
      hookCall(node) &&
      !isInsideVariableInitializer(node) &&
      !isBareHookStatement(node) &&
      !isTypedPresentationProp(node)
    ) {
      rendersHookData = true;
      return;
    }
    if (
      ts.isIdentifier(node) &&
      hookValues.has(node.text) &&
      !isNonValueName(node) &&
      !isTypedPresentationProp(node)
    ) {
      rendersHookData = true;
      return;
    }
    ts.forEachChild(node, findUsage);
  }
  findUsage(component);
  return rendersHookData;
}

function componentPropsViolation(
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile> = new Map([[file.path, file]]),
): string | null {
  const components = productionComponentsWithReExports(file, filesByPath);
  if (components.length === 0) {
    return null;
  }
  const fixtureModule = fixtureDataImport(file);
  if (fixtureModule) {
    return `${file.path}: component imports fixture/data module ${fixtureModule} instead of receiving typed props`;
  }
  for (const component of components) {
    const ownerFile = component.ownerFile ?? file;
    const ownerFixtureModule = ownerFile.path === file.path ? null : fixtureDataImport(ownerFile);
    if (ownerFixtureModule) {
      return `${file.path}: component ${component.name} reaches fixture/data module ${ownerFixtureModule}`;
    }
    if (component.unresolvedValue) {
      return `${file.path}: component ${component.name} resolves through an unmodeled component value`;
    }
    if (component.unrecognizedHoc && !reactContextValue(component)) {
      return `${file.path}: component ${component.name} uses an unrecognized HOC wrapper`;
    }
    const propsType = declaredPropsType(component);
    if (!propsType) {
      return `${file.path}: component ${component.name} must declare typed props`;
    }
    if (typeHasUnresolvedReferences(propsType, ownerFile, filesByPath)) {
      return `${file.path}: component ${component.name} has an unresolved props type`;
    }
    if (typeUsesExplicitAny(propsType, ownerFile, filesByPath)) {
      return `${file.path}: component ${component.name} uses explicit any props`;
    }
    if (propsTypeAllowsNoData(propsType, ownerFile, filesByPath)) {
      return `${file.path}: component ${component.name} declares empty props instead of fixture-backed data props`;
    }
    if (componentRendersHookData(component.declaration)) {
      return `${file.path}: component ${component.name} renders hook data instead of delegating to a typed presentational component`;
    }
    if (embedsFixtureData(component.declaration)) {
      return `${file.path}: component ${component.name} embeds fixture data instead of receiving typed props`;
    }
  }
  return null;
}

function componentTransportViolation(file: SourceFile, clientMethods: ReadonlySet<string>): string | null {
  if (!isComponentSource(file)) {
    return null;
  }
  const references = transportReferences(file, clientMethods);
  return references.length > 0
    ? `${file.path}: components must receive data through props or hooks, found ${references.join(", ")}`
    : null;
}

function importedRuntimeNames(file: SourceFile, module: string): readonly string[] | null {
  const names: string[] = [];
  let matched = false;
  for (const statement of parse(file).statements) {
    if (
      !ts.isImportDeclaration(statement) ||
      literalText(statement.moduleSpecifier) !== module ||
      statement.importClause?.isTypeOnly
    ) {
      continue;
    }
    matched = true;
    const clause = statement.importClause;
    if (!clause) {
      return null;
    }
    if (clause.name) {
      names.push("default");
    }
    const bindings = clause.namedBindings;
    if (bindings && ts.isNamespaceImport(bindings)) {
      return null;
    }
    if (bindings && ts.isNamedImports(bindings)) {
      for (const element of bindings.elements) {
        if (!element.isTypeOnly) {
          names.push(element.propertyName?.text ?? element.name.text);
        }
      }
    }
  }
  return matched ? names : null;
}

function exportedFixtureShape(file: SourceFile): boolean {
  function containsFixtureShape(node: ts.Node): boolean {
    if (ts.isObjectLiteralExpression(node) && fixtureObjectShape(node)) {
      return true;
    }
    let found = false;
    ts.forEachChild(node, (child) => {
      if (!found && containsFixtureShape(child)) {
        found = true;
      }
    });
    return found;
  }

  const source = parse(file);

  function localExportNode(name: string): ts.Node | null {
    for (const statement of source.statements) {
      if (ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) {
        if (statement.name?.text === name) {
          return statement;
        }
      }
      if (ts.isVariableStatement(statement)) {
        const declaration = statement.declarationList.declarations.find(
          (candidate) => ts.isIdentifier(candidate.name) && candidate.name.text === name,
        );
        if (declaration) {
          return declaration;
        }
      }
    }
    return null;
  }

  function functionReturnsFixtureShape(
    declaration: ts.FunctionDeclaration | ts.FunctionExpression | ts.ArrowFunction,
  ): boolean {
    if (ts.isArrowFunction(declaration) && !ts.isBlock(declaration.body)) {
      return containsFixtureShape(declaration.body);
    }

    const fixtureAliases = new Set<string>();
    function expressionReferencesFixtureAlias(expression: ts.Expression): boolean {
      const path = loaderAccessPath(unwrapExpression(expression));
      return path !== null && fixtureAliases.has(path.split(".", 1)[0] ?? "");
    }
    function fixtureValue(expression: ts.Expression): boolean {
      return containsFixtureShape(expression) || expressionReferencesFixtureAlias(expression);
    }

    let changed = true;
    while (changed) {
      changed = false;
      function record(name: ts.Node, initializer: ts.Expression | undefined): void {
        if (!initializer || !ts.isIdentifier(name) || !fixtureValue(initializer)) {
          return;
        }
        if (!fixtureAliases.has(name.text)) {
          fixtureAliases.add(name.text);
          changed = true;
        }
      }
      function collectAliases(node: ts.Node): void {
        if (node !== declaration && ts.isFunctionLike(node)) {
          return;
        }
        if (ts.isVariableDeclaration(node)) {
          record(node.name, node.initializer);
        } else if (
          ts.isBinaryExpression(node) &&
          node.operatorToken.kind === ts.SyntaxKind.EqualsToken
        ) {
          record(node.left, node.right);
        }
        ts.forEachChild(node, collectAliases);
      }
      collectAliases(declaration);
    }

    let found = false;
    function visitReturns(node: ts.Node): void {
      if (found || (node !== declaration && ts.isFunctionLike(node))) {
        return;
      }
      if (ts.isReturnStatement(node) && node.expression && fixtureValue(node.expression)) {
        found = true;
        return;
      }
      ts.forEachChild(node, visitReturns);
    }
    visitReturns(declaration);
    return found;
  }

  function exportedValueContainsFixture(node: ts.Node): boolean {
    if (ts.isFunctionDeclaration(node)) {
      return functionReturnsFixtureShape(node);
    }
    const expression = ts.isVariableDeclaration(node) ? node.initializer : ts.isExpression(node) ? node : undefined;
    if (!expression) {
      return false;
    }
    const value = unwrapExpression(expression);
    if (ts.isArrowFunction(value) || ts.isFunctionExpression(value)) {
      return functionReturnsFixtureShape(value);
    }
    if (ts.isClassExpression(value)) {
      return false;
    }
    return containsFixtureShape(value);
  }

  for (const statement of source.statements) {
    if (
      ts.isFunctionDeclaration(statement) &&
      hasExportModifier(statement) &&
      exportedValueContainsFixture(statement)
    ) {
      return true;
    }
    if (ts.isExportAssignment(statement) && exportedValueContainsFixture(statement.expression)) {
      return true;
    }
    if (ts.isVariableStatement(statement) && hasExportModifier(statement)) {
      if (statement.declarationList.declarations.some(exportedValueContainsFixture)) {
        return true;
      }
    }
    if (ts.isExportDeclaration(statement) && !statement.moduleSpecifier) {
      const clause = statement.exportClause;
      if (clause && ts.isNamedExports(clause)) {
        for (const element of clause.elements) {
          const local = localExportNode(element.propertyName?.text ?? element.name.text);
          if (local && exportedValueContainsFixture(local)) {
            return true;
          }
        }
      }
    }
  }
  return false;
}

function presentationComponentNames(
  file: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
): ReadonlySet<string> {
  const components = productionComponentsWithReExports(file, filesByPath);
  if (components.length === 0 || componentPropsViolation(file, filesByPath) !== null) {
    return new Set();
  }
  return new Set(components.map((component) => component.name));
}

function componentOwnershipViolation(
  root: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
  clientMethods: ReadonlySet<string>,
): string | null {
  if (!isComponentSource(root)) {
    return null;
  }

  const componentValues = productionComponentsWithReExports(root, filesByPath);
  if (
    componentValues.some(
      (component) =>
        component.unresolvedValue ||
        (component.ownerFile !== undefined && component.ownerFile.path !== root.path),
    )
  ) {
    const propsViolation = componentPropsViolation(root, filesByPath);
    if (propsViolation) {
      return propsViolation;
    }
  }

  const pending: Array<{ file: SourceFile; chain: string[] }> = [{ file: root, chain: [root.path] }];
  const visited = new Set<string>();

  while (pending.length > 0) {
    const current = pending.pop();
    if (!current || visited.has(current.file.path)) {
      continue;
    }
    visited.add(current.file.path);

    if (current.file.path !== root.path && hasBrowserGlobalAccess(current.file)) {
      return `${root.path}: presentation helper chain ${current.chain.join(" -> ")} touches browser globals`;
    }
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
      if (isAllowedComponentAssetImport(module)) {
        continue;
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
      if (isFixtureDataSupportPath(imported?.path ?? base)) {
        return `${root.path}: component value import ${module} reaches fixture/data support module ${imported?.path ?? base}`;
      }
      if (!imported) {
        return `${root.path}: component value import ${module} does not resolve to an audited hook, presentation component, or type-only module`;
      }
      const hookNames = actualReactHookNames(imported, filesByPath);
      if (hookNames.size > 0) {
        const importedNames = importedRuntimeNames(current.file, module);
        if (
          current.file.path !== root.path ||
          !importedNames ||
          importedNames.length === 0 ||
          importedNames.some((name) => !hookNames.has(name))
        ) {
          return `${root.path}: component chain reaches non-hook exports in ${imported.path}`;
        }
        const hookBoundaryViolation = hookModuleBoundaryViolation(
          imported,
          filesByPath,
          clientMethods,
        );
        if (hookBoundaryViolation) {
          return `${root.path}: ${hookBoundaryViolation}`;
        }
        continue;
      }
      if (exportedFixtureShape(imported)) {
        return `${root.path}: component value import ${module} reaches fixture-shaped exports in ${imported.path}`;
      }
      if (imported.path.startsWith("src/api/")) {
        return `${root.path}: components must not import API modules (${imported.path})`;
      }
      const presentationNames = presentationComponentNames(imported, filesByPath);
      if (presentationNames.size > 0) {
        const importedNames = importedRuntimeNames(current.file, module);
        if (
          !importedNames ||
          importedNames.length === 0 ||
          importedNames.some((name) => !presentationNames.has(name))
        ) {
          return `${root.path}: component value import ${module} reaches non-presentation exports in ${imported.path}`;
        }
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
  const production = isProductionPath(root.path) || root.path === "index.html";
  const endToEnd = isEndToEndPath(root.path);
  const viteConfig = isViteConfigPath(root.path);
  if (!production && !endToEnd && !viteConfig) {
    return null;
  }
  const configViolation = viteConfigViolation(root);
  if (configViolation) {
    return configViolation;
  }
  const interceptionViolation = playwrightNetworkInterceptionViolation(root);
  if (interceptionViolation) {
    return interceptionViolation;
  }

  const pending: Array<{ file: SourceFile; chain: string[] }> = [{ file: root, chain: [root.path] }];
  const visited = new Set<string>();

  while (pending.length > 0) {
    const current = pending.pop();
    if (!current || visited.has(current.file.path)) {
      continue;
    }
    visited.add(current.file.path);

    if (hasReflectAccess(current.file)) {
      return `${root.path}: import chain ${current.chain.join(" -> ")} reaches forbidden Reflect access`;
    }
    const references =
      extname(current.file.path) === ".html"
        ? []
        : transportReferences(current.file, clientMethods, {
            skipExportedHookBodies: true,
          });
    const hookOwnsTransport = isActualHookTransportOwner(current.file);
    const ownsTransport = isTransportOwner(current.file.path) || hookOwnsTransport;
    if (references.length > 0 && (endToEnd || !ownsTransport)) {
      return `${root.path}: import chain ${current.chain.join(" -> ")} reaches ${references.join(", ")}`;
    }
    if (hookOwnsTransport) {
      const hookBoundaryReferences = transportReferences(current.file, clientMethods, {
        skipNodeRanges: hookLifecycleFunctionNodes(current.file),
      });
      if (hookBoundaryReferences.length > 0) {
        return `${root.path}: import chain ${current.chain.join(" -> ")} reaches hook module ${current.file.path} with ${hookBoundaryReferences.join(", ")} outside exported hook lifecycle`;
      }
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
        const allowedExternalModules = viteConfig
          ? SAFE_VITE_CONFIG_EXTERNAL_MODULES
          : production
            ? SAFE_PRODUCTION_EXTERNAL_MODULES
            : SAFE_END_TO_END_EXTERNAL_MODULES;
        if (!isAllowedExternal(module, allowedExternalModules)) {
          return `${root.path}: unaudited external runtime import ${module}`;
        }
        continue;
      }
      const importedPath = imported?.path ?? base;
      if (importedPath && isRestrictedSupportPath(importedPath)) {
        return `${root.path}: import chain ${[...current.chain, importedPath].join(" -> ")} enters test/dev code`;
      }
      if (!imported) {
        if (base && isCodeLikeLocalImport(module)) {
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

const REVIEWED_MSW_COMPONENT_TESTS: ReadonlySet<string> = new Set([
  "tests/component-contract.test.tsx",
]);

function isIsolatedComponentTestPath(path: string): boolean {
  return REVIEWED_MSW_COMPONENT_TESTS.has(path);
}

function isIsolatedComponentTest(file: SourceFile): boolean {
  if (!isIsolatedComponentTestPath(file.path)) {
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
  if (importsMsw && !isDevelopmentMockPath(file.path) && !isIsolatedComponentTest(file)) {
    return `${file.path}: MSW is allowed only inside development mocks or explicitly reviewed component tests (${[...REVIEWED_MSW_COMPONENT_TESTS].join(", ")}) that call render()`;
  }
  return null;
}

function isQualificationRootPath(path: string): boolean {
  return (
    /(?:^|\/)[^/]+\.(?:test|spec)\.[cm]?[jt]sx?$/u.test(path) ||
    isEndToEndPath(path) ||
    /(?:^|\/)(?:acceptance|qualification)(?:\/|$)/u.test(path)
  );
}

const PLAYWRIGHT_NETWORK_INTERCEPTION_METHODS = new Set([
  "route",
  "routeFromHAR",
  "routeWebSocket",
  "fulfill",
]);

function playwrightNetworkInterceptionViolation(file: SourceFile): string | null {
  if (!isQualificationRootPath(file.path) || extname(file.path) === ".html") {
    return null;
  }
  const source = parse(file);

  function memberName(node: ts.Expression): string | null {
    if (ts.isPropertyAccessExpression(node)) {
      return node.name.text;
    }
    if (ts.isElementAccessExpression(node)) {
      return literalText(node.argumentExpression);
    }
    return null;
  }

  let violation: string | null = null;
  function inspect(node: ts.Node): void {
    if (violation) {
      return;
    }
    if (ts.isPropertyAccessExpression(node) || ts.isElementAccessExpression(node)) {
      const name = memberName(node);
      if (name && PLAYWRIGHT_NETWORK_INTERCEPTION_METHODS.has(name)) {
        violation = `${file.path}: Playwright qualification roots must use the real backend and cannot use network interception API ${name}`;
        return;
      }
    }
    if (ts.isBindingElement(node)) {
      const name = propertyName(node.propertyName) ?? propertyName(node.name);
      if (name && PLAYWRIGHT_NETWORK_INTERCEPTION_METHODS.has(name)) {
        violation = `${file.path}: Playwright qualification roots must use the real backend and cannot use network interception API ${name}`;
        return;
      }
    }
    ts.forEachChild(node, inspect);
  }
  inspect(source);
  return violation;
}

function testMswReachabilityViolation(
  root: SourceFile,
  filesByPath: ReadonlyMap<string, SourceFile>,
): string | null {
  if (!isQualificationRootPath(root.path)) {
    return null;
  }
  const interceptionViolation = playwrightNetworkInterceptionViolation(root);
  if (interceptionViolation) {
    return interceptionViolation;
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
        const allowedExternalModules = isEndToEndPath(root.path)
          ? SAFE_END_TO_END_EXTERNAL_MODULES
          : SAFE_TEST_EXTERNAL_MODULES;
        if (!isAllowedExternal(module, allowedExternalModules)) {
          return `${root.path}: unaudited test helper runtime import ${module}`;
        }
        continue;
      }
      if (base === ".." || base?.startsWith("../")) {
        if (extname(module) === ".json") {
          continue;
        }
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

  it("checks context value types and rejects other factories, defaults and untyped inputs", () => {
    const source = "import {createContext} from 'react'; export const Scope = createContext<{name:string}|null>(null);";
    const check = (source: string) => componentPropsViolation({ path: "src/Scope.ts", source });
    expect(check(source)).toBeNull();
    expect(check(source.replace("react", "./other"))).toContain("unrecognized HOC");
    expect(check(source.replace("(null)", "(fixture)"))).toContain("unrecognized HOC");
    expect(check(source.replace("name:string", "name:any"))).toContain("explicit any");
    expect(check(source.replace("name:string", "name:Missing"))).toContain("unresolved props");
  });

  it("keeps components transport-free and limits ownership to hooks/API modules", () => {
    expect(files.map((file) => componentTransportViolation(file, clientMethods)).filter(Boolean)).toEqual([]);
    expect(
      files.map((file) => componentPropsViolation(file, filesByPath)).filter(Boolean),
    ).toEqual([]);
    expect(
      files.map((file) => componentOwnershipViolation(file, filesByPath, clientMethods)).filter(Boolean),
    ).toEqual([]);
    expect(
      files.map((file) => environmentImportViolation(file, filesByPath, clientMethods)).filter(Boolean),
    ).toEqual([]);
  }, 90_000);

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
        path: "src/components/ObjectBrowserAliasRoom.tsx",
        source: "interface Props { keyName: string } export function ObjectBrowserAliasRoom({ keyName }: Props) { const box = { browser: window }; const invoke = box.browser[keyName]; invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/GetterBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function GetterBrowserAliasRoom({ title }: Props) { const box = { get browser() { return window; } }; box.browser.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/ArrayBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function ArrayBrowserAliasRoom({ title }: Props) { [window][0].fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/DestructuredArrayBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function DestructuredArrayBrowserAliasRoom({ title }: Props) { const [view] = [window]; view.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/AssignedArrayBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function AssignedArrayBrowserAliasRoom({ title }: Props) { const aliases = [window]; aliases[0].fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/WindowProxyGlobalsRoom.tsx",
        source: "interface Props { title: string } export function WindowProxyGlobalsRoom({ title }: Props) { void top?.fetch('/rooms'); void parent.fetch('/rooms'); void frames.fetch('/rooms'); void opener?.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/ProxyWrappedBrowserRoom.tsx",
        source: "interface Props { title: string } export function ProxyWrappedBrowserRoom({ title }: Props) { const browser = new Proxy(window, {}); browser.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/ObjectWrappedBrowserRoom.tsx",
        source: "interface Props { title: string } export function ObjectWrappedBrowserRoom({ title }: Props) { const browser = Object(window); browser.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/DynamicArrayBrowserAliasRoom.tsx",
        source: "interface Props { index: number } export function DynamicArrayBrowserAliasRoom({ index }: Props) { const browsers = [window]; browsers[index].fetch('/rooms'); return <main />; }",
      },
      {
        path: "src/components/ExtractedMethodBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function ExtractedMethodBrowserAliasRoom({ title }: Props) { const helpers = { browser() { return window; } }; const browser = helpers.browser; browser().fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/SetBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function SetBrowserAliasRoom({ title }: Props) { const browsers = new Set([window]); const view = browsers.values().next().value; view.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/IdentityBrowserAliasRoom.tsx",
        source: "interface Props { title: string } function identity<T>(value: T): T { return value; } export function IdentityBrowserAliasRoom({ title }: Props) { const view = identity(window); view.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/MethodBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function MethodBrowserAliasRoom({ title }: Props) { ({ browser() { return window; } }).browser().fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/FactoryRestBrowserAliasRoom.tsx",
        source: "interface Props { title: string } function browser() { return window; } export function FactoryRestBrowserAliasRoom({ title }: Props) { const { ...view } = browser(); view.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/ReflectRoom.tsx",
        source: "export function Room() { const invoke = Reflect.get(window, 'fetch'); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/DynamicReflectProbe.tsx",
        source: "interface Props { name: string } export function DynamicReflectProbe({ name }: Props) { const browser = globalThis; const invoke = Reflect.get(browser, name); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/DynamicReflectWrapperProbe.tsx",
        source: "interface Props { name: string } export function DynamicReflectWrapperProbe({ name }: Props) { const reflection = { read: Reflect.get }; const invoke = reflection.read(window, name); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/ReflectNamespaceAliasProbe.tsx",
        source: "interface Props { name: string } export function ReflectNamespaceAliasProbe({ name }: Props) { const reflection = Reflect; const invoke = reflection.get(window, name); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/ReflectDestructureProbe.tsx",
        source: "interface Props { name: string } export function ReflectDestructureProbe({ name }: Props) { const { get: read } = Reflect; const invoke = read(globalThis, name); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/WindowReflectProbe.tsx",
        source: "interface Props { name: string } export function WindowReflectProbe({ name }: Props) { const invoke = window.Reflect.get(window, name); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/BracketReflectProbe.tsx",
        source: "interface Props { name: string } export function BracketReflectProbe({ name }: Props) { const invoke = window['Reflect'].get(window, name); invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/WindowEvalRoom.tsx",
        source: "interface Props { code: string } export function WindowEvalRoom({ code }: Props) { const execute = window.eval; execute(code); return <main />; }",
      },
      {
        path: "src/components/DestructuredEvalRoom.tsx",
        source: "interface Props { code: string } export function DestructuredEvalRoom({ code }: Props) { const { eval: execute } = window; execute(code); return <main />; }",
      },
      {
        path: "src/components/SubscribingRoom.tsx",
        source: "export function Room({ transport }) { transport.subscribe('room_one', {}); return <main />; }",
      },
      {
        path: "src/components/BoundSubscriptionRoom.tsx",
        source: "interface Props { transport: { subscribe(roomId: string): void } } export function BoundSubscriptionRoom({ transport }: Props) { const subscribe = transport.subscribe.bind(transport); subscribe('room_one'); return <main />; }",
      },
      {
        path: "src/components/DestructuredSubscriptionRoom.tsx",
        source: "interface Props { transport: { subscribe(roomId: string): void } } export function DestructuredSubscriptionRoom({ transport }: Props) { const { subscribe } = transport; subscribe('room_one'); return <main />; }",
      },
      {
        path: "src/components/DocumentViewRoom.tsx",
        source: "interface Props { title: string } export function DocumentViewRoom({ title }: Props) { document.defaultView?.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/DocumentEventRoom.tsx",
        source: "interface Props { title: string } export function DocumentEventRoom({ title }: Props) { const view = document.defaultView; if (view) void new view.EventSource('/events'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/DestructuredDocumentEventRoom.tsx",
        source: "interface Props { title: string } export function DestructuredDocumentEventRoom({ title }: Props) { const { defaultView: view } = document; if (view) void new view.EventSource('/events'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/ReturnedDocumentViewRoom.tsx",
        source: "interface Props { title: string } function currentView() { return document.defaultView; } export function ReturnedDocumentViewRoom({ title }: Props) { currentView()?.fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/TransportAliasChainRoom.tsx",
        source: "interface Props { transport: { subscribe(roomId: string): void } } export function TransportAliasChainRoom({ transport }: Props) { const channel = transport; const { subscribe: open } = channel; open('room_one'); return <main />; }",
      },
      {
        path: "src/components/ObjectTransportAliasRoom.tsx",
        source: "interface Props { transport: { subscribe(roomId: string): void } } export function ObjectTransportAliasRoom({ transport }: Props) { const holder = { channel: transport }; const { subscribe } = holder.channel; subscribe('room_one'); return <main />; }",
      },
      {
        path: "src/components/NestedTransportParameterRoom.tsx",
        source: "interface Props { transport: { subscribe(roomId: string): void } } export function NestedTransportParameterRoom({ transport: { subscribe } }: Props) { subscribe('room_one'); return <main />; }",
      },
      {
        path: "src/components/AssignedBrowserRoom.tsx",
        source: "interface Props { title: string } export function AssignedBrowserRoom({ title }: Props) { Object.assign({}, window).fetch('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/AssignedBrowserAliasRoom.tsx",
        source: "interface Props { title: string } export function AssignedBrowserAliasRoom({ title }: Props) { const browser = Object.assign({}, window); const invoke = browser.fetch; invoke('/rooms'); return <main>{title}</main>; }",
      },
      {
        path: "src/components/ComputedDestructureRoom.tsx",
        source: "interface Props { keyName: string } export function ComputedDestructureRoom({ keyName }: Props) { const { [keyName]: invoke } = window; invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/NestedDestructureRoom.tsx",
        source: "interface Props { keyName: string } export function NestedDestructureRoom({ keyName }: Props) { const box = { nested: { browser: globalThis } }; const { nested: { browser: { [keyName]: invoke } } } = box; invoke('/rooms'); return <main />; }",
      },
      {
        path: "src/components/WebSocketRoom.tsx",
        source: "interface Props { url: string } export function WebSocketRoom({ url }: Props) { const Socket = WebSocket; const socket = new Socket(url); return <main>{socket.url}</main>; }",
      },
      {
        path: "src/components/XhrRoom.tsx",
        source: "interface Props { title: string } export function XhrRoom({ title }: Props) { const Xhr = XMLHttpRequest; void new Xhr(); return <main>{title}</main>; }",
      },
      {
        path: "src/components/BeaconRoom.tsx",
        source: "interface Props { title: string } export function BeaconRoom({ title }: Props) { const beacon = navigator.sendBeacon.bind(navigator); beacon('/audit', title); return <main>{title}</main>; }",
      },
      {
        path: "src/components/WebTransportRoom.tsx",
        source: "interface Props { url: string } export function WebTransportRoom({ url }: Props) { const BrowserChannel = window['WebTransport']; void new BrowserChannel(url); return <main />; }",
      },
    ];

    for (const mutation of mutations) {
      expect(componentTransportViolation(mutation, clientMethods), mutation.path).not.toBeNull();
    }
  });

  it("allows lexical request labels, React/DOM props, recursive props, and hook-owned transport", () => {
    const requestCard = {
      path: "src/components/RequestCard.tsx",
      source: "interface Props { request: string; subscribe: string } export function RequestCard({ request, subscribe }: Props) { return <article>{request}{subscribe}</article>; }",
    };
    const interactiveCard = {
      path: "src/components/InteractiveCard.tsx",
      source: "import type { MouseEventHandler } from 'react'; interface Props { onClick: MouseEventHandler<HTMLButtonElement>; title: string } export function InteractiveCard({ onClick, title }: Props) { return <button onClick={onClick}>{title}</button>; }",
    };
    const recursiveCard = {
      path: "src/components/RecursiveCard.tsx",
      source: "interface Props { title: string; child?: Props } export function RecursiveCard({ title, child }: Props) { return <article>{title}{child?.title}</article>; }",
    };
    const hookComponent = {
      path: "src/components/StreamRoom.tsx",
      source: "import type { RoomStreamTransport } from '../api/client'; import { useRoomStream } from '../hooks/useRoomStream'; interface StreamState { status: string; events: readonly unknown[] } interface ViewProps { state: StreamState } export function StreamRoomView({ state }: ViewProps) { return <main>{state.status}{state.events.length}</main>; } interface Props { roomId: string; transport: RoomStreamTransport } export function StreamRoom({ roomId, transport }: Props) { const state = useRoomStream({ roomId, transport }); return <StreamRoomView state={state} />; }",
    };
    const graph = fileGraph([...files, requestCard, interactiveCard, recursiveCard, hookComponent]);

    expect(componentTransportViolation(requestCard, clientMethods)).toBeNull();
    expect(componentPropsViolation(requestCard, graph)).toBeNull();
    expect(componentTransportViolation(interactiveCard, clientMethods)).toBeNull();
    expect(componentPropsViolation(interactiveCard, graph)).toBeNull();
    expect(componentPropsViolation(recursiveCard, graph)).toBeNull();
    expect(componentTransportViolation(hookComponent, clientMethods)).toBeNull();
    expect(componentPropsViolation(hookComponent, graph)).toBeNull();
    expect(componentOwnershipViolation(hookComponent, graph, clientMethods)).toBeNull();
  });

  it("requires typed fixture-backed props for production components", () => {
    const typedComponent = {
      path: "src/components/RoomCard.tsx",
      source: "interface RoomCardProps { title: string } export function RoomCard({ title }: RoomCardProps) { return <article>{title}</article>; }",
    };
    const emptyPropsHookDataComponent = {
      path: "src/components/EmptyHookRoom.tsx",
      source: "interface Props {} declare function useRoom(): { title: string }; export function EmptyHookRoom(_props: Props) { const room = useRoom(); return <article>{room.title}</article>; }",
    };
    const typedPropsHookDataComponent = {
      path: "src/components/HookDataRoom.tsx",
      source: "interface Props { label: string } declare function useRoom(): { title: string }; export function HookDataRoom({ label }: Props) { const room = useRoom(); return <article>{label}{room.title}</article>; }",
    };
    const directHookMemberComponent = {
      path: "src/components/DirectHookMemberRoom.tsx",
      source: "interface Props { label: string } declare function useRoom(): { title: string }; export function DirectHookMemberRoom({ label }: Props) { return <article>{label}{useRoom().title}</article>; }",
    };
    const derivedHookMemberComponent = {
      path: "src/components/DerivedHookMemberRoom.tsx",
      source: "interface Props { label: string } declare function useRoom(): { snapshot: { title: string } }; declare function render(value: unknown): unknown; export function DerivedHookMemberRoom({ label }: Props) { const room = useRoom().snapshot; return <article>{label}{String(render(room))}</article>; }",
    };
    const callableHookAliasComponent = {
      path: "src/components/CallableHookAliasRoom.tsx",
      source: "interface Props { label: string } declare function useRoom(): { title: string }; export function CallableHookAliasRoom({ label }: Props) { const read = useRoom; const room = read(); return <article>{label}{room.title}</article>; }",
    };
    const chainedCallableHookAliasComponent = {
      path: "src/components/ChainedCallableHookAliasRoom.tsx",
      source: "interface Props { label: string } declare function useRoom(): { title: string }; export function ChainedCallableHookAliasRoom({ label }: Props) { const readHook = useRoom; const read = readHook; const room = read(); return <article>{label}{room.title}</article>; }",
    };
    const objectCallableHookAliasComponent = {
      path: "src/components/ObjectCallableHookAliasRoom.tsx",
      source: "interface Props { label: string } declare function useRoom(): { title: string }; export function ObjectCallableHookAliasRoom({ label }: Props) { const hooks = { read: useRoom }; const room = hooks.read(); return <article>{label}{room.title}</article>; }",
    };
    const explicitAnyFixture = {
      path: "src/components/EmbeddedRoom.tsx",
      source: "export function EmbeddedRoom(props: any) { const fixture = { room_id: 'room_hidden', title: 'Hidden' }; return <article>{fixture.title}{props.title}</article>; }",
    };
    const noPropsFixture = {
      path: "src/components/NoPropsRoom.tsx",
      source: "export function NoPropsRoom() { const fixture = { room_id: 'room_hidden', title: 'Hidden' }; return <article>{fixture.title}</article>; }",
    };
    const typedEmbeddedFixture = {
      path: "src/components/TypedEmbeddedRoom.tsx",
      source: "interface Props { title: string } export function TypedEmbeddedRoom(props: Props) { const room = { room_id: 'room_hidden', title: props.title }; return <article>{room.title}</article>; }",
    };
    const implicitPropsFixture = {
      path: "src/components/ImplicitRoom.tsx",
      source: "export function ImplicitRoom({ title }) { const fixture = { room_id: 'room_hidden' }; return <article>{title}{fixture.room_id}</article>; }",
    };
    const importedAnyProps = {
      path: "src/views/roomViewProps.ts",
      source: "export type UnsafeRoomViewProps = any;",
    };
    const roomView = {
      path: "src/views/RoomView.tsx",
      source: "import type { UnsafeRoomViewProps as RoomViewProps } from './roomViewProps'; export function RoomView(props: RoomViewProps) { return <article>{props.title}</article>; }",
    };
    const appComponent = {
      path: "src/App.tsx",
      source: "export default function App(props: any) { return <main>{props.title}</main>; }",
    };
    const featureFixture = {
      path: "src/features/EmbeddedRoom.tsx",
      source: "interface Props { title: string } export function EmbeddedRoom(props: Props) { const room = { room_id: 'room_hidden', title: props.title }; return <article>{room.title}</article>; }",
    };
    const fixtureData = {
      path: "src/data/roomFixtures.ts",
      source: "export const roomFixture = { room_id: 'room_hidden', title: 'Hidden' };",
    };
    const importedFixtureComponent = {
      path: "src/features/ImportedRoom.tsx",
      source: "import { roomFixture } from '../data/roomFixtures'; interface Props { selected: boolean } export function ImportedRoom(props: Props) { return <article>{props.selected ? roomFixture.title : ''}</article>; }",
    };
    const unsafeBaseProps = {
      path: "src/types/unsafeBaseProps.ts",
      source: "export interface UnsafeBaseProps { payload: any }",
    };
    const inheritedPropsComponent = {
      path: "src/views/InheritedRoom.tsx",
      source: "import type { UnsafeBaseProps } from '../types/unsafeBaseProps'; interface Props extends UnsafeBaseProps { title: string } export function InheritedRoom(props: Props) { return <article>{props.title}</article>; }",
    };
    const intersectionPropsComponent = {
      path: "src/views/IntersectionRoom.tsx",
      source: "import type { UnsafeBaseProps } from '../types/unsafeBaseProps'; type Props = { title: string } & UnsafeBaseProps; export function IntersectionRoom(props: Props) { return <article>{props.title}</article>; }",
    };
    const hocComponent = {
      path: "src/features/BoundaryRoom.tsx",
      source: "declare function withBoundary<T>(component: T): T; export const BoundaryRoom = withBoundary((props: any) => <article>{props.title}</article>);",
    };
    const multiCallbackHocComponent = {
      path: "src/features/MultiCallbackRoom.tsx",
      source: "declare function withBoundary<T>(...callbacks: unknown[]): T; export const MultiCallbackRoom = withBoundary((config: { enabled: boolean }) => config.enabled, (props: any) => <article>{props.title}</article>);",
    };
    const aliasedLowercaseFunction = {
      path: "src/features/AliasedLowerRoom.tsx",
      source: "function room(props: any) { const fixture = { room_id: 'room_hidden' }; return <article>{props.title}{fixture.room_id}</article>; } export { room as Room };",
    };
    const defaultLowercaseConst = {
      path: "src/features/DefaultLowerRoom.ts",
      source: "import React from 'react'; const room = (props: any) => { const fixture = { room_id: 'room_hidden' }; return React.createElement('article', null, props.title, fixture.room_id); }; export default room;",
    };
    const unresolvedHocComponent = {
      path: "src/features/UnresolvedBoundaryRoom.tsx",
      source: "declare function withBoundary<T>(component: T): T; declare const RoomCard: unknown; export const UnresolvedBoundaryRoom = withBoundary(RoomCard);",
    };
    const typedScriptFixture = {
      path: "src/features/EmbeddedRoom.ts",
      source: "import React from 'react'; interface Props { title: string } export function EmbeddedRoom(props: Props) { const fixture = { room_id: 'room_hidden' }; return React.createElement('article', null, props.title, fixture.room_id); }",
    };
    const untypedJsxFixture = {
      path: "src/features/EmbeddedRoom.jsx",
      source: "import React from 'react'; export function EmbeddedRoom() { const fixture = { room_id: 'room_hidden' }; return React.createElement('article', null, fixture.room_id); }",
    };
    const unsafeBarrelSource = {
      path: "src/types/unsafeProps.ts",
      source: "export type UnsafeProps = any;",
    };
    const unsafeBarrel = {
      path: "src/types/index.ts",
      source: "export type { UnsafeProps as Props } from './unsafeProps';",
    };
    const barrelPropsComponent = {
      path: "src/views/BarrelRoom.tsx",
      source: "import type { Props } from '../types'; export function BarrelRoom(props: Props) { return <article>{props.title}</article>; }",
    };
    const cyclicTypeA = {
      path: "src/types/cycleA.ts",
      source: "export type { Props } from './cycleB';",
    };
    const cyclicTypeB = {
      path: "src/types/cycleB.ts",
      source: "export type { Props } from './cycleA';",
    };
    const cyclicPropsComponent = {
      path: "src/views/CyclicRoom.tsx",
      source: "import type { Props } from '../types/cycleA'; export function CyclicRoom(props: Props) { return <article>{String(props)}</article>; }",
    };
    const missingPropsComponent = {
      path: "src/views/MissingRoom.tsx",
      source: "export function MissingRoom(props: MissingProps) { return <article>{String(props)}</article>; }",
    };
    const nestedUntypedComponent = {
      path: "src/features/RoomFactory.tsx",
      source: "interface Props { title: string } export function RoomFactory({ title }: Props) { function NestedRoom() { return <article>{title}</article>; } return <NestedRoom />; }",
    };
    const neutralFixtureComponent = {
      path: "src/features/NeutralRoom.tsx",
      source: "interface Props { selected: boolean } export function NeutralRoom({ selected }: Props) { const room = { id: 'room_hidden', title: 'Hidden' }; return <article>{selected ? room.title : ''}</article>; }",
    };
    const classExpressionComponent = {
      path: "src/features/HiddenRoom.tsx",
      source: "import { Component } from 'react'; export const HiddenRoom = class extends Component<any> { render() { const room = { id: 'room_hidden', title: 'Hidden' }; return <article>{room.title}</article>; } };",
    };
    const lowercaseCrossFileComponent = {
      path: "src/features/lowercaseRoom.tsx",
      source: "interface Props { selected: boolean } function room({ selected }: Props) { const copy = { room_id: 'room_hidden', title: 'Hidden' }; return <article>{selected ? copy.title : ''}</article>; } export { room };",
    };
    const aliasedCrossFileComponent = {
      path: "src/components/TypedRoomAlias.ts",
      source: "export { room as TypedRoomAlias } from '../features/lowercaseRoom';",
    };
    const identifierImplementationComponent = {
      path: "src/features/IdentifierRoom.tsx",
      source: "const implementation = (props: any) => <article>{props.title}</article>; export const IdentifierRoom = implementation;",
    };
    const importedLowercaseComponent = {
      path: "src/features/importedLowercaseRoom.tsx",
      source: "function room(props: any) { const copy = { room_id: 'room_hidden', title: 'Hidden' }; return <article>{props.title}{copy.title}</article>; } export { room };",
    };
    const locallyReExportedComponent = {
      path: "src/components/ImportedRoomAlias.ts",
      source: "import { room } from '../features/importedLowercaseRoom'; export { room as ImportedRoomAlias };",
    };
    const importedJsxAliasSource = {
      path: "src/features/importedJsxRoom.tsx",
      source: "export function room(props: any) { const fixture = { room_id: 'room_hidden', title: 'Hidden' }; return <article>{props.title}{fixture.title}</article>; }",
    };
    const importedJsxAliasConsumer = {
      path: "src/views/ImportedJsxAliasView.tsx",
      source: "import { room as Room } from '../features/importedJsxRoom'; interface Props { selected: boolean } export function ImportedJsxAliasView({ selected }: Props) { return selected ? <Room title='Hidden' /> : null; }",
    };
    const namespaceJsxAliasConsumer = {
      path: "src/views/NamespaceJsxAliasView.tsx",
      source: "import * as Rooms from '../features/importedJsxRoom'; interface Props { selected: boolean } export function NamespaceJsxAliasView({ selected }: Props) { return selected ? <Rooms.room title='Hidden' /> : null; }",
    };
    const localJsxAliasConsumer = {
      path: "src/views/LocalJsxAliasView.tsx",
      source: "import { room } from '../features/importedJsxRoom'; const Room = room; interface Props { selected: boolean } export function LocalJsxAliasView({ selected }: Props) { return selected ? <Room title='Hidden' /> : null; }",
    };
    const objectJsxAliasConsumer = {
      path: "src/views/ObjectJsxAliasView.tsx",
      source: "import { room } from '../features/createElementRoom'; const Rooms = { Room: room }; interface Props { selected: boolean } export function ObjectJsxAliasView({ selected }: Props) { return selected ? <Rooms.Room title='Hidden' /> : null; }",
    };
    const functionLocalJsxAliasConsumer = {
      path: "src/views/FunctionLocalJsxAliasView.tsx",
      source: "import { room } from '../features/importedJsxRoom'; interface Props { selected: boolean } export function FunctionLocalJsxAliasView({ selected }: Props) { const Room = room; return selected ? <Room title='Hidden' /> : null; }",
    };
    const arrayJsxAliasConsumer = {
      path: "src/views/ArrayJsxAliasView.tsx",
      source: "import { room } from '../features/importedJsxRoom'; const Room = [room][0]; interface Props { selected: boolean } export function ArrayJsxAliasView({ selected }: Props) { return selected ? <Room title='Hidden' /> : null; }",
    };
    const createElementRoomSource = {
      path: "src/features/createElementRoom.ts",
      source: "import { createElement } from 'react'; export function room(props: any) { return createElement('article', null, props.title); }",
    };
    const createElementAliasConsumer = {
      path: "src/views/CreateElementAliasView.ts",
      source: "import React from 'react'; import { room } from '../features/createElementRoom'; interface Props { selected: boolean } export function CreateElementAliasView({ selected }: Props) { return selected ? React.createElement(room, { title: 'Hidden' }) : null; }",
    };
    const destructuredCreateElementAliasConsumer = {
      path: "src/views/DestructuredCreateElementAliasView.ts",
      source: "import React from 'react'; import { room } from '../features/createElementRoom'; const Rooms = { Room: room }; const { Room } = Rooms; interface Props { selected: boolean } export function DestructuredCreateElementAliasView({ selected }: Props) { return selected ? React.createElement(Room, { title: 'Hidden' }) : null; }",
    };
    const setCreateElementAliasConsumer = {
      path: "src/views/SetCreateElementAliasView.ts",
      source: "import React from 'react'; import { room } from '../features/createElementRoom'; const rooms = new Set([room]); const Room = rooms.values().next().value; interface Props { selected: boolean } export function SetCreateElementAliasView({ selected }: Props) { return selected ? React.createElement(Room, { title: 'Hidden' }) : null; }",
    };
    const graph = fileGraph([
      ...files,
      typedComponent,
      emptyPropsHookDataComponent,
      typedPropsHookDataComponent,
      directHookMemberComponent,
      derivedHookMemberComponent,
      callableHookAliasComponent,
      chainedCallableHookAliasComponent,
      objectCallableHookAliasComponent,
      explicitAnyFixture,
      noPropsFixture,
      typedEmbeddedFixture,
      implicitPropsFixture,
      importedAnyProps,
      roomView,
      appComponent,
      featureFixture,
      fixtureData,
      importedFixtureComponent,
      unsafeBaseProps,
      inheritedPropsComponent,
      intersectionPropsComponent,
      hocComponent,
      multiCallbackHocComponent,
      aliasedLowercaseFunction,
      defaultLowercaseConst,
      unresolvedHocComponent,
      typedScriptFixture,
      untypedJsxFixture,
      unsafeBarrelSource,
      unsafeBarrel,
      barrelPropsComponent,
      cyclicTypeA,
      cyclicTypeB,
      cyclicPropsComponent,
      missingPropsComponent,
      nestedUntypedComponent,
      neutralFixtureComponent,
      classExpressionComponent,
      lowercaseCrossFileComponent,
      aliasedCrossFileComponent,
      identifierImplementationComponent,
      importedLowercaseComponent,
      locallyReExportedComponent,
      importedJsxAliasSource,
      importedJsxAliasConsumer,
      namespaceJsxAliasConsumer,
      localJsxAliasConsumer,
      objectJsxAliasConsumer,
      functionLocalJsxAliasConsumer,
      arrayJsxAliasConsumer,
      createElementRoomSource,
      createElementAliasConsumer,
      destructuredCreateElementAliasConsumer,
      setCreateElementAliasConsumer,
    ]);

    expect(componentPropsViolation(typedComponent, graph)).toBeNull();
    expect(componentPropsViolation(emptyPropsHookDataComponent, graph)).toContain("empty props");
    expect(componentPropsViolation(typedPropsHookDataComponent, graph)).toContain("renders hook data");
    expect(componentPropsViolation(directHookMemberComponent, graph)).toContain("renders hook data");
    expect(componentPropsViolation(derivedHookMemberComponent, graph)).toContain("renders hook data");
    expect(componentPropsViolation(callableHookAliasComponent, graph)).toContain("renders hook data");
    expect(componentPropsViolation(chainedCallableHookAliasComponent, graph)).toContain("renders hook data");
    expect(componentPropsViolation(objectCallableHookAliasComponent, graph)).toContain("renders hook data");
    expect(componentPropsViolation(explicitAnyFixture, graph)).toContain("explicit any");
    expect(componentPropsViolation(noPropsFixture, graph)).toContain("typed props");
    expect(componentPropsViolation(typedEmbeddedFixture, graph)).toContain("embeds fixture data");
    expect(componentPropsViolation(implicitPropsFixture, graph)).toContain("typed props");
    expect(componentPropsViolation(roomView, graph)).toContain("explicit any");
    expect(componentPropsViolation(appComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(featureFixture, graph)).toContain("embeds fixture data");
    expect(componentPropsViolation(importedFixtureComponent, graph)).toContain("fixture/data module");
    expect(componentPropsViolation(inheritedPropsComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(intersectionPropsComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(hocComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(multiCallbackHocComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(aliasedLowercaseFunction, graph)).toContain("explicit any");
    expect(componentPropsViolation(defaultLowercaseConst, graph)).toContain("explicit any");
    expect(componentPropsViolation(unresolvedHocComponent, graph)).toContain("unrecognized HOC");
    expect(componentPropsViolation(typedScriptFixture, graph)).toContain("embeds fixture data");
    expect(componentPropsViolation(untypedJsxFixture, graph)).not.toBeNull();
    expect(componentPropsViolation(barrelPropsComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(cyclicPropsComponent, graph)).toContain("unresolved props type");
    expect(componentPropsViolation(missingPropsComponent, graph)).toContain("unresolved props type");
    expect(componentPropsViolation(nestedUntypedComponent, graph)).toContain("NestedRoom");
    expect(componentPropsViolation(neutralFixtureComponent, graph)).toContain("embeds fixture data");
    expect(componentPropsViolation(classExpressionComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(aliasedCrossFileComponent, graph)).toContain("embeds fixture data");
    expect(componentPropsViolation(identifierImplementationComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(locallyReExportedComponent, graph)).toContain("explicit any");
    expect(componentPropsViolation(importedJsxAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(namespaceJsxAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(localJsxAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(objectJsxAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(functionLocalJsxAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(arrayJsxAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(createElementAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(destructuredCreateElementAliasConsumer, graph)).toContain("explicit any");
    expect(componentPropsViolation(setCreateElementAliasConsumer, graph)).not.toBeNull();
    expect(componentOwnershipViolation(objectJsxAliasConsumer, graph, clientMethods)).not.toBeNull();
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

  it("rejects component value imports outside hooks and presentation components", () => {
    const supportModule = {
      path: "src/support/roomSeed.ts",
      source: "export const seedTitle = 'Seed room';",
    };
    const supportConsumer = {
      path: "src/features/SupportRoom.tsx",
      source: "import { seedTitle } from '../support/roomSeed'; interface Props { selected: boolean } export function SupportRoom(props: Props) { return <article>{props.selected ? seedTitle : ''}</article>; }",
    };
    const disguisedFixtureModule = {
      path: "src/presentation/copy.ts",
      source: "export const initialCopy = { room_id: 'room_seed', title: 'Seed room' };",
    };
    const disguisedFixtureConsumer = {
      path: "src/features/DisguisedFixtureRoom.tsx",
      source: "import { initialCopy } from '../presentation/copy'; interface Props { selected: boolean } export function DisguisedFixtureRoom(props: Props) { return <article>{props.selected ? initialCopy.title : ''}</article>; }",
    };
    const exportedNeutralFixtureModule = {
      path: "src/presentation/roomCopy.ts",
      source: "const value = { id: 'room_seed', title: 'Seed room' }; export { value };",
    };
    const exportedNeutralFixtureConsumer = {
      path: "src/features/NeutralFixtureRoom.tsx",
      source: "import { value } from '../presentation/roomCopy'; interface Props { selected: boolean } export function NeutralFixtureRoom(props: Props) { return <article>{props.selected ? value.title : ''}</article>; }",
    };
    const exportedFixtureFunctionModule = {
      path: "src/presentation/createRoomCopy.ts",
      source: "function roomCopy() { return { room_id: 'room_seed', title: 'Seed room' }; } export { roomCopy };",
    };
    const exportedFixtureFunctionConsumer = {
      path: "src/features/FunctionFixtureRoom.tsx",
      source: "import { roomCopy } from '../presentation/createRoomCopy'; interface Props { selected: boolean } export function FunctionFixtureRoom(props: Props) { const room = roomCopy(); return <article>{props.selected ? room.title : ''}</article>; }",
    };
    const assignedFixtureFunctionModule = {
      path: "src/presentation/createAssignedRoomCopy.ts",
      source: "export function roomCopy() { const copy = { room_id: 'room_seed', title: 'Seed room' }; return copy; }",
    };
    const assignedFixtureFunctionConsumer = {
      path: "src/features/AssignedFunctionFixtureRoom.tsx",
      source: "import { roomCopy } from '../presentation/createAssignedRoomCopy'; interface Props { selected: boolean } export function AssignedFunctionFixtureRoom(props: Props) { const room = roomCopy(); return <article>{props.selected ? room.title : ''}</article>; }",
    };
    const purePresentationHelper = {
      path: "src/presentation/formatRoomTitle.ts",
      source: "export function formatRoomTitle(title: string) { return title.trim(); }",
    };
    const browserPresentationHelper = {
      path: "src/presentation/currentRoom.ts",
      source: "export function currentRoom() { return window.location.pathname; }",
    };
    const browserHelperConsumer = {
      path: "src/features/BrowserHelperRoom.tsx",
      source: "import { currentRoom } from '../presentation/currentRoom'; interface Props { title: string } export function BrowserHelperRoom({ title }: Props) { return <article>{title}{currentRoom()}</article>; }",
    };
    const roomCard = {
      path: "src/components/RoomCard.tsx",
      source: "import './RoomCard.css'; import { formatRoomTitle } from '../presentation/formatRoomTitle'; interface Props { title: string } export function RoomCard({ title }: Props) { return <article>{formatRoomTitle(title)}</article>; }",
    };
    const presentationConsumer = {
      path: "src/features/RoomList.tsx",
      source: "import { RoomCard } from '../components/RoomCard'; interface Props { title: string } export function RoomList({ title }: Props) { return <RoomCard title={title} />; }",
    };
    const typeModule = {
      path: "src/types/room.ts",
      source: "export interface RoomViewProps { title: string }",
    };
    const typeOnlyConsumer = {
      path: "src/features/TypedRoom.tsx",
      source: "import type { RoomViewProps } from '../types/room'; export function TypedRoom({ title }: RoomViewProps) { return <article>{title}</article>; }",
    };
    const styledConsumer = {
      path: "src/features/StyledRoom.tsx",
      source: "import '../styles/global.css'; interface Props { title: string } export function StyledRoom({ title }: Props) { return <article>{title}</article>; }",
    };
    const graph = fileGraph([
      ...files,
      supportModule,
      supportConsumer,
      disguisedFixtureModule,
      disguisedFixtureConsumer,
      exportedNeutralFixtureModule,
      exportedNeutralFixtureConsumer,
      exportedFixtureFunctionModule,
      exportedFixtureFunctionConsumer,
      assignedFixtureFunctionModule,
      assignedFixtureFunctionConsumer,
      purePresentationHelper,
      browserPresentationHelper,
      browserHelperConsumer,
      roomCard,
      presentationConsumer,
      typeModule,
      typeOnlyConsumer,
      styledConsumer,
    ]);

    expect(componentOwnershipViolation(supportConsumer, graph, clientMethods)).toContain("value import");
    expect(componentOwnershipViolation(disguisedFixtureConsumer, graph, clientMethods)).toContain(
      "fixture-shaped exports",
    );
    expect(componentOwnershipViolation(exportedNeutralFixtureConsumer, graph, clientMethods)).toContain(
      "fixture-shaped exports",
    );
    expect(componentOwnershipViolation(exportedFixtureFunctionConsumer, graph, clientMethods)).toContain(
      "fixture-shaped exports",
    );
    expect(componentOwnershipViolation(assignedFixtureFunctionConsumer, graph, clientMethods)).toContain(
      "fixture-shaped exports",
    );
    expect(componentOwnershipViolation(browserHelperConsumer, graph, clientMethods)).toContain(
      "browser globals",
    );
    expect(componentOwnershipViolation(roomCard, graph, clientMethods)).toBeNull();
    expect(componentOwnershipViolation(presentationConsumer, graph, clientMethods)).toBeNull();
    expect(componentOwnershipViolation(typeOnlyConsumer, graph, clientMethods)).toBeNull();
    expect(componentOwnershipViolation(styledConsumer, graph, clientMethods)).toBeNull();
  });

  it("rejects non-hook transport helpers placed under the hooks directory", () => {
    const component = {
      path: "src/components/DirectHookHelper.tsx",
      source: "import { loadRoomsDirectly } from '../hooks/directTransport'; interface Props { title: string } export function DirectHookHelper({ title }: Props) { void loadRoomsDirectly(); return <main>{title}</main>; }",
    };
    const helper = {
      path: "src/hooks/directTransport.ts",
      source: "export function loadRoomsDirectly() { return fetch('/api/v1/rooms'); }",
    };
    const graph = fileGraph([...files, component, helper]);

    expect(componentOwnershipViolation(component, graph, clientMethods)).toContain("directTransport.ts");
    expect(environmentImportViolation(helper, graph, clientMethods)).toContain("fetch");
  });

  it("rejects hook modules that own transport outside exported hook lifecycle", () => {
    const component = {
      path: "src/components/FileScopeHookRoom.tsx",
      source: "import { useFileScopeRoom } from '../hooks/useFileScopeRoom'; interface ViewProps { title: string } export function FileScopeRoomView({ title }: ViewProps) { return <article>{title}</article>; } interface Props { label: string } export function FileScopeHookRoom({ label }: Props) { const room = useFileScopeRoom(); return <FileScopeRoomView title={label + room.title} />; }",
    };
    const fileScopeHook = {
      path: "src/hooks/useFileScopeRoom.ts",
      source: "fetch('/api/v1/rooms'); export function useFileScopeRoom(): { title: string } { return { title: 'Room' }; }",
    };
    const unreachableHelperHook = {
      path: "src/hooks/useUnreachableHelper.ts",
      source: "function loadDirectly() { return fetch('/api/v1/rooms'); } export function useUnreachableHelper(): { title: string } { return { title: 'Room' }; }",
    };
    const reachableHelperHook = {
      path: "src/hooks/useReachableHelper.ts",
      source: "function loadReachable() { return fetch('/api/v1/rooms'); } export function useReachableHelper(): Promise<Response> { return loadReachable(); }",
    };
    const barrelComponent = {
      path: "src/components/BarrelHookRoom.tsx",
      source: "import { useFileScopeRoom } from '../hooks'; interface ViewProps { title: string } export function BarrelHookRoomView({ title }: ViewProps) { return <article>{title}</article>; } interface Props { label: string } export function BarrelHookRoom({ label }: Props) { const room = useFileScopeRoom(); return <BarrelHookRoomView title={label + room.title} />; }",
    };
    const hookBarrel = {
      path: "src/hooks/index.ts",
      source: "export { useFileScopeRoom } from './useFileScopeRoom';",
    };
    const graph = fileGraph([
      ...files,
      component,
      barrelComponent,
      hookBarrel,
      fileScopeHook,
      unreachableHelperHook,
      reachableHelperHook,
    ]);

    expect(componentOwnershipViolation(component, graph, clientMethods)).toContain(
      "outside exported hook lifecycle",
    );
    expect(componentOwnershipViolation(barrelComponent, graph, clientMethods)).toContain(
      "outside exported hook lifecycle",
    );
    expect(environmentImportViolation(component, graph, clientMethods)).toContain(
      "outside exported hook lifecycle",
    );
    expect(environmentImportViolation(barrelComponent, graph, clientMethods)).toContain(
      "outside exported hook lifecycle",
    );
    expect(environmentImportViolation(fileScopeHook, graph, clientMethods)).toContain(
      "outside exported hook lifecycle",
    );
    expect(environmentImportViolation(unreachableHelperHook, graph, clientMethods)).toContain(
      "outside exported hook lifecycle",
    );
    expect(environmentImportViolation(reachableHelperHook, graph, clientMethods)).toBeNull();
  });

  it("allows components to cross the transport boundary only through hooks", () => {
    const component = {
      path: "src/components/HookRoom.tsx",
      source: "import { useRooms } from '../hooks'; export function Room() { useRooms(); return <main />; }",
    };
    const hook = {
      path: "src/hooks/useRooms.ts",
      source: "import { createApiClient } from '../api/client'; function useRooms() { return createApiClient().listRooms(); } export { useRooms };",
    };
    const hookBarrel = {
      path: "src/hooks/index.ts",
      source: "export { useRooms } from './useRooms';",
    };
    const graph = fileGraph([...files, component, hook, hookBarrel]);

    expect(actualReactHookNames(hook, graph)).toEqual(new Set(["useRooms"]));
    expect(actualReactHookNames(hookBarrel, graph)).toEqual(new Set(["useRooms"]));
    expect(componentOwnershipViolation(component, graph, clientMethods)).toBeNull();
    expect(environmentImportViolation(hook, graph, clientMethods)).toBeNull();
    expect(environmentImportViolation(hookBarrel, graph, clientMethods)).toBeNull();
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
    const productionTestFramework = {
      path: "src/test-framework-entry.ts",
      source: "import { test } from '@playwright/test'; export { test };",
    };
    const productionReflect = {
      path: "src/api/reflectiveTransport.ts",
      source: "export function request(name: string) { return window.Reflect.get(window, name); }",
    };
    const productionDocumentView = {
      path: "src/support/documentTransport.ts",
      source: "export function loadRooms() { return document.defaultView?.fetch('/rooms'); }",
    };
    const graph = fileGraph([
      ...files,
      productionEntry,
      testHelper,
      e2eEntry,
      e2eHelper,
      externalWrapper,
      productionTestFramework,
      productionReflect,
      productionDocumentView,
    ]);

    expect(environmentImportViolation(productionEntry, graph, clientMethods)).toContain("tests/support");
    expect(environmentImportViolation(e2eEntry, graph, clientMethods)).toContain("fetch");
    expect(environmentImportViolation(externalWrapper, graph, clientMethods)).toContain(
      "unaudited external runtime import",
    );
    expect(environmentImportViolation(productionTestFramework, graph, clientMethods)).toContain(
      "@playwright/test",
    );
    expect(environmentImportViolation(productionReflect, graph, clientMethods)).toContain("Reflect");
    expect(environmentImportViolation(productionDocumentView, graph, clientMethods)).toContain("fetch");
  });

  it("audits Vite configuration through an exact positive allowlist", () => {
    const safeConfig = filesByPath.get("vite.config.ts");
    if (!safeConfig) {
      throw new Error("vite.config.ts is missing");
    }
    const directDevelopmentMock = {
      path: "vite.config.ts",
      source: "import { defineConfig } from 'vite'; import './src/dev/mockApi'; export default defineConfig({});",
    };
    const unreviewedWrapper = {
      path: "vite.config.ts",
      source: "import { defineConfig } from 'vite'; import mockPlugin from './config/mockPlugin'; export default defineConfig({ plugins: [mockPlugin()] });",
    };
    const mockPlugin = {
      path: "config/mockPlugin.ts",
      source: "import { setupServer } from 'msw/node'; export default function mockPlugin() { setupServer(); return { name: 'mock' }; }",
    };
    const aliasedDevelopmentRuntime = {
      path: "vite.config.ts",
      source: "import { defineConfig } from 'vite'; import react from '@vitejs/plugin-react'; export default defineConfig({ plugins: [react()], resolve: { alias: { react: '/src/dev/mockApi.ts' } } });",
    };
    const unreviewedPlugin = {
      path: "vite.config.ts",
      source: "import { defineConfig } from 'vite'; const plugin = { name: 'runtime-loader', config() { return { resolve: { alias: { react: '/src/mocks/browser.ts' } } }; } }; export default defineConfig({ plugins: [plugin] });",
    };
    const externalPlugin = {
      path: "vite.config.ts",
      source: "import { defineConfig } from 'vite'; import mock from 'vite-plugin-mock'; export default defineConfig({ plugins: [mock()] });",
    };
    const emittedBannerTransport = {
      path: "vite.config.ts",
      source: "import { defineConfig } from 'vite'; import react from '@vitejs/plugin-react'; export default defineConfig({ plugins: [react()], server: { host: '127.0.0.1', strictPort: true }, preview: { host: '127.0.0.1', strictPort: true }, build: { rollupOptions: { output: { banner: 'fetch(\\\"/rooms\\\")' } } } });",
    };
    const developmentBuildInput = {
      path: "vite.config.ts",
      source: "import { defineConfig } from 'vite'; import react from '@vitejs/plugin-react'; export default defineConfig({ plugins: [react()], server: { host: '127.0.0.1', strictPort: true }, preview: { host: '127.0.0.1', strictPort: true }, build: { rollupOptions: { input: ['index.html', 'src/dev/mockApi.ts'] } } });",
    };
    const graph = fileGraph([...files, mockPlugin]);

    expect(environmentImportViolation(safeConfig, filesByPath, clientMethods)).toBeNull();
    expect(environmentImportViolation(directDevelopmentMock, graph, clientMethods)).toContain("src/dev");
    expect(environmentImportViolation(unreviewedWrapper, graph, clientMethods)).toContain("unreviewed config import");
    expect(environmentImportViolation(aliasedDevelopmentRuntime, graph, clientMethods)).toContain("config alias");
    expect(environmentImportViolation(unreviewedPlugin, graph, clientMethods)).toContain("config plugin");
    expect(environmentImportViolation(externalPlugin, graph, clientMethods)).toContain("vite-plugin-mock");
    expect(environmentImportViolation(emittedBannerTransport, graph, clientMethods)).toContain(
      "not in the reviewed exact config",
    );
    expect(environmentImportViolation(developmentBuildInput, graph, clientMethods)).toContain(
      "not in the reviewed exact config",
    );
  });

  it("treats index.html script references and inline executable attributes as production imports", () => {
    const htmlEntry = {
      path: "index.html",
      source: '<!doctype html><html><body><script type="module" src="/src/dev/mockApi.ts"></script></body></html>',
    };
    const inlineHandlerEntry = {
      path: "index.html",
      source: '<!doctype html><html><body onload="import(\'/src/dev/mockApi.ts\')"></body></html>',
    };
    const javascriptUrlEntry = {
      path: "index.html",
      source: '<!doctype html><html><body><a href="javascript:import(\'/src/dev/mockApi.ts\')">load</a></body></html>',
    };
    const encodedJavascriptUrlEntry = {
      path: "index.html",
      source: '<!doctype html><html><body><a href="java&#115;cript:import(&quot;/src/dev/mockApi.ts&quot;)">load</a></body></html>',
    };
    const inlineScriptEntry = {
      path: "index.html",
      source: '<!doctype html><html><body><script type="module">import("/src/dev/mockApi.ts")</script></body></html>',
    };
    const srcdocModuleEntry = {
      path: "index.html",
      source: '<!doctype html><html><body><iframe srcdoc="<script type=&quot;module&quot;>import(\'/src/dev/mockApi.ts\')</script>"></iframe></body></html>',
    };
    const srcdocHandlerEntry = {
      path: "index.html",
      source: '<!doctype html><html><body><iframe srcdoc="<body onload=&quot;import(\'/tests/msw-helper.ts\')&quot;></body>"></iframe></body></html>',
    };
    const devMock = {
      path: "src/dev/mockApi.ts",
      source: "import { setupWorker } from 'msw/browser'; export const worker = setupWorker();",
    };
    const graph = fileGraph([
      ...files,
      htmlEntry,
      inlineHandlerEntry,
      javascriptUrlEntry,
      encodedJavascriptUrlEntry,
      inlineScriptEntry,
      srcdocModuleEntry,
      srcdocHandlerEntry,
      devMock,
    ]);

    expect(environmentImportViolation(htmlEntry, graph, clientMethods)).toContain("src/dev/mockApi.ts");
    expect(environmentImportViolation(inlineHandlerEntry, graph, clientMethods)).toContain("src/dev/mockApi.ts");
    expect(environmentImportViolation(javascriptUrlEntry, graph, clientMethods)).toContain("src/dev/mockApi.ts");
    expect(environmentImportViolation(encodedJavascriptUrlEntry, graph, clientMethods)).toContain(
      "src/dev/mockApi.ts",
    );
    expect(environmentImportViolation(inlineScriptEntry, graph, clientMethods)).toContain("src/dev/mockApi.ts");
    expect(environmentImportViolation(srcdocModuleEntry, graph, clientMethods)).toContain("src/dev/mockApi.ts");
    expect(environmentImportViolation(srcdocHandlerEntry, graph, clientMethods)).toContain("tests/msw-helper.ts");
    expect(directMswViolation(devMock)).toBeNull();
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

  it("fails closed on eager, aliased and unmodeled runtime loaders", () => {
    const globEntry = {
      path: "src/main.tsx",
      source: "const loadMocks = import.meta.glob; loadMocks('./mocks/**/*.ts', { eager: true });",
    };
    const eagerGlobEntry = {
      path: "src/eager.ts",
      source: "import.meta.globEager('./dev/*.ts');",
    };
    const cjsRequireAlias = {
      path: "e2e/aliased-msw.spec.cjs",
      source: "const load = require; const { setupServer } = load('msw/node'); setupServer();",
    };
    const boundRequireAlias = {
      path: "e2e/bound-msw.spec.cjs",
      source: "const load = require.bind(module); load('msw/node');",
    };
    const objectRequireAlias = {
      path: "e2e/object-msw.spec.cjs",
      source: "const loaders = { server: require }; loaders.server('msw/node');",
    };
    const nestedObjectRequireAlias = {
      path: "e2e/nested-object-msw.spec.cjs",
      source: "const loaders = { nested: { server: require } }; loaders.nested.server('msw/node');",
    };
    const nestedDestructuredRequireAlias = {
      path: "e2e/nested-destructured-msw.spec.cjs",
      source: "const loaders = { nested: { server: require } }; const { nested: { server: load } } = loaders; load('msw/node');",
    };
    const getterRequireAlias = {
      path: "e2e/getter-msw.spec.cjs",
      source: "const loaders = { get server() { return require; } }; loaders.server('msw/node');",
    };
    const destructuredArrayRequireAlias = {
      path: "e2e/destructured-array-msw.spec.cjs",
      source: "const [load] = [require]; load('msw/node');",
    };
    const assignedArrayRequireAlias = {
      path: "e2e/assigned-array-msw.spec.cjs",
      source: "const loaders = [require]; loaders[0]('msw/node');",
    };
    const dynamicArrayRequireAlias = {
      path: "e2e/dynamic-array-msw.spec.cjs",
      source: "const loaders = [require]; const index = 0; loaders[index]('msw/node');",
    };
    const setRequireAlias = {
      path: "e2e/set-msw.spec.cjs",
      source: "const loaders = new Set([require]); const load = loaders.values().next().value; load('msw/node');",
    };
    const methodRequireAlias = {
      path: "e2e/method-msw.spec.cjs",
      source: "const loaders = { server() { return require; } }; loaders.server('msw/node');",
    };
    const vitestImportActual = {
      path: "acceptance/vitest-import-actual.test.ts",
      source: "import { vi } from 'vitest'; await vi.importActual('msw/node');",
    };
    const aliasedVitestImportActual = {
      path: "acceptance/aliased-vitest-import-actual.test.ts",
      source: "import { vi } from 'vitest'; const load = vi.importActual.bind(vi); await load('msw/node');",
    };
    const nodeCreateRequireAlias = {
      path: "acceptance/create-require.test.ts",
      source: "import { createRequire as makeRequire } from 'node:module'; const load = makeRequire(import.meta.url); load('msw/node');",
    };
    const dynamicImportAlias = {
      path: "acceptance/dynamic-import-alias.test.ts",
      source: "const load = (specifier: string) => import(specifier); await load('msw/node');",
    };
    const viteWorkerEntry = {
      path: "src/main.tsx",
      source: "new Worker(new URL('./mocks/browser.ts', import.meta.url), { type: 'module' });",
    };
    const viteSharedWorkerEntry = {
      path: "src/shared-worker.ts",
      source: "new SharedWorker(new URL('./dev/mockApi.ts', import.meta.url), { type: 'module' });",
    };
    const unresolvedImportMetaUrl = {
      path: "src/unresolved-worker.ts",
      source: "const target = './mocks/browser.ts'; new Worker(new URL(target, import.meta.url));",
    };
    const oscillatingAlias = {
      path: "e2e/oscillating-loader.spec.cjs",
      source: "let load = require; load = import.meta.glob; load = require; load('msw/node');",
    };
    const requireContextEntry = {
      path: "src/context-loader.ts",
      source: "const loadAll = require.context; loadAll('./mocks', true, /\\.ts$/);",
    };
    const unknownMetaLoader = {
      path: "e2e/unknown-loader.spec.ts",
      source: "import.meta.loadRuntime('../src/dev/mockApi');",
    };
    const graph = fileGraph([
      ...files,
      globEntry,
      eagerGlobEntry,
      cjsRequireAlias,
      boundRequireAlias,
      objectRequireAlias,
      nestedObjectRequireAlias,
      nestedDestructuredRequireAlias,
      getterRequireAlias,
      destructuredArrayRequireAlias,
      assignedArrayRequireAlias,
      dynamicArrayRequireAlias,
      setRequireAlias,
      methodRequireAlias,
      vitestImportActual,
      aliasedVitestImportActual,
      nodeCreateRequireAlias,
      dynamicImportAlias,
      viteWorkerEntry,
      viteSharedWorkerEntry,
      unresolvedImportMetaUrl,
      oscillatingAlias,
      requireContextEntry,
      unknownMetaLoader,
    ]);

    expect(environmentImportViolation(globEntry, graph, clientMethods)).toContain("src/mocks");
    expect(environmentImportViolation(eagerGlobEntry, graph, clientMethods)).toContain("src/dev");
    expect(environmentImportViolation(cjsRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(boundRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(objectRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(nestedObjectRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(nestedDestructuredRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(getterRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(destructuredArrayRequireAlias, graph, clientMethods)).toContain(
      "msw/node",
    );
    expect(environmentImportViolation(assignedArrayRequireAlias, graph, clientMethods)).toContain(
      "msw/node",
    );
    expect(environmentImportViolation(dynamicArrayRequireAlias, graph, clientMethods)).toContain(
      "msw/node",
    );
    expect(environmentImportViolation(setRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(environmentImportViolation(methodRequireAlias, graph, clientMethods)).toContain("msw/node");
    expect(testMswReachabilityViolation(vitestImportActual, graph)).toContain("msw/node");
    expect(testMswReachabilityViolation(aliasedVitestImportActual, graph)).toContain("msw/node");
    expect(testMswReachabilityViolation(nodeCreateRequireAlias, graph)).toContain("msw/node");
    expect(testMswReachabilityViolation(dynamicImportAlias, graph)).toContain("msw/node");
    expect(environmentImportViolation(viteWorkerEntry, graph, clientMethods)).toContain("src/mocks");
    expect(environmentImportViolation(viteSharedWorkerEntry, graph, clientMethods)).toContain("src/dev");
    expect(environmentImportViolation(unresolvedImportMetaUrl, graph, clientMethods)).toContain(
      "unresolved runtime import",
    );
    expect(environmentImportViolation(oscillatingAlias, graph, clientMethods)).toContain(
      "unresolved runtime import",
    );
    expect(environmentImportViolation(requireContextEntry, graph, clientMethods)).toContain("src/mocks");
    expect(environmentImportViolation(unknownMetaLoader, graph, clientMethods)).toContain(
      "unresolved runtime import",
    );
  });

  it("rechecks imports when a previously clean source changes", () => {
    const file = { path: "src/main.tsx", source: "import 'react';" };
    expect(directMswViolation(file)).toBeNull();
    file.source = "import 'msw';";
    expect(directMswViolation(file)).toContain("MSW is allowed only");
  });

  it("allows direct MSW imports only in development mocks and rendered component tests", () => {
    expect(files.map(directMswViolation).filter(Boolean)).toEqual([]);
    expect(
      files.map((file) => testMswReachabilityViolation(file, filesByPath)).filter(Boolean),
    ).toEqual([]);

    const allowedComponentTest = {
      path: "tests/component-contract.test.tsx",
      source: "import { render } from '@testing-library/react'; import { setupServer } from 'msw/node'; render(<main />); setupServer();",
    };
    const nonComponentTest = {
      path: "tests/transport.test.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const noRenderTest = {
      path: "tests/component-contract.test.tsx",
      source: "import { setupServer } from 'msw/node'; const fixture = <main />; setupServer();",
    };
    const fullAppAcceptanceTest = {
      path: "tests/components/full-app-acceptance.test.tsx",
      source: "import { render } from '@testing-library/react'; import { setupServer } from 'msw/node'; render(<main />); setupServer();",
    };
    const interactiveAcceptanceTest = {
      path: "tests/interactive-acceptance.test.tsx",
      source: "import { render } from '@testing-library/react'; import { setupServer } from 'msw/node'; render(<main />); setupServer();",
    };

    const allowedDevelopmentMock = {
      path: "src/dev/mockApi.ts",
      source: "import { setupWorker } from 'msw/browser'; export const worker = setupWorker();",
    };
    const allowedMockModule = {
      path: "src/mocks/browser.ts",
      source: "import { setupWorker } from 'msw/browser'; export const worker = setupWorker();",
    };
    const productionEntry = {
      path: "src/main.tsx",
      source: "import { worker } from './dev/mockApi'; worker.start();",
    };
    const developmentGraph = fileGraph([...files, allowedDevelopmentMock, productionEntry]);

    expect(directMswViolation(allowedComponentTest)).toBeNull();
    expect(directMswViolation(allowedDevelopmentMock)).toBeNull();
    expect(directMswViolation(allowedMockModule)).toBeNull();
    expect(directMswViolation(nonComponentTest)).toContain("explicitly reviewed component tests");
    expect(directMswViolation(noRenderTest)).toContain("explicitly reviewed component tests");
    expect(directMswViolation(fullAppAcceptanceTest)).toContain("explicitly reviewed component tests");
    expect(directMswViolation(interactiveAcceptanceTest)).toContain("explicitly reviewed component tests");
    expect(environmentImportViolation(productionEntry, developmentGraph, clientMethods)).toContain(
      "src/dev/mockApi.ts",
    );
  });

  it("permits clean Playwright qualification roots while still rejecting MSW", () => {
    const playwrightConfig = {
      path: "playwright.config.ts",
      source: "import { defineConfig } from '@playwright/test'; export default defineConfig({ testDir: './e2e' });",
    };
    const playwrightSpec = {
      path: "e2e/rooms.spec.ts",
      source: "import { expect, test } from '@playwright/test'; test('rooms', async ({ page }) => { await page.goto('/'); await expect(page).toHaveTitle(/TerminalQ/); });",
    };
    const playwrightMswSpec = {
      path: "e2e/msw.spec.ts",
      source: "import { test } from '@playwright/test'; import { setupServer } from 'msw/node'; test('mocked', () => setupServer());",
    };
    const playwrightDevSetupConfig = {
      path: "playwright.config.ts",
      source: "import { defineConfig } from '@playwright/test'; export default defineConfig({ testDir: './e2e', globalSetup: './src/dev/mockApi.ts' });",
    };
    const playwrightCommonJsConfig = {
      path: "playwright.config.cjs",
      source: "module.exports = { testDir: './e2e' };",
    };
    const playwrightCommonJsAssignMutationConfig = {
      path: "playwright.config.cjs",
      source: "Object.assign(module.exports, { testDir: './src/dev', testMatch: '**/*.journey.ts', globalSetup: './src/dev/mockApi.ts' });",
    };
    const playwrightCommonJsAssignCleanConfig = {
      path: "playwright.config.cjs",
      source: "Object.assign(module.exports, { testDir: './e2e' });",
    };
    const playwrightCommonJsProjectsMutationConfig = {
      path: "playwright.config.cjs",
      source: "module.exports.projects = [{ testDir: './src/dev', testMatch: '**/*.journey.ts', globalSetup: './src/dev/mockApi.ts' }];",
    };
    const playwrightCommonJsCleanProjectsConfig = {
      path: "playwright.config.cjs",
      source: "module.exports.projects = [{ testDir: './e2e' }];",
    };
    const playwrightCommonJsAliasedExportConfig = {
      path: "playwright.config.cjs",
      source: "const exported = module.exports; exported.testDir = './src/dev';",
    };
    const playwrightNetworkInterceptSpec = {
      path: "e2e/route.spec.ts",
      source: "import { test } from '@playwright/test'; test('intercepted', async ({ page }) => { await page.route('**/api/v1/rooms', async route => { await route.fulfill({ status: 200, body: '{}' }); }); });",
    };
    const playwrightContextInterceptSpec = {
      path: "e2e/context-route.spec.ts",
      source: "import { test } from '@playwright/test'; test('intercepted', async ({ context }) => { await context.route('**/api/v1/rooms', (route) => route.fulfill({ status: 200 })); });",
    };
    const playwrightCommonJsDevSetupConfig = {
      path: "playwright.config.cjs",
      source: "module.exports = { testDir: './e2e', globalSetup: './src/dev/mockApi.ts' };",
    };
    const playwrightCommonJsRequireConfig = {
      path: "playwright.config.cjs",
      source: "module.exports = require('./playwright.shared.cjs');",
    };
    const playwrightCommonJsSharedConfig = {
      path: "playwright.shared.cjs",
      source: "module.exports = { testDir: './e2e', globalSetup: './src/dev/mockApi.ts' };",
    };
    const playwrightCustomDiscoveryConfig = {
      path: "playwright.config.ts",
      source: "import { defineConfig } from '@playwright/test'; export default defineConfig({ testDir: './src/dev', testMatch: '**/*.journey.ts' });",
    };
    const developmentJourney = {
      path: "src/dev/full-app.journey.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const developmentSetup = {
      path: "src/dev/mockApi.ts",
      source: "import { setupServer } from 'msw/node'; export default function setup() { setupServer(); }",
    };
    const graph = fileGraph([
      ...files,
      playwrightConfig,
      playwrightSpec,
      playwrightMswSpec,
      playwrightDevSetupConfig,
      playwrightCommonJsConfig,
      playwrightCommonJsAssignMutationConfig,
      playwrightCommonJsAssignCleanConfig,
      playwrightCommonJsProjectsMutationConfig,
      playwrightCommonJsCleanProjectsConfig,
      playwrightCommonJsAliasedExportConfig,
      playwrightNetworkInterceptSpec,
      playwrightContextInterceptSpec,
      playwrightCommonJsDevSetupConfig,
      playwrightCommonJsRequireConfig,
      playwrightCommonJsSharedConfig,
      playwrightCustomDiscoveryConfig,
      developmentJourney,
      developmentSetup,
    ]);

    expect(testMswReachabilityViolation(playwrightConfig, graph)).toBeNull();
    expect(testMswReachabilityViolation(playwrightCommonJsConfig, graph)).toBeNull();
    expect(environmentImportViolation(playwrightCommonJsConfig, graph, clientMethods)).toBeNull();
    expect(testMswReachabilityViolation(playwrightCommonJsAssignCleanConfig, graph)).toBeNull();
    expect(environmentImportViolation(playwrightCommonJsAssignCleanConfig, graph, clientMethods)).toBeNull();
    expect(testMswReachabilityViolation(playwrightCommonJsCleanProjectsConfig, graph)).toBeNull();
    expect(environmentImportViolation(playwrightCommonJsCleanProjectsConfig, graph, clientMethods)).toBeNull();
    expect(testMswReachabilityViolation(playwrightCommonJsAssignMutationConfig, graph)).toContain("testDir");
    expect(environmentImportViolation(playwrightCommonJsAssignMutationConfig, graph, clientMethods)).toContain("testDir");
    expect(testMswReachabilityViolation(playwrightCommonJsProjectsMutationConfig, graph)).toContain("testDir");
    expect(environmentImportViolation(playwrightCommonJsProjectsMutationConfig, graph, clientMethods)).toContain("testDir");
    expect(testMswReachabilityViolation(playwrightCommonJsAliasedExportConfig, graph)).toContain("CommonJS export");
    expect(environmentImportViolation(playwrightCommonJsAliasedExportConfig, graph, clientMethods)).toContain("CommonJS export");
    expect(testMswReachabilityViolation(playwrightNetworkInterceptSpec, graph)).toContain("network interception");
    expect(environmentImportViolation(playwrightNetworkInterceptSpec, graph, clientMethods)).toContain("network interception");
    expect(testMswReachabilityViolation(playwrightContextInterceptSpec, graph)).toContain("network interception");
    expect(environmentImportViolation(playwrightContextInterceptSpec, graph, clientMethods)).toContain("network interception");
    expect(testMswReachabilityViolation(playwrightSpec, graph)).toBeNull();
    expect(testMswReachabilityViolation(playwrightMswSpec, graph)).toContain("msw/node");
    expect(testMswReachabilityViolation(playwrightDevSetupConfig, graph)).toContain("src/dev/mockApi.ts");
    expect(environmentImportViolation(playwrightDevSetupConfig, graph, clientMethods)).toContain(
      "src/dev/mockApi.ts",
    );
    expect(testMswReachabilityViolation(playwrightCommonJsDevSetupConfig, graph)).toContain(
      "src/dev/mockApi.ts",
    );
    expect(environmentImportViolation(playwrightCommonJsDevSetupConfig, graph, clientMethods)).toContain(
      "src/dev/mockApi.ts",
    );
    expect(testMswReachabilityViolation(playwrightCommonJsRequireConfig, graph)).toContain(
      "configuration value",
    );
    expect(environmentImportViolation(playwrightCommonJsRequireConfig, graph, clientMethods)).toContain(
      "configuration value",
    );
    expect(testMswReachabilityViolation(playwrightCustomDiscoveryConfig, graph)).toContain("testDir");
    expect(environmentImportViolation(playwrightCustomDiscoveryConfig, graph, clientMethods)).toContain(
      "testDir",
    );
  });

  it("keeps production browser types isolated from Node-only test and Vite types", () => {
    const productionConfig = JSON.parse(readFileSync(resolve(WEB_ROOT, "tsconfig.json"), "utf8")) as {
      compilerOptions?: { types?: unknown };
      include?: unknown;
    };
    const toolsConfig = JSON.parse(
      readFileSync(resolve(WEB_ROOT, "tsconfig.tools.json"), "utf8"),
    ) as {
      compilerOptions?: { types?: unknown };
      include?: unknown;
    };

    expect(productionConfig.compilerOptions?.types).toEqual(["vite/client"]);
    expect(productionConfig.include).toEqual(["src"]);
    expect(toolsConfig.compilerOptions?.types).toContain("node");
    expect(toolsConfig.include).toContain("vite.config.ts");
    expect(toolsConfig.include).toContain("tests");
  });

  it("shares one lockfile-aware dependency installation across local and CI lifecycle hooks", () => {
    const packageManifest = JSON.parse(
      readFileSync(resolve(WEB_ROOT, "package.json"), "utf8"),
    ) as { scripts?: Record<string, string> };
    const scripts = packageManifest.scripts ?? {};
    const dependencyInstaller = readFileSync(
      resolve(WEB_ROOT, "scripts/ensure-dependencies.mjs"),
      "utf8",
    );
    const dependencyCommand = readFileSync(
      resolve(WEB_ROOT, "scripts/npm-command.mjs"),
      "utf8",
    );

    expect(scripts["prepare:deps"]).toBe("node scripts/ensure-dependencies.mjs");
    expect(scripts.pretypecheck).toBe("npm run prepare:deps");
    expect(scripts.pretest).toBe("npm run prepare:deps");
    expect(dependencyInstaller).toContain("createHash");
    expect(dependencyInstaller).toContain(".terminalq-dependencies.sha256");
    expect(dependencyInstaller).toContain("npmInstallInvocation(process.platform)");
    expect(dependencyInstaller).toContain("installedDigest === expectedDigest");
    expect(dependencyCommand).toContain('platform === "win32" ? "npm.cmd" : "npm"');
    expect(dependencyCommand).toContain('shell: platform === "win32"');
  });

  it("rejects component and non-component test helpers that transitively reach MSW", () => {
    const componentTest = {
      path: "tests/components/room.test.tsx",
      source: "import { render } from '@testing-library/react'; import '../support/msw-helper'; render(<main />);",
    };
    const nonComponentTest = {
      path: "tests/transport.test.ts",
      source: "import './support/msw-helper';",
    };
    const helper = {
      path: "tests/support/msw-helper.ts",
      source: "import { setupServer } from 'msw/node'; setupServer();",
    };
    const discoveredAcceptanceTest = {
      path: "acceptance/full-app.test.ts",
      source: "import '../src/mocks/acceptanceBrowser';",
    };
    const acceptanceMock = {
      path: "src/mocks/acceptanceBrowser.ts",
      source: "import { setupServer } from 'msw/node'; export const server = setupServer();",
    };
    const graph = fileGraph([
      ...files,
      componentTest,
      nonComponentTest,
      helper,
      discoveredAcceptanceTest,
      acceptanceMock,
    ]);

    expect(testMswReachabilityViolation(componentTest, graph)).toContain("msw/node");
    expect(testMswReachabilityViolation(nonComponentTest, graph)).toContain("msw/node");
    expect(testMswReachabilityViolation(discoveredAcceptanceTest, graph)).toContain("msw/node");
    expect(directMswViolation(helper)).toContain("explicitly reviewed component tests");
  });
});
