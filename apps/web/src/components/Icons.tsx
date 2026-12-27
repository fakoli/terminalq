import type { CSSProperties, SVGProps } from "react";

export interface IconProps {
  readonly size?: number;
  readonly className?: string;
  readonly style?: CSSProperties;
}

export interface ChevronIconProps extends IconProps {
  readonly expanded?: boolean;
}

function baseProps(
  size: number,
  className?: string,
  style?: CSSProperties,
): SVGProps<SVGSVGElement> {
  return {
    width: size,
    height: size,
    viewBox: "0 0 16 16",
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.5,
    strokeLinecap: "round",
    strokeLinejoin: "round",
    "aria-hidden": true,
    focusable: false,
    className,
    style,
  };
}

/** Crisp send / submit icon replacing redundant text+symbol buttons. */
export function SendIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M13.5 2.5L7.25 8.75" />
      <path d="M13.5 2.5L9.5 13.5L7.25 8.75L2.5 6.5L13.5 2.5Z" />
    </svg>
  );
}

/** Plus icon for creating a new room or adding items. */
export function PlusIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M8 3.25V12.75" />
      <path d="M3.25 8H12.75" />
    </svg>
  );
}

/** Minimal bot / agent emblem icon. */
export function BotIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="2.5" y="4.5" width="11" height="8.5" rx="2" />
      <path d="M8 2V4.5" />
      <circle cx="6" cy="8.75" r="0.75" fill="currentColor" stroke="none" />
      <circle cx="10" cy="8.75" r="0.75" fill="currentColor" stroke="none" />
    </svg>
  );
}

/** Add-bot icon (bot silhouette with plus). */
export function BotPlusIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M2.25 5.5C2.25 4.67 2.92 4 3.75 4H9.25C10.08 4 10.75 4.67 10.75 5.5V10.5C10.75 11.33 10.08 12 9.25 12H3.75C2.92 12 2.25 11.33 2.25 10.5V5.5Z" />
      <path d="M6.5 2V4" />
      <circle cx="5" cy="8" r="0.7" fill="currentColor" stroke="none" />
      <circle cx="8" cy="8" r="0.7" fill="currentColor" stroke="none" />
      <path d="M13 7.5V11.5" />
      <path d="M11 9.5H15" />
    </svg>
  );
}

/** Invite human participant icon. */
export function UserPlusIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="6" cy="5.25" r="2.25" />
      <path d="M2.25 13C2.65 10.75 4.1 9.75 6 9.75C7.9 9.75 9.35 10.75 9.75 13" />
      <path d="M12.5 6.25V10.25" />
      <path d="M10.5 8.25H14.5" />
    </svg>
  );
}

/** Room controls / responder policy sliders icon. */
export function SlidersIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M2.5 4.5H13.5" />
      <path d="M2.5 8H13.5" />
      <path d="M2.5 11.5H13.5" />
      <circle cx="5.5" cy="4.5" r="1.25" fill="var(--nw-bg, #0e0c09)" />
      <circle cx="10.5" cy="8" r="1.25" fill="var(--nw-bg, #0e0c09)" />
      <circle cx="6.5" cy="11.5" r="1.25" fill="var(--nw-bg, #0e0c09)" />
    </svg>
  );
}

/** Inspector Overview tab icon. */
export function OverviewIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="2.25" y="2.5" width="11.5" height="11" rx="1.5" />
      <path d="M2.25 6.25H13.75" />
      <path d="M6.75 6.25V13.5" />
    </svg>
  );
}

/** Inspector Bot Spec tab icon (processor / capability chip). */
export function CpuSpecIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="4.5" y="4.5" width="7" height="7" rx="1" />
      <path d="M6.5 2V4.5M9.5 2V4.5M6.5 11.5V14M9.5 11.5V14" />
      <path d="M2 6.5H4.5M2 9.5H4.5M11.5 6.5H14M11.5 9.5H14" />
    </svg>
  );
}

/** Inspector Evidence tab icon (document with verification lines). */
export function EvidenceIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M4 2.25H9.75L12.5 5V13.75H4V2.25Z" />
      <path d="M9.5 2.25V5.25H12.5" />
      <path d="M6 8.25H10.5" />
      <path d="M6 10.75H9.25" />
    </svg>
  );
}

/** Inspector Tool Receipts tab icon (ledger / terminal receipt). */
export function ReceiptsIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M3.25 2.25H12.75V13.5L11 12.25L9.25 13.5L7.5 12.25L5.75 13.5L3.25 12V2.25Z" />
      <path d="M5.5 5.5H10.5" />
      <path d="M5.5 8.25H9" />
    </svg>
  );
}

/** Inspector Re-briefs delta tab icon. */
export function RebriefIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M3 5.5H11.5L9.25 3.25" />
      <path d="M13 10.5H4.5L6.75 12.75" />
    </svg>
  );
}

/** Inspector Search & Pins tab icon. */
export function SearchPinIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="7" cy="7" r="4" />
      <path d="M10.25 10.25L13.5 13.5" />
    </svg>
  );
}

/** Chevron icon indicating expanded/collapsed room sub-tree. */
export function ChevronIcon({
  size = 12,
  expanded = false,
  className,
  style,
}: ChevronIconProps) {
  return (
    <svg
      {...baseProps(size, className, {
        transform: expanded ? "rotate(90deg)" : "rotate(0deg)",
        transition: "transform 120ms ease",
        ...style,
      })}
    >
      <path d="M6 3.5L10.5 8L6 12.5" />
    </svg>
  );
}

/** Close / dismiss X icon. */
export function CloseIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M4 4L12 12" />
      <path d="M12 4L4 12" />
    </svg>
  );
}

/** Right inspector panel toggle icon. */
export function PanelRightIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="2" y="2.5" width="12" height="11" rx="1.5" />
      <path d="M10 2.5V13.5" />
    </svg>
  );
}

/** Shield icon for privacy controls. */
export function ShieldIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M8 2L13 4V7.75C13 10.75 10.9 12.95 8 14C5.1 12.95 3 10.75 3 7.75V4L8 2Z" />
    </svg>
  );
}

/** Hamburger menu icon for mobile navigation drawer/sheet trigger. */
export function MenuIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M2.5 4.25H13.5" />
      <path d="M2.5 8H13.5" />
      <path d="M2.5 11.75H13.5" />
    </svg>
  );
}

/** Settings gear icon for per-bot loadout & character sheet configuration. */
export function SettingsGearIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="8" cy="8" r="2.25" />
      <path d="M8 2.25V3.75M8 12.25V13.75M2.25 8H3.75M12.25 8H13.75M3.9 3.9L5 5M11 11L12.1 12.1M12.1 3.9L11 5M5 11L3.9 12.1" />
    </svg>
  );
}

/** Globe icon indicating live internet egress access. */
export function GlobeIcon({ size = 13, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="8" cy="8" r="5.5" />
      <path d="M2.75 8H13.25" />
      <path d="M8 2.5C9.6 4.1 10.4 6 10.4 8C10.4 10 9.6 11.9 8 13.5C6.4 11.9 5.6 10 5.6 8C5.6 6 6.4 4.1 8 2.5Z" />
    </svg>
  );
}

/** Heartbeat pulse icon indicating autonomous periodic check loop. */
export function HeartbeatIcon({ size = 13, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M1.75 8.5H4.25L5.75 4.25L8.25 11.75L10.25 6.75L11.5 8.5H14.25" />
    </svg>
  );
}

/** Wrench icon for tools. */
export function WrenchIcon({ size = 13, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M10.75 2.75A3 3 0 0 0 7.2 6.8L3.1 10.9A1.4 1.4 0 0 0 5.1 12.9L9.2 8.8A3 3 0 0 0 13.25 5.25L11.35 7.15L8.85 4.65L10.75 2.75Z" />
    </svg>
  );
}

/** Sparkles icon for skills. */
export function SparklesIcon({ size = 13, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M8 2.25L9.2 6.1L13 7.25L9.2 8.4L8 12.25L6.8 8.4L3 7.25L6.8 6.1L8 2.25Z" />
      <path d="M12.5 10.75L13 12.25L14.5 12.75L13 13.25L12.5 14.75L12 13.25L10.5 12.75L12 12.25L12.5 10.75Z" />
    </svg>
  );
}

/** Plug / connector icon for plugins and MCP servers. */
export function PlugIcon({ size = 13, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M6 2.5V5.5M10 2.5V5.5" />
      <path d="M4.25 5.5H11.75V7.75A3.75 3.75 0 0 1 8 11.5A3.75 3.75 0 0 1 4.25 7.75V5.5Z" />
      <path d="M8 11.5V14" />
    </svg>
  );
}
