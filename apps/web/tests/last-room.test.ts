import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import snapshot from "../../../contracts/examples/room-snapshot.json";
import { useLastRoom } from "../src/hooks/useLastRoom";

const preferences = {
  principal_id: "prn_owner_human",
  last_selected_room_id: "room_night_wire",
  last_selected_status: "available",
  unavailable_notice: null,
  revision: 3,
  updated_at: "2026-01-15T14:30:00Z",
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function stubFetch(...responses: Array<Response | Error>) {
  const fetchMock = vi.fn<typeof fetch>();
  for (const response of responses) {
    if (response instanceof Error) {
      fetchMock.mockRejectedValueOnce(response);
    } else {
      fetchMock.mockResolvedValueOnce(response);
    }
  }
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

function withUndeclaredField(path: Array<string | number>): unknown {
  const malformed: unknown = structuredClone(snapshot);
  let target = malformed;
  for (const segment of path) {
    if (typeof segment === "number" && Array.isArray(target)) {
      target = target[segment];
    } else if (typeof segment === "string" && typeof target === "object" && target !== null) {
      target = (target as Record<string, unknown>)[segment];
    } else {
      throw new Error(`invalid fixture path: ${path.join(".")}`);
    }
  }
  if (typeof target !== "object" || target === null || Array.isArray(target)) {
    throw new Error(`fixture target is not an object: ${path.join(".")}`);
  }
  (target as Record<string, unknown>).private_content = "must not cross the validation boundary";
  return malformed;
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("useLastRoom", () => {
  it("restores the authorized snapshot verbatim with authenticated GET requests", async () => {
    const fetchMock = stubFetch(jsonResponse(preferences), jsonResponse(snapshot));

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("ready"));
    expect(result.current).toEqual({
      status: "ready",
      roomId: "room_night_wire",
      snapshot,
      notice: null,
    });
    expect(result.current.snapshot?.artifacts[0]).toMatchObject({
      artifact_id: "brief_0001",
      lede: "Synthetic evidence supports a measured watch posture while concentration remains within the demonstration mandate.",
    });
    expect(result.current.snapshot?.evidence[0]).toMatchObject({
      evidence_id: "evd_filing_001",
      excerpt: "Deterministic fixture excerpt showing stable synthetic revenue and margins.",
    });
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock).toHaveBeenNthCalledWith(
      1,
      "/api/v1/preferences",
      expect.objectContaining({ method: "GET", credentials: "same-origin" }),
    );
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      "/api/v1/rooms/room_night_wire/snapshot",
      expect.objectContaining({ method: "GET", credentials: "same-origin" }),
    );
  });

  it("uses the safe server notice and never requests protected room content when unavailable", async () => {
    const fetchMock = stubFetch(
      jsonResponse({
        ...preferences,
        last_selected_status: "unavailable",
        unavailable_notice: "The saved room is no longer available.",
      }),
    );

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current).toEqual({
      status: "unavailable",
      roomId: null,
      snapshot: null,
      notice: "The saved room is no longer available.",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("rejects an unavailable preference with an invalid saved room identifier", async () => {
    const fetchMock = stubFetch(
      jsonResponse({
        ...preferences,
        last_selected_room_id: "../private-room",
        last_selected_status: "unavailable",
        unavailable_notice: "Malformed contract notice must not be trusted.",
      }),
    );

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current).toEqual({
      status: "unavailable",
      roomId: null,
      snapshot: null,
      notice: "The saved room is no longer available.",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["principal identifier", { ...preferences, principal_id: undefined }],
    ["selected room identifier", { ...preferences, last_selected_room_id: undefined }],
    ["selection status", { ...preferences, last_selected_status: undefined }],
    ["unavailable notice", { ...preferences, unavailable_notice: undefined }],
    ["revision", { ...preferences, revision: "3" }],
    ["updated timestamp", { ...preferences, updated_at: "not-a-timestamp" }],
    ["undeclared field", { ...preferences, private_content: "must not be accepted" }],
  ])("rejects preferences with a missing or corrupt %s", async (_field, corruptPreferences) => {
    const fetchMock = stubFetch(jsonResponse(corruptPreferences));

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("error"));
    expect(result.current).toEqual({
      status: "error",
      roomId: null,
      snapshot: null,
      notice: "The saved room could not be restored.",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("returns an empty state when no room is selected", async () => {
    const fetchMock = stubFetch(
      jsonResponse({
        ...preferences,
        last_selected_room_id: null,
        last_selected_status: "none",
      }),
    );

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("empty"));
    expect(result.current).toEqual({
      status: "empty",
      roomId: null,
      snapshot: null,
      notice: null,
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("fails closed without protected content when the session is unauthorized", async () => {
    const fetchMock = stubFetch(jsonResponse({ code: "unauthorized" }, 401));

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unauthorized"));
    expect(result.current).toEqual({
      status: "unauthorized",
      roomId: null,
      snapshot: null,
      notice: "Sign in to reopen your saved room.",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("clears the selected identifier and content when the saved snapshot is inaccessible", async () => {
    const fetchMock = stubFetch(
      jsonResponse(preferences),
      jsonResponse({ code: "not_found" }, 404),
    );

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current).toEqual({
      status: "unavailable",
      roomId: null,
      snapshot: null,
      notice: "The saved room is no longer available.",
    });
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("rejects a cross-room snapshot and clears protected content", async () => {
    stubFetch(
      jsonResponse(preferences),
      jsonResponse({
        ...snapshot,
        room: { ...snapshot.room, room_id: "room_private" },
      }),
    );

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current).toEqual({
      status: "unavailable",
      roomId: null,
      snapshot: null,
      notice: "The saved room is no longer available.",
    });
  });

  it.each([
    ["mode", { ...snapshot, mode: undefined }],
    ["synthetic marker", { ...snapshot, synthetic: undefined }],
    ["revision", { ...snapshot, revision: undefined }],
    ["watermark", { ...snapshot, watermark: undefined }],
    ["participants", { ...snapshot, participants: undefined }],
    ["counts", { ...snapshot, counts: undefined }],
    ["generated timestamp", { ...snapshot, generated_at: undefined }],
  ])("rejects a snapshot without its required %s", async (_field, malformedSnapshot) => {
    stubFetch(jsonResponse(preferences), jsonResponse(malformedSnapshot));

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current).toEqual({
      status: "unavailable",
      roomId: null,
      snapshot: null,
      notice: "The saved room is no longer available.",
    });
  });

  it.each([
    ["null contribution", { ...snapshot, contributions: [null] }],
    ["primitive evidence", { ...snapshot, evidence: [123] }],
    [
      "malformed artifact",
      { ...snapshot, artifacts: [{ room_id: "room_night_wire" }] },
    ],
    [
      "cross-room artifact",
      {
        ...snapshot,
        artifacts: [{ ...snapshot.artifacts[0], room_id: "room_private" }],
      },
    ],
  ])("rejects a snapshot with a %s", async (_case, malformedSnapshot) => {
    stubFetch(jsonResponse(preferences), jsonResponse(malformedSnapshot));

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current).toEqual({
      status: "unavailable",
      roomId: null,
      snapshot: null,
      notice: "The saved room is no longer available.",
    });
  });

  it.each([
    ["snapshot", []],
    ["room", ["room"]],
    ["watermark", ["watermark"]],
    ["participant", ["participants", 0]],
    ["contribution", ["contributions", 0]],
    ["contribution author", ["contributions", 0, "author"]],
    ["briefing artifact", ["artifacts", 0]],
    ["mandate artifact", ["artifacts", 1]],
    ["mandate cap", ["artifacts", 1, "cap"]],
    ["mandate target", ["artifacts", 1, "targets", 0]],
    ["book artifact", ["artifacts", 2]],
    ["book position", ["artifacts", 2, "positions", 0]],
    ["book totals", ["artifacts", 2, "totals"]],
    ["ledger artifact", ["artifacts", 3]],
    ["ledger entry", ["artifacts", 3, "entries", 0]],
    ["verdict artifact", ["artifacts", 4]],
    ["dissent item", ["artifacts", 4, "dissent", 0]],
    ["dissent contributor", ["artifacts", 4, "dissent", 0, "contributor"]],
    ["watchlist artifact", ["artifacts", 5]],
    ["watchlist item", ["artifacts", 5, "items", 0]],
    ["evidence item", ["evidence", 0]],
    ["counts", ["counts"]],
    ["filing", ["filing"]],
    ["filing step", ["filing", "steps", 0]],
  ] as Array<[string, Array<string | number>]>)(
    "rejects an undeclared field on the nested %s contract object",
    async (_case, path) => {
      stubFetch(jsonResponse(preferences), jsonResponse(withUndeclaredField(path)));

      const { result } = renderHook(() => useLastRoom());

      await waitFor(() => expect(result.current.status).toBe("unavailable"));
      expect(result.current).toEqual({
        status: "unavailable",
        roomId: null,
        snapshot: null,
        notice: "The saved room is no longer available.",
      });
    },
  );

  it.each([
    [
      "filed with a scope explanation",
      {
        ...snapshot,
        filing: {
          ...snapshot.filing,
          status: "filed",
          scope_explanation: "Contradictory explanation.",
        },
      },
    ],
    [
      "unsupported without a scope explanation",
      {
        ...snapshot,
        filing: {
          ...snapshot.filing,
          status: "unsupported",
          scope_explanation: null,
        },
      },
    ],
    [
      "unsupported with an empty scope explanation",
      {
        ...snapshot,
        filing: {
          ...snapshot.filing,
          status: "unsupported",
          scope_explanation: "",
        },
      },
    ],
  ])("rejects contradictory filing state: %s", async (_case, malformedSnapshot) => {
    stubFetch(jsonResponse(preferences), jsonResponse(malformedSnapshot));

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("unavailable"));
    expect(result.current).toEqual({
      status: "unavailable",
      roomId: null,
      snapshot: null,
      notice: "The saved room is no longer available.",
    });
  });

  it("fails closed on a network error", async () => {
    stubFetch(new Error("private transport detail"));

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("error"));
    expect(result.current).toEqual({
      status: "error",
      roomId: null,
      snapshot: null,
      notice: "The saved room could not be restored.",
    });
  });
});
