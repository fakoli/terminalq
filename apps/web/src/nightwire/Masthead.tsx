import { AccountButton } from "../accounts/AccountButton";
import type { ReactNode } from "react";
import { CloseIcon, MenuIcon, PanelRightIcon, ShieldIcon, TerminalMark } from "../components/Icons";
import type { MastheadPrivacyTriggerProps } from "../AppPrivacyController";

export type NightWireMode = "synthetic" | "live";

export type DeskPanel = "wire" | "desk" | "side";

export interface MastheadProps {
  readonly mode: NightWireMode;
  readonly productName?: string;
  readonly children?: ReactNode;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly panel: DeskPanel;
  readonly onChangePanel: (panel: DeskPanel) => void;
}

export function Masthead({
  mode,
  productName = "TerminalQ",
  panel,
  onChangePanel,
  children,
  privacyTrigger,
}: MastheadProps) {
  const inChat = panel === "wire";
  const safePendingCount =
    privacyTrigger && Number.isSafeInteger(privacyTrigger.pendingCount) && privacyTrigger.pendingCount > 0
      ? privacyTrigger.pendingCount
      : 0;

  return (
    <header className="nightwire-masthead" data-mode={mode}>
      <div className="nightwire-masthead-brand">
        <button
          className="nightwire-menu-toggle"
          type="button"
          aria-label={inChat ? "Open desk and rooms" : "Back to chat"}
          aria-expanded={!inChat}
          onClick={() => onChangePanel(inChat ? "desk" : "wire")}
        >
          {inChat ? <MenuIcon size={20} /> : <CloseIcon size={18} />}
          {!inChat && <span>Chat</span>}
          {inChat && safePendingCount > 0 && <span aria-label="Pending privacy items">{safePendingCount}</span>}
        </button>
        <TerminalMark className="tq-mark" />
        <h1 className="nightwire-wordmark">{productName}</h1>
      </div>
      {children}
      <div className="nightwire-masthead-meta">
        <span className="nightwire-badge">{mode === "synthetic" ? "Synthetic demo" : "Live"}</span>
        <button type="button" className="nightwire-show-inspector" onClick={() => onChangePanel("side")}>
          <PanelRightIcon size={16} /> Inspector
        </button>
        {privacyTrigger ? (
          <button
            ref={privacyTrigger.buttonRef}
            type="button"
            className="nightwire-masthead-privacy"
            data-testid="masthead-privacy-button"
            aria-haspopup="dialog"
            aria-expanded={privacyTrigger.open}
            aria-controls={privacyTrigger.open ? privacyTrigger.controlsId : undefined}
            onClick={privacyTrigger.onToggle}
          >
            <ShieldIcon size={16} /> Privacy
            <span
              className={`nightwire-masthead-privacy-count${safePendingCount === 0 ? " is-zero" : ""}`}
              data-testid="masthead-privacy-count"
              aria-label={
                safePendingCount === 1
                  ? "1 pending item"
                  : `${safePendingCount} pending items`
              }
            >
              {safePendingCount}
            </span>
          </button>
        ) : null}
        <AccountButton />
      </div>
    </header>
  );
}
