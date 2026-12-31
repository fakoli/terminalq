import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import preview from "../../../contracts/examples/test-bed-preview.json";
import resetExample from "../../../contracts/examples/test-bed-reset.json";
import { AccountDialog } from "../src/accounts/AccountDialog";
import { createAccountApi } from "../src/api/accounts";
import { ApiResponseError } from "../src/api/client";
import * as sessions from "../src/hooks/useNativeSession";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;

async function openReset(overrides: Partial<ReturnType<typeof createAccountApi>> = {}, email = false) {
  const api: ReturnType<typeof createAccountApi> = {
    ...createAccountApi(),
    accounts: async () => [],
    mailDirectory: async () => ({ email_enabled: true, setup: [], verified: [] }),
    accessRequests: async () => ({ enabled: false, requests: [] }),
    security: async () => ({
      test_bed: true, verification: email ? "email" : "confirmed", passkey_site: "https",
      email_enabled: true, email: email ? "reader@example.test" : null, passkeys: [],
    }),
    testBedPreview: async () => preview,
    ...overrides,
  };
  vi.spyOn(sessions, "useRequiredAccountApi").mockReturnValue(api);
  const close = vi.fn();
  const signOut = vi.fn();
  function dialog() {
    return <AccountDialog principal={{ display_name: "Presenter", role: "owner" }}
      inbox={null} close={close} signOut={signOut} changePassword={vi.fn()} />;
  }
  const view = render(dialog());
  fireEvent.click(button("My account"));
  fireEvent.click(await screen.findByRole("button", { name: "Preview reset" }));
  function reconnect() {
    vi.mocked(sessions.useRequiredAccountApi).mockReturnValue({ ...api });
    view.rerender(dialog());
  }
  return { close, signOut, reconnect };
}

async function submit() {
  await screen.findByLabelText("After reset");
  fireEvent.click(button("Continue"));
  const field = await screen.findByLabelText("Type RESET to confirm");
  fireEvent.change(field, { target: { value: "RESET" } });
  fireEvent.click(button("Reset test bed"));
}

// scripts/check-reset-parity exercises the host command with these same examples.
it.each([
  ["desk", "Keep member logins", "All member logins will stay in place."],
  ["owner_only", "Keep only my account", "Only your account will remain."],
] as const)("previews and confirms the %s reset for exactly the selected scope", async (scope, label, effect) => {
  const resetTestBed = vi.fn(async () => {});
  await openReset({ resetTestBed });
  const choice = await screen.findByLabelText<HTMLSelectElement>("After reset");
  expect(choice.value).toBe("desk");
  expect(Array.from(choice.options, option => option.value)).toEqual(["desk", "owner_only"]);
  for (const [term, count] of [
    ["Rooms", preview.rooms], ["Messages", preview.messages], ["Saved drafts", preview.drafts],
    ["Room invitations", preview.invitations], ["Member accounts", preview.members],
  ] as const) {
    expect(screen.getByText(term, { selector: "dt" }).nextElementSibling?.textContent).toBe(String(count));
  }
  fireEvent.change(choice, { target: { value: scope } });
  expect(choice.selectedOptions[0]?.textContent).toBe(label);
  fireEvent.click(button("Continue"));
  const field = await screen.findByLabelText<HTMLInputElement>("Type RESET to confirm");
  expect(screen.getByText(text => text.includes(effect))).toBeTruthy();
  fireEvent.change(field, { target: { value: "reset" } });
  fireEvent.click(button("Reset test bed"));
  expect(resetTestBed).not.toHaveBeenCalled();
  fireEvent.change(field, { target: { value: resetExample.confirmation } });
  fireEvent.click(button("Reset test bed"));
  await screen.findByText("Reset requested");
  expect(resetTestBed).toHaveBeenCalledExactlyOnceWith({ ...resetExample, scope }, expect.any(AbortSignal));
});

it("returns from Escape to Preview reset and cannot abandon or repeat a submitted reset", async () => {
  let finish!: () => void;
  const resetTestBed = vi.fn(() => new Promise<void>(resolve => { finish = resolve; }));
  const { close, signOut } = await openReset({ resetTestBed });
  await screen.findByLabelText("After reset");
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  await waitFor(() => expect(document.activeElement).toBe(button("Preview reset")));
  fireEvent.click(button("Preview reset"));
  await submit();
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  expect(button("Back").disabled).toBe(true);
  expect(button("Sign out").disabled).toBe(true);
  expect(screen.queryByRole("button", { name: "People" })).toBeNull();
  fireEvent.click(button("Please wait…"));
  expect(resetTestBed).toHaveBeenCalledTimes(1);
  expect(close).not.toHaveBeenCalled();
  expect(signOut).not.toHaveBeenCalled();
  await act(async () => finish());
  expect(await screen.findByText("Reset requested")).toBeTruthy();
  fireEvent.click(button("Back to account"));
  expect(document.activeElement).toBe(button("Preview reset"));
});

it("announces a fresh code and clears the superseded value on successful resend", async () => {
  const startVerification = vi.fn(async () => "accepted" as const);
  await openReset({ startVerification }, true);
  fireEvent.click(await screen.findByRole("button", { name: "Send verification code" }));
  const field = await screen.findByLabelText("Verification code") as HTMLInputElement;
  fireEvent.change(field, { target: { value: "old" } });
  button("Resend code").focus();
  fireEvent.click(button("Resend code"));
  await screen.findByText(/Check your inbox for the new code/);
  expect(document.activeElement).toBe(field);
  expect(field.value).toBe("");
  expect(startVerification).toHaveBeenCalledTimes(2);
});

it.each([[401, "Sign in again"], [403, "access to that action"]] as const)(
  "reports denied preview %i without blaming the connection", async (status, expected) => {
    await openReset({ testBedPreview: async () => { throw new ApiResponseError(status); } });
    const error = await screen.findByRole("alert");
    expect(error.textContent).toContain(expected);
    expect(document.activeElement).toBe(error);
    expect(screen.queryByLabelText("After reset")).toBeNull();
  });

it.each([[401, "Sign in again"], [409, "desk changed"], [503, "may already be underway"]] as const)(
  "does not retry after reset status %i", async (status, expected) => {
    const resetTestBed = vi.fn(async () => { throw new ApiResponseError(status); });
    await openReset({ resetTestBed });
    await submit();
    expect((await screen.findByRole("alert")).textContent).toContain(expected);
    expect(screen.queryByLabelText("Type RESET to confirm")).toBeNull();
    expect(resetTestBed).toHaveBeenCalledTimes(1);
  });

it("holds the dialog through code delivery and restores Cancel afterward", async () => {
  let finish!: () => void;
  const startVerification = () => new Promise<"accepted">(resolve => { finish = () => resolve("accepted"); });
  const { close } = await openReset({ startVerification }, true);
  fireEvent.click(await screen.findByRole("button", { name: "Send verification code" }));
  expect(button("Cancel").disabled).toBe(true);
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  expect(close).not.toHaveBeenCalled();
  await act(async () => finish());
  expect(button("Cancel").disabled).toBe(false);
  fireEvent.click(button("Cancel"));
  expect(document.activeElement).toBe(button("Preview reset"));
});

it.each(["limited", "failed"] as const)("handles %s verification delivery followed by a successful retry", async (result) => {
  const startVerification = vi.fn(async () => "accepted" as "accepted" | "limited" | "failed")
    .mockResolvedValueOnce("accepted").mockResolvedValueOnce(result);
  await openReset({ startVerification }, true);
  fireEvent.click(await screen.findByRole("button", { name: "Send verification code" }));
  const field = await screen.findByLabelText("Verification code") as HTMLInputElement;
  fireEvent.change(field, { target: { value: "old" } });
  button("Resend code").focus();
  fireEvent.click(button("Resend code"));
  const failure = await screen.findByRole("alert");
  expect(failure.textContent).toContain(result === "limited" ? "limit reached" : "Check your inbox");
  expect(field.value).toBe(result === "limited" ? "old" : "");
  expect(document.activeElement).toBe(failure);
  button("Resend code").focus();
  fireEvent.click(button("Resend code"));
  await screen.findByText(/Check your inbox for the new code/);
  expect(field.value).toBe("");
  expect(document.activeElement).toBe(field);
  expect(startVerification).toHaveBeenCalledTimes(3);
});

it("unlocks the dialog when reconnecting during code delivery and ignores late delivery", async () => {
  let finish!: () => void;
  const startVerification = () => new Promise<"accepted">(resolve => { finish = () => resolve("accepted"); });
  const { reconnect } = await openReset({ startVerification }, true);
  fireEvent.click(await screen.findByRole("button", { name: "Send verification code" }));
  expect(button("Back").disabled).toBe(true);
  reconnect();
  await screen.findByRole("button", { name: "Send verification code" });
  expect(button("Back").disabled).toBe(false);
  await act(async () => finish());
  expect(screen.queryByLabelText("Verification code")).toBeNull();
  fireEvent.click(button("Back"));
  expect(document.activeElement).toBe(button("Preview reset"));
});
