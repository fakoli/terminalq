export type RoomProfile = "night_wire" | "general";
export type RoomRole = "owner" | "member" | "bot";

export interface RoomSummary {
  readonly room_id: string;
  readonly title: string;
  readonly profile: RoomProfile;
  readonly revision: number;
  readonly role: RoomRole;
  readonly participant_count: number;
  readonly contribution_count: number;
  readonly last_selected: boolean;
  readonly updated_at: string;
}

export interface RoomList {
  readonly rooms: readonly RoomSummary[];
}

export type RoomEventType = "submission.filing" | "contribution.created" | "artifact.published";

export interface RoomEventCause {
  readonly kind: "submission" | "mutation" | "system";
  readonly actor_principal_id?: string | null;
  readonly request_id?: string | null;
}

interface RoomEventEnvelope<EventType extends RoomEventType, Payload> {
  readonly event_id: string;
  readonly room_id: string;
  readonly room_seq: number;
  readonly event_type: EventType;
  readonly entity_id: string;
  readonly entity_revision: number;
  readonly cause: RoomEventCause;
  readonly occurred_at: string;
  readonly payload: Payload;
}

export interface SubmissionFilingPayload {
  readonly submission_id: string;
  readonly step_id: string;
  readonly label: string;
  readonly status: "pending" | "active" | "complete" | "skipped";
}

export interface ContributionAuthor {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
}

export interface ContributionCreatedPayload {
  readonly contribution_id: string;
  readonly order: number;
  readonly author: ContributionAuthor;
  readonly contribution_kind: "message" | "dispatch" | "synthesis";
  readonly title: string;
  readonly summary: string;
  readonly status: "filing" | "filed" | "superseded";
  readonly stance?: "supports" | "challenges" | "neutral" | null;
}

export interface ArtifactPublishedPayload {
  readonly artifact_id: string;
  readonly artifact_kind:
    | "briefing"
    | "mandate"
    | "book"
    | "ledger"
    | "verdict"
    | "watchlist";
  readonly revision: number;
  readonly version?: number | null;
  readonly status: "current" | "superseded";
}

export type SubmissionFilingEvent = RoomEventEnvelope<"submission.filing", SubmissionFilingPayload>;
export type ContributionCreatedEvent = RoomEventEnvelope<"contribution.created", ContributionCreatedPayload>;
export type ArtifactPublishedEvent = RoomEventEnvelope<"artifact.published", ArtifactPublishedPayload>;
export type RoomEvent = SubmissionFilingEvent | ContributionCreatedEvent | ArtifactPublishedEvent;

export interface RoomStreamHandlers {
  readonly onOpen: () => void;
  readonly onEvent: (event: RoomEvent) => void;
  readonly onError: (error: Error) => void;
}

export interface RoomStreamSubscription {
  close(): void;
}

export interface RoomStreamTransport {
  subscribe(roomId: string, handlers: RoomStreamHandlers): RoomStreamSubscription;
}

export interface ApiClient {
  listRooms(signal?: AbortSignal): Promise<RoomList>;
}

export type FetchImplementation = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

export interface ApiClientOptions {
  readonly baseUrl?: string;
  readonly fetchImplementation?: FetchImplementation;
}

export class ApiResponseError extends Error {
  readonly status: number;

  constructor(status: number) {
    super(`TerminalQ API request failed with status ${status}`);
    this.name = "ApiResponseError";
    this.status = status;
  }
}

function apiUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, "")}/${path.replace(/^\//, "")}`;
}

export function createApiClient(options: ApiClientOptions = {}): ApiClient {
  const baseUrl = options.baseUrl ?? "/api/v1";
  const request = options.fetchImplementation ?? globalThis.fetch.bind(globalThis);

  return {
    async listRooms(signal) {
      const response = await request(apiUrl(baseUrl, "rooms"), {
        credentials: "same-origin",
        headers: { Accept: "application/json" },
        signal,
      });

      if (!response.ok) {
        throw new ApiResponseError(response.status);
      }

      return (await response.json()) as RoomList;
    },
  };
}
