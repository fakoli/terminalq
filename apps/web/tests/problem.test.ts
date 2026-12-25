import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it, vi } from "vitest";

import {
  ApiPayloadError,
  ApiProblemError,
  ApiResponseError,
  PROBLEM_MEDIA_TYPE,
  createApiClient,
  createPendingInputController,
  isApiProblemError,
  isConflictProblemError,
  isSafeProblemText,
  isValidationProblemError,
  parseProblemResponse,
  parseProblemText,
  type KnownProblem,
  type PreferencesUpdate,
  type ProblemVariantName,
  type SubmissionRequest,
} from "../src/api/client";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const PROBLEM_EXAMPLE_PATH = resolve(REPO_ROOT, "contracts/examples/problem.json");
const SUBMISSION_EXAMPLE_PATH = resolve(REPO_ROOT, "contracts/examples/submission.json");
const PREFERENCES_EXAMPLE_PATH = resolve(REPO_ROOT, "contracts/examples/preferences.json");

function problemResponse(body: unknown, status: number, contentType = PROBLEM_MEDIA_TYPE): Response {
  return new Response(typeof body === "string" ? body : JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": contentType,
      "Cache-Control": "no-store",
    },
  });
}

describe("RFC 9457 typed browser problem errors", () => {
  const allVariants: readonly {
    readonly variant: ProblemVariantName;
    readonly problem: KnownProblem;
  }[] = [
    {
      variant: "ValidationProblem",
      problem: {
        type: "https://terminalq.local/problems/validation-error",
        title: "Validation failed",
        status: 400,
        detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
        code: "validation_error",
        instance: "/api/v1/rooms/room_night_wire/submissions",
        errors: [
          {
            field: "prompt",
            code: "required",
            message: "prompt is required",
          },
        ],
      },
    },
    {
      variant: "UnauthorizedProblem",
      problem: {
        type: "https://terminalq.local/problems/unauthorized",
        title: "Unauthorized",
        status: 401,
        detail: "A valid application session is required.",
        code: "unauthorized",
        instance: "/api/v1/rooms",
      },
    },
    {
      variant: "BootstrapUnauthorizedProblem",
      problem: {
        type: "https://terminalq.local/problems/bootstrap-unauthorized",
        title: "Unauthorized",
        status: 401,
        detail: "Bootstrap exchange failed; no credential was issued.",
        code: "invalid_bootstrap_secret",
        instance: "/api/v1/session/bootstrap",
      },
    },
    {
      variant: "ForbiddenProblem",
      problem: {
        type: "https://terminalq.local/problems/forbidden",
        title: "Forbidden",
        status: 403,
        detail: "Request host, origin or authorization is not permitted.",
        code: "forbidden_origin",
        instance: "/api/v1/rooms",
      },
    },
    {
      variant: "NotFoundProblem",
      problem: {
        type: "https://terminalq.local/problems/not-found",
        title: "Not found",
        status: 404,
        detail: "The requested resource is not available.",
        code: "room_not_found",
        instance: "/api/v1/rooms/room_night_wire/snapshot",
      },
    },
    {
      variant: "SubmissionConflictProblem",
      problem: {
        type: "https://terminalq.local/problems/submission-conflict",
        title: "Conflict",
        status: 409,
        detail: "The submission could not be accepted because of a conflict.",
        code: "conflicting_idempotency_key",
        instance: "/api/v1/rooms/room_night_wire/submissions",
      },
    },
    {
      variant: "StaleRevisionConflictProblem",
      problem: {
        type: "https://terminalq.local/problems/stale-revision-conflict",
        title: "Conflict",
        status: 409,
        detail: "The preferences revision is stale.",
        code: "stale_revision",
        instance: "/api/v1/preferences",
      },
    },
    {
      variant: "InternalProblem",
      problem: {
        type: "https://terminalq.local/problems/internal-error",
        title: "Internal error",
        status: 500,
        detail: "An internal error occurred.",
        code: "internal_error",
        instance: "/api/v1/rooms",
      },
    },
    {
      variant: "UnavailableProblem",
      problem: {
        type: "https://terminalq.local/problems/unavailable",
        title: "Service unavailable",
        status: 503,
        detail: "The store is temporarily unavailable.",
        code: "store_unavailable",
        instance: "/api/v1/preferences",
      },
    },
  ];

  it.each(allVariants)(
    "raises a typed ApiProblemError for $variant ($problem.status / $problem.code)",
    async ({ variant, problem }) => {
      const client = createApiClient({
        baseUrl: "http://127.0.0.1:7313/api/v1",
        fetchImplementation: async () =>
          problemResponse(problem, problem.status, "application/problem+json; charset=utf-8"),
      });

      let caught: unknown;
      try {
        await client.listRooms();
      } catch (error) {
        caught = error;
      }

      expect(isApiProblemError(caught)).toBe(true);
      expect(caught).toBeInstanceOf(ApiProblemError);
      expect(caught).toBeInstanceOf(ApiResponseError);
      if (!isApiProblemError(caught)) {
        throw new Error("Expected ApiProblemError");
      }
      expect(caught.variant).toBe(variant);
      expect(caught.status).toBe(problem.status);
      expect(caught.problemType).toBe(problem.type);
      expect(caught.title).toBe(problem.title);
      expect(caught.detail).toBe(problem.detail);
      expect(caught.code).toBe(problem.code);
      expect(caught.instance).toBe(problem.instance);
      expect(caught.message).toBe(problem.detail);
      expect(caught.problem).toEqual(problem);
      expect(isValidationProblemError(caught)).toBe(variant === "ValidationProblem");
      expect(isConflictProblemError(caught)).toBe(
        variant === "SubmissionConflictProblem" || variant === "StaleRevisionConflictProblem",
      );
      if (isValidationProblemError(caught)) {
        expect(caught.errors).toHaveLength(1);
        expect(caught.errors[0]).toEqual({
          field: "prompt",
          code: "required",
          message: "prompt is required",
        });
      } else {
        expect(caught.errors).toEqual([]);
      }
    },
  );

  it("parses the golden contracts/examples/problem.json fixture into a typed ValidationProblem", async () => {
    const goldenRaw = readFileSync(PROBLEM_EXAMPLE_PATH, "utf8");
    const parsed = parseProblemText(goldenRaw, 400);
    expect(parsed.status).toBe(400);
    expect(parsed.code).toBe("validation_error");

    const error = await parseProblemResponse(problemResponse(goldenRaw, 400));
    expect(isValidationProblemError(error)).toBe(true);
    if (isValidationProblemError(error)) {
      expect(error.errors).toEqual([
        {
          field: "prompt",
          code: "required",
          message: "prompt is required",
        },
      ]);
      expect(error.instance).toBe("/api/v1/rooms/room_night_wire/submissions");
    }
  });

  it("falls back to ApiResponseError without leaking raw body when Content-Type is not application/problem+json", async () => {
    const sensitiveBody = "upstream secret-sentinel-999 html error page";
    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () =>
        new Response(sensitiveBody, {
          status: 502,
          headers: { "Content-Type": "text/plain" },
        }),
    });

    let caught: unknown;
    try {
      await client.listRooms();
    } catch (error) {
      caught = error;
    }

    expect(caught).toBeInstanceOf(ApiResponseError);
    expect(isApiProblemError(caught)).toBe(false);
    expect((caught as ApiResponseError).status).toBe(502);
    expect((caught as ApiResponseError).message).not.toContain("secret-sentinel-999");
  });

  it("fails closed with ApiPayloadError on contract-violating or sensitive-echoing problem payloads", async () => {
    const baseUnauthorized = {
      type: "https://terminalq.local/problems/unauthorized",
      title: "Unauthorized",
      status: 401,
      detail: "A valid application session is required.",
      code: "unauthorized",
      instance: "/api/v1/rooms",
    };

    const malformedCases: readonly {
      readonly label: string;
      readonly status: number;
      readonly raw: string;
    }[] = [
      {
        label: "HTTP status mismatch",
        status: 403,
        raw: JSON.stringify(baseUnauthorized),
      },
      {
        label: "unexpected errors array on non-validation problem",
        status: 401,
        raw: JSON.stringify({ ...baseUnauthorized, errors: [] }),
      },
      {
        label: "undeclared additional property",
        status: 401,
        raw: JSON.stringify({ ...baseUnauthorized, debug_trace: "secret-leak" }),
      },
      {
        label: "duplicate JSON key",
        status: 401,
        raw: '{"type":"https://terminalq.local/problems/unauthorized","title":"Unauthorized","status":401,"detail":"A valid application session is required.","code":"unauthorized","code":"unauthorized","instance":"/api/v1/rooms"}',
      },
      {
        label: "cross-variant code",
        status: 401,
        raw: JSON.stringify({ ...baseUnauthorized, code: "invalid_bootstrap_secret" }),
      },
      {
        label: "empty validation errors array",
        status: 400,
        raw: JSON.stringify({
          type: "https://terminalq.local/problems/validation-error",
          title: "Validation failed",
          status: 400,
          detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
          code: "validation_error",
          instance: "/api/v1/preferences",
          errors: [],
        }),
      },
      {
        label: "validation message echoing sensitive keyword",
        status: 400,
        raw: JSON.stringify({
          type: "https://terminalq.local/problems/validation-error",
          title: "Validation failed",
          status: 400,
          detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
          code: "validation_error",
          instance: "/api/v1/preferences",
          errors: [
            {
              field: "secret",
              code: "invalid_length",
              message: "The secret was too short",
            },
          ],
        }),
      },
      {
        label: "validation message echoing submitted value phrase",
        status: 400,
        raw: JSON.stringify({
          type: "https://terminalq.local/problems/validation-error",
          title: "Validation failed",
          status: 400,
          detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
          code: "validation_error",
          instance: "/api/v1/preferences",
          errors: [
            {
              field: "prompt",
              code: "invalid",
              message: "submitted   value leaked-user-input",
            },
          ],
        }),
      },
      {
        label: "path traversal instance",
        status: 401,
        raw: JSON.stringify({ ...baseUnauthorized, instance: "/api/v1/rooms/../admin" }),
      },
      {
        label: "fractional status that rounds to integer in float64",
        status: 400,
        raw: '{"type":"https://terminalq.local/problems/validation-error","title":"Validation failed","status":400.000000000000000001,"detail":"Request validation failed; field identifiers and safe messages are listed in errors.","code":"validation_error","instance":"/api/v1/preferences","errors":[{"field":"prompt","code":"required","message":"prompt is required"}]}',
      },
      {
        label: "invalid JSON body",
        status: 500,
        raw: "{not-json",
      },
    ];

    for (const testCase of malformedCases) {
      const result = parseProblemResponse(problemResponse(testCase.raw, testCase.status));
      await expect(result, testCase.label).rejects.toBeInstanceOf(ApiPayloadError);
      await expect(result, testCase.label).rejects.not.toThrow("secret-leak");
      await expect(result, testCase.label).rejects.not.toThrow("leaked-user-input");
    }
  });

  it("enforces streaming byte bounds and preserves AbortError while reading problem responses", async () => {
    const cancel = vi.fn();
    const oversizedResponse = {
      ok: false,
      status: 400,
      headers: new Headers({ "Content-Type": PROBLEM_MEDIA_TYPE }),
      body: {
        getReader() {
          return {
            read: async () => ({
              done: false,
              value: new Uint8Array(64 * 1024 + 1),
            }),
            cancel: async () => {
              cancel();
            },
          };
        },
      },
      text: async () => {
        throw new Error("must not buffer oversized stream");
      },
    } as unknown as Response;

    await expect(parseProblemResponse(oversizedResponse)).rejects.toBeInstanceOf(ApiPayloadError);
    expect(cancel).toHaveBeenCalledTimes(1);

    const abortError = new DOMException("The request was aborted", "AbortError");
    const abortedResponse = {
      ok: false,
      status: 500,
      headers: new Headers({ "Content-Type": PROBLEM_MEDIA_TYPE }),
      text: async () => {
        throw abortError;
      },
    } as unknown as Response;

    await expect(parseProblemResponse(abortedResponse)).rejects.toBe(abortError);
  });

  it("enforces safe-text invariants on problem messages", () => {
    expect(isSafeProblemText("prompt is required")).toBe(true);
    expect(isSafeProblemText("é".repeat(240), 240)).toBe(true);
    expect(isSafeProblemText("é".repeat(241), 240)).toBe(false);
    expect(isSafeProblemText("")).toBe(false);
    expect(isSafeProblemText("bad TOKEN value")).toBe(false);
    expect(isSafeProblemText("invalid password")).toBe(false);
    expect(isSafeProblemText("bad Cookie header")).toBe(false);
    expect(isSafeProblemText("Bearer auth missing")).toBe(false);
    expect(isSafeProblemText("value\u00A0was 123")).toBe(false);
    expect(isSafeProblemText("line1\nline2")).toBe(false);
  });
});

describe("pending user input preservation on conflict problems", () => {
  it("raises a typed SubmissionConflictProblem and preserves the pending submission draft until a retry succeeds", async () => {
    const goldenSubmission = readFileSync(SUBMISSION_EXAMPLE_PATH, "utf8");
    let attempt = 0;

    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () => {
        attempt += 1;
        if (attempt === 1) {
          return problemResponse(
            {
              type: "https://terminalq.local/problems/submission-conflict",
              title: "Conflict",
              status: 409,
              detail: "The submission could not be accepted because of a conflict.",
              code: "stale_revision",
              instance: "/api/v1/rooms/room_night_wire/submissions",
            },
            409,
          );
        }
        return new Response(goldenSubmission, {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      },
    });

    const initialDraft: SubmissionRequest = {
      prompt: "Compare single-name concentration against the demonstration mandate.",
      idempotency_key: "sub_conflict_retry_001",
      expected_revision: 6,
    };
    const controller = createPendingInputController<SubmissionRequest>(initialDraft);

    let caught: unknown;
    try {
      await controller.submit((draft) => client.createSubmission("room_night_wire", draft));
    } catch (error) {
      caught = error;
    }

    expect(isConflictProblemError(caught)).toBe(true);
    if (!isConflictProblemError(caught)) {
      throw new Error("Expected conflict ApiProblemError");
    }
    expect(caught.variant).toBe("SubmissionConflictProblem");
    expect(caught.code).toBe("stale_revision");

    const afterConflict = controller.getState();
    expect(afterConflict.hasConflict).toBe(true);
    expect(afterConflict.submitting).toBe(false);
    expect(afterConflict.lastProblem).toBe(caught);
    expect(afterConflict.pendingInput).toEqual(initialDraft);

    // Retry with refreshed revision while preserving the user's prompt text verbatim.
    controller.setPendingInput({
      ...afterConflict.pendingInput!,
      expected_revision: 7,
    });
    const result = await controller.submit((draft) =>
      client.createSubmission("room_night_wire", draft),
    );
    expect(result.submission_id).toBe("sub_demo_001");
    expect(result.revision).toBe(7);

    const afterSuccess = controller.getState();
    expect(afterSuccess.pendingInput).toBeNull();
    expect(afterSuccess.lastProblem).toBeNull();
    expect(afterSuccess.hasConflict).toBe(false);
  });

  it("raises a typed StaleRevisionConflictProblem and preserves pending preference selection", async () => {
    const goldenPreferences = readFileSync(PREFERENCES_EXAMPLE_PATH, "utf8");
    let attempt = 0;

    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () => {
        attempt += 1;
        if (attempt === 1) {
          return problemResponse(
            {
              type: "https://terminalq.local/problems/stale-revision-conflict",
              title: "Conflict",
              status: 409,
              detail: "The preferences revision is stale.",
              code: "stale_revision",
              instance: "/api/v1/preferences",
            },
            409,
          );
        }
        return new Response(goldenPreferences, {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      },
    });

    const pendingUpdate: PreferencesUpdate = {
      last_selected_room_id: "room_night_wire",
      expected_revision: 2,
    };
    const controller = createPendingInputController<PreferencesUpdate>(pendingUpdate);

    await expect(
      controller.submit((update) => client.updatePreferences(update)),
    ).rejects.toSatisfy((error: unknown) => {
      return (
        isConflictProblemError(error) &&
        error.variant === "StaleRevisionConflictProblem" &&
        error.code === "stale_revision"
      );
    });

    const stateAfterConflict = controller.getState();
    expect(stateAfterConflict.hasConflict).toBe(true);
    expect(stateAfterConflict.pendingInput).toEqual(pendingUpdate);

    controller.setPendingInput({
      last_selected_room_id: stateAfterConflict.pendingInput!.last_selected_room_id,
      expected_revision: 3,
    });
    const updated = await controller.submit((update) => client.updatePreferences(update));
    expect(updated.revision).toBe(3);
    expect(controller.getState().pendingInput).toBeNull();
  });

  it("preserves newer user edits made while a failing or succeeding request is in flight", async () => {
    let resolveFetch!: (response: Response) => void;
    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: () =>
        new Promise<Response>((resolveResponse) => {
          resolveFetch = resolveResponse;
        }),
    });

    const controller = createPendingInputController<SubmissionRequest>({
      prompt: "First draft prompt",
      idempotency_key: "sub_inflight_001",
      expected_revision: 5,
    });

    const pendingSubmit = controller.submit((draft) =>
      client.createSubmission("room_night_wire", draft),
    );
    expect(controller.getState().submitting).toBe(true);

    const newerDraft: SubmissionRequest = {
      prompt: "Updated prompt typed while first request was in flight",
      idempotency_key: "sub_inflight_002",
      expected_revision: 6,
    };
    controller.setPendingInput(newerDraft);

    resolveFetch(
      problemResponse(
        {
          type: "https://terminalq.local/problems/submission-conflict",
          title: "Conflict",
          status: 409,
          detail: "The submission could not be accepted because of a conflict.",
          code: "conflicting_idempotency_key",
          instance: "/api/v1/rooms/room_night_wire/submissions",
        },
        409,
      ),
    );

    await expect(pendingSubmit).rejects.toBeInstanceOf(ApiProblemError);
    expect(controller.getState().pendingInput).toEqual(newerDraft);
    expect(controller.getState().hasConflict).toBe(true);
  });

  it("rejects invalid room identifiers client-side without echoing them", async () => {
    const fetchMock = vi.fn();
    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: fetchMock,
    });

    const badRoomId = "../secret-room-id";
    await expect(
      client.createSubmission(badRoomId, {
        prompt: "Check portfolio",
        idempotency_key: "sub_invalid_room_001",
      }),
    ).rejects.toThrow("Invalid room identifier");
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("clears stale lastProblem and hasConflict when a subsequent retry fails with a non-problem error", async () => {
    const controller = createPendingInputController<SubmissionRequest>({
      prompt: "Retry after transient conflict",
      idempotency_key: "sub_non_problem_retry_001",
      expected_revision: 4,
    });

    const conflictClient = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () =>
        problemResponse(
          {
            type: "https://terminalq.local/problems/submission-conflict",
            title: "Conflict",
            status: 409,
            detail: "The submission could not be accepted because of a conflict.",
            code: "stale_revision",
            instance: "/api/v1/rooms/room_night_wire/submissions",
          },
          409,
        ),
    });

    await expect(
      controller.submit((draft) => conflictClient.createSubmission("room_night_wire", draft)),
    ).rejects.toBeInstanceOf(ApiProblemError);
    expect(controller.getState().hasConflict).toBe(true);
    expect(controller.getState().lastProblem).not.toBeNull();

    const networkError = new TypeError("Failed to fetch");
    await expect(
      controller.submit(async () => {
        throw networkError;
      }),
    ).rejects.toBe(networkError);

    const stateAfterNetworkError = controller.getState();
    expect(stateAfterNetworkError.hasConflict).toBe(false);
    expect(stateAfterNetworkError.lastProblem).toBeNull();
    expect(stateAfterNetworkError.pendingInput?.prompt).toBe("Retry after transient conflict");
  });

  it("preserves pendingInput when an earlier overlapping submit resolves before a newer conflicting submit rejects", async () => {
    const goldenSubmission = readFileSync(SUBMISSION_EXAMPLE_PATH, "utf8");
    const pendingResolvers: Array<(response: Response) => void> = [];

    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: () =>
        new Promise<Response>((resolveResponse) => {
          pendingResolvers.push(resolveResponse);
        }),
    });

    const draft: SubmissionRequest = {
      prompt: "Overlapping submit draft must stay intact",
      idempotency_key: "sub_overlap_001",
      expected_revision: 5,
    };
    const controller = createPendingInputController<SubmissionRequest>(draft);

    const firstAttempt = controller.submit((input) =>
      client.createSubmission("room_night_wire", input),
    );
    const secondAttempt = controller.submit((input) =>
      client.createSubmission("room_night_wire", input),
    );

    pendingResolvers[0]!(
      new Response(goldenSubmission, {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );
    await firstAttempt;
    expect(controller.getState().pendingInput).toEqual(draft);
    expect(controller.getState().submitting).toBe(true);

    pendingResolvers[1]!(
      problemResponse(
        {
          type: "https://terminalq.local/problems/submission-conflict",
          title: "Conflict",
          status: 409,
          detail: "The submission could not be accepted because of a conflict.",
          code: "stale_revision",
          instance: "/api/v1/rooms/room_night_wire/submissions",
        },
        409,
      ),
    );
    await expect(secondAttempt).rejects.toBeInstanceOf(ApiProblemError);

    const finalState = controller.getState();
    expect(finalState.submitting).toBe(false);
    expect(finalState.hasConflict).toBe(true);
    expect(finalState.pendingInput).toEqual(draft);
  });

  it("normalizes -0 revision to +0 and enforces parseProblemResponse status guards", async () => {
    const preferencesRaw = readFileSync(PREFERENCES_EXAMPLE_PATH, "utf8").replace(
      '"revision": 3',
      '"revision": -0',
    );
    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () =>
        new Response(preferencesRaw, {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
    });

    const updated = await client.updatePreferences({ last_selected_room_id: "room_night_wire" });
    expect(Object.is(updated.revision, 0)).toBe(true);

    const redirectError = await parseProblemResponse(
      new Response("", { status: 302, headers: { "Content-Type": "text/plain" } }),
    );
    expect(redirectError).toBeInstanceOf(ApiResponseError);
    expect(isApiProblemError(redirectError)).toBe(false);
    expect(redirectError.status).toBe(302);

    await expect(
      parseProblemResponse({
        status: Number.NaN,
        headers: new Headers({ "Content-Type": "text/plain" }),
      } as unknown as Response),
    ).rejects.toBeInstanceOf(ApiPayloadError);

    await expect(
      parseProblemResponse(problemResponse("{}", 200, PROBLEM_MEDIA_TYPE)),
    ).rejects.toBeInstanceOf(ApiPayloadError);
  });
});
