import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  RoomDocumentApiError,
  type DocumentRecord,
  type DocumentUploadRequest,
  type RoomDocumentsApiClient,
} from "../src/api/roomDocuments";
import {
  RoomComposer,
  type ComposerMember,
  type ComposerPolicy,
  type ComposerPreviewTransport,
} from "../src/components/RoomComposer";

afterEach(() => {
  cleanup();
});

const SAMPLE_SHA = "a".repeat(64);

const BASE_POLICY: ComposerPolicy = {
  room_kind: "persistent",
  room_status: "active",
  reply_policy: {
    mode: "explicit_only",
    allow_broadcast: false,
    allow_handoffs: true,
    coordinator_principal_id: null,
  },
  execution_limits: { max_bot_replies_per_message: 3 },
  policy_revision: 1,
  roster_revision: 1,
};

const SHARED_MEMBERS: readonly ComposerMember[] = [
  {
    principal_id: "prn_owner",
    kind: "human",
    display_name: "Owner",
    handle: "@owner",
    room_role: "owner",
    status: "active",
  },
  {
    principal_id: "prn_member",
    kind: "human",
    display_name: "Member",
    handle: "@member",
    room_role: "member",
    status: "active",
  },
];

const NOOP_TRANSPORT: ComposerPreviewTransport = {
  async previewMessage(roomId) {
    return {
      room_id: roomId,
      roster_revision: 1,
      policy_revision: 1,
      addressing_mode: "default_policy",
      audience: [],
      responders: [],
      ambiguous_mentions: [],
      broadcast_bound_exceeded: false,
      display_filter_ignored: true,
      estimated_bot_runs: 0,
    };
  },
  async createMessage() {
    throw new Error("not used in document upload tests");
  },
};

function makeDoc(overrides: Partial<DocumentRecord> = {}): DocumentRecord {
  return {
    document_id: "doc_abc123",
    room_id: "room_docs",
    owner_principal_id: "prn_owner",
    filename: "q3-memo.md",
    mime_type: "text/markdown",
    kind: "markdown",
    scope: "room_shared",
    sha256: SAMPLE_SHA,
    byte_size: 128,
    extraction_status: "extracted",
    unit_count: 1,
    chunk_count: 1,
    license_class: "user_supplied",
    warnings: [],
    created_at: "2027-01-02T12:00:00Z",
    ...overrides,
  };
}

function makeClient(overrides: Partial<RoomDocumentsApiClient> = {}): RoomDocumentsApiClient {
  return {
    list: vi.fn(async () => ({
      room_id: "room_docs",
      items: [],
      vault_used_bytes: 0,
      vault_cap_bytes: 2 * 1024 * 1024 * 1024,
    })),
    upload: vi.fn(async (_roomId, req: DocumentUploadRequest) =>
      makeDoc({
        filename: req.filename,
        mime_type: req.mime_type,
        scope: req.scope,
      }),
    ),
    excerpts: vi.fn(async () => ({
      document_id: "doc_abc123",
      room_id: "room_docs",
      scope: "room_shared" as const,
      filename: "q3-memo.md",
      extraction_status: "extracted" as const,
      license_class: "user_supplied" as const,
      excerpts: [],
    })),
    remove: vi.fn(async (_roomId, documentId) => ({
      document_id: documentId,
      room_id: "room_docs",
      deleted: true,
      blob_unlinked: true,
      vault_used_bytes: 0,
    })),
    ...overrides,
  };
}

describe("RoomComposer document vault upload (T1406)", () => {
  it("hides attach trigger for read-only viewers and renders icon-only tooltip trigger for writers", () => {
    const client = makeClient();
    const { rerender } = render(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Research Desk"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        canAttachDocuments={false}
        documentsClient={client}
      />,
    );
    expect(screen.queryByTestId("composer-attach-btn")).toBeNull();

    rerender(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Research Desk"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        canAttachDocuments
        documentsClient={client}
      />,
    );
    const btn = screen.getByTestId("composer-attach-btn");
    expect(btn.getAttribute("aria-label")).toBe("Attach document");
    expect(btn.getAttribute("data-tooltip")).toContain("Attach document");
    expect(btn.textContent).toBe("");
    // Does not eagerly fetch before the sheet is opened.
    expect(client.list).not.toHaveBeenCalled();
  });

  it("blocks upload until explicit visibility scope is chosen and submits selected scope", async () => {
    const serverItems: DocumentRecord[] = [];
    const upload = vi.fn(async (_roomId: string, req: DocumentUploadRequest) => {
      const created = makeDoc({
        filename: req.filename,
        mime_type: req.mime_type,
        scope: req.scope,
      });
      serverItems.unshift(created);
      return created;
    });
    const client = makeClient({
      list: vi.fn(async () => ({
        room_id: "room_docs",
        items: [...serverItems],
        vault_used_bytes: serverItems.reduce((acc, d) => acc + d.byte_size, 0),
        vault_cap_bytes: 2 * 1024 * 1024 * 1024,
      })),
      upload,
    });

    render(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Shared Desk"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        documentsClient={client}
      />,
    );

    fireEvent.click(screen.getByTestId("composer-attach-btn"));
    await screen.findByTestId("document-upload-sheet");
    expect(screen.getByTestId("document-vault-usage").textContent).toContain("0 B");

    const fileInput = screen.getByLabelText("Document file") as HTMLInputElement;
    const file = new File(["# Q3 Thesis\nMargin expanded.\n"], "q3-memo.md", {
      type: "text/markdown",
    });
    fireEvent.change(fileInput, { target: { files: [file] } });

    const ownerRadio = screen.getByTestId("document-scope-owner-private") as HTMLInputElement;
    const sharedRadio = screen.getByTestId("document-scope-room-shared") as HTMLInputElement;
    const submitBtn = screen.getByTestId("document-upload-submit") as HTMLButtonElement;

    // Neither scope is pre-selected, and upload stays disabled.
    expect(ownerRadio.checked).toBe(false);
    expect(sharedRadio.checked).toBe(false);
    expect(submitBtn.disabled).toBe(true);

    fireEvent.click(sharedRadio);
    expect(submitBtn.disabled).toBe(false);

    fireEvent.click(submitBtn);
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    const [calledRoomId, calledReq] = upload.mock.calls[0]!;
    expect(calledRoomId).toBe("room_docs");
    expect(calledReq.filename).toBe("q3-memo.md");
    expect(calledReq.mime_type).toBe("text/markdown");
    expect(calledReq.scope).toBe("room_shared");
    expect(calledReq.idempotency_key).toMatch(/^docup_[0-9a-f]+$/);
    expect(calledReq.content_base64.length).toBeGreaterThan(4);

    await screen.findByTestId("document-upload-status");
    expect(screen.getByTestId("document-list").textContent).toContain("q3-memo.md");
  });

  it("opens explicit scope sheet on drag-and-drop onto composer and renders verbatim server error", async () => {
    const serverDetail = "PDF document is missing %PDF- header magic bytes.";
    const client = makeClient({
      upload: vi.fn(async () => {
        throw new RoomDocumentApiError(400, serverDetail);
      }),
    });

    render(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Shared Desk"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        documentsClient={client}
      />,
    );

    const form = screen.getByTestId("composer-form");
    const badPdf = new File(["not-a-pdf"], "spoof.pdf", { type: "application/pdf" });
    fireEvent.drop(form, {
      dataTransfer: { types: ["Files"], files: [badPdf] },
    });

    await screen.findByTestId("document-upload-sheet");
    expect(screen.getByTestId("document-pending-file").textContent).toContain("spoof.pdf");
    const submitBtn = screen.getByTestId("document-upload-submit") as HTMLButtonElement;
    expect(submitBtn.disabled).toBe(true);

    fireEvent.click(screen.getByTestId("document-scope-owner-private"));
    expect(submitBtn.disabled).toBe(false);
    fireEvent.click(submitBtn);

    const alert = await screen.findByTestId("document-upload-error");
    expect(alert.getAttribute("role")).toBe("alert");
    expect(alert.textContent).toBe(serverDetail);
  });

  it("deletes an attached document and updates vault usage from server response", async () => {
    const doc = makeDoc({ document_id: "doc_del01", filename: "notes.txt", byte_size: 2048 });
    const remove = vi.fn(async () => ({
      document_id: "doc_del01",
      room_id: "room_docs",
      deleted: true,
      blob_unlinked: true,
      vault_used_bytes: 512,
    }));
    const client = makeClient({
      list: vi.fn(async () => ({
        room_id: "room_docs",
        items: [doc],
        vault_used_bytes: 2048,
        vault_cap_bytes: 10 * 1024,
      })),
      remove,
    });

    render(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Research Desk"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        documentsClient={client}
      />,
    );

    fireEvent.click(screen.getByTestId("composer-attach-btn"));
    await screen.findByTestId("document-delete-doc_del01");
    expect(screen.getByTestId("document-vault-usage").textContent).toContain("2.0 KB");

    fireEvent.click(screen.getByTestId("document-delete-doc_del01"));
    await waitFor(() => expect(remove).toHaveBeenCalledWith("room_docs", "doc_del01"));
    await waitFor(() =>
      expect(screen.getByTestId("document-vault-usage").textContent).toContain("512 B"),
    );
    expect(screen.queryByTestId("document-delete-doc_del01")).toBeNull();
  });

  it("reuses the same idempotency_key when retrying a failed upload", async () => {
    let attempts = 0;
    const keys: string[] = [];
    const client = makeClient({
      upload: vi.fn(async (_roomId, req: DocumentUploadRequest) => {
        attempts += 1;
        keys.push(req.idempotency_key ?? "");
        if (attempts === 1) {
          throw new RoomDocumentApiError(503, "Temporary vault timeout.");
        }
        return makeDoc({ filename: req.filename, scope: req.scope });
      }),
    });

    render(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Research Desk"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        documentsClient={client}
      />,
    );

    fireEvent.click(screen.getByTestId("composer-attach-btn"));
    await screen.findByTestId("document-upload-sheet");
    const fileInput = screen.getByLabelText("Document file") as HTMLInputElement;
    fireEvent.change(fileInput, {
      target: { files: [new File(["# Retry\n"], "retry.md", { type: "text/markdown" })] },
    });
    fireEvent.click(screen.getByTestId("document-scope-room-shared"));
    fireEvent.click(screen.getByTestId("document-upload-submit"));
    await screen.findByTestId("document-upload-error");

    // Retry the exact same pending file + scope.
    fireEvent.click(screen.getByTestId("document-upload-submit"));
    await screen.findByTestId("document-upload-status");
    expect(attempts).toBe(2);
    expect(keys[0]).toMatch(/^docup_[0-9a-f]+$/);
    expect(keys[1]).toBe(keys[0]);
  });

  it("does not prevent default on non-file text drops onto the composer", () => {
    const client = makeClient();
    render(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Research Desk"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        documentsClient={client}
      />,
    );

    const form = screen.getByTestId("composer-form");
    const notCanceled = fireEvent.drop(form, {
      dataTransfer: { types: ["text/plain"], files: [] },
    });
    expect(notCanceled).toBe(true);
    expect(screen.queryByTestId("document-upload-sheet")).toBeNull();
  });

  it("discards stale list responses and resets uploading state on room switch", async () => {
    type ListResult = Awaited<ReturnType<RoomDocumentsApiClient["list"]>>;
    const pendingListByRoom = new Map<string, (v: ListResult) => void>();
    const pendingUploadByRoom = new Map<string, (v: DocumentRecord) => void>();
    const client = makeClient({
      list: vi.fn(
        (roomId: string) =>
          new Promise<ListResult>((resolve) => {
            pendingListByRoom.set(roomId, resolve);
          }),
      ),
      upload: vi.fn(
        (roomId: string) =>
          new Promise<DocumentRecord>((resolve) => {
            pendingUploadByRoom.set(roomId, resolve);
          }),
      ),
    });

    const { rerender } = render(
      <RoomComposer
        roomId="room_docs"
        roomTitle="Room A"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        documentsClient={client}
      />,
    );

    fireEvent.click(screen.getByTestId("composer-attach-btn"));
    await screen.findByTestId("document-upload-sheet");
    const fileInput = screen.getByLabelText("Document file") as HTMLInputElement;
    fireEvent.change(fileInput, {
      target: { files: [new File(["# Switching\n"], "switch.md", { type: "text/markdown" })] },
    });
    fireEvent.click(screen.getByTestId("document-scope-room-shared"));
    fireEvent.click(screen.getByTestId("document-upload-submit"));
    await waitFor(() =>
      expect((screen.getByTestId("document-upload-submit") as HTMLButtonElement).disabled).toBe(true),
    );

    // Switch rooms while upload and Room A's list are still in flight -> uploading clears cleanly.
    rerender(
      <RoomComposer
        roomId="room_other"
        roomTitle="Room B"
        policy={BASE_POLICY}
        members={SHARED_MEMBERS}
        transport={NOOP_TRANSPORT}
        documentsClient={client}
      />,
    );
    await waitFor(() =>
      expect((screen.getByTestId("document-upload-submit") as HTMLButtonElement).textContent).toBe(
        "Upload document",
      ),
    );
    expect(pendingListByRoom.has("room_docs")).toBe(true);
    expect(pendingListByRoom.has("room_other")).toBe(true);

    // Resolve Room B cleanly, then resolve Room A's stale promises and flush microtasks.
    await act(async () => {
      pendingListByRoom.get("room_other")?.({
        room_id: "room_other",
        items: [],
        vault_used_bytes: 0,
        vault_cap_bytes: 1024,
      });
      pendingUploadByRoom.get("room_docs")?.(
        makeDoc({ room_id: "room_docs", filename: "stale.md" }),
      );
      pendingListByRoom.get("room_docs")?.({
        room_id: "room_docs",
        items: [makeDoc({ room_id: "room_docs", filename: "stale.md" })],
        vault_used_bytes: 128,
        vault_cap_bytes: 1024,
      });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.queryByText("stale.md")).toBeNull();
  });
});
