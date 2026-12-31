import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { accountAccessApi } from "../src/api/accountAccess";
import { ApiPayloadError } from "../src/api/client";
import { passkeyError } from "../src/hooks/useNativeSession";

const golden = (name: string) => readFileSync(resolve("../../contracts/examples", name + ".json"), "utf8");
const reply = (payload: string) => accountAccessApi(async () => payload);

describe("native sign-in and delivery contracts", () => {
  it("reads the public options and only the signed-in person's sign-in methods", async () => {
    const signal = new AbortController().signal;
    const options = golden("sign-in-options");
    expect(await reply(options).signInOptions(signal)).toEqual(JSON.parse(options));
    const security = golden("account-security");
    expect(await reply(security).security()).toEqual(JSON.parse(security));
    for (const invalid of [
      '{"email_enabled":false,"email_enabled":true,"passkey_site":"https"}',
      '{"email_enabled":true,"passkey_site":"https","accounts":[]}',
      '{"email_enabled":"true","passkey_site":"https"}',
      '{"email_enabled":false}',
      '{"email_enabled":true,"passkey_site":"other"}',
    ]) await expect(reply(invalid).signInOptions(signal)).rejects.toThrow(ApiPayloadError);
  });

  it("rejects extra data, unmatched confirmation state and repeated or malformed passkeys", async () => {
    const data = JSON.parse(golden("account-security"));
    const key = data.passkeys[0];
    for (const changed of [
      { passkey_site: "other" }, { verification: "confirmed" }, { email: "invalid" }, { passkeys: [key, key] },
      { passkeys: [{ ...key, label: " " }] }, { passkeys: [{ ...key, label: "Reader\nName" }] },
      { passkeys: [{ ...key, created_at: "today" }] }, { passkeys: [{ ...key, public_record: {} }] },
      { passkeys: [{ ...key, passkey_id: "other" }] }, { private: true },
    ]) await expect(reply(JSON.stringify({ ...data, ...changed })).security()).rejects.toThrow(ApiPayloadError);
  });

  it("keeps setup and verified member IDs distinct and hides the addresses from the directory", async () => {
    const raw = golden("account-mail");
    const directory = JSON.parse(raw);
    expect(await reply(raw).mailDirectory()).toEqual(directory);
    for (const invalid of [{ verified: directory.setup }, { setup: ["bad id"] }, { addresses: [] }]) {
      await expect(reply(JSON.stringify({ ...directory, ...invalid })).mailDirectory()).rejects.toThrow(ApiPayloadError);
    }
  });

  it("resends separately from account or invitation creation and rejects invented delivery states", async () => {
    const calls: string[] = [];
    const api = accountAccessApi(async (path, method) => {
      calls.push(method + " " + path);
      return path.startsWith("session/") ? golden("account-action") : golden("mail-delivery");
    });
    const member = JSON.parse(golden("account-mail")).setup[0];
    await api.requestRecovery("reader");
    expect(await api.resendSetup(member)).toBe("accepted");
    expect(await api.emailInvitation("inv_reader")).toBe("accepted");
    expect(calls).toEqual(["POST session/recovery/request", "POST accounts/resend", "POST invitations/email"]);
    for (const invalid of ['{"delivery":"opened"}', '{"delivery":"accepted","to":[]}']) {
      await expect(reply(invalid).resendSetup(member)).rejects.toThrow(ApiPayloadError);
    }
    await expect(reply('{"ok":true,"known":true}').requestRecovery("reader")).rejects.toThrow(ApiPayloadError);
  });

  it("reads the private queue strictly and sends only the reviewed ID and account fields", async () => {
    const signal = new AbortController().signal;
    const raw = golden("access-requests");
    const queue = JSON.parse(raw);
    const item = queue.requests[0];
    expect(await reply(raw).accessRequests(signal)).toEqual(queue);
    const legacy = { ...item, display_name: "", reason: "", email: "other@example.test", request_id: "req_" + "b".repeat(32) };
    const mixed = { ...queue, requests: [item, legacy] };
    expect(await reply(JSON.stringify(mixed)).accessRequests(signal)).toEqual(mixed);
    for (const change of [
      { display_name: "\ufeffReader" }, { reason: "Compare.\ufeff" }, { reason: " " },
      { display_name: "R\u0085eader" }, { reason: "First\rSecond" },
      { request_id: "other" }, { created_at: "tomorrow" }, { display_name: " " },
      { email: "no address" }, { email: "a\u0000b@example.test" }, { email: "a@example\u007f.test" },
      { email: "r\u202eobin@example.test" }, { email: "a@\u2066example.test" }, { reason: "bad\u202eorder" }, { reason: "x".repeat(361) }, { room_id: "extra" },
    ]) await expect(reply(JSON.stringify({ ...queue, requests: [{ ...item, ...change }] }))
      .accessRequests(signal)).rejects.toThrow(ApiPayloadError);
    for (const items of [[item, item], [item, { ...item, request_id: "req_" + "b".repeat(32) }]]) {
      await expect(reply(JSON.stringify({ ...queue, requests: items })).accessRequests(signal)).rejects.toThrow(ApiPayloadError);
    }
    const calls: unknown[] = [];
    const api = accountAccessApi(async (path, method, data) => {
      calls.push({ path, method, data });
      return path.endsWith("approve") ? golden("mail-delivery") : golden("account-action");
    });
    const decision = { request_id: item.request_id, username: "robin", display_name: item.display_name };
    expect(await api.approveRequest(decision)).toBe("accepted");
    await api.declineRequest(item.request_id);
    expect(calls).toEqual([
      { path: "accounts/requests/approve", method: "POST", data: decision },
      { path: "accounts/requests/decline", method: "POST", data: { request_id: item.request_id } },
    ]);
  });

  it("validates the server's public options before invoking a device", async () => {
    const challenge = { challenge: "a".repeat(43), flow_id: "flow_" + "a".repeat(32), rp_id: location.hostname };
    const signal = new AbortController().signal;
    for (const invalid of [{ rp_id: "another.example.test" }, { extra: true }, { challenge: "" }]) {
      await expect(reply(JSON.stringify({ ...challenge, ...invalid })).signInWithPasskey(signal)).rejects.toThrow(ApiPayloadError);
    }
    const creating = JSON.stringify({ ...challenge, user_handle: "b".repeat(43), username: "reader",
      display_name: "Reader", algorithms: [-7, -8], exclude_ids: [] });
    for (const invalid of ["[-9]", "[-8,-8]", "[-7.000000000000000001]", "[-8e0]", "[]"]) {
      await expect(reply(creating.replace("[-7,-8]", invalid)).registerPasskey({ label: "Device" }, signal))
        .rejects.toThrow(ApiPayloadError);
    }
  });

  it("explains device cancellation without exposing platform diagnostics", () => {
    expect(passkeyError(new DOMException("private", "AbortError"))).toContain("canceled");
    expect(passkeyError(new DOMException("private", "NotAllowedError"))).toContain("timed out");
    expect(passkeyError(new DOMException("private", "InvalidStateError"))).toContain("already");
    expect(passkeyError(new Error("private"))).not.toContain("private");
  });
});

describe("managed test bed", () => {
  const signal = new AbortController().signal;
  it("keeps the owner-only flag opt-in and rejects malformed flags", async () => {
    const security = JSON.parse(golden("account-security"));
    const enabled = { ...security, test_bed: true };
    expect(await reply(JSON.stringify(enabled)).security()).toEqual(enabled);
    for (const test_bed of [false, "true", null, 1]) {
      await expect(reply(JSON.stringify({ ...security, test_bed })).security()).rejects.toThrow(ApiPayloadError);
    }
  });

  it("only displays the exact scoped counts and revision", async () => {
    const raw = golden("test-bed-preview");
    expect(await reply(raw).testBedPreview(signal)).toEqual(JSON.parse(raw));
    for (const invalid of [
      ...["-1", "1.00000000000000001", "1e-1", "4294967296", "9007199254740993", "null", '"1"'].map(number => raw.replace('"rooms": 3', '"rooms": ' + number)),
      raw.replace('"busy": false', '"busy": 0'),
      raw.replace('"busy": false', '"busy": false, "busy": true'),
      raw.replace('"busy": false', '"busy": false, "current": true'),
      raw.replace("aabb", "~~~~"), raw.replace('  "drafts": 1,', ""), raw + " ".repeat(513),
    ]) await expect(reply(invalid).testBedPreview(signal)).rejects.toThrow(ApiPayloadError);
  });

  it("only sends the selected action after an explicit request and requires an acknowledgement", async () => {
    const request = JSON.parse(golden("test-bed-reset"));
    const calls: string[] = [];
    const api = accountAccessApi(async (path, method, data) => {
      calls.push(method + " " + path);
      if (method === "GET") {
        expect(data).toBeUndefined();
        return golden("test-bed-preview");
      }
      expect(data).toEqual(request);
      return golden("account-action");
    });
    await api.testBedPreview(signal);
    expect(calls).toEqual(["GET accounts/test-bed"]);
    await api.resetTestBed(request, signal);
    expect(calls).toEqual(["GET accounts/test-bed", "POST accounts/test-bed"]);
    for (const receipt of ['{"ok":true,"ok":true}', '{"ok":false}', '{"ok":true,"complete":true}']) {
      await expect(reply(receipt).resetTestBed(request, signal)).rejects.toThrow(ApiPayloadError);
    }
  });
});
