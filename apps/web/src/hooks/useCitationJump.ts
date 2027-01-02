import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  RoomDocumentApiError,
  createRoomDocumentsClient,
  type RoomDocumentsApiClient,
} from "../api/roomDocuments";
import type { InspectorCitedDocumentState } from "../components/RoomInspector";

export interface UseCitationJumpOptions {
  readonly roomId: string | null;
  readonly client?: RoomDocumentsApiClient;
}

interface ScopedCitedDocument {
  readonly roomId: string;
  readonly state: InspectorCitedDocumentState;
}

interface ScopedMissingEvidence {
  readonly roomId: string;
  readonly evidenceId: string;
}

export function useCitationJump({ roomId, client: providedClient }: UseCitationJumpOptions) {
  const client = useMemo(
    () => providedClient ?? createRoomDocumentsClient(),
    [providedClient],
  );
  const [scopedDoc, setScopedDoc] = useState<ScopedCitedDocument | null>(null);
  const [scopedMissing, setScopedMissing] = useState<ScopedMissingEvidence | null>(null);
  const [focusRequestId, setFocusRequestId] = useState(0);
  const requestSeqRef = useRef(0);
  const roomRef = useRef<string | null>(roomId);
  roomRef.current = roomId;
  const abortControllerRef = useRef<AbortController | null>(null);

  const abortInFlight = useCallback(() => {
    abortControllerRef.current?.abort();
    abortControllerRef.current = null;
  }, []);

  useEffect(() => {
    requestSeqRef.current += 1;
    abortInFlight();
    setScopedDoc(null);
    setScopedMissing(null);
    return () => {
      abortInFlight();
    };
  }, [abortInFlight, roomId]);

  const jumpToDocument = useCallback(
    (documentId: string, pageOrRow: number, citationId: string) => {
      if (!roomId) return;
      const requestedRoom = roomId;
      abortInFlight();
      const controller = new AbortController();
      abortControllerRef.current = controller;
      const seq = requestSeqRef.current + 1;
      requestSeqRef.current = seq;
      setScopedMissing(null);
      setFocusRequestId(seq);
      setScopedDoc({
        roomId: requestedRoom,
        state: {
          status: "loading",
          documentId,
          citationId,
          pageOrRow,
          filename: null,
          scope: null,
          licenseClass: null,
          locatorLabel: null,
          excerptText: null,
          unavailableReason: null,
        },
      });

      void client
        .excerpts(requestedRoom, documentId, { pageOrRow }, controller.signal)
        .then((response) => {
          if (
            controller.signal.aborted ||
            roomRef.current !== requestedRoom ||
            requestSeqRef.current !== seq
          ) {
            return;
          }
          const match =
            response.excerpts.find((e) => e.page_or_row === pageOrRow) ?? null;
          if (!match) {
            setScopedDoc({
              roomId: requestedRoom,
              state: {
                status: "unavailable",
                documentId,
                citationId,
                pageOrRow,
                filename: response.filename,
                scope: response.scope,
                licenseClass: response.license_class,
                locatorLabel: null,
                excerptText: null,
                unavailableReason:
                  "No extracted text excerpt is available for this cited page or row.",
              },
            });
            return;
          }
          setScopedDoc({
            roomId: requestedRoom,
            state: {
              status: "ready",
              documentId: response.document_id,
              citationId: match.citation_id,
              pageOrRow: match.page_or_row,
              filename: response.filename,
              scope: response.scope,
              licenseClass: response.license_class,
              locatorLabel: match.locator_label,
              excerptText: match.text,
              unavailableReason: null,
            },
          });
        })
        .catch((err) => {
          if (
            controller.signal.aborted ||
            roomRef.current !== requestedRoom ||
            requestSeqRef.current !== seq
          ) {
            return;
          }
          const unavailableReason =
            err instanceof RoomDocumentApiError && err.status === 404
              ? "This cited document was deleted, revoked, or is not accessible in this room."
              : err instanceof RoomDocumentApiError
                ? err.detail
                : "Cited document excerpt is currently unavailable.";
          setScopedDoc({
            roomId: requestedRoom,
            state: {
              status: "unavailable",
              documentId,
              citationId,
              pageOrRow,
              filename: null,
              scope: null,
              licenseClass: null,
              locatorLabel: null,
              excerptText: null,
              unavailableReason,
            },
          });
        });
    },
    [abortInFlight, client, roomId],
  );

  const markMissingEvidence = useCallback(
    (evidenceId: string) => {
      if (!roomId) return;
      abortInFlight();
      const seq = requestSeqRef.current + 1;
      requestSeqRef.current = seq;
      setScopedDoc(null);
      setScopedMissing({ roomId, evidenceId });
      setFocusRequestId(seq);
    },
    [abortInFlight, roomId],
  );

  const focusEvidence = useCallback(() => {
    abortInFlight();
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;
    setScopedDoc(null);
    setScopedMissing(null);
    setFocusRequestId(seq);
  }, [abortInFlight]);

  // Derive null synchronously on room switch so prior-room excerpts never commit.
  const citedDocument = scopedDoc && scopedDoc.roomId === roomId ? scopedDoc.state : null;
  const missingEvidenceId =
    scopedMissing && scopedMissing.roomId === roomId ? scopedMissing.evidenceId : null;

  return {
    citedDocument,
    missingEvidenceId,
    focusRequestId,
    jumpToDocument,
    markMissingEvidence,
    focusEvidence,
  };
}
