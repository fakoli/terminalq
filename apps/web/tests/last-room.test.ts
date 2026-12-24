import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { useLastRoom } from "../src/hooks/useLastRoom";

const preferences = {
  principal_id: "prn_owner_human",
  last_selected_room_id: "room_night_wire",
  last_selected_status: "available",
  unavailable_notice: null,
  revision: 3,
  updated_at: "2026-01-15T14:30:00Z",
};

const snapshot = {
  room: {
    room_id: "room_night_wire",
    title: "Night Wire",
    profile: "night_wire",
  },
  revision: 7,
  contributions: [],
  artifacts: [
    {
      artifact_id: "brief_0001",
      room_id: "room_night_wire",
      kind: "briefing",
      lede: "Saved briefing, returned without regeneration.",
    },
  ],
  evidence: [
    {
      evidence_id: "evd_filing_001",
      room_id: "room_night_wire",
      excerpt: "Saved evidence.",
    },
  ],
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
      lede: "Saved briefing, returned without regeneration.",
    });
    expect(result.current.snapshot?.evidence[0]).toMatchObject({
      evidence_id: "evd_filing_001",
      excerpt: "Saved evidence.",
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

  it("rejects a cross-room or malformed snapshot and clears protected content", async () => {
    stubFetch(
      jsonResponse(preferences),
      jsonResponse({
        ...snapshot,
        room: { ...snapshot.room, room_id: "room_private" },
      }),
    );

    const { result } = renderHook(() => useLastRoom());

    await waitFor(() => expect(result.current.status).toBe("error"));
    expect(result.current).toEqual({
      status: "error",
      roomId: null,
      snapshot: null,
      notice: "The saved room could not be restored.",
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
