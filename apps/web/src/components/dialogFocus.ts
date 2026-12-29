import type { KeyboardEvent } from "react";

// Native modality makes the page inert, but Tab can still reach browser chrome.
export function wrapDialogTab(event: KeyboardEvent<HTMLElement>, container: HTMLElement | null) {
  if (!container || event.key !== "Tab" || event.defaultPrevented) return;
  if (event.altKey || event.ctrlKey || event.metaKey) return;

  // Controls can change while a sheet loads or the user switches tabs.
  const candidates = container.querySelectorAll<HTMLElement>(
    "button, input, select, textarea, a[href], summary, [tabindex]",
  );
  const controls = Array.from(candidates).filter(
    (control) =>
      control.tabIndex >= 0 &&
      !control.matches(":disabled, input[type=hidden]") &&
      !control.closest('[hidden], [inert], [aria-hidden="true"]') &&
      control.checkVisibility?.({ visibilityProperty: true }) !== false,
  );

  const first = controls[0];
  const last = controls.at(-1);
  const active = container.ownerDocument.activeElement;
  const boundary = event.shiftKey ? first : last;
  if (!first || active === container || !container.contains(active) || active === boundary) {
    event.preventDefault();
    (event.shiftKey ? last : first)?.focus();
  }
}
