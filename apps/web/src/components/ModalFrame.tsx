import type { ReactNode } from "react";
import { wrapDialogTab } from "./dialogFocus";

interface ModalFrameProps {
  readonly titleId: string;
  readonly backdropId?: string;
  readonly onDismiss?: () => void;
  readonly dismissOnBackdrop?: boolean;
  readonly children: ReactNode;
}

function showDialog(dialog: HTMLDialogElement | null) {
  if (!dialog) return;
  if (dialog.showModal) {
    dialog.showModal();
    return () => dialog.close();
  }
  // DOM implementations without native dialog support (including unit tests).
  const opener = document.activeElement;
  dialog.open = true;
  return () => {
    dialog.open = false;
    if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
  };
}

export function ModalFrame({
  titleId, backdropId, onDismiss, dismissOnBackdrop, children,
}: ModalFrameProps) {
  return (
    <dialog
      ref={showDialog}
      className="tq-modal-backdrop"
      aria-modal="true"
      aria-labelledby={titleId}
      data-testid={backdropId}
      onCancel={(event) => { event.preventDefault(); onDismiss?.(); }}
      onKeyDown={(event) => {
        wrapDialogTab(event, event.currentTarget);
        if (event.key === "Escape" && !event.defaultPrevented) {
          event.preventDefault();
          event.stopPropagation();
          onDismiss?.();
        }
      }}
      onClick={(event) => {
        if (dismissOnBackdrop && event.target === event.currentTarget) onDismiss?.();
      }}
    >
      {children}
    </dialog>
  );
}
