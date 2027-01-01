import { useContext } from "react";
import { AccountContext, type AccountContextValue } from "./context";

export function AccountButton({ roomId }: { roomId?: string | null }) {
  return <AccountBadge account={useContext(AccountContext)} roomId={roomId} />;
}

function AccountBadge({ account, roomId }: { account: AccountContextValue | null; roomId?: string | null }) {
  if (!account) return null;
  const name = account.session.principal.display_name;
  const initials = name.split(/\s+/).slice(0, 2).map((part) => Array.from(part)[0]).join("").toLocaleUpperCase();
  const count = account.invitationCount;
  return (
    <button type="button" className="account-button" title={`Account · ${name}`} aria-haspopup="dialog"
      aria-label={`${initials} · Account for ${name}${count ? `, ${count} pending invitation${count === 1 ? "" : "s"}` : ""}`}
      onClick={() => account.open(roomId ?? undefined)}>
      <span aria-hidden="true">{initials}</span>
      {count > 0 && <span className="account-dot" aria-hidden="true">{count > 9 ? "9+" : count}</span>}
    </button>
  );
}
