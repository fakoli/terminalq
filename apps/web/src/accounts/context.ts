import { createContext } from "react";
import type { NightWireWorkspaceSession } from "../nightwire/NightWireWorkspace";

export interface AccountContextValue {
  session: NightWireWorkspaceSession;
  invitationCount: number;
  open: (roomId?: string, access?: boolean) => void;
}

export const AccountContext = createContext<AccountContextValue | null>(null);
