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
  platform?: string;
  version?: string;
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
  close?: () => void;
  ready?: () => void;
  expand?: () => void;
  isVersionAtLeast?: (version: string) => boolean;
  disableVerticalSwipes?: () => void;
};

type Telegram = {
  WebApp?: Bridge;
  WebView?: { postEvent?: (event: "web_app_request_viewport") => void };
};
type TelegramWindow = Window & {
  Telegram?: Telegram;
  TelegramWebviewProxy?: { postEvent?: unknown };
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

const launchWindowMs = 10_000;
const initDataWaitMs = 4_000;
const exchangeTimeoutMs = 5_000;
const backoffsMs = [250, 750, 1_500, 2_500, 4_500];
const pause = (ms: number) =>
  new Promise<void>((resolve) => setTimeout(resolve, ms));
const launchParams = new URLSearchParams(
  typeof location === "undefined" ? "" : location.hash.slice(1),
);
const fragmentInitData = launchParams.get("tgWebAppData") ?? "";
let launchKey: string | undefined;
const sdkScript = () => document.getElementById("telegram-sdk");

type LaunchFailure =
  | { stage: "no_telegram" | "empty_init_data" | "network_error" }
  | { stage: "session_http"; status: number }
  | { stage: "invalid_session_response" };

type LaunchResult =
  | ({ kind: "session"; link: ChatLink | null } & ReturnType<
      typeof followBridge
    >["view"])
  | { kind: "not_admitted"; returnToChat: () => void }
  | { kind: "outside_telegram" | "retry" };

type ExchangeResult =
  | { link: ChatLink | null }
  | { failure: LaunchFailure; code?: "stale_init_data" | "not_admitted" };

function reportFailure(
  failure: LaunchFailure,
  bridge: Bridge | undefined,
  attempt: number,
) {
  const metadata = (value?: string) =>
    typeof value === "string" && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,31}$/.test(value)
      ? value
      : undefined;
  try {
    navigator.sendBeacon(
      "/telegram/launch-failure",
      new Blob(
        [
          JSON.stringify({
            ...failure,
            platform: metadata(
              bridge?.platform ??
                launchParams.get("tgWebAppPlatform") ??
                undefined,
            ),
            version: metadata(
              bridge?.version ??
                launchParams.get("tgWebAppVersion") ??
                undefined,
            ),
            attempt,
          }),
        ],
        { type: "application/json" },
      ),
    );
  } catch {
    // Diagnostics must never interrupt startup.
  }
}

async function exchange(
  initData: string,
  timeoutMs: number,
): Promise<ExchangeResult> {
  try {
    launchKey ??= Array.from(
      crypto.getRandomValues(new Uint8Array(32)),
      (byte) => byte.toString(16).padStart(2, "0"),
    ).join("");
    const response = await fetch("/telegram/session", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ init_data: initData, launch_key: launchKey }),
      credentials: "same-origin",
      mode: "same-origin",
      cache: "no-store",
      redirect: "error",
      signal: AbortSignal.timeout(Math.ceil(timeoutMs)),
    });
    if (!response.ok) {
      const { status } = response;
      const error: { code?: unknown } | null =
        status === 401 || status === 403
          ? await response.json().catch(() => null)
          : null;
      const code = error?.code;
      return {
        failure: { stage: "session_http", status },
        code:
          code === "stale_init_data" || code === "not_admitted"
            ? code
            : undefined,
      };
    }
    const data: { start_param?: unknown } | null = await response.json();
    if (
      !data ||
      (data.start_param !== null && typeof data.start_param !== "string")
    )
      return { failure: { stage: "invalid_session_response" } };
    forgetRetiredScope(response.headers.get(retiredScopeHeader));
    return { link: startLink(data.start_param) };
  } catch (error) {
    return {
      failure: {
        stage:
          error instanceof SyntaxError
            ? "invalid_session_response"
            : "network_error",
      },
    };
  }
}

export async function openTelegram(firstOpen = false): Promise<LaunchResult> {
  const telegramWindow = window as TelegramWindow;
  document.documentElement.dataset.telegram = "";
  const deadline = performance.now() + launchWindowMs;
  // These hints select a help screen only. The server still verifies every proof.
  let launchedFromTelegram =
    launchParams.has("tgWebAppData") ||
    launchParams.has("tgWebAppPlatform") ||
    typeof telegramWindow.TelegramWebviewProxy?.postEvent === "function" ||
    telegramWindow.parent !== telegramWindow;
  const { refresh, view } = followBridge(telegramWindow);
  const read = (preferFragment: boolean) => {
    const bridge = refresh();
    const initData = bridge?.initData;
    if (initData || (bridge?.platform && bridge.platform !== "unknown"))
      launchedFromTelegram = true;
    const sdkData = typeof initData === "string" ? initData : "";
    return {
      bridge,
      initData: preferFragment
        ? fragmentInitData || sdkData
        : sdkData || fragmentInitData,
    };
  };
  let transientFailures = 0;
  for (const [index, delay] of [0, ...backoffsMs].entries()) {
    const remaining = deadline - performance.now();
    if (remaining <= 0) break;
    const backoff = Math.min(delay, Math.max(0, remaining - 1_000));
    if (backoff) await pause(backoff);
    const waitUntil = Math.min(deadline, performance.now() + initDataWaitMs);
    const preferFragment = firstOpen && index === 0;
    let launch = read(preferFragment);
    while (!launch.initData && performance.now() < waitUntil) {
      await pause(Math.min(50, Math.max(0, waitUntil - performance.now())));
      launch = read(preferFragment);
    }
    const { bridge, initData } = launch;
    if (!initData) {
      reportFailure(
        { stage: bridge ? "empty_init_data" : "no_telegram" },
        bridge,
        index + 1,
      );
      continue;
    }
    const timeout = Math.min(exchangeTimeoutMs, deadline - performance.now());
    if (timeout <= 0) break;
    const result = await exchange(initData, timeout);
    if ("link" in result)
      return { kind: "session", ...view, link: result.link };
    const { failure, code } = result;
    reportFailure(failure, telegramWindow.Telegram?.WebApp, index + 1);
    if (code === "not_admitted") {
      view.close();
      const close = () => telegramWindow.Telegram?.WebApp?.close?.();
      return {
        kind: "not_admitted",
        returnToChat: () => {
          if (telegramWindow.Telegram?.WebApp?.close) close();
          else sdkScript()?.addEventListener("load", close, { once: true });
        },
      };
    }
    if (code === "stale_init_data") continue;
    const transient =
      failure.stage === "network_error" ||
      (failure.stage === "session_http" &&
        (failure.status === 408 ||
          failure.status === 429 ||
          failure.status >= 500));
    if (!transient || ++transientFailures > 2) break;
  }
  view.close();
  return { kind: launchedFromTelegram ? "retry" : "outside_telegram" };
}

function followBridge(telegramWindow: TelegramWindow) {
  const script = sdkScript();
  const resumes = new Set<() => void>();
  let active: Bridge | undefined;
  let connected: ReturnType<typeof connectBridge> | undefined;
  let back: (() => void) | null = null;
  const refresh = () => {
    const bridge = telegramWindow.Telegram?.WebApp;
    if (bridge !== active) {
      connected?.close();
      active = bridge;
      connected = bridge
        ? connectBridge(telegramWindow, bridge, () => {
            for (const resume of resumes) resume();
          })
        : undefined;
      connected?.setBack(back);
    }
    return bridge;
  };
  script?.addEventListener("load", refresh);
  return {
    refresh,
    view: {
      onResume(resume: () => void) {
        resumes.add(resume);
        return () => resumes.delete(resume);
      },
      setBack(handler: (() => void) | null) {
        back = handler;
        connected?.setBack(handler);
      },
      close() {
        script?.removeEventListener("load", refresh);
        resumes.clear();
        connected?.close();
      },
    },
  };
}

function connectBridge(
  telegramWindow: TelegramWindow,
  bridge: Bridge,
  resume: () => void,
) {
  const root = document.documentElement;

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
      telegramWindow.Telegram?.WebView?.postEvent?.("web_app_request_viewport");
  };
  const activate = (initial = false) => {
    // Before the first viewport report the SDK assumes it is expanded.
    if (initial || bridge.isExpanded !== true) bridge.expand?.();
    if (bridge.isVersionAtLeast?.("7.7") !== false)
      bridge.disableVerticalSwipes?.();
    syncTheme();
    refreshViewport();
    if (!initial) resume();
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
  const back = bridge.BackButton;
  let onBack: (() => void) | null = null;
  const click = () => onBack?.();
  const hasBack = back?.onClick && back.offClick && back.show && back.hide;
  if (hasBack) back.onClick?.(click);
  back?.hide?.();
  return {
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
      onBack = null;
      if (hasBack) back.offClick?.(click);
      back?.hide?.();
    },
  };
}
