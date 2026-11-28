import type { ChatLink } from "../generated/api";
import { forgetRetiredScope, retiredScopeHeader } from "./chat-outbox";

type Insets = Partial<Record<"top" | "bottom" | "left" | "right", number>>;
type BridgeEvent =
  | "themeChanged"
  | "viewportChanged"
  | "safeAreaChanged"
  | "contentSafeAreaChanged"
  | "activated"
  | "deactivated";
type BackButton = {
  onClick?: (run: () => void) => void;
  offClick?: (run: () => void) => void;
  show?: () => void;
  hide?: () => void;
};
type Bridge = {
  initData?: string;
  colorScheme?: string;
  isActive?: boolean;
  isExpanded?: boolean;
  viewportHeight?: number;
  viewportStableHeight?: number;
  safeAreaInset?: Insets;
  contentSafeAreaInset?: Insets;
  onEvent?: (event: BridgeEvent, run: () => void) => void;
  offEvent?: (event: BridgeEvent, run: () => void) => void;
  BackButton?: BackButton;
  ready?: () => void;
  expand?: () => void;
  isVersionAtLeast?: (version: string) => boolean;
  disableVerticalSwipes?: () => void;
};

type Telegram = {
  WebApp?: Bridge;
  WebView?: { postEvent?: (event: "web_app_request_viewport") => void };
};

const toUuid = (hex: string) =>
  hex
    .toLowerCase()
    .replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, "$1-$2-$3-$4-$5");
function startLink(start: string | null): ChatLink | null {
  const match = /^m_([0-9a-fA-F]{32})(?:_p_([0-9a-fA-F]{32}))?$/.exec(
    start ?? "",
  );
  if (!match?.[1] || match[0] !== start) return null;
  return {
    message: toUuid(match[1]),
    page: match[2] ? toUuid(match[2]) : null,
  };
}

async function session(initData: string) {
  try {
    const response = await fetch("/telegram/session", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ init_data: initData }),
      credentials: "same-origin",
      mode: "same-origin",
      cache: "no-store",
      redirect: "error",
      signal: AbortSignal.timeout(10_000),
    });
    if (!response.ok) return null;
    const data: { start_param?: unknown } | null = await response.json();
    if (
      !data ||
      (data.start_param !== null && typeof data.start_param !== "string")
    )
      return null;
    forgetRetiredScope(response.headers.get(retiredScopeHeader));
    return { link: startLink(data.start_param) };
  } catch {
    return null;
  }
}

export async function openTelegram() {
  const telegram = (window as Window & { Telegram?: Telegram }).Telegram;
  const bridge = telegram?.WebApp;
  const root = document.documentElement;
  root.dataset.telegram = "";
  if (!bridge) return null;

  const syncTheme = () => {
    root.dataset.theme = bridge.colorScheme === "light" ? "light" : "dark";
  };
  const inset = (n?: number) =>
    typeof n === "number" && Number.isFinite(n) && n >= 0 ? n : 0;
  const syncLayout = () => {
    const height =
      inset(bridge.viewportHeight) || inset(bridge.viewportStableHeight);
    if (height) root.style.setProperty("--tg-height-fallback", `${height}px`);
    else root.style.removeProperty("--tg-height-fallback");
    for (const side of ["top", "bottom", "left", "right"] as const) {
      // Device cutout plus Telegram chrome; CSS uses the browser inset only
      // when it is larger, rather than counting the device cutout twice.
      const value =
        inset(bridge.safeAreaInset?.[side]) +
        inset(bridge.contentSafeAreaInset?.[side]);
      root.style.setProperty(`--tg-inset-${side}`, `${value}px`);
    }
  };
  const refreshViewport = () => {
    syncLayout();
    // The SDK stops listening for browser resize after the first native
    // viewport report. Ask the client for current dimensions on recovery.
    if (bridge.isActive !== false)
      telegram.WebView?.postEvent?.("web_app_request_viewport");
  };
  const resumes = new Set<() => void>();
  const activate = (initial = false) => {
    // Before the first viewport report the SDK assumes it is expanded.
    if (initial || bridge.isExpanded !== true) bridge.expand?.();
    if (bridge.isVersionAtLeast?.("7.7") !== false)
      bridge.disableVerticalSwipes?.();
    syncTheme();
    refreshViewport();
    if (!initial) for (const resume of resumes) resume();
  };
  const syncVisibility = () => {
    if (document.visibilityState === "visible" && bridge.isActive !== false)
      activate();
    else syncLayout();
  };
  const events = [
    ["themeChanged", syncTheme],
    ["viewportChanged", syncLayout],
    ["safeAreaChanged", syncLayout],
    ["contentSafeAreaChanged", syncLayout],
    ["activated", () => activate()],
    ["deactivated", syncLayout],
  ] as const;
  for (const [event, sync] of events) bridge.onEvent?.(event, sync);
  document.addEventListener("visibilitychange", syncVisibility);
  window.addEventListener("resize", refreshViewport);
  window.addEventListener("focus", syncVisibility);
  const stopLayout = () => {
    document.removeEventListener("visibilitychange", syncVisibility);
    window.removeEventListener("resize", refreshViewport);
    window.removeEventListener("focus", syncVisibility);
    for (const [event, sync] of events) bridge.offEvent?.(event, sync);
  };
  activate(true);
  bridge.ready?.();
  const verified =
    typeof bridge.initData === "string" && bridge.initData
      ? await session(bridge.initData)
      : null;
  if (!verified) {
    stopLayout();
    return null;
  }
  const back = bridge.BackButton;
  let onBack: (() => void) | null = null;
  const click = () => onBack?.();
  const hasBack = back?.onClick && back.offClick && back.show && back.hide;
  if (hasBack) back.onClick?.(click);
  back?.hide?.();
  return {
    link: verified.link,
    onResume(resume: () => void) {
      resumes.add(resume);
      return () => resumes.delete(resume);
    },
    setBack(handler: (() => void) | null) {
      if (!hasBack) return;
      if (Boolean(handler) !== Boolean(onBack)) {
        if (handler) back.show?.();
        else back.hide?.();
      }
      onBack = handler;
    },
    close() {
      stopLayout();
      resumes.clear();
      onBack = null;
      if (hasBack) back.offClick?.(click);
      back?.hide?.();
    },
  };
}
