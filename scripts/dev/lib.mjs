/**
 * Shared local development, simulation, and test-bed helpers for TerminalQ.
 *
 * Security invariants:
 * - Never print or log passwords, bootstrap secrets, or tq_session cookie values.
 * - Never weaken --accounts enrollment or fall back to launcher access.
 * - All state/storageState files written with mode 0600 inside private 0700 dirs.
 */
import { spawn, spawnSync } from "node:child_process";
import crypto from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
export const WEB_ROOT = resolve(REPO_ROOT, "apps/web");
export const WEBSITE_PUBLIC_DIR = resolve(REPO_ROOT, "website/public");

const webRequire = createRequire(resolve(WEB_ROOT, "package.json"));

export function loadPlaywright() {
  return webRequire("@playwright/test");
}

export function loadAxeBuilder() {
  const mod = webRequire("@axe-core/playwright");
  return mod.default ?? mod.AxeBuilder ?? mod;
}

export function defaultStateDir() {
  const uid = typeof process.getuid === "function" ? process.getuid() : "local";
  return resolve(os.tmpdir(), `terminalq-workbench-${uid}`);
}

export function ensurePrivateDir(dirPath) {
  mkdirSync(dirPath, { recursive: true, mode: 0o700 });
  try {
    chmodSync(dirPath, 0o700);
  } catch {
    // Ignore on filesystems that disallow chmod.
  }
  return dirPath;
}

export function writePrivateFile(filePath, content) {
  ensurePrivateDir(dirname(filePath));
  const tmpPath = `${filePath}.tmp.${process.pid}.${crypto.randomBytes(4).toString("hex")}`;
  writeFileSync(tmpPath, content, { mode: 0o600, encoding: "utf8" });
  chmodSync(tmpPath, 0o600);
  // Atomic replace via rename
  renameSync(tmpPath, filePath);
  return filePath;
}

export function assertPrivateFilePermissions(filePath) {
  const st = statSync(filePath);
  if (!st.isFile()) {
    throw new Error(`Expected regular file at ${filePath}`);
  }
  if ((st.mode & 0o077) !== 0) {
    throw new Error(
      `Refusing to read ${filePath}: permissions must be 0600 (owner-only), got ${(st.mode & 0o777).toString(8)}. Run: chmod 600 "${filePath}"`,
    );
  }
}

function resolveRealPathWithMissingTail(filePath) {
  let current = resolve(filePath);
  const tail = [];
  while (!existsSync(current)) {
    const parent = dirname(current);
    if (parent === current) break;
    tail.unshift(current.slice(parent.length).replace(/^\/+/, ""));
    current = parent;
  }
  const baseReal = existsSync(current) ? realpathSync(current) : current;
  return tail.length > 0 ? join(baseReal, ...tail) : baseReal;
}

export function assertOutsideRepo(filePath) {
  const targetReal = resolveRealPathWithMissingTail(filePath);
  const repoReal = realpathSync(REPO_ROOT);
  const rel = relative(repoReal, targetReal);
  if (rel === "" || (!rel.startsWith("..") && !rel.startsWith("/"))) {
    throw new Error(
      `Refusing to store or read credentials inside the git checkout (${targetReal}). Use an out-of-repo path like ~/.config/terminalq/test-bed-auth.json.`,
    );
  }
}

export function assertLoopbackOrigin(origin, label = "origin") {
  if (!/^http:\/\/127\.0\.0\.1:[1-9][0-9]{0,4}$/.test(origin)) {
    throw new Error(`${label} must be an explicit http://127.0.0.1:<port> origin; got: ${origin}`);
  }
  return origin;
}

export function assertTargetOrigin(origin, label = "origin") {
  if (/^http:\/\/127\.0\.0\.1:[1-9][0-9]{0,4}$/.test(origin)) {
    return origin;
  }
  if (/^https:\/\/[a-z0-9.-]+(?::[1-9][0-9]{0,4})?$/i.test(origin)) {
    return origin;
  }
  throw new Error(`${label} must be an explicit loopback http://127.0.0.1:<port> or https:// origin; got: ${origin}`);
}

export function resolveTqBin() {
  const envBin = process.env.TERMINALQ_TQ_BIN?.trim();
  const targetDir = process.env.CARGO_TARGET_DIR?.trim() || join(REPO_ROOT, "target");
  const candidates = [
    envBin,
    join(targetDir, "debug", "tq"),
    join(targetDir, "release", "tq"),
  ].filter(Boolean);

  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return resolve(candidate);
    }
  }
  throw new Error(
    `Built tq binary not found. Build once with:\n  cargo build --locked -p terminalq-cli --bin tq\nor set TERMINALQ_TQ_BIN.`,
  );
}

export function resolveChromiumExecutable() {
  const configured = process.env.TERMINALQ_CHROMIUM_EXECUTABLE?.trim();
  if (configured && existsSync(configured)) {
    return configured;
  }
  try {
    const { chromium } = loadPlaywright();
    const managed = chromium.executablePath();
    if (managed && existsSync(managed)) {
      return undefined;
    }
  } catch {
    // Fall through to cache discovery.
  }

  const cacheRoots = [
    process.env.PLAYWRIGHT_BROWSERS_PATH?.trim(),
    join(os.homedir(), ".cache", "ms-playwright"),
  ].filter(Boolean);

  for (const root of cacheRoots) {
    if (!existsSync(root)) continue;
    const entries = readdirSync(root);
    const headlessDirs = entries
      .filter((name) => /^chromium_headless_shell-\d+$/.test(name))
      .sort((a, b) => Number(b.slice(24)) - Number(a.slice(24)));
    for (const dir of headlessDirs) {
      for (const rel of [
        "chrome-headless-shell-linux64/chrome-headless-shell",
        "chrome-linux/headless_shell",
      ]) {
        const candidate = join(root, dir, rel);
        if (existsSync(candidate)) return candidate;
      }
    }
    const chromeDirs = entries
      .filter((name) => /^chromium-\d+$/.test(name))
      .sort((a, b) => Number(b.slice(9)) - Number(a.slice(9)));
    for (const dir of chromeDirs) {
      for (const rel of ["chrome-linux64/chrome", "chrome-linux/chrome"]) {
        const candidate = join(root, dir, rel);
        if (existsSync(candidate)) return candidate;
      }
    }
  }

  for (const sys of [
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
  ]) {
    if (existsSync(sys)) return sys;
  }
  return undefined;
}

/**
 * Check whether Playwright's WebKit engine is installed and launchable.
 * Returns { available, executablePath } without hardcoding machine paths.
 */
export function resolveWebKitAvailability() {
  const configured = process.env.TERMINALQ_WEBKIT_EXECUTABLE?.trim();
  if (configured && existsSync(configured)) {
    return { available: true, executablePath: configured };
  }
  try {
    const { webkit } = loadPlaywright();
    const managed = webkit.executablePath();
    if (managed && existsSync(managed)) {
      return { available: true, executablePath: undefined };
    }
  } catch {
    // Fall through to cache discovery.
  }

  const cacheRoots = [
    process.env.PLAYWRIGHT_BROWSERS_PATH?.trim(),
    join(os.homedir(), ".cache", "ms-playwright"),
  ].filter(Boolean);

  for (const root of cacheRoots) {
    if (!existsSync(root)) continue;
    const entries = readdirSync(root);
    const webkitDirs = entries
      .filter((name) => /^webkit-\d+$/.test(name))
      .sort((a, b) => Number(b.slice(7)) - Number(a.slice(7)));
    for (const dir of webkitDirs) {
      for (const rel of [
        "pw_run.sh",
        "minibrowser-wpe/MiniBrowser",
        "minibrowser-gtk/MiniBrowser",
      ]) {
        const candidate = join(root, dir, rel);
        if (existsSync(candidate)) {
          return { available: true, executablePath: candidate };
        }
      }
    }
  }

  return { available: false, executablePath: undefined };
}

export function generateStrongPassword() {
  return `tq-dev-${crypto.randomBytes(18).toString("base64url")}`;
}

/**
 * Enroll an isolated local --accounts workspace using a PTY, keeping passwords
 * out of argv, env, logs, and disk.
 */
export function enrollAccounts({
  homeDir,
  mode = "synthetic",
  username = "devowner",
  displayName = "Dev Owner",
  password,
  tqBin = resolveTqBin(),
}) {
  if (!password || password.length < 15) {
    throw new Error("Owner password must be at least 15 characters");
  }
  const py = String.raw`
import os, pty, sys
password = sys.stdin.buffer.read()
username = sys.argv[1].encode()
display_name = sys.argv[2].encode()
cmd = sys.argv[3:]
pid, terminal = pty.fork()
if pid == 0:
    os.execv(cmd[0], cmd)
for prompt, value in [
    (b"Owner username", username),
    (b"Display name", display_name),
    (b"Password (", password),
    (b"Confirm password", password),
]:
    output = b""
    while prompt not in output:
        chunk = os.read(terminal, 1024)
        if not chunk:
            break
        output += chunk
    os.write(terminal, value + b"\n")
_, status = os.waitpid(pid, 0)
sys.exit(os.waitstatus_to_exitcode(status))
`;
  const result = spawnSync(
    "python3",
    ["-c", py, username, displayName, tqBin, "setup", "--accounts", "--home", homeDir, "--mode", mode],
    { input: password, timeout: 25_000, encoding: "utf8" },
  );
  if (result.status !== 0) {
    throw new Error(
      `tq setup --accounts failed (exit ${result.status}): ${(result.stderr || "").trim()}`,
    );
  }
}

/**
 * Start a local `tq` process on IPv4 loopback.
 * In non-account mode, captures the one-time bootstrap handoff file via TERMINALQ_BROWSER.
 */
export async function startTq({
  homeDir,
  mode = "synthetic",
  accounts = false,
  port = 0,
  allowedOrigin = null,
  tqBin = resolveTqBin(),
  extraEnv = {},
}) {
  ensurePrivateDir(homeDir);
  const captureDir = ensurePrivateDir(join(homeDir, ".dev-capture"));
  const captureScript = join(captureDir, "capture-handoff.sh");
  const handoffFile = join(captureDir, `handoff-${process.pid}-${Date.now()}.html`);

  if (!accounts) {
    writeFileSync(
      captureScript,
      `#!/usr/bin/env bash\nset -euo pipefail\ntmp="\${TERMINALQ_CAPTURE_HANDOFF}.tmp.$$"\ncp "$1" "\${tmp}"\nmv "\${tmp}" "\${TERMINALQ_CAPTURE_HANDOFF}"\n`,
      { mode: 0o700 },
    );
    chmodSync(captureScript, 0o700);
  }

  const env = {
    ...process.env,
    ...extraEnv,
    ...(accounts
      ? {}
      : {
          TERMINALQ_BROWSER: captureScript,
          TERMINALQ_CAPTURE_HANDOFF: handoffFile,
        }),
  };

  let stdout = "";
  let stderr = "";
  const args = ["start", "--home", homeDir, "--mode", mode, "--port", String(port)];
  if (allowedOrigin) {
    args.push("--allowed-origin", assertTargetOrigin(allowedOrigin, "allowedOrigin"));
  }
  const child = spawn(tqBin, args, {
    env,
    stdio: ["ignore", "pipe", "pipe"],
  });

  let exited = false;
  let exitCode = null;
  let spawnError = null;
  const exitPromise = new Promise((resolveExit) => {
    child.once("exit", (code) => {
      exited = true;
      exitCode = code;
      resolveExit();
    });
    child.once("error", (err) => {
      spawnError = err;
      exited = true;
      resolveExit();
    });
  });
  child.stdout.on("data", (chunk) => {
    stdout += chunk.toString("utf8");
  });
  child.stderr.on("data", (chunk) => {
    stderr += chunk.toString("utf8");
  });

  const stop = async () => {
    if (exited) return;
    child.kill("SIGTERM");
    await Promise.race([
      exitPromise,
      new Promise((r) => setTimeout(r, 4_000)),
    ]);
    if (!exited) {
      child.kill("SIGKILL");
      await exitPromise;
    }
    try {
      if (existsSync(handoffFile)) unlinkSync(handoffFile);
    } catch {
      // Ignore cleanup errors.
    }
  };

  const deadline = Date.now() + 20_000;
  try {
    while (Date.now() < deadline) {
      if (spawnError) {
        throw new Error(`Failed to spawn tq (${tqBin}): ${spawnError.message}`);
      }
      if (exited) {
        throw new Error(`tq exited prematurely (code=${exitCode}). stderr:\n${stderr}`);
      }
      const match = stdout.match(/TerminalQ ready: (http:\/\/127\.0\.0\.1:\d+) mode=\w+ status=ready/);
      if (match) {
        const origin = assertLoopbackOrigin(match[1], "tq origin");
        if (accounts) {
          return { pid: child.pid, origin, handoffFile: null, bootstrapSecret: null, stop };
        }
        if (existsSync(handoffFile)) {
          const html = readFileSync(handoffFile, "utf8");
          const secretMatch = html.match(/bootstrapSecret="([0-9a-f]{64})"/);
          if (secretMatch) {
            return {
              pid: child.pid,
              origin,
              handoffFile,
              bootstrapSecret: secretMatch[1],
              stop,
            };
          }
        }
      }
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`Timed out waiting for tq readiness. stdout:\n${stdout}\nstderr:\n${stderr}`);
  } catch (error) {
    await stop();
    throw error;
  }
}

export function extractTqSessionCookie(response) {
  const getSetCookie = typeof response.headers.getSetCookie === "function"
    ? response.headers.getSetCookie()
    : [response.headers.get("set-cookie")].filter(Boolean);

  for (const header of getSetCookie) {
    const match = header.match(/(?:^|,\s*)tq_session=([^;]+)/);
    if (match) return match[1];
  }
  return null;
}

export async function mintBootstrapCookie({ origin, bootstrapSecret }) {
  const response = await fetch(`${origin}/api/v1/session/bootstrap`, {
    method: "POST",
    headers: {
      Origin: origin,
      "Content-Type": "application/json",
      Accept: "application/json",
    },
    body: JSON.stringify({ secret: bootstrapSecret }),
    redirect: "manual",
  });
  if (!response.ok) {
    throw new Error(`Bootstrap session exchange failed (HTTP ${response.status})`);
  }
  const cookie = extractTqSessionCookie(response);
  if (!cookie) {
    throw new Error("Bootstrap response did not set tq_session cookie");
  }
  return cookie;
}

export async function loginNativeSession({ origin, username, password, newPassword }) {
  const payload = newPassword
    ? { username, password, new_password: newPassword }
    : { username, password };
  const response = await fetch(`${origin}/api/v1/session/login`, {
    method: "POST",
    headers: {
      Origin: origin,
      "Content-Type": "application/json",
      Accept: "application/json",
    },
    body: JSON.stringify(payload),
    redirect: "manual",
  });
  if (!response.ok) {
    const err = new Error(`Native login failed for ${username} (HTTP ${response.status})`);
    err.status = response.status;
    throw err;
  }
  const body = await response.json();
  const cookie = extractTqSessionCookie(response);
  return { cookie, body };
}

export async function apiRequest({ origin, cookie, method = "GET", path, body }) {
  const url = `${origin}/api/v1/${path.replace(/^\/+/, "")}`;
  const headers = {
    Accept: "application/json",
    ...(cookie ? { Cookie: `tq_session=${cookie}` } : {}),
    ...(method !== "GET" && method !== "HEAD" ? { Origin: origin } : {}),
    ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
  };
  const response = await fetch(url, {
    method,
    headers,
    body: body !== undefined ? JSON.stringify(body) : undefined,
    redirect: "manual",
  });
  const text = await response.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = null;
  }
  return { status: response.status, ok: response.ok, json, text, response };
}

export function writeStorageState({ filePath, origin, cookieValue }) {
  const parsed = new URL(origin);
  const secure = parsed.protocol === "https:";
  const state = {
    cookies: [
      {
        name: "tq_session",
        value: cookieValue,
        domain: parsed.hostname,
        path: "/api/v1",
        expires: -1,
        httpOnly: true,
        secure,
        sameSite: "Strict",
      },
    ],
    origins: [],
  };
  return writePrivateFile(filePath, JSON.stringify(state, null, 2) + "\n");
}

export function readCookieFromStorageState(filePath, expectedOrigin = null) {
  assertPrivateFilePermissions(filePath);
  const parsed = JSON.parse(readFileSync(filePath, "utf8"));
  const entry = (parsed.cookies || []).find((c) => c.name === "tq_session");
  if (!entry?.value) {
    throw new Error(`No tq_session cookie found in ${filePath}`);
  }
  if (expectedOrigin) {
    const target = new URL(expectedOrigin);
    if (entry.domain && entry.domain.toLowerCase() !== target.hostname.toLowerCase()) {
      throw new Error(
        `Refusing to send session cookie from ${filePath} (domain=${entry.domain}) to mismatched target host ${target.hostname}.`,
      );
    }
    if (entry.secure && target.protocol !== "https:") {
      throw new Error(
        `Refusing to send Secure session cookie from ${filePath} over non-HTTPS origin ${expectedOrigin}.`,
      );
    }
  }
  return entry.value;
}

/**
 * Ensure a workspace member account exists and has a finalized (non-temporary) password.
 * Returns { principalId, cookie }.
 */
export async function ensureMemberAccount({
  origin,
  ownerCookie,
  username,
  displayName,
  password,
}) {
  const list = await apiRequest({ origin, cookie: ownerCookie, path: "accounts" });
  if (!list.ok) {
    throw new Error(`Failed listing workspace accounts (HTTP ${list.status})`);
  }
  const existing = (list.json?.accounts || []).find(
    (acct) => acct.username.toLowerCase() === username.toLowerCase(),
  );

  if (!existing) {
    const tempPassword = generateStrongPassword();
    const created = await apiRequest({
      origin,
      cookie: ownerCookie,
      method: "POST",
      path: "accounts",
      body: { username, display_name: displayName, password: tempPassword },
    });
    if (!created.ok) {
      throw new Error(`Failed creating member ${username} (HTTP ${created.status})`);
    }
    const login = await loginNativeSession({
      origin,
      username,
      password: tempPassword,
      newPassword: password,
    });
    if (!login.cookie) {
      throw new Error(`Password rotation login for ${username} did not return a session cookie`);
    }
    return { principalId: created.json.principal_id, cookie: login.cookie };
  }

  if (!existing.enabled) {
    const reenabled = await apiRequest({
      origin,
      cookie: ownerCookie,
      method: "PATCH",
      path: `accounts/${existing.principal_id}`,
      body: { expected_revision: existing.revision, enabled: true },
    });
    if (!reenabled.ok) {
      throw new Error(`Failed re-enabling member ${username} (HTTP ${reenabled.status})`);
    }
  }

  try {
    const login = await loginNativeSession({ origin, username, password });
    if (login.cookie) {
      return { principalId: existing.principal_id, cookie: login.cookie };
    }
  } catch (err) {
    // Only rotate password on explicit auth/rotation rejection — never on 5xx/network faults.
    if (err?.status !== 401 && err?.status !== 403) {
      throw err;
    }
  }

  const freshList = await apiRequest({ origin, cookie: ownerCookie, path: "accounts" });
  if (!freshList.ok) {
    throw new Error(`Failed refreshing accounts list for ${username} (HTTP ${freshList.status})`);
  }
  const fresh = (freshList.json?.accounts || []).find(
    (acct) => acct.principal_id === existing.principal_id,
  );
  if (!fresh) {
    throw new Error(`Member account ${username} (${existing.principal_id}) disappeared before password reset`);
  }
  const resetTemp = generateStrongPassword();
  const patched = await apiRequest({
    origin,
    cookie: ownerCookie,
    method: "PATCH",
    path: `accounts/${existing.principal_id}`,
    body: { expected_revision: fresh.revision, password: resetTemp },
  });
  if (!patched.ok) {
    throw new Error(`Failed resetting member ${username} password (HTTP ${patched.status})`);
  }
  const rotated = await loginNativeSession({
    origin,
    username,
    password: resetTemp,
    newPassword: password,
  });
  if (!rotated.cookie) {
    throw new Error(`Rotated login for ${username} did not issue a session cookie`);
  }
  return { principalId: existing.principal_id, cookie: rotated.cookie };
}

/**
 * Invite a human or bot into a room using the current roster revision, and optionally auto-accept.
 */
export async function inviteAndAccept({
  origin,
  ownerCookie,
  roomId,
  inviteePrincipalId,
  inviteeKind,
  roomRole = "member",
  historyMode = "future_only",
  inviteeCookie = null,
}) {
  const detail = await apiRequest({ origin, cookie: ownerCookie, path: `rooms/${roomId}` });
  if (!detail.ok) {
    throw new Error(`Failed reading room ${roomId} (HTTP ${detail.status})`);
  }
  const members = detail.json?.members || [];
  if (members.some((m) => m.principal_id === inviteePrincipalId && m.status === "active")) {
    return { alreadyMember: true };
  }

  const payload = {
    invitee_principal_id: inviteePrincipalId,
    invitee_kind: inviteeKind,
    room_role: roomRole,
    history_mode: historyMode,
    history_visible_from_seq: historyMode === "explicit_range" ? 0 : null,
    expected_roster_revision: detail.json.policy.roster_revision,
    idempotency_key: `dev-inv-${crypto.randomUUID()}`,
    ...(inviteeKind === "bot" ? { confirm_bot_disclosure: true } : {}),
  };
  const inv = await apiRequest({
    origin,
    cookie: ownerCookie,
    method: "POST",
    path: `rooms/${roomId}/invitations`,
    body: payload,
  });
  if (!inv.ok) {
    throw new Error(`Failed inviting ${inviteePrincipalId} to ${roomId} (HTTP ${inv.status}): ${inv.text}`);
  }

  const acceptCookie = inviteeKind === "bot" ? ownerCookie : inviteeCookie;
  if (acceptCookie) {
    const acceptPayload = {
      confirm_role_and_boundary: true,
      idempotency_key: `dev-acc-${crypto.randomUUID()}`,
      ...(inv.json?.invitation_code ? { invitation_code: inv.json.invitation_code } : {}),
    };
    const accepted = await apiRequest({
      origin,
      cookie: acceptCookie,
      method: "POST",
      path: `invitations/${inv.json.invitation_id}/accept`,
      body: acceptPayload,
    });
    if (!accepted.ok) {
      throw new Error(
        `Failed accepting invitation ${inv.json.invitation_id} (HTTP ${accepted.status}): ${accepted.text}`,
      );
    }
  }
  return { alreadyMember: false, invitation: inv.json };
}

/**
 * Post a room message using the current roster & policy revisions.
 */
export async function postRoomMessage({
  origin,
  cookie,
  roomId,
  body,
  parentContributionId = null,
  selectedBotPrincipalIds = [],
  mentionHandles = [],
}) {
  const detail = await apiRequest({ origin, cookie, path: `rooms/${roomId}` });
  if (!detail.ok) {
    throw new Error(`Failed reading room ${roomId} before posting (HTTP ${detail.status})`);
  }
  const addressing =
    selectedBotPrincipalIds.length > 0
      ? {
          mode: "explicit_selection",
          selected_principal_ids: selectedBotPrincipalIds,
          ...(mentionHandles.length > 0 ? { mention_handles: mentionHandles } : {}),
        }
      : { mode: "default_policy" };

  const payload = {
    body,
    addressing,
    ...(parentContributionId ? { parent_contribution_id: parentContributionId } : {}),
    expected_roster_revision: detail.json.policy.roster_revision,
    expected_policy_revision: detail.json.policy.policy_revision,
    idempotency_key: `dev-msg-${crypto.randomUUID()}`,
  };
  return apiRequest({
    origin,
    cookie,
    method: "POST",
    path: `rooms/${roomId}/messages`,
    body: payload,
  });
}

export function loadActiveWorkbenchState(stateDir = defaultStateDir()) {
  const statePath = join(stateDir, "state.json");
  if (!existsSync(statePath)) {
    return null;
  }
  assertPrivateFilePermissions(statePath);
  return JSON.parse(readFileSync(statePath, "utf8"));
}
