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
const { origin, password, website, testBed } = await read();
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
  for (const width of (name.startsWith("request-") || name.startsWith("reset-")) ? [1280, 390, 320] : [1280, 320]) {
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
  if (testBed) {
    stage = "Preview, cancel and refresh a changed desk";
    const previewOwner = await openPage();
    await login(previewOwner, "alex", password);
    await account(previewOwner).click();
    await click(previewOwner, "My account");
    await button(previewOwner, "Preview reset").focus();
    await previewOwner.keyboard.press("Enter");
    await expect(dialog(previewOwner).getByLabel("After reset")).toHaveValue("desk");
    await check(previewOwner, "reset-preview");
    await previewOwner.keyboard.press("Escape");
    await expect(button(previewOwner, "Preview reset")).toBeFocused();
    await click(previewOwner, "Preview reset");
    await click(previewOwner, "Continue");
    await check(previewOwner, "reset-password");
    await fill(previewOwner, "password", password);
    await fill(previewOwner, "confirmation", "RESET");
    await click(previewOwner, "Reset test bed");
    await expect(dialog(previewOwner).getByRole("alert")).toContainText("desk changed");
    await click(previewOwner, "Refresh preview");
    await expect(dialog(previewOwner).getByLabel("After reset")).toHaveValue("desk");
    await click(previewOwner, "Cancel");
    await previewOwner.context().close();
  }
  await login(owner, "alex", password);
  stage = "Visitors request access on the separate public site";
  await account(owner).click();
  await expect(dialog(owner)).toContainText("No pending access requests.");
  const visitor = await (await browser.newContext()).newPage();
  visitor.setDefaultTimeout(10_000);
  visitor.on("pageerror", () => errors++);
  visitor.on("request", (request) => {
    const url = new URL(request.url());
    if (![website, origin].includes(url.origin)) external++;
    if (url.origin === origin && (url.pathname !== "/api/v1/access-requests" || url.search ||
        request.headers().authorization || request.headers().cookie)) errors++;
  });
  const openForm = async (linkIndex) => {
    await visitor.goto(website);
    await visitor.getByRole("link", { name: "Request access", exact: true }).nth(linkIndex).click();
    await visitor.waitForURL(website + "/request-access/");
  };
  const fillForm = async (name, email, reason) => {
    await fill(visitor, "display_name", name);
    await fill(visitor, "email", email);
    await visitor.locator("textarea").fill(reason);
  };
  const send = button(visitor, "Send request");
  const submitRequest = async () => {
    await send.press("Enter");
    await expect(visitor.getByRole("heading", { name: "Request received" })).toBeFocused();
    if (visitor.url() !== website + "/request-access/") throw new Error("Visitor left the request form");
  };

  stage = "Check the blank form and required name";
  await openForm(0);
  await check(visitor, "request-form");
  await send.click();
  await expect(visitor.getByLabel("Name", { exact: true })).toBeFocused();

  stage = "Keep the visitor’s request on network and validation failures";
  const firstReason = "I want to try research briefs.";
  await fillForm("Taylor", "taylor@example.test", firstReason);
  // Start offline before this visitor has a connection to the sandbox.
  await visitor.context().setOffline(true);
  await send.press("Enter");
  await expect(visitor.getByRole("alert")).toContainText("Try again");
  await expect(send).toBeFocused();
  await expect(visitor.locator("textarea")).toHaveValue(firstReason);
  await visitor.context().setOffline(false);
  await visitor.locator("textarea").fill("First\tSecond");
  const [invalid] = await Promise.all([
    visitor.waitForResponse((response) => response.url() === origin + "/api/v1/access-requests" &&
      response.request().method() === "POST"),
    send.press("Enter"),
  ]);
  if (invalid.status() !== 400) throw new Error("Expected a validation response");
  await expect(visitor.getByRole("alert")).toContainText("Check your name");
  await expect(send).toBeFocused();
  await expect(visitor.locator("textarea")).toHaveValue("First\tSecond");
  await visitor.locator("textarea").fill(firstReason);
  await submitRequest();
  console.log("Blank form, required name, offline retry and HTTP 400 recovery passed.");

  stage = "Preserve multiline text, trim boundary marks and ignore repeat submissions";
  const reason = "Compare earnings forecasts with the filing.\nCheck last quarter’s assumptions.";
  await openForm(1);
  await fillForm("\ufeff Sam Lee\ufeff", "sam@example.test", "\ufeff " + reason + "\ufeff");
  await submitRequest();
  await check(visitor, "request-confirmed");
  await openForm(0);
  await fillForm("Different person", "SAM@example.test", "A repeated request.");
  await submitRequest();
  await visitor.context().close();
  stage = "Owner declines a request without sending mail";
  // Keep People open across submissions. No page reload or manual refresh.
  await dialog(owner).getByText("Access requests (2)", { exact: true }).click({ timeout: 20000 });
  await check(owner, "request-queue");
  // A second owner window keeps the queue open while decisions arrive.
  const observer = await openPage();
  await login(observer, "alex", password);
  await account(observer).click();
  const observerQueue = dialog(observer).locator(".request-queue");
  await observerQueue.getByText("Access requests (2)", { exact: true }).click();
  await button(observer, "Review request from Taylor").focus();
  let decisions = 0;
  owner.on("request", request => {
    if (request.method() === "POST" && request.url().startsWith(origin + "/api/v1/accounts/requests/")) decisions++;
  });
  stage = "Exit review and return to its open request";
  const queue = dialog(owner).locator(".request-queue");
  for (const dismiss of ["Escape", "Back", "Cancel"]) {
    await click(owner, "Review request from Taylor");
    await expect(inputField(owner, "username")).toBeVisible();
    if (dismiss === "Escape") await owner.keyboard.press("Escape");
    else await click(owner, dismiss);
    await expect(button(owner, "Review request from Taylor")).toBeFocused();
    await expect(queue).toHaveJSProperty("open", true);
    if (decisions !== 0) throw new Error("Leaving review changed the queue");
  }
  await click(owner, "Review request from Taylor");
  stage = "Cancel decline without losing account edits";
  await fill(owner, "username", "taylor-sample");
  await fill(owner, "display_name", "Taylor Morgan");
  for (const dismiss of ["Escape", "Back", "Cancel"]) {
    await click(owner, "Decline");
    await expect(button(owner, "Decline request")).toBeVisible();
    await expect(dialog(owner).getByText("This deletes the request without sending an email.")).toBeFocused();
    if (dismiss === "Escape") await owner.keyboard.press("Escape");
    else await click(owner, dismiss);
    await expect(button(owner, "Decline")).toBeFocused();
    await expect(inputField(owner, "username")).toHaveValue("taylor-sample");
    await expect(inputField(owner, "display_name")).toHaveValue("Taylor Morgan");
    if (decisions !== 0) throw new Error("Canceling changed the queue");
  }
  stage = "Open decline confirmation";
  await click(owner, "Decline");
  await expect(dialog(owner)).toContainText("without sending an email");
  await check(owner, "request-decline");
  await expect(button(owner, "Decline request")).toBeVisible();
  stage = "Confirm decline";
  await click(owner, "Decline request");
  stage = "Only one request remains";
  await expect(dialog(owner)).toContainText("Request declined.");
  if (decisions !== 1) throw new Error("Expected one explicit decline");
  await queue.getByText("Access requests (1)", { exact: true }).waitFor();
  await expect(queue.locator("summary")).toBeFocused();
  await expect(queue).toHaveJSProperty("open", true);
  stage = "A remote decline returns focus to the surviving request list";
  await expect(observerQueue.locator("summary")).toBeFocused({ timeout: 20000 });
  await expect(observerQueue.locator("summary")).toHaveText("Access requests (1)");
  stage = "Review the unchanged request";
  await click(owner, "Review request from Sam Lee");
  const submittedReason = dialog(owner).locator("blockquote");
  await expect(submittedReason).toHaveJSProperty("textContent", reason);
  await expect(submittedReason).toHaveCSS("white-space", "pre-wrap");
  await expect(dialog(owner)).not.toContainText("A repeated request.");
  await check(owner, "request-review");
  stage = "Approve once and invite without room access";
  await expect(inputField(owner, "username")).toHaveValue("sam-lee");
  await fill(owner, "username", "alex");
  await click(owner, "Approve and invite");
  await expect(dialog(owner).getByRole("alert")).toContainText("different username");
  await expect(dialog(owner).getByRole("alert")).toBeFocused();
  await expect(submittedReason).toHaveJSProperty("textContent", reason);
  await expect(inputField(owner, "username")).toHaveValue("alex");
  await fill(owner, "username", "sam");
  await click(owner, "Approve and invite");
  await expect(dialog(owner)).toContainText("Account created. Setup email requested.");
  await expect(dialog(owner)).toContainText("No pending access requests.");
  await expect(button(owner, "People")).toBeFocused();
  const memberSetup = await code("sam", "Set up");
  stage = "A remote approval empties the list without stranding focus";
  await expect(button(observer, "People")).toBeFocused({ timeout: 20000 });
  await expect(dialog(observer)).toContainText("No pending access requests.");
  stage = "The second People window shows the newly approved account without reopening";
  const approvedMember = dialog(observer).locator(".account-row").filter({ hasText: "@sam" });
  await expect(approvedMember).toContainText("@sam · Awaiting setup", { timeout: 8000 });
  await expect(button(approvedMember, "Resend setup email")).toBeVisible();
  await expect(button(observer, "People")).toBeFocused();
  await observer.context().close();
  console.log("Public form, duplicate suppression, owner review, decline and account-only approval passed.");
  stage = "Owner invites another account manually";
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
  const avery = dialog(owner).locator(".account-row").filter({ hasText: "@avery" });
  const resendAvery = button(avery, "Resend setup email");
  await resendAvery.press("Enter");
  await expect(dialog(owner).getByRole("alert")).toContainText("Email limit");
  await expect(resendAvery).toBeFocused();
  stage = "Member sets password and signs in";
  const sam = dialog(owner).locator(".account-row").filter({ hasText: "@sam" });
  const resendSam = button(sam, "Resend setup email");
  await resendSam.focus();
  await expect(resendSam).toBeFocused();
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
  stage = "Completing setup returns focus to People when Resend disappears";
  await expect(sam).toContainText("@sam · Member", { timeout: 8000 });
  await expect(resendSam).toHaveCount(0);
  await expect(button(owner, "People")).toBeFocused();
  for (const route of ["accounts", "accounts/mail", "accounts/requests"]) {
    if ((await member.request.get(origin + "/api/v1/" + route)).status() !== 403) throw new Error("Member directory");
  }
  for (const route of ["accounts/resend", "accounts/invite", "accounts/requests/approve", "accounts/requests/decline", "invitations/email", "session/passkey/start",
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
  await dialog(owner).getByLabel("Person", { exact: true }).selectOption({ label: "Sam Lee (@sam)" });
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

  await account(owner).click();
  await click(owner, "My account");
  stage = "Owner verifies recovery address";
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
  await resendAvery.press("Enter");
  const latest = await code("avery", "Set up");
  await expect(dialog(owner).getByRole("status")).toContainText("Email requested.");
  await expect(resendAvery).toBeFocused();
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
  if (testBed) {
    stage = "Owner-only confirmation with a new session and a private inbox";
    const admin = await openPage();
    await login(admin, "alex", password);
    await account(admin).click();
    await click(admin, "My account");
    await click(admin, "Preview reset");
    await dialog(admin).getByLabel("After reset").selectOption("owner_only");
    await click(admin, "Send verification code");
    await expect(inputField(admin, "verification_code")).toBeVisible();
    await check(admin, "reset-verify");
    await fill(admin, "verification_code", await code("alex", "identity"));
    await click(admin, "Confirm code");
    await expect(dialog(admin)).toContainText("remove all member accounts");
    await check(admin, "reset-confirm");
    await fill(admin, "confirmation", "reset");
    await click(admin, "Reset test bed");
    await expect(inputField(admin, "confirmation")).toBeFocused();
    await fill(admin, "confirmation", "RESET");
    await admin.keyboard.press("Enter");
    await expect(dialog(admin)).toContainText("Reset requested");
    await check(admin, "reset-scheduled");
    await admin.context().close();
    console.log("Owner reset previews, stale refusal, re-verification, typed confirmation and scheduling passed.");
  }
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
