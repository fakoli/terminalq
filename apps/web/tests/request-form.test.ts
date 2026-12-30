import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { runInNewContext } from "node:vm";
import { waitFor } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";

const site = resolve("../../website/public/request-access");
const html = readFileSync(resolve(site, "index.html"), "utf8");
const handler = readFileSync(resolve(site, "form.js"), "utf8");
const sample = { display_name: "Reader", email: "reader@example.test", reason: "Check the filing." };
const json = { "Content-Type": "application/json; charset=utf-8" };

afterEach(() => {
  document.body.replaceChildren();
  document.title = "";
});

// Exercise the actual static page in isolation, without any network or application session.
async function submit(response: Response, moveFocus = false) {
  document.body.innerHTML = new DOMParser().parseFromString(html, "text/html").body.innerHTML;
  runInNewContext(handler, { document, FormData, AbortSignal, TextDecoder, fetch: async () => response });
  const form = document.querySelector("form")!;
  const submit = form.querySelector("button")!;
  for (const [field, text] of Object.entries(sample)) {
    (form.elements.namedItem(field) as HTMLInputElement | HTMLTextAreaElement).value = text;
  }
  submit.focus();
  form.requestSubmit();
  // Browsers blur disabled buttons. A visitor may then move on before the reply.
  submit.blur();
  if (moveFocus) form.querySelector("textarea")!.focus();
  await waitFor(() => expect(submit.disabled).toBe(false));
  return form;
}

it.each([400, 503])("returns lost focus after HTTP %d, but keeps a visitor’s newer focus", async (status) => {
  const form = await submit(new Response(null, { status }));
  expect(document.activeElement).toBe(form.querySelector("button"));
  expect(Object.fromEntries(new FormData(form))).toEqual(sample);
  const moved = await submit(new Response(null, { status }), true);
  expect(document.activeElement).toBe(moved.querySelector("textarea"));
});

it.each([
  '{"ok":true,"extra":0}', '{"ok":false,"ok":true}', '{"ok":true,"ok":true}',
  '{"ok":true,"\\u006fk":true}', '{"ok":"true"}', '{"ok":false}', "null", '{"ok":true}{}',
  '{"ok":true}'.padEnd(129), '{"ok":true',
])("keeps the inquiry after an uncertain receipt %#", async (body) => {
  const form = await submit(new Response(body, { headers: json }));
  expect(document.getElementById("problem")?.hidden).toBe(false);
  expect(document.activeElement).toBe(form.querySelector("button"));
  expect(form.closest<HTMLElement>(".entry")?.hidden).toBe(false);
  expect(Object.fromEntries(new FormData(form))).toEqual(sample);
});

it("stops reading an oversized stream and keeps all fields for retry", async () => {
  let canceled = false;
  const body = new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode('{"ok":true}'));
      controller.enqueue(new Uint8Array(118).fill(32));
    },
    cancel() { canceled = true; },
  });
  const form = await submit(new Response(body, { headers: json }));
  expect(canceled).toBe(true);
  expect(Object.fromEntries(new FormData(form))).toEqual(sample);
});

it("clears fields and focuses the receipt only after a valid single acknowledgment", async () => {
  const body = readFileSync(resolve("../../contracts/examples/account-action.json"), "utf8");
  const form = await submit(new Response(body, { headers: json }));
  expect(form.closest<HTMLElement>(".entry")?.hidden).toBe(true);
  expect([...new FormData(form).values()]).toEqual(["", "", ""]);
  expect(document.activeElement).toBe(document.querySelector("h1"));
});
