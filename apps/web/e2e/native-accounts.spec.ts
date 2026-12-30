import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, renameSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

test.use({ screenshot: "off", trace: "off", video: "off" });
const password = () => crypto.randomUUID();
const binary = process.env.TERMINALQ_TQ_BIN!;
const capture = process.env.TERMINALQ_ACCOUNT_CAPTURES;
const syntheticHome = (home: string) => ["--home", home, "--mode", "synthetic"];

// Exercise the actual hidden prompts. No password in argv, environment, saved state or logs.
function enroll(home: string, passphrase: string) {
  const setup = ["setup", "--accounts", ...syntheticHome(home)];
  const unattended = spawnSync(binary, setup, { encoding: "utf8", timeout: 12_000 });
  expect(unattended.status).toBe(1);
  expect(unattended.stderr).toContain("Run owner setup in a local terminal.");
  const result = spawnSync("python3", ["-c", String.raw`
import os, pty, sys
password = sys.stdin.buffer.read()
pid, terminal = pty.fork()
if pid == 0:
    os.execv(sys.argv[1], sys.argv[1:])
for prompt, value in [(b"Owner username", b"alex"), (b"Display name", b"Alex Rivera"),
                      (b"Password (", password), (b"Confirm password", password)]:
    output = b""
    while prompt not in output:
        output += os.read(terminal, 1024)
    os.write(terminal, value + b"\n")
sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))
`, binary, ...setup], { input: passphrase, timeout: 20_000 });
  expect(result.status, "local owner enrollment").toBe(0);
  expect(statSync(join(home, "synthetic.accounts-required")).mode & 0o077).toBe(0);
  expect(existsSync(join(home, "live.accounts-required"))).toBe(false);
  const duplicate = spawnSync(binary, setup, { encoding: "utf8", timeout: 12_000 });
  expect(duplicate.status).toBe(1);
  expect(duplicate.stderr).toContain("An owner already exists.");
  for (const file of ["accounts.sqlite3", "accounts.enabled"]) {
    expect(existsSync(join(home, "live", file))).toBe(false);
    expect(statSync(join(home, "synthetic", file)).mode & 0o077).toBe(0);
  }
}

async function start(home: string, allowedOrigin?: string) {
  const args = ["start", ...syntheticHome(home), "--port", "0"];
  if (allowedOrigin) args.push("--allowed-origin", allowedOrigin);
  const child = spawn(binary, args, { stdio: ["ignore", "pipe", "ignore"] });
  const ready = await new Promise<string>((resolve) => {
    let output = "";
    const timeout = setTimeout(() => resolve(""), 12_000);
    child.stdout.on("data", (chunk) => {
      output += chunk.toString();
      if (output.includes("\n")) { clearTimeout(timeout); resolve(output); }
    });
    child.once("exit", () => { clearTimeout(timeout); resolve(""); });
  });
  const origin = ready.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  if (!origin || !ready.includes("mode=synthetic") || ready.includes("handoff")) {
    child.kill();
    throw new Error("Expected a synthetic account workspace without a handoff");
  }
  return { origin, async stop() {
    if (child.exitCode === null && child.signalCode === null) {
      const stopped = new Promise((resolve) => child.once("exit", resolve));
      child.kill();
      await stopped;
    }
  }};
}

const button = (page: Page, name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
const composer = (page: Page) => page.locator(".tq-rooms-composer-dock textarea");
const thread = (page: Page) => page.getByTestId("rooms-wire-scroll");
const panel = (page: Page) => page.getByRole("dialog");
const account = (page: Page) => button(page, /Account for /);

async function field(page: Page, value: string, name = "password") {
  const input = page.locator(`input[type="password"][name="${name}"]`);
  await expect(input).toBeVisible();
  try { await input.fill(value); } catch { throw new Error("Could not fill a password field."); }
}

async function signIn(page: Page, username: string, value: string, replacement?: string) {
  await page.getByLabel("Username", { exact: true }).fill(username);
  await field(page, value);
  await button(page, "Sign in").press("Enter");
  if (replacement) {
    await expect(page.getByRole("heading", { name: "Choose your password" })).toBeVisible();
    expect((await page.request.get(new URL("/api/v1/session", page.url()).href)).status()).toBe(401);
    await field(page, replacement, "new_password");
    await button(page, "Save and sign in").click();
  }
  await expect(account(page)).toBeVisible();
  expect((await page.context().cookies(page.url() + "api/v1/session")).some((cookie) =>
    cookie.name === "tq_session" && cookie.path === "/api/v1" && cookie.httpOnly && cookie.sameSite === "Strict")).toBe(true);
}

async function inspect(page: Page, label: string, width = 1280) {
  const previous = page.viewportSize()!;
  await page.setViewportSize({ width, height: width < 500 ? 780 : 820 });
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  const violations = (await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"])
    .analyze()).violations.map((v) => [v.id, v.nodes.map((node) => node.target)]);
  if (capture) {
    const safe = await page.locator('input[autocomplete$="-password"], input[autocomplete="one-time-code"]').evaluateAll(
      (fields) => fields.every((field) => field instanceof HTMLInputElement && field.value === ""),
    );
    expect(safe, "Never capture a populated password field").toBe(true);
    await page.screenshot({ path: join(capture, `${label}-${width}.png`), animations: "disabled" });
  }
  expect(violations, label).toEqual([]);
  expect(await page.evaluate(() => [document.documentElement, ...document.querySelectorAll("dialog[open], .account-body, .account-entry, .tq-rooms-shell")]
    .every((node) => node.scrollWidth <= node.clientWidth + 1)), label + " reflows").toBe(true);
  await page.setViewportSize(previous);
}

async function createAccountAndSignIn(owner: Page, page: Page, username: string) {
  const initial = password();
  const origin = new URL(owner.url()).origin;
  const created = await owner.request.post(origin + "/api/v1/accounts", {
    headers: { Origin: origin }, data: { username, display_name: username, password: initial },
  });
  expect(created.status()).toBe(201);
  await signIn(page, username, initial, password());
}

async function prepareInvite(owner: Page, username: string, role: "member" | "viewer") {
  await panel(owner).getByRole("button", { name: "Invite", exact: true }).click();
  await panel(owner).getByLabel("Person", { exact: true }).selectOption({ label: username + " (@" + username + ")" });
  await panel(owner).getByLabel("Room role").selectOption(role);
}

async function acceptInvitation(page: Page) {
  await button(page, "Review invitation").click();
  await panel(page).getByRole("checkbox").check();
  await button(page, "Accept and join room").click();
  await expect(thread(page)).toBeVisible();
}

async function createRoom(owner: Page, title: string) {
  await owner.getByTestId("rail-new-room-button").or(owner.getByTestId("open-create-room-button")).first().click();
  await panel(owner).getByLabel(/Room title/i).fill(title);
  await panel(owner).getByRole("button", { name: /Create room/i }).click();
  await expect(owner.getByRole("heading", { name: title, exact: true })).toBeVisible();
}

async function send(page: Page, body: string) {
  await composer(page).fill(body);
  await page.locator('.tq-rooms-composer-dock button[type="submit"]').click();
  await expect(thread(page)).toContainText(body);
  await expect(composer(page)).toHaveValue("");
}

test("local sign-in respects a configured HTTPS passkey site", async ({ browser }) => {
  const home = mkdtempSync(join(process.env.TMPDIR || "/tmp", "tq-https-site-"));
  const ownerKey = password();
  let server: Awaited<ReturnType<typeof start>> | undefined;
  try {
    enroll(home, ownerKey);
    server = await start(home, "https://workspace.example.test");
    for (const origin of [server.origin, server.origin.replace("127.0.0.1", "localhost")]) {
      const page = await browser.newPage();
      try {
        await page.goto(origin);
        const guidance = "Open the workspace at its HTTPS address to use passkeys.";
        await expect(page.getByText(guidance)).toBeVisible();
        await expect(page.getByRole("link", { name: /localhost/ })).toHaveCount(0);
        await expect(button(page, "Sign in with a passkey")).toHaveCount(0);
        const challenge = await page.request.post(origin + "/api/v1/session/passkey/start", {
          headers: { Origin: origin }, data: {},
        });
        expect(challenge.status()).toBe(400);
        expect(await challenge.text()).toContain(guidance);
        await signIn(page, "alex", ownerKey);
        await account(page).click();
        await button(page, "My account").click();
        await expect(panel(page).getByText(guidance)).toBeVisible();
        await expect(button(page, "Add passkey")).toHaveCount(0);
      } finally {
        await page.close();
      }
    }
  } finally {
    await server?.stop();
    rmSync(home, { recursive: true, force: true });
  }
});

test("native accounts keep the owner, member and read-only participant separate", async ({ browser }) => {
  test.setTimeout(120_000);
  const home = mkdtempSync(join(process.env.TMPDIR || "/tmp", "tq-accounts-"));
  const ownerKey = password();
  const users = [
    { username: "sam", name: "Sam Chen", role: "member", initial: password(), current: password() },
    { username: "jules", name: "Jules Park", role: "viewer", initial: password(), current: password() },
  ];
  const pages = await Promise.all([0, 1, 2].map(async () => (await browser.newContext()).newPage()));
  const [owner, member, viewer] = pages;
  let server: Awaited<ReturnType<typeof start>> | undefined;
  try {
    enroll(home, ownerKey);
    server = await start(home);
    const { origin } = server;
    let pageErrors = 0;
    let externalRequests = 0;
    for (const page of pages) {
      page.on("pageerror", () => pageErrors++);
      page.on("request", (request) => {
        const url = new URL(request.url());
        if (url.protocol.startsWith("http") && url.hostname !== "127.0.0.1") externalRequests++;
      });
    }
    await Promise.all(pages.map((page) => page.goto(origin)));
    await expect(owner.getByRole("link", { name: "Open localhost to use passkeys" }))
      .toHaveAttribute("href", origin.replace("127.0.0.1", "localhost") + "/");
    const login = origin + "/api/v1/session/login";
    const malformed = await owner.request.post(login, {
      headers: { Origin: origin, "Content-Type": "application/json" },
      data: '{"username":"alex","username":"alex"}',
    });
    expect(malformed.status()).toBe(400);
    expect(malformed.headers()["cache-control"]).toBe("no-store");
    expect(malformed.headers()["content-type"]).toContain("application/problem+json");
    expect((await owner.request.post(login, { headers: { Origin: "https://example.invalid" }, data: {} })).status()).toBe(403);
    expect((await owner.request.get(origin + "/api/v1/accounts")).status()).toBe(401);
    await expect(button(owner, "Sign in")).toBeVisible();
    await owner.keyboard.press("Tab");
    await expect(owner.getByLabel("Username")).toBeFocused();
    await inspect(owner, "01-sign-in");
    await inspect(owner, "01-sign-in", 320);
    await owner.getByLabel("Username", { exact: true }).fill("alex");
    await field(owner, password());
    await button(owner, "Sign in").press("Enter");
    await expect(owner.getByRole("alert")).toContainText("Check your username and password.");
    expect((await owner.request.get(origin + "/api/v1/session")).status()).toBe(401);
    const outOfSequence = await owner.request.post(login, {
      headers: { Origin: origin }, data: { username: "alex", password: ownerKey, new_password: password() },
    });
    expect(outOfSequence.status()).toBe(400);
    expect((await outOfSequence.json()).errors[0].message).toContain("Sign in first");
    await signIn(owner, "Alex", ownerKey);
    await expect(owner.getByTestId("rail-new-room-button")).toBeVisible();
    await expect(owner.getByRole("region", { name: "Idle desk" })).toBeVisible();
    for (const name of ["Mandate", "Portfolio", "Sources"]) {
      const region = owner.getByRole("region", { name, exact: true });
      await expect(region.getByRole("heading", { name, level: 2 })).toBeVisible();
    }
    await inspect(owner, "02-owner");
    await inspect(owner, "02-owner", 320);
    const accountsUrl = origin + "/api/v1/accounts";
    const ownerRecord = (await (await owner.request.get(accountsUrl)).json()).accounts[0];
    expect((await owner.request.patch(accountsUrl + "/" + ownerRecord.principal_id, {
      headers: { Origin: origin }, data: { enabled: false, expected_revision: ownerRecord.revision },
    })).status()).toBe(400);
    await account(owner).press("Enter");
    await expect(panel(owner)).toBeVisible();
    for (const user of users) {
      await button(owner, "Add member").click();
      await panel(owner).getByLabel("Display name").fill(user.name);
      await panel(owner).getByLabel("Username").fill(user.username);
      await field(owner, user.initial);
      await button(owner, "Create account").click();
      await expect(panel(owner)).toContainText(user.name);
    }
    const { accounts } = await (await owner.request.get(accountsUrl)).json();
    expect(accounts).toHaveLength(3);
    for (const person of accounts) {
      expect(Object.keys(person).sort()).toEqual(["display_name", "enabled", "must_change", "principal_id", "revision", "role", "username"]);
    }
    expect((await owner.request.patch(accountsUrl + "/" + accounts[1].principal_id, {
      headers: { Origin: origin }, data: { enabled: false, expected_revision: accounts[1].revision + 1 },
    })).status()).toBe(409);
    const nightWire = await owner.request.post(origin + "/api/v1/rooms/room_night_wire/invitations", {
      headers: { Origin: origin }, data: { invitee_principal_id: accounts[1].principal_id, invitee_kind: "human",
        room_role: "member", history_mode: "future_only", idempotency_key: crypto.randomUUID() },
    });
    expect(nightWire.status()).toBe(400);
    await inspect(owner, "03-people");
    await inspect(owner, "03-people", 320);
    await owner.keyboard.press("Escape");
    await expect(account(owner)).toBeFocused();
    await createRoom(owner, "Earnings research");
    await expect(composer(owner)).toBeVisible();
    // An independent creation must be visible without a page reload or changing the active draft.
    const firstPost = "Earlier research, before invitations.";
    await composer(owner).fill(firstPost);
    const created = await owner.request.post(origin + "/api/v1/rooms", {
      headers: { Origin: origin },
      data: { title: "Other window", profile: "general", room_kind: "persistent", idempotency_key: crypto.randomUUID() },
    });
    expect(created.status()).toBe(201);
    await expect(button(owner, /Other window/)).toBeVisible();
    await expect(owner.getByRole("heading", { name: "Earnings research" })).toBeVisible();
    await expect(composer(owner)).toBeFocused();
    await expect(composer(owner)).toHaveValue(firstPost);
    await send(owner, firstPost);
    for (const [index, page] of [member, viewer].entries()) {
      const user = users[index];
      await signIn(page, user.username, user.initial, user.current);
      await expect(page.getByText(/No rooms shared yet/)).toBeVisible();
      for (const path of ["accounts", "preferences", "diagnostics", "room-list/events", "rooms/room_night_wire/snapshot"]) {
        expect((await page.request.get(origin + "/api/v1/" + path)).status()).toBe(403);
      }
      expect((await (await page.request.get(origin + "/api/v1/rooms")).json()).rooms).toHaveLength(0);
      expect((await page.request.get(origin + "/api/v1/rooms/room_night_wire")).ok()).toBe(false);
    }
    const inbox = origin + "/api/v1/invitations";
    await button(owner, "Invite participant").click();
    async function invite(user: typeof users[number]) {
      await button(owner, "Invite").click();
      await panel(owner).getByLabel("Person", { exact: true }).selectOption({ label: `${user.name} (@${user.username})` });
      await panel(owner).getByLabel("Room role").selectOption(user.role);
      if (user.role === "member") {
        await inspect(owner, "04-invite");
        await inspect(owner, "04-invite", 320);
      }
      await button(owner, "Send invitation").click();
      await expect(panel(owner)).toContainText("Invitation sent.");
      await expect(panel(owner).locator(".account-row").filter({ hasText: user.name })).toContainText("Invited");
    }
    for (const user of users) await invite(user);
    const [withdrawn] = (await (await viewer.request.get(inbox)).json()).invitations;
    expect(withdrawn.room_role).toBe("viewer");
    // A second owner session can invite the same person with a different role.
    // Revoke the second visible row and verify the other invitation survives.
    const duplicate = await owner.request.post(origin + "/api/v1/rooms/" + withdrawn.room_id + "/invitations", {
      headers: { Origin: origin }, data: {
        invitee_principal_id: accounts.find((item: { username: string }) => item.username === users[1].username).principal_id,
        invitee_kind: "human", room_role: "member", history_mode: "future_only", idempotency_key: crypto.randomUUID(),
      },
    });
    expect(duplicate.status()).toBe(201);
    const invites = panel(owner).locator(".account-row").filter({ hasText: users[1].name });
    await expect(invites).toHaveCount(2);
    const remainingRole = (await invites.first().innerText()).includes("Read only") ? "viewer" : "member";
    await invites.last().getByRole("button", { name: "Revoke" }).click();
    await button(owner, "Revoke").click();
    await expect(invites).toHaveCount(1);
    const remaining = (await (await viewer.request.get(inbox)).json()).invitations;
    expect(remaining.map((invite: { room_role: string }) => invite.room_role)).toEqual([remainingRole]);
    await panel(owner).locator(".account-row").filter({ hasText: users[1].name })
      .getByRole("button", { name: "Revoke" }).click();
    await button(owner, "Revoke").click();
    await expect(panel(owner)).toContainText("Invitation revoked.");
    expect((await (await viewer.request.get(inbox)).json()).invitations).toHaveLength(0);
    await expect(button(viewer, "Review invitation")).toHaveCount(0);
    await invite(users[1]);
    const [replacement] = (await (await viewer.request.get(inbox)).json()).invitations;
    expect(replacement.invitation_id).not.toBe(withdrawn.invitation_id);
    const pending = (await (await member.request.get(inbox)).json()).invitations;
    expect(pending).toHaveLength(1);
    expect([403, 404]).toContain((await viewer.request.get(inbox + "/" + pending[0].invitation_id)).status());
    await panel(owner).locator(".account-row").filter({ hasText: users[0].name })
      .getByRole("button", { name: "Revoke" }).focus();
    for (const page of [member, viewer]) {
      await button(page, "Review invitation").click();
      await expect(button(page, "Accept and join room")).toBeDisabled();
      await panel(page).getByRole("checkbox").check();
      if (page === member) {
        await inspect(page, "05-consent");
        await inspect(page, "05-consent", 320);
      }
      await button(page, "Accept and join room").click();
      await expect(thread(page)).toBeVisible();
      await expect(thread(page)).not.toContainText("Earlier research");
    }
    // The owner's open access list must follow acceptances from both other sessions.
    await expect(panel(owner).getByLabel("Access for Sam Chen")).toHaveValue("member");
    await expect(panel(owner).getByLabel("Access for Jules Park")).toHaveValue("viewer");
    await expect(panel(owner)).not.toContainText("Invited");
    await expect(panel(owner).getByLabel("Access for Sam Chen")).toBeFocused();
    await button(owner, "Close dialog").click();
    await expect(thread(member)).toContainText("3 participants");
    await send(member, "What changed in the latest guidance?");
    await expect(thread(viewer)).toContainText("What changed");
    await expect(thread(owner)).toContainText("What changed");
    await expect(composer(viewer)).toHaveCount(0);
    await expect(thread(viewer).getByRole("button", { name: /^Reply to / })).toHaveCount(0);
    await inspect(member, "06-member");
    await inspect(member, "06-member", 320);
    await inspect(viewer, "07-read-only");
    await inspect(viewer, "07-read-only", 320);
    const roomId = (await (await member.request.get(origin + "/api/v1/rooms")).json()).rooms[0].room_id;
    const roomUrl = origin + "/api/v1/rooms/" + roomId;
    const policy = (await (await viewer.request.get(roomUrl)).json()).policy;
    const post = {
      body: "A reader cannot send this.", addressing: { mode: "default_policy" },
      expected_roster_revision: policy.roster_revision, expected_policy_revision: policy.policy_revision,
      idempotency_key: crypto.randomUUID(),
    };
    const rejected = await viewer.request.post(roomUrl + "/messages", { headers: { Origin: origin }, data: post });
    expect(rejected.status()).toBe(403);
    await expect(thread(owner)).not.toContainText(post.body);

    await button(owner, "Invite participant").click();
    await expect(panel(owner).getByLabel("Access for Sam Chen")).toHaveValue("member");
    await inspect(owner, "08-access");
    await inspect(owner, "08-access", 390);
    await inspect(owner, "08-access", 320);
    const roomSelector = panel(owner).getByRole("combobox", { name: "Room", exact: true });
    await roomSelector.focus();
    await roomSelector.selectOption({ label: "Other window" });
    await expect(panel(owner)).toContainText("No one else has access yet.");
    await expect(roomSelector).toBeFocused();
    await roomSelector.selectOption({ label: "Earnings research" });
    const jules = panel(owner).getByLabel("Access for Jules Park");
    await expect(jules).toHaveValue("viewer");
    await expect(roomSelector).toBeFocused();
    await jules.focus();
    await jules.selectOption("member");
    await expect(composer(viewer)).toBeVisible();
    await expect(roomSelector).toBeFocused();
    await composer(viewer).fill("Jules’s private draft");
    await expect(composer(member)).toHaveValue("");
    await jules.selectOption("viewer");
    await expect(composer(viewer)).toHaveCount(0);
    await expect(viewer.getByText(/Read only · You/)).toBeVisible();
    await jules.selectOption("member");
    await expect(composer(viewer)).toHaveValue("");
    await jules.selectOption("viewer");
    await expect(composer(viewer)).toHaveCount(0);
    await panel(owner).locator(".account-row").filter({ hasText: "Jules Park" }).getByRole("button", { name: "Remove" }).click();
    await button(owner, "Remove").click();
    await expect(viewer.getByText(/No rooms shared yet/)).toBeVisible();
    await expect(thread(viewer)).toHaveCount(0);
    for (const suffix of ["", "/members", "/messages"]) {
      expect([403, 404]).toContain((await viewer.request.get(roomUrl + suffix)).status());
    }
    await expect(thread(member)).toContainText("What changed");
    await button(owner, "Close dialog").click();

    // The same person has different access in each room. Switching preserves exact draft whitespace.
    const draft = "  draft for earnings\nsecond line  ";
    await composer(member).fill(draft);
    await owner.getByTestId("open-create-room-button").click();
    await panel(owner).getByLabel(/Room title/i).fill("Market notes");
    await panel(owner).getByRole("button", { name: /Create room/i }).click();
    await expect(owner.getByRole("heading", { name: "Market notes" })).toBeVisible();
    await button(owner, "Invite participant").click();
    await button(owner, "Invite").click();
    await panel(owner).getByLabel("Person", { exact: true }).selectOption({ label: "Sam Chen (@sam)" });
    await expect(panel(owner).getByLabel("Room role")).toHaveValue("viewer");
    await button(owner, "Send invitation").click();
    await expect(panel(owner)).toContainText("Invitation sent.");
    await expect(button(member, /pending invitation/)).toBeVisible();
    await account(member).click();
    await button(member, "Review invitation").click();
    await panel(member).getByRole("checkbox").check();
    await button(member, "Accept and join room").click();
    await expect(member.getByRole("heading", { name: "Market notes" })).toBeVisible();
    await expect(composer(member)).toHaveCount(0);
    await expect(thread(member)).not.toContainText("What changed");
    await member.locator(`button[data-room-id="${roomId}"]`).click();
    await expect(composer(member)).toHaveValue(draft);
    const history = await owner.request.get(roomUrl + "/messages");
    expect(history.ok()).toBe(true);
    const posted = await history.text();
    expect(posted).toContain("What changed in the latest guidance?");
    expect(posted).not.toContain("draft for earnings");
    expect(posted).not.toContain("Jules’s private draft");
    await button(owner, "People").click();
    const sam = panel(owner).locator(".account-row").filter({ hasText: "Sam Chen" });
    await composer(member).fill("Sam’s private draft");
    await sam.getByRole("button", { name: "Disable" }).click();
    await button(owner, "Disable").click();
    await expect(button(member, "Sign in")).toBeVisible();
    expect((await member.request.get(origin + "/api/v1/session")).status()).toBe(401);
    await member.getByLabel("Username", { exact: true }).fill(users[0].username);
    await field(member, users[0].current);
    await button(member, "Sign in").press("Enter");
    await expect(member.getByRole("alert")).toContainText("Check your username and password.");
    await sam.getByRole("button", { name: "Enable" }).click();
    await button(owner, "Enable").click();
    await expect(sam.getByRole("button", { name: "Disable" })).toBeVisible();
    await signIn(member, users[0].username, users[0].current);
    await member.locator(`button[data-room-id="${roomId}"]`).click();
    await expect(composer(member)).toHaveValue("");
    await sam.getByRole("button", { name: "Reset password" }).click();
    const reset = password();
    await field(owner, reset);
    await button(owner, "Reset password").click();
    await expect(button(member, "Sign in")).toBeVisible();
    const chosen = password();
    await signIn(member, users[0].username, reset, chosen);
    await account(member).click();
    await button(member, "Change password").click();
    await field(member, chosen);
    const changed = password();
    await field(member, changed, "new_password");
    await button(member, "Change password").click();
    await expect(button(member, "Sign in")).toBeVisible();
    await signIn(member, users[0].username, changed);
    await member.locator(`button[data-room-id="${roomId}"]`).click();
    await expect(composer(member)).toHaveValue("");
    const sessionUrl = origin + "/api/v1/session";
    const staleTab = (await (await member.request.get(sessionUrl)).json()).session_id;
    const secondTab = await member.context().newPage();
    await secondTab.goto(origin);
    await expect(account(secondTab)).toBeVisible();
    await composer(member).fill("Draft left before sign-out");
    await account(member).click();
    await button(member, "Sign out").click();
    await expect(button(member, "Sign in")).toBeVisible();
    await expect(button(secondTab, "Sign in")).toBeVisible();
    expect((await member.request.get(sessionUrl)).status()).toBe(401);
    await signIn(member, users[1].username, users[1].current);
    await expect(member.getByText(/No rooms shared yet/)).toBeVisible();
    await expect(secondTab.getByText(/No rooms shared yet/)).toBeVisible();
    expect((await secondTab.request.get(sessionUrl, { headers: { "X-TQ-Session-Id": staleTab } })).status()).toBe(401);
    await secondTab.close();
    await expect(member.locator("body")).not.toContainText("Draft left before sign-out");

    await server.stop();
    server = await start(home);
    await owner.goto(server.origin);
    await expect(button(owner, "Sign in")).toBeVisible();
    await signIn(owner, "alex", ownerKey);
    await account(owner).click();
    await expect(panel(owner)).toContainText("Sam Chen");
    await member.goto(server.origin);
    await signIn(member, users[0].username, changed);
    await member.locator(`button[data-room-id="${roomId}"]`).click();
    await expect(thread(member)).toContainText("What changed");
    await expect(thread(member)).not.toContainText("Earlier research");
    await expect(composer(member)).toHaveValue("");
    await button(owner, "My account").click();
    await button(owner, "Change password").click();
    await field(owner, ownerKey);
    const nextOwnerKey = password();
    await field(owner, nextOwnerKey, "new_password");
    await button(owner, "Change password").click();
    await expect(button(owner, "Sign in")).toBeVisible();
    await signIn(owner, "alex", nextOwnerKey);
    await expect(thread(member)).toContainText("What changed");
    expect(pageErrors).toBe(0);
    expect(externalRequests).toBe(0);
    await server.stop();
    server = undefined;
    renameSync(join(home, "synthetic", "accounts.sqlite3"), join(home, "missing.sqlite3"));
    const incomplete = spawnSync(binary, ["start", ...syntheticHome(home), "--port", "0"], {
      encoding: "utf8", timeout: 8_000,
    });
    expect(incomplete.status).toBe(1);
    expect(incomplete.stderr).toContain("Account files are incomplete");
  } finally {
    await Promise.all(pages.map((page) => page.context().close()));
    await server?.stop();
    rmSync(home, { recursive: true, force: true });
  }
});

test("enrolled synthetic homes require restored accounts after local data loss", async () => {
  const home = mkdtempSync(join(process.env.TMPDIR || "/tmp", "tq-account-restore-"));
  const root = join(home, "synthetic");
  const requirement = join(home, "synthetic.accounts-required");
  const blocked = (args: string[], mode = "synthetic") => {
    const attempt = spawnSync(binary, [...args, "--home", home, "--mode", mode], {
      encoding: "utf8", timeout: 8_000, env: { ...process.env, TERMINALQ_BROWSER: "false" },
    });
    expect(attempt.status).toBe(1);
    expect(attempt.stderr).toContain("Account files are incomplete");
    expect(attempt.stdout).not.toContain("TerminalQ ready");
  };

  try {
    enroll(home, password());

    // A healthy directory enrolled by an older build is adopted at startup.
    rmSync(requirement);
    const running = await start(home);
    await running.stop();
    expect(existsSync(requirement)).toBe(true);

    for (const file of ["accounts.enabled", "accounts.sqlite3"]) {
      renameSync(join(root, file), join(home, file));
    }
    blocked(["start", "--port", "0", "--allowed-origin", "https://desk.example.test"]);
    blocked(["setup", "--accounts"]);
    for (const file of ["accounts.enabled", "accounts.sqlite3"]) {
      renameSync(join(home, file), join(root, file));
    }
    renameSync(root, join(home, "saved-mode"));
    blocked(["start", "--port", "0"]);
    // Setup prepares both modes. Neither may overwrite the missing directory.
    blocked(["setup"], "live");
    expect(existsSync(root)).toBe(false);

    renameSync(join(home, "saved-mode"), root);
    const restored = await start(home);
    await restored.stop();
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

test("open invitations use the current roster after someone joins, for people and bots", async ({ browser }) => {
  test.setTimeout(90_000);
  const home = mkdtempSync(join(process.env.TMPDIR || "/tmp", "tq-invites-"));
  const ownerKey = password();
  const pages = await Promise.all([0, 1, 2].map(async () => (await browser.newContext()).newPage()));
  const [owner, member, reader] = pages;
  let server: Awaited<ReturnType<typeof start>> | undefined;
  try {
    enroll(home, ownerKey);
    server = await start(home);
    const { origin } = server;
    await Promise.all(pages.map((page) => page.goto(origin)));
    await signIn(owner, "alex", ownerKey);

    // Put one bot in the library before opening the shared room.
    await createRoom(owner, "Private research");
    await owner.getByTestId("open-add-bot-button").first().click();
    await owner.getByTestId("open-character-creator-tab").click();
    await owner.getByTestId("archetype-risk_sentinel").click();
    await owner.getByTestId("sheet-bot-name").fill("Sentinel");
    await owner.getByTestId("sheet-save-button").click();
    await expect(owner.getByTestId("bot-character-sheet-modal")).toBeHidden();
    await createRoom(owner, "Reading group");
    const { rooms } = await (await owner.request.get(origin + "/api/v1/rooms")).json();
    const roomId = rooms.find((room: { title: string }) => room.title === "Reading group").room_id;
    const roomUrl = origin + "/api/v1/rooms/" + roomId;
    async function inviteWithCurrentRoster(action: string, kind: "human" | "bot", role: "member" | "viewer") {
      const roster = await (await owner.request.get(roomUrl + "/members")).json();
      const response = owner.waitForResponse((r) => r.url() === roomUrl + "/invitations" && r.request().method() === "POST");
      await panel(owner).getByRole("button", { name: action, exact: true }).click();
      const result = await response;
      expect(result.request().postDataJSON()).toMatchObject({
        invitee_kind: kind, room_role: role, history_mode: "future_only",
        expected_roster_revision: roster.roster_revision,
      });
      expect(result.status()).toBe(201);
    }
    const draft = "Keep this unsent while the room changes.";
    await composer(owner).fill(draft);
    await button(owner, "Invite participant").click();
    await expect(panel(owner)).toContainText("Add a member under People first.");
    // Accounts created elsewhere must become eligible in this already-open list.
    const accountsUrl = origin + "/api/v1/accounts";
    for (const [username, page] of [["sam", member], ["jules", reader]] as const) {
      await createAccountAndSignIn(owner, page, username);
    }
    await prepareInvite(owner, "sam", "member");
    await button(owner, "Send invitation").click();
    await expect(panel(owner)).toContainText("Invitation sent.");
    await prepareInvite(owner, "jules", "viewer");
    await acceptInvitation(member);
    await inviteWithCurrentRoster("Send invitation", "human", "viewer");
    await expect(panel(owner).getByLabel("Access for sam")).toHaveValue("member");
    await button(owner, "Close dialog").click();

    await owner.getByTestId("open-add-bot-button").first().click();
    await expect(panel(owner)).toContainText("Sentinel");
    await acceptInvitation(reader);
    await inviteWithCurrentRoster("Add", "bot", "member");
    await expect(thread(member)).toContainText("4 participants");
    await expect(composer(owner)).toHaveValue(draft);
    await expect(thread(member)).not.toContainText(draft);
    await expect(composer(reader)).toHaveCount(0);

    await button(owner, "Close bots dialog").click();
    await button(owner, "Invite participant").click();
    const access = panel(owner).getByLabel("Access for sam");
    await access.focus();
    const directory = await (await owner.request.get(accountsUrl)).json();
    const jules = directory.accounts.find((item: { username: string }) => item.username === "jules");
    const disabled = await owner.request.patch(accountsUrl + "/" + jules.principal_id, {
      headers: { Origin: origin }, data: { enabled: false, expected_revision: jules.revision },
    });
    expect(disabled.status()).toBe(200);
    await expect(panel(owner)).toContainText("@jules · Disabled");
    await expect(access).toBeFocused();
  } finally {
    await Promise.all(pages.map((page) => page.context().close()));
    await server?.stop();
    rmSync(home, { recursive: true, force: true });
  }
});

test("room filters preserve the audience and replies stay under their original message", async ({ browser }) => {
  test.setTimeout(90_000);
  const home = mkdtempSync(join(process.env.TMPDIR || "/tmp", "tq-replies-"));
  const ownerKey = password();
  const ownerContext = await browser.newContext();
  const memberContext = await browser.newContext({ hasTouch: true, viewport: { width: 390, height: 844 } });
  const owner = await ownerContext.newPage();
  const phone = await memberContext.newPage();
  let server: Awaited<ReturnType<typeof start>> | undefined;
  try {
    enroll(home, ownerKey);
    server = await start(home);
    const { origin } = server;
    await owner.goto(origin);
    await signIn(owner, "alex", ownerKey);

    // Use the actual scripted adapter in this isolated home, independently of installed local models.
    const registered = await owner.request.post(origin + "/api/v1/bots", {
      headers: { Origin: origin }, data: {
        display_name: "Scout", role: "Research analyst",
        instructions: "Review the room discussion.", instructions_summary: "Review the room discussion.",
        harness_id: "synthetic", model_selection: { provider_alias: "synthetic", model_id: "synthetic-v1" },
        declared_capabilities: ["read_room_context", "publish_contribution"],
        required_tools: [], supported_output_types: ["contribution"],
        processing_policy: {
          default_destination: { kind: "local", endpoint_id: "synthetic" },
          allowed_local_endpoints: ["synthetic"], selected_external_destinations: [],
          paid_api_opt_in: false, paid_api_disabled_in_v1: true,
        },
        idempotency_key: crypto.randomUUID(),
      },
    });
    expect(registered.status()).toBe(201);
    await createRoom(owner, "Morning research");
    await owner.getByTestId("open-add-bot-button").first().click();
    await panel(owner).getByRole("button", { name: "Add", exact: true }).click();
    await button(owner, "Close bots dialog").click();
    await expect(thread(owner)).toContainText("2 participants");
    await phone.goto(origin);
    await createAccountAndSignIn(owner, phone, "sam");
    await button(owner, "Invite participant").click();
    await prepareInvite(owner, "sam", "member");
    await button(owner, "Send invitation").click();
    await expect(panel(owner)).toContainText("Invitation sent.");
    await button(owner, "Close dialog").click();
    await acceptInvitation(phone);
    await expect(thread(owner)).toContainText("3 participants");

    const ownerName = button(owner, /Alex Rivera.*1 bot/);
    const managedBots = owner.getByRole("list", { name: "Bots managed by Alex Rivera" });
    const scout = managedBots.locator('button[data-principal-kind="bot"]');
    await expect(ownerName).toHaveAttribute("aria-expanded", "false");
    await ownerName.press("Enter");
    await expect(scout).toContainText("Scout");
    const rootText = "Review this morning’s research.";
    const separateText = "Separate question for tomorrow.";
    const controls = button(owner, "Room controls");
    await controls.click();
    await button(owner, "Select responders").click();
    const responder = owner.getByRole("checkbox", { name: /Scout/ });
    await responder.check();
    await controls.click();
    await send(owner, rootText);
    const root = thread(owner).locator("[data-thread-root]").filter({ hasText: rootText });
    const bot = root.locator('[data-row-kind="bot-dispatch"]').first();
    await expect(bot).toBeVisible();
    await controls.click();
    await button(owner, "Room policy").click();
    await controls.click();
    await send(owner, separateText);

    await test.step("the owner disclosure and both filters preserve the draft and its audience", async () => {
      const draft = "This draft stays with the room.";
      await composer(owner).fill(draft);
      await controls.click();
      await button(owner, "Select responders").click();
      await responder.check();
      const audience = owner.locator('[data-preview-stale="false"] [data-preview-section="audience"]');
      const responders = owner.locator('[data-preview-stale="false"] [data-preview-section="responders"]');
      await expect(responders).toContainText("Scout");
      const originalAudience = await audience.innerText();
      const originalResponders = await responders.innerText();
      await controls.click();

      const room = owner.locator('button[data-room-id][aria-current="page"]').filter({ hasText: "Morning research" });
      const ownerFilter = button(owner, "Messages from Alex Rivera");
      await ownerName.click();
      await expect(managedBots).toBeHidden();
      await expect(ownerFilter).toHaveAttribute("aria-pressed", "false");
      await ownerName.click();
      for (const filter of [scout, ownerFilter]) {
        await filter.click();
        await expect(filter).toHaveAttribute("aria-pressed", "true");
        if (filter === scout) {
          await expect(bot).toBeVisible();
          await expect(thread(owner)).not.toContainText(separateText);
        } else {
          await expect(bot).toHaveCount(0);
          await expect(thread(owner)).toContainText(separateText);
        }
        await room.click();
        await expect(filter).toHaveAttribute("aria-pressed", "false");
        await expect(bot).toBeVisible();
        await expect(thread(owner)).toContainText(separateText);
        await expect(composer(owner)).toHaveValue(draft);
        await controls.click();
        await expect(responder).toBeChecked();
        await expect(audience).toHaveText(originalAudience, { useInnerText: true });
        await expect(responders).toHaveText(originalResponders, { useInnerText: true });
        await controls.click();
      }
      await composer(owner).clear();
    });

    const person = root.locator('[data-row-kind="human-message"][data-reply-level="0"]');
    const replyToPerson = person.getByRole("button", { name: "Reply to Alex Rivera" });
    const replyToBot = bot.getByRole("button", { name: "Reply to Scout" });
    await test.step("mouse and keyboard reveal Reply on both kinds of message", async () => {
      for (const [row, reply] of [[person, replyToPerson], [bot, replyToBot]] as const) {
        await composer(owner).focus();
        await owner.mouse.move(0, 0);
        await expect(reply).toHaveCSS("opacity", "0");
        await row.hover();
        await expect(reply).toHaveCSS("opacity", "1");
        await owner.mouse.move(0, 0);
        await row.focus();
        await expect(reply).toHaveCSS("opacity", "1");
        await owner.keyboard.press("Tab");
        await expect(reply).toBeFocused();
      }
    });

    const firstReply = "Check the sources for that conclusion.";
    const nextReply = "Please include the filing date.";
    const replyText = root.locator('[data-reply-level="1"][data-row-kind="human-message"] .tq-message-body');
    await test.step("a reply to the bot stays below the original question", async () => {
      await replyToBot.press("Enter");
      await expect(composer(owner)).toBeFocused();
      await expect(owner.locator(".tq-reply-context")).toContainText("Replying to Scout");
      await send(owner, firstReply);
      await expect(replyText).toHaveText([firstReply]);
      const botId = await bot.getAttribute("data-contribution-id");
      await expect(root.locator('article[data-reply-level="1"][data-row-kind="human-message"] [data-parent-contribution-id]'))
        .toHaveAttribute("data-parent-contribution-id", botId!);
    });

    await test.step("touch keeps Reply visible without hovering, including on a reply", async () => {
      const conversation = thread(phone);
      await expect(conversation).toContainText(firstReply);
      const actions = conversation.getByRole("button", { name: /^Reply to / });
      await expect(conversation.getByRole("button", { name: "Reply to Scout" }).first()).toBeVisible();
      for (const action of await actions.all()) await expect(action).toHaveCSS("opacity", "1");
      await phone.setViewportSize({ width: 320, height: 780 });
      const reply = conversation.locator("article").filter({ has: phone.getByText(firstReply, { exact: true }) });
      await reply.getByRole("button", { name: "Reply to Alex Rivera" }).tap();
      await expect(phone.locator(".tq-reply-context")).toContainText("Replying to Alex Rivera");
      await composer(phone).fill(nextReply);
      await button(phone, "Format message").tap();
      await phone.getByLabel("Heading style").selectOption({ label: "Heading 2" });
      await button(phone, "Preview").tap();
      await expect(phone.getByRole("region", { name: "Message preview" })
        .getByRole("heading", { name: nextReply })).toBeVisible();
      await button(phone, "Send").tap();
      await expect(composer(phone)).toHaveValue("");
      await expect(replyText).toHaveText([firstReply, nextReply]);
      await expect(replyText.last().getByRole("heading", { name: nextReply })).toBeVisible();
      const posted = conversation.getByRole("heading", { name: nextReply });
      await expect(posted).toBeInViewport({ ratio: 1 });
      await inspect(phone, "08-threaded-reply", 320);
      await expect(posted).toBeInViewport({ ratio: 1 });
    });

    await owner.setViewportSize({ width: 1280, height: 820 });
    const ownerSessionId = async () => {
      const session = await owner.request.get(origin + "/api/v1/session");
      expect(session.status()).toBe(200);
      const { session_id } = await session.json();
      expect(typeof session_id === "string" && session_id.length > 0).toBe(true);
      return session_id;
    };
    const beforeReload = await ownerSessionId();
    await owner.reload();
    await expect(account(owner)).toBeVisible();
    expect(await ownerSessionId() === beforeReload).toBe(true);
    await owner.getByRole("tab", { name: /^Rooms/ }).click();
    await button(owner, /Morning research/).click();
    await expect(replyText).toHaveText([firstReply, nextReply]);
    await expect(thread(owner).locator("[data-thread-root]")).toHaveCount(2);
    await expect(thread(owner).locator("[data-thread-root]").last()).toContainText(separateText);
    const replies = root.locator('[data-row-kind="human-message"][data-reply-level="1"]');
    await expect(replies.last().getByRole("button", { name: "Reply to sam" })).toHaveCount(1);
    const firstId = await replies.first().getAttribute("data-contribution-id");
    await expect(replies.last().locator("[data-parent-contribution-id]"))
      .toHaveAttribute("data-parent-contribution-id", firstId!);
    await expect(root.locator('[data-reply-level="2"]')).toHaveCount(0);
    await replies.last().scrollIntoViewIfNeeded();
    await expect(replyText.last()).toBeInViewport({ ratio: 1 });
    await inspect(owner, "09-thread-after-reload");
  } finally {
    await Promise.all([ownerContext.close(), memberContext.close()]);
    await server?.stop();
    rmSync(home, { recursive: true, force: true });
  }
});

test("optional passkeys sign in independent accounts across restart and revoke cleanly", async ({ browser, browserName }) => {
  test.skip(browserName !== "chromium", "The virtual authenticator uses the Chromium testing protocol.");
  test.setTimeout(100_000);
  const home = mkdtempSync(join(process.env.TMPDIR || "/tmp", "tq-passkeys-"));
  const ownerKey = password();
  const memberKey = password();
  const owner = await (await browser.newContext()).newPage();
  const member = await (await browser.newContext()).newPage();
  const other = await (await browser.newContext()).newPage();
  let server: Awaited<ReturnType<typeof start>> | undefined;
  const pages = [owner, member, other];
  let errors = 0;
  let external = 0;
  try {
    enroll(home, ownerKey);
    server = await start(home);
    let origin = server.origin.replace("127.0.0.1", "localhost");
    const openWithDevice = async (page: Page) => {
      page.on("pageerror", () => errors++);
      page.on("request", (request) => {
        if (/^https?:/.test(request.url()) && new URL(request.url()).hostname !== "localhost") external++;
      });
      const device = await page.context().newCDPSession(page);
      await device.send("WebAuthn.enable");
      // Hold the owner's first prompt open. An automatic response from an empty
      // device can dismiss the prompt before the keyboard reaches Cancel.
      const { authenticatorId } = await device.send("WebAuthn.addVirtualAuthenticator", { options: {
        protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true,
        isUserVerified: true, automaticPresenceSimulation: page !== owner,
      } });
      await page.goto(origin);
      return { device, authenticatorId };
    };
    const { device, authenticatorId } = await openWithDevice(owner);
    await openWithDevice(member);
    await openWithDevice(other);
    await expect(button(owner, "Sign in with a passkey")).toBeVisible();
    await expect(button(owner, "Forgot password?")).toHaveCount(0);
    await inspect(owner, "09-passkey-login", 320);
    await inspect(owner, "09-passkey-login");
    const [challenge] = await Promise.all([
      owner.waitForResponse((response) => response.url() === origin + "/api/v1/session/passkey/start"),
      button(owner, "Sign in with a passkey").press("Enter"),
    ]);
    expect(challenge.status()).toBe(200);
    await button(owner, "Cancel passkey sign-in").press("Enter");
    await expect(owner.getByRole("alert")).toContainText("canceled or timed out");
    expect((await owner.request.get(origin + "/api/v1/session")).status()).toBe(401);
    await device.send("WebAuthn.setAutomaticPresenceSimulation", { authenticatorId, enabled: true });
    await signIn(owner, "alex", ownerKey);
    const initial = password();
    const created = await owner.request.post(origin + "/api/v1/accounts", {
      headers: { Origin: origin }, data: { username: "reader", display_name: "Avery", password: initial },
    });
    expect(created.status()).toBe(201);
    await signIn(member, "reader", initial, memberKey);
    for (const [page, label, key] of [[owner, "Office laptop", ownerKey], [member, "Personal phone", memberKey]] as const) {
      await account(page).click();
      if (page === owner) await button(page, "My account").click();
      await button(page, "Add passkey").press("Enter");
      await expect(page.getByLabel(/Passkey name/)).toBeFocused();
      if (page === owner) {
        await inspect(page, "10-add-passkey", 320);
        await inspect(page, "10-add-passkey");
      }
      await page.getByLabel(/Passkey name/).fill(label);
      if (page === member) {
        await field(page, password());
        await button(page, "Add passkey").click();
        await expect(panel(page).getByRole("alert")).toContainText("Check your current entry");
      }
      await field(page, key);
      await button(page, "Add passkey").click();
      await expect(button(page, "Remove passkey " + label)).toBeVisible();
      await expect(panel(page)).toContainText("Passkey added");
      if (page === owner) {
        await inspect(page, "11-passkey-list", 320);
        await inspect(page, "11-passkey-list");
      }
      await button(page, "Sign out").click();
      await expect(button(page, "Sign in with a passkey")).toBeVisible();
    }
    await server.stop();
    server = await start(home);
    origin = server.origin.replace("127.0.0.1", "localhost");
    await Promise.all(pages.map((page) => page.goto(origin)));
    await signIn(other, "alex", ownerKey);
    for (const [page, label] of [[owner, "Office laptop"], [member, "Personal phone"]] as const) {
      await button(page, "Sign in with a passkey").press("Enter");
      await expect(account(page)).toBeVisible();
      const directory = await page.request.get(origin + "/api/v1/accounts");
      expect(directory.status()).toBe(page === owner ? 200 : 403);
      const response = await page.request.get(origin + "/api/v1/session/security");
      expect(response.status()).toBe(200);
      expect(response.headers()["cache-control"]).toBe("no-store");
      const summary = await response.json();
      expect(summary.passkeys.map((entry: { label: string }) => entry.label)).toEqual([label]);
      expect(Object.keys(summary.passkeys[0]).sort()).toEqual(["created_at", "label", "passkey_id", "rp_id"]);
    }
    await account(owner).click();
    await button(owner, "My account").click();
    await button(owner, "Remove passkey Office laptop").click();
    await field(owner, ownerKey);
    await button(owner, "Remove passkey").click();
    await expect(panel(owner)).toContainText("Passkey removed");
    await expect(button(other, "Sign in")).toBeVisible();
    await expect(account(member)).toBeVisible();
    await button(owner, "Sign out").click();
    await button(owner, "Sign in with a passkey").click();
    await expect(owner.getByRole("alert")).toContainText("Couldn’t verify this passkey");
    await signIn(owner, "alex", ownerKey);
    await account(owner).click();
    await button(owner, "Disable").click();
    await button(owner, "Disable").click();
    await expect(button(member, "Sign in")).toBeVisible();
    await button(owner, "Enable").click();
    await button(owner, "Enable").click();
    await expect(button(owner, "Disable")).toBeVisible();
    await button(member, "Sign in with a passkey").click();
    await expect(member.getByRole("alert")).toContainText("Couldn’t verify this passkey");
    await signIn(member, "reader", memberKey);
    expect(errors).toBe(0);
    expect(external).toBe(0);
  } finally {
    await Promise.all(pages.map((page) => page.context().close()));
    await server?.stop();
    rmSync(home, { recursive: true, force: true });
  }
});
