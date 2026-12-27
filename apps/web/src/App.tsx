import { useCallback, useEffect, useId, useRef, useState } from "react";

import {
  AppPrivacyController,
  AppPrivacyDrawerView,
  type AppPrivacyControllerProps,
  type AppPrivacyDrawerViewProps,
  type InitialPrivacyDrawerTab,
  type MastheadPrivacyTriggerProps,
  type PrivacyControllerAuthLossReason,
  type PrivacyDrawerTab,
} from "./AppPrivacyController";
import type { PanelMemoryCitation } from "./components/MemoryPanel";
import {
  TerminalQApp,
  type ActiveRoomContext,
  type AppAuthorizationLossReason,
  type NightWireAppOptions,
} from "./TerminalQApp";

export { AppPrivacyController, AppPrivacyDrawerView };
export type {
  AppPrivacyControllerProps,
  AppPrivacyDrawerViewProps,
  InitialPrivacyDrawerTab,
  MastheadPrivacyTriggerProps,
  PrivacyControllerAuthLossReason,
  PrivacyDrawerTab,
};

export interface AppProps {
  readonly productName: string;
  readonly privacyRoomId?: string | null;
  readonly privacyBaseUrl?: string;
  readonly initialPrivacyOpen?: boolean;
  readonly initialPrivacyTab?: InitialPrivacyDrawerTab;
  readonly activeCitations?: readonly PanelMemoryCitation[];
  readonly roomRevision?: number;
  readonly roomExpiresAt?: string | null;
  readonly enableMultiRoom?: boolean;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly onAuthorizationLost?: (
    reason: AppAuthorizationLossReason | PrivacyControllerAuthLossReason,
  ) => void;
}

interface AppShellViewProps {
  readonly productName: string;
  readonly privacyRoomId: string | null;
  readonly privacyBaseUrl?: string;
  readonly activeCitations: readonly PanelMemoryCitation[];
  readonly roomRevision: number;
  readonly roomExpiresAt: string | null;
  readonly enableMultiRoom: boolean;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly drawerPanelId: string;
  readonly drawerOpen: boolean;
  readonly activeTab: PrivacyDrawerTab;
  readonly liveRoom: ActiveRoomContext | null;
  readonly pendingDisclosureCount: number;
  readonly pendingApprovalCount: number;
  readonly authLost: boolean;
  readonly onToggleDrawer: () => void;
  readonly onCloseDrawer: () => void;
  readonly onSelectTab: (tab: PrivacyDrawerTab) => void;
  readonly onToggleButtonRef: (node: HTMLButtonElement | null) => void;
  readonly onRestoreFocusToToggle: () => void;
  readonly onCloseButtonRef: (node: HTMLButtonElement | null) => void;
  readonly onActiveRoomChange: (nextRoom: ActiveRoomContext) => void;
  readonly onPendingDisclosureCountChange: (count: number) => void;
  readonly onPendingApprovalCountChange: (count: number) => void;
  readonly onAuthorizationLost: (
    reason: AppAuthorizationLossReason | PrivacyControllerAuthLossReason,
  ) => void;
}

const SESSION_AUTH_LOSS_REASONS: ReadonlySet<
  AppAuthorizationLossReason | PrivacyControllerAuthLossReason
> = new Set(["unauthorized", "forbidden", "identity_changed", "authorization_changed"]);

function normalizeInitialPrivacyTab(tab: InitialPrivacyDrawerTab): PrivacyDrawerTab {
  if (tab === "disclosures") {
    return "room_privacy";
  }
  return tab;
}

function AppShellView({
  productName,
  privacyRoomId,
  privacyBaseUrl,
  activeCitations,
  roomRevision,
  roomExpiresAt,
  enableMultiRoom,
  nightWireOptions,
  drawerPanelId,
  drawerOpen,
  activeTab,
  liveRoom,
  pendingDisclosureCount,
  pendingApprovalCount,
  authLost,
  onToggleDrawer,
  onCloseDrawer,
  onSelectTab,
  onToggleButtonRef,
  onRestoreFocusToToggle,
  onCloseButtonRef,
  onActiveRoomChange,
  onPendingDisclosureCountChange,
  onPendingApprovalCountChange,
  onAuthorizationLost,
}: AppShellViewProps) {
  const wasDrawerOpenRef = useRef(drawerOpen);

  useEffect(() => {
    if (wasDrawerOpenRef.current && !drawerOpen) {
      onRestoreFocusToToggle();
    }
    wasDrawerOpenRef.current = drawerOpen;
  }, [drawerOpen, onRestoreFocusToToggle]);

  const effectiveRoomId = authLost ? null : (liveRoom?.roomId ?? privacyRoomId);
  const effectiveRoomTitle = authLost ? null : (liveRoom?.roomTitle ?? null);
  const effectiveRoomRevision =
    !authLost && liveRoom?.roomId ? liveRoom.roomRevision : roomRevision;
  const effectiveRoomExpiresAt =
    !authLost && liveRoom?.roomId ? liveRoom.roomExpiresAt : roomExpiresAt;
  const effectivePrincipalId = authLost ? null : undefined;
  const totalPendingPrivacyCount = authLost ? 0 : pendingDisclosureCount + pendingApprovalCount;

  const privacyTrigger: MastheadPrivacyTriggerProps = {
    open: drawerOpen,
    pendingCount: totalPendingPrivacyCount,
    controlsId: drawerPanelId,
    onToggle: onToggleDrawer,
    buttonRef: onToggleButtonRef,
  };

  return (
    <>
      <TerminalQApp
        productName={productName}
        enableMultiRoom={enableMultiRoom}
        principalId={effectivePrincipalId}
        nightWireOptions={nightWireOptions}
        privacyTrigger={privacyTrigger}
        onActiveRoomChange={onActiveRoomChange}
        onPendingApprovalCountChange={onPendingApprovalCountChange}
        onAuthorizationLost={onAuthorizationLost}
      />
      <AppPrivacyController
        drawerOpen={drawerOpen}
        drawerPanelId={drawerPanelId}
        activeTab={activeTab}
        privacyRoomId={effectiveRoomId}
        activeRoomTitle={effectiveRoomTitle}
        privacyBaseUrl={privacyBaseUrl}
        activeCitations={activeCitations}
        roomRevision={effectiveRoomRevision}
        roomExpiresAt={effectiveRoomExpiresAt}
        onPendingDisclosureCountChange={onPendingDisclosureCountChange}
        onAuthorizationLost={onAuthorizationLost}
        onCloseDrawer={onCloseDrawer}
        onSelectTab={onSelectTab}
        onCloseButtonRef={onCloseButtonRef}
      />
    </>
  );
}

export function App({
  productName,
  privacyRoomId = null,
  privacyBaseUrl,
  initialPrivacyOpen = false,
  initialPrivacyTab = "services",
  activeCitations = [],
  roomRevision = 1,
  roomExpiresAt = null,
  enableMultiRoom = true,
  nightWireOptions,
  onAuthorizationLost,
}: AppProps) {
  const drawerPanelId = useId();
  const [drawerOpen, setDrawerOpen] = useState(initialPrivacyOpen);
  const [activeTab, setActiveTab] = useState<PrivacyDrawerTab>(() =>
    normalizeInitialPrivacyTab(initialPrivacyTab),
  );
  const [liveRoom, setLiveRoom] = useState<ActiveRoomContext | null>(null);
  const [pendingDisclosureCount, setPendingDisclosureCount] = useState(0);
  const [pendingApprovalCount, setPendingApprovalCount] = useState(0);
  const [authLost, setAuthLost] = useState(false);

  const toggleButtonRef = useRef<HTMLButtonElement | null>(null);
  const closeButtonRef = useRef<HTMLButtonElement | null>(null);

  const handleToggleButtonRef = useCallback((node: HTMLButtonElement | null) => {
    toggleButtonRef.current = node;
  }, []);

  const handleRestoreFocusToToggle = useCallback(() => {
    toggleButtonRef.current?.focus();
  }, []);

  const handleCloseButtonRef = useCallback((node: HTMLButtonElement | null) => {
    if (node && node !== closeButtonRef.current) {
      node.focus();
    }
    closeButtonRef.current = node;
  }, []);

  const closeDrawer = useCallback(() => {
    setDrawerOpen(false);
  }, []);

  const handleToggleDrawer = useCallback(() => {
    setDrawerOpen((currentlyOpen) => !currentlyOpen);
  }, []);

  const handleActiveRoomChange = useCallback((nextRoom: ActiveRoomContext) => {
    setAuthLost(false);
    setLiveRoom((current) => {
      if (
        current &&
        current.roomId === nextRoom.roomId &&
        current.roomTitle === nextRoom.roomTitle &&
        current.roomRevision === nextRoom.roomRevision &&
        current.roomExpiresAt === nextRoom.roomExpiresAt &&
        current.principalId === nextRoom.principalId
      ) {
        return current;
      }
      return nextRoom;
    });
  }, []);

  const handleAuthorizationLost = useCallback(
    (reason: AppAuthorizationLossReason | PrivacyControllerAuthLossReason) => {
      if (SESSION_AUTH_LOSS_REASONS.has(reason)) {
        setAuthLost(true);
        setLiveRoom(null);
        setDrawerOpen(false);
        setPendingDisclosureCount(0);
        setPendingApprovalCount(0);
      }
      onAuthorizationLost?.(reason);
    },
    [onAuthorizationLost],
  );

  return (
    <AppShellView
      productName={productName}
      privacyRoomId={privacyRoomId}
      privacyBaseUrl={privacyBaseUrl}
      activeCitations={activeCitations}
      roomRevision={roomRevision}
      roomExpiresAt={roomExpiresAt}
      enableMultiRoom={enableMultiRoom}
      nightWireOptions={nightWireOptions}
      drawerPanelId={drawerPanelId}
      drawerOpen={drawerOpen}
      activeTab={activeTab}
      liveRoom={liveRoom}
      pendingDisclosureCount={pendingDisclosureCount}
      pendingApprovalCount={pendingApprovalCount}
      authLost={authLost}
      onToggleDrawer={handleToggleDrawer}
      onCloseDrawer={closeDrawer}
      onSelectTab={setActiveTab}
      onToggleButtonRef={handleToggleButtonRef}
      onRestoreFocusToToggle={handleRestoreFocusToToggle}
      onCloseButtonRef={handleCloseButtonRef}
      onActiveRoomChange={handleActiveRoomChange}
      onPendingDisclosureCountChange={setPendingDisclosureCount}
      onPendingApprovalCountChange={setPendingApprovalCount}
      onAuthorizationLost={handleAuthorizationLost}
    />
  );
}
