import { useState, type ReactNode } from "react";
import { App } from "../App";
import { RoomInviteDialog, type InviteAcceptPayload, type InvitePreviewData } from "../components/RoomInviteDialog";
import { RoomsWorkspaceLayout, type RoomsWorkspaceLayoutProps } from "../components/RoomsWorkspaceLayout";
import { useNativeSession } from "../hooks/useNativeSession";
import { AccountContext, type AccountContextValue } from "./context";
import { useSharedRooms } from "../hooks/useSharedRooms";
import type { NightWireWorkspaceSession } from "../nightwire/NightWireWorkspace";
import { AccountButton } from "./AccountButton";
import { AccountDialog } from "./AccountDialog";
import { Brand, SignIn } from "./SignIn";
import "./accounts.css";

interface WorkspaceProps {
  productName: string;
  refresh: () => Promise<void>;
  signOut: () => Promise<void>;
  changePassword: (current: string, next: string) => Promise<void>;
}

export function NativeWorkspace({ productName }: { productName: string }) {
  const auth = useNativeSession();
  return <Entry productName={productName} session={auth.session} notice={auth.notice} failed={auth.failed}
    signInWithPasskey={auth.signInWithPasskey} cancelPasskey={auth.cancelPasskey}
    accountError={auth.accountError} signIn={auth.signIn} refresh={auth.refresh} signOut={auth.signOut} changePassword={auth.changePassword} />;
}

function Entry({ session, failed, notice, signIn, signInWithPasskey, cancelPasskey, accountError, ...workspace }: WorkspaceProps & {
  session?: NightWireWorkspaceSession | null;
  failed: boolean;
  notice: string;
  accountError: (error: unknown) => string;
  signIn: (name: string, password: string, replacement?: string) => Promise<boolean>;
  signInWithPasskey: () => Promise<void>;
  cancelPasskey: () => void;
}) {
  if (failed || session === undefined) {
    return <main className="account-entry"><div className="account-entry-inner">
      <Brand productName={workspace.productName} />
      {failed ? <>
        <p role="alert">Couldn’t verify your sign-in.</p>
        <button className="account-primary" onClick={workspace.refresh}>Try again</button>
      </> : <p role="status">Checking sign-in…</p>}
    </div></main>;
  }
  if (!session) return <SignIn accountError={accountError} productName={workspace.productName} notice={notice}
    signIn={signIn} signInWithPasskey={signInWithPasskey} cancelPasskey={cancelPasskey} />;
  return <SignedIn key={session.session_id} session={session} {...workspace} />;
}

type Panel = { initialRoom?: string; access?: boolean };

function SignedIn({ session, ...workspace }: WorkspaceProps & { session: NightWireWorkspaceSession }) {
  const [panel, setPanel] = useState<Panel>();
  const shared = useSharedRooms(session);
  return (
    <AccountProvider session={session} invitationCount={shared.invitations?.length ?? 0}
      open={(initialRoom, access) => setPanel({ initialRoom, access })}>
      <WorkspaceView {...workspace} session={session} panel={panel} close={() => setPanel(undefined)}
        preview={shared.preview} error={shared.error} room={shared.room}
        inviteError={shared.inviteError} busy={shared.busy} invitations={shared.invitations}
        review={shared.review} accept={shared.accept} dismiss={shared.dismiss} />
    </AccountProvider>
  );
}

function AccountProvider({ children, ...account }: AccountContextValue & { children: ReactNode }) {
  return <AccountContext value={account}>{children}</AccountContext>;
}

interface InboxProps {
  invitations?: readonly { invitation_id: string; room_title: string; room_role: "member" | "viewer" }[];
  preview?: InvitePreviewData;
  busy: boolean;
  inviteError: string;
  review: (id: string) => void;
  accept: (id: string, request: InviteAcceptPayload) => Promise<boolean>;
  dismiss: () => void;
}

function WorkspaceView({ productName, session, panel, close, refresh, signOut, changePassword, room, error,
  invitations, preview, busy, inviteError, review, accept, dismiss }: WorkspaceProps & InboxProps & {
    session: NightWireWorkspaceSession;
    panel?: Panel;
    close: () => void;
    room?: RoomsWorkspaceLayoutProps;
    error: string;
  }) {
  const inbox: ReactNode = <>
    {inviteError && !preview && <p role="alert" className="account-error">{inviteError}</p>}
    {invitations?.map((invite) => <div key={invite.invitation_id} className="account-row">
      <div><strong>{invite.room_title}</strong>
        <small>Invited · {invite.room_role === "member" ? "Member" : "Read only"}</small></div>
      <button className="account-primary" disabled={busy}
        onClick={() => review(invite.invitation_id)}>Review invitation</button>
    </div>)}
  </>;
  return <>
    {session.principal.role === "owner" ? (
      <App productName={productName} nightWireOptions={{ initialSession: session }} onAuthorizationLost={refresh} />
    ) : room ? (
      <RoomsWorkspaceLayout productName={productName} {...room} />
    ) : (
      <main className="account-entry">
        <div className="account-entry-inner">
          <header><Brand productName={productName} /><AccountButton /></header>
          <h1>Shared rooms</h1>
          {error ? <p role="alert">{error}</p> :
            !invitations ? <p role="status">Loading rooms…</p> :
            !invitations.length ? <p>No rooms shared yet. Invitations from the workspace owner will appear here.</p> : null}
          {!panel && inbox}
        </div>
      </main>
    )}
    {panel && !preview && <AccountDialog {...panel} principal={session.principal} close={close}
      signOut={signOut} changePassword={changePassword} inbox={inbox} />}
    {preview && <RoomInviteDialog open mode="accept" nativeAccounts preview={preview} error={inviteError} submitting={busy}
      onClose={dismiss} onAcceptInvitation={async (id, request) => { if (await accept(id, request)) close(); }} />}
  </>;
}
