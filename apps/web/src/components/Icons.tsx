import type { CSSProperties, SVGProps } from "react";

export interface IconProps {
  readonly size?: number;
  readonly className?: string;
  readonly style?: CSSProperties;
}

export interface ChevronIconProps extends IconProps {
  readonly direction?: "right" | "up" | "down";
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

export function PasskeyIcon({ size = 19, className, style }: IconProps) {
  return <svg {...baseProps(size, className, style)}>
    <circle cx="6" cy="4" r="2.5" />
    <path d="M1 13v-1a4 4 0 0 1 4-4h2c.7 0 1.3.1 1.8.5M12.5 10v5m0-2h1.7" />
    <circle cx="12.5" cy="8" r="2" />
  </svg>;
}

export function ListIcon({ numbered = false }: { numbered?: boolean }) {
  return (
    <svg {...baseProps(17)}>
      <path d="M6 4h8M6 12h8" />
      {numbered
        ? <path strokeWidth="1.25" d="M1 3l1.5-1v4M1 11c0-2.4 4-1.5 2.2.6L1 14h3" />
        : <path strokeWidth="2.5" d="M2 4h.01M2 12h.01" />}
    </svg>
  );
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

/** Upward arrow icon for the 2-row composer send button. */
export function ArrowUpIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)} strokeWidth={1.9}>
      <path d="M8 12.75V3.5" />
      <path d="M4 7.25L8 3.25L12 7.25" />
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
      <circle cx="5.5" cy="4.5" r="1.25" fill="var(--nw-canvas)" />
      <circle cx="10.5" cy="8" r="1.25" fill="var(--nw-canvas)" />
      <circle cx="6.5" cy="11.5" r="1.25" fill="var(--nw-canvas)" />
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

/** Navigation points right, disclosures point toward the next action. */
export function ChevronIcon({
  size = 12,
  direction = "right",
  className,
  style,
}: ChevronIconProps) {
  return (
    <svg
      {...baseProps(size, className, {
        transform: direction === "right" ? "none" : direction === "up" ? "rotate(-90deg)" : "rotate(90deg)",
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

/** Left rooms/bots rail panel toggle icon. */
export function PanelLeftIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="2" y="2.5" width="12" height="11" rx="1.5" />
      <path d="M6 2.5V13.5" />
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

export function TerminalMark({ size = 26, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)} viewBox="0 0 28 28" strokeWidth={3.2} strokeLinecap="butt">
      <path d="M23.5 13.7A9.8 9.8 0 1 1 13.7 4h10M4 14h12l9 10" />
    </svg>
  );
}

export function PinIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="m10 1 5 5-3 .6-3.5 3.5-.1 3.2-5.7-5.7 3.2-.1L9.4 4ZM5.5 10.5 1.5 14.5" />
    </svg>
  );
}

export function InfoIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="8" cy="8" r="6.5" />
      <path d="M8 7v4M8 4.75v.1" />
    </svg>
  );
}

export function CheckIcon({ size = 16, className, style }: IconProps) {
  return <svg {...baseProps(size, className, style)}><path d="m2.5 8 3.6 3.5L13.5 4" /></svg>;
}

export function AlertIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M7.1 2.4a1 1 0 0 1 1.8 0l6 10.3a1 1 0 0 1-.9 1.5H2a1 1 0 0 1-.9-1.5Z" />
      <path d="M8 6v3m0 2.4v.1" />
    </svg>
  );
}

export function PeopleIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="5.5" cy="5" r="3" />
      <path d="M1 14v-1a3 3 0 0 1 3-3h3a3 3 0 0 1 3 3v1m1-12a3 3 0 0 1 0 6m1 2c2 0 3 1.5 3 3v1" />
    </svg>
  );
}

export function ClockIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="8" cy="8" r="6.5" />
      <path d="M8 4v4l3 1.5" />
    </svg>
  );
}


export function LockIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x={2.5} y={7} width={11} height={7} rx={1} />
      <path d="M5 7V4.5a3 3 0 0 1 6 0V7m-3 3v1" />
    </svg>
  );
}

export function ReplyIcon({ size = 18, className, style }: IconProps) {
  return <svg {...baseProps(size, className, style)}><path d="M6 3 1 7l5 4V8.5c4 0 6 1.5 9 4.5-.5-5.5-3.5-8-9-8Z" /></svg>;
}

export function MessageIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M3.5 2h9a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2h-6l-4 2.5V12a2 2 0 0 1-1-2V4a2 2 0 0 1 2-2Z" />
      <path d="M5 5.5h6M5 8.5h4" />
    </svg>
  );
}

export function FormatIcon({ size = 18 }: IconProps) {
  return <svg {...baseProps(size)}><path d="M3.5 11 8 2l4.5 9M5 8h6M2 14h12" /></svg>;
}

/** Emoji / trend icon picker trigger icon. */
export function SmileIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <circle cx="8" cy="8" r="6.25" />
      <path d="M5.5 9.75C6.15 10.75 7 11.25 8 11.25C9 11.25 9.85 10.75 10.5 9.75" />
      <circle cx="6" cy="6.5" r="0.7" fill="currentColor" stroke="none" />
      <circle cx="10" cy="6.5" r="0.7" fill="currentColor" stroke="none" />
    </svg>
  );
}

/** Microphone icon for Anvil Voice dictation. */
export function MicIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="5.75" y="2" width="4.5" height="7.25" rx="2.25" />
      <path d="M3.5 7.75A4.5 4.5 0 0 0 12.5 7.75" />
      <path d="M8 12.25V14.25" />
      <path d="M5.75 14.25H10.25" />
    </svg>
  );
}

/** Solid stop square icon while Anvil Voice recording is active. */
export function StopSquareIcon({ size = 14, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="3.5" y="3.5" width="9" height="9" rx="1.5" fill="currentColor" stroke="none" />
    </svg>
  );
}

/** Paperclip icon for attaching local documents to a room. */
export function PaperclipIcon({ size = 16, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M13.2 7.4L7.7 12.9a3.2 3.2 0 0 1-4.5-4.5L9.1 2.5a2.1 2.1 0 0 1 3 3L6.2 11.4a1 1 0 0 1-1.4-1.4l5.4-5.4" />
    </svg>
  );
}

/** Trash icon for deleting attached room documents. */
export function TrashIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M2.5 4h11M6 4V2.5h4V4M4.5 4l.6 9.5h5.8L11.5 4" />
    </svg>
  );
}

/** Calendar icon for upcoming catalysts in the room inspector. */
export function CalendarIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <rect x="2.25" y="3.5" width="11.5" height="10.25" rx="1.75" />
      <path d="M5.25 2V4.5M10.75 2V4.5M2.25 7H13.75" />
    </svg>
  );
}

/** Journal icon for the Thesis & Decision Journal in the room inspector. */
export function JournalIcon({ size = 15, className, style }: IconProps) {
  return (
    <svg {...baseProps(size, className, style)}>
      <path d="M3.5 2.25h8.25a1.5 1.5 0 0 1 1.5 1.5v8.5a1.5 1.5 0 0 1-1.5 1.5H3.5a1 1 0 0 1-1-1V3.25a1 1 0 0 1 1-1Z" />
      <path d="M5.5 2.25v11.5M7.75 5.5h3.25M7.75 8.25h3.25" />
    </svg>
  );
}
