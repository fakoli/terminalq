// Launched only by the Rust test fixture. Every address belongs to the reserved
// .test domain. Test passwords and the inbox use an anonymous, one-way pipe.
import { createInterface } from "node:readline";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { chromium, firefox, expect } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";

const input = createInterface({ input: process.stdin });
const lines = input[Symbol.asyncIterator]();
const read = async () => {
  const controller = new AbortController();
  try {
    const line = await Promise.race([lines.next(), delay(12_000, null, { signal: controller.signal })]);
    if (!line?.value) throw new Error("Inbox timeout");
    return JSON.parse(line.value);
  } finally { controller.abort(); }
};
const { origin, password } = await read();
const browserName = process.env.TERMINALQ_ACCOUNT_BROWSER ?? "chromium";
if (!["firefox", "chromium"].includes(browserName)) throw new Error("Unknown account browser");
const virtualDevice = browserName === "chromium";
const browser = await (virtualDevice ?
  chromium.launch({ executablePath: process.env.TERMINALQ_CHROMIUM_EXECUTABLE }) : firefox.launch());
const captures = process.env.TERMINALQ_ACCOUNT_CAPTURES;
const button = (page, name) => page.getByRole("button", { name, exact: typeof name === "string" });
const click = (page, name) => button(page, name).click();
const account = (page) => button(page, /Account for /);
const inputField = (page, name) => page.locator('input[name="' + name + '"]');
const fill = (page, name, value) => inputField(page, name).fill(value);
const dialog = (page) => page.getByRole("dialog");
const login = async (page, name, value) => {
  await fill(page, "username", name);
  await fill(page, "password", value);
  await click(page, "Sign in");
  await expect(account(page)).toBeVisible();
};
const code = async (name, subject) => {
  const message = await read();
  if (message.to.length !== 1 || message.to[0] !== name + "@example.test" || !message.subject.includes(subject) ||
      !message.text.includes(origin) || message.text.includes(password)) throw new Error("Unexpected notification");
  const value = message.text.split("\n")[2];
  if (!/^[0-9a-f]{10}$/.test(value) || message.text.split("\n")[0].includes(value)) throw new Error("Bad code");
  return value;
};
const check = async (page, name) => {
  for (const width of [1280, 320]) {
    await page.setViewportSize({ width, height: 800 });
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    const violations = (await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"])
      .analyze()).violations;
    if (violations.length) {
      console.error("Accessibility checks", name, width, violations.map((v) => v.id));
      throw new Error("Accessibility violation");
    }
    const safe = await page.evaluate(() => [document.documentElement, ...document.querySelectorAll("dialog[open],.account-body,.account-entry")]
      .every((element) => element.scrollWidth <= element.clientWidth + 1) &&
      [...document.querySelectorAll("input")].every((field) => !field.value ||
        !["password", "new_password", "verification_code"].includes(field.name)));
    if (!safe) throw new Error("Unsafe capture or horizontal overflow");
    if (captures) await page.screenshot({ path: join(captures, name + "-" + width + ".png"), animations: "disabled" });
  }
  await page.setViewportSize({ width: 1280, height: 800 });
};
let stage = "Open sign-in";
let external = 0;
let errors = 0;
async function openPage() {
  const page = await (await browser.newContext()).newPage();
  page.setDefaultTimeout(10_000);
  page.on("pageerror", () => errors++);
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.protocol.startsWith("http") && url.origin !== origin) external++;
  });
  await page.goto(origin);
  await expect(page.getByText(/Unconfigured:/)).toHaveCount(0);
  return page;
}

try {
  const [owner, member, guest] = await Promise.all([openPage(), openPage(), openPage()]);
  await expect(button(owner, "Forgot password?")).toBeVisible();
  await check(owner, "12-email-sign-in");
  await login(owner, "alex", password);
  stage = "Owner invites two accounts";
  await account(owner).click();
  const setup = async (username) => {
    await click(owner, "Add member");
    if (username === "avery") await check(owner, "13-invite-account");
    await fill(owner, "username", username);
    await fill(owner, "display_name", username);
    await fill(owner, "email", username + "@example.test");
    await click(owner, "Create account");
    await expect(dialog(owner)).toContainText("Account created.");
    return code(username, "Set up");
  };
  const oldSetup = await setup("avery");
  const earliestSetup = Date.now() + 60_500;
  const memberSetup = await setup("sam");
  const avery = dialog(owner).locator(".account-row").filter({ hasText: "@avery" });
  await click(avery, "Resend setup email");
  await expect(dialog(owner).getByRole("alert")).toContainText("Email limit");
  stage = "Member sets password and signs in";
  const memberPassword = crypto.randomUUID();
  await click(member, "Set up account");
  await check(member, "14-first-setup");
  await fill(member, "username", "sam");
  await fill(member, "verification_code", memberSetup);
  await fill(member, "new_password", memberPassword);
  await click(member, "Save password");
  await expect(member.locator(".account-entry").getByRole("status")).toContainText("Account ready");
  await login(member, "sam", memberPassword);
  await expect(member.getByText(/No rooms shared yet/)).toBeVisible();
  await expect(dialog(owner).locator(".account-row").filter({ hasText: "@sam" })).toContainText("@sam · Member", { timeout: 8000 });
  for (const route of ["accounts", "accounts/mail"]) {
    if ((await member.request.get(origin + "/api/v1/" + route)).status() !== 403) throw new Error("Member directory");
  }
  for (const route of ["accounts/resend", "accounts/invite", "invitations/email", "session/passkey/start",
    "session/recovery/request", "session/recovery/complete"]) {
    const denied = await member.request.post(origin + "/api/v1/" + route, { headers: { Origin: origin }, data: {} });
    if (denied.status() !== 403 || denied.headers()["set-cookie"]) throw new Error("Shared account boundary");
  }
  const stale = await member.request.get(origin + "/api/v1/session/security", {
    headers: { "X-TQ-Session-Id": "stale" },
  });
  if (stale.status() !== 401) throw new Error("Stale account tab");
  stage = "Member confirms identity before a security change";
  if (virtualDevice) {
    const device = await member.context().newCDPSession(member);
    await device.send("WebAuthn.enable");
    await device.send("WebAuthn.addVirtualAuthenticator", { options: {
      protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true,
      isUserVerified: true, automaticPresenceSimulation: true,
    } });
  }
  await account(member).click();
  await click(member, virtualDevice ? "Add passkey" : "Change email");
  const verification = await code("sam", "identity");
  await expect(dialog(member)).toContainText("five-minute code");
  await check(member, "15-confirm-identity");
  await fill(member, "verification_code", verification);
  await click(member, "Confirm code");
  if (virtualDevice) {
    await fill(member, "label", "Work laptop");
    await click(member, "Add passkey");
    await expect(button(member, "Remove passkey Work laptop")).toBeVisible();
  } else {
    await expect(inputField(member, "email")).toBeVisible();
    await click(member, "Cancel");
    await expect(button(member, "Change email")).toBeVisible();
  }
  await check(member, "16-member-security");
  await click(member, "Close dialog");

  stage = "Owner invites member as read-only and checks delivery";
  await click(owner, "Close dialog");
  const title = "Private project name";
  await owner.getByTestId("rail-new-room-button").or(owner.getByTestId("open-create-room-button")).first().click();
  await dialog(owner).getByLabel(/Room title/i).fill(title);
  await dialog(owner).getByRole("button", { name: /Create room/i }).click();
  await expect(owner.getByRole("heading", { name: title, exact: true })).toBeVisible();
  await click(owner, "Invite participant");
  await click(owner, "Invite");
  await dialog(owner).getByLabel("Person", { exact: true }).selectOption({ label: "sam (@sam)" });
  await dialog(owner).getByLabel("Room role").selectOption("viewer");
  await click(owner, "Send invitation");
  await expect(dialog(owner)).toContainText("Email requested.");
  const notification = await read();
  if (notification.to[0] !== "sam@example.test" || !notification.subject.includes("room invitation") ||
      !notification.text.includes(origin) || notification.text.includes(title) || notification.text.includes("inv_")) {
    throw new Error("Notification scope");
  }
  const earliestReminder = Date.now() + 60_500;
  const invited = async () => (await (await member.request.get(origin + "/api/v1/invitations")).json()).invitations;
  const before = await invited();
  if (before.length !== 1 || before[0].room_role !== "viewer") throw new Error("Pending scope");
  await check(owner, "17-room-email");
  await click(owner, "Resend invitation");
  await expect(dialog(owner).getByRole("alert")).toContainText("Email limit");
  await click(owner, "Close dialog");

  stage = "Owner verifies recovery address";
  await account(owner).click();
  await click(owner, "My account");
  await click(owner, "Add email");
  await fill(owner, "email", "alex@example.test");
  await fill(owner, "password", password);
  await click(owner, "Send code");
  await fill(owner, "verification_code", await code("alex", "email"));
  await click(owner, "Confirm code");
  await expect(dialog(owner)).toContainText("Email verified");
  await click(owner, "People");
  stage = "Recovery signs out other sessions and retains member passkey";
  await click(guest, "Forgot password?");
  await fill(guest, "username", "sam");
  await click(guest, "Send code");
  await expect(button(guest, "Resend code")).toBeVisible();
  const firstRecovery = await code("sam", "Reset");
  const earliestRecovery = Date.now() + 60_500;
  // A recipient opening the email in another browser needs to enter the existing
  // code without sending a replacement. No account secret crosses in the URL.
  const secondDevice = await openPage();
  let newRequests = 0;
  secondDevice.on("request", (request) => {
    if (request.url().endsWith("/session/recovery/request")) newRequests++;
  });
  await click(secondDevice, "Forgot password?");
  await fill(secondDevice, "username", "sam");
  await click(secondDevice, "I have a code");
  await check(secondDevice, "18-account-recovery");
  await delay(Math.max(0, earliestRecovery - Date.now()));
  await click(guest, "Resend code");
  const recovery = await code("sam", "Reset");
  const newPassword = crypto.randomUUID();
  await fill(secondDevice, "verification_code", firstRecovery);
  await fill(secondDevice, "new_password", newPassword);
  await click(secondDevice, "Save password");
  await expect(secondDevice.getByRole("alert")).toContainText("latest code");
  await fill(secondDevice, "verification_code", recovery);
  await click(secondDevice, "Save password");
  await expect(secondDevice.locator(".account-entry").getByRole("status")).toContainText("Password reset.");
  if (newRequests) throw new Error("Replaced a code while opening another browser");
  await secondDevice.context().close();
  await click(guest, "Back to sign in");
  await expect(button(member, "Sign in")).toBeVisible();
  if (virtualDevice) await click(member, "Sign in with a passkey");
  else await login(member, "sam", newPassword);
  await expect(button(member, "Review invitation")).toBeVisible();
  await login(guest, "sam", newPassword);
  await account(guest).click();
  await click(guest, "Sign out");
  console.log(browserName, "setup, confirmation, private notification, resend and cross-browser recovery passed.");
  if (virtualDevice) console.log("Passkey registration and post-recovery sign-in passed.");

  stage = "New setup code invalidates the old code";
  await delay(Math.max(0, earliestSetup - Date.now()));
  await click(avery, "Resend setup email");
  const latest = await code("avery", "Set up");
  await click(guest, "Set up account");
  await fill(guest, "username", "avery");
  await fill(guest, "verification_code", oldSetup);
  await fill(guest, "new_password", crypto.randomUUID());
  await click(guest, "Save password");
  await expect(guest.getByRole("alert")).toContainText("latest code");
  await fill(guest, "verification_code", latest);
  await click(guest, "Save password");
  await expect(guest.locator(".account-entry").getByRole("status")).toContainText("Account ready");
  await click(owner, "Room access");
  stage = "Resending preserves invitation, expiry and consent";
  await delay(Math.max(0, earliestReminder - Date.now()));
  await click(owner, "Resend invitation");
  const reminder = await read();
  if (JSON.stringify(reminder) !== JSON.stringify(notification) ||
      JSON.stringify(await invited()) !== JSON.stringify(before)) throw new Error("Invitation changed");
  await click(member, "Review invitation");
  await dialog(member).getByRole("checkbox").check();
  await click(member, "Accept and join room");
  await expect(member.getByTestId("rooms-wire-scroll")).toBeVisible();
  await expect(member.locator(".tq-rooms-composer-dock textarea")).toHaveCount(0);
  await expect(button(owner, "Resend invitation")).toHaveCount(0);
  const response = await owner.request.post(origin + "/api/v1/invitations/email", {
    headers: { Origin: origin }, data: { invitation_id: before[0].invitation_id },
  });
  if (response.status() !== 400 || external || errors) throw new Error("Stale invitation, network or UI error");
  console.log("Setup resend, superseded code, room resend, explicit consent and read-only access passed.");
} catch (error) {
  const line = String(error.stack).match(/account-email\.mjs:(\d+):/)?.[1];
  console.error("Account email step failed", stage, "line", line, error.name, String(error.message).includes("strict mode") ? "ambiguous target" : "check did not pass");
  process.exitCode = 1;
} finally {
  input.close();
  process.stdin.destroy();
  await browser.close();
}
