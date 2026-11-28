import {
  attributesModule,
  classModule,
  eventListenersModule,
  h,
  init,
  propsModule,
  styleModule,
  type VNode,
} from "snabbdom";
import { assistantAvatar } from "./assistant-identity";
import { mountChat } from "./chat";
import type { Outbox } from "./chat-outbox";
import { demoAction } from "./live-morning";
import { memoryView } from "./memory";
import { initial, type Message, routeFromHash, update } from "./model";
import { openTelegram } from "./telegram";
import { inTelegram } from "./web-context";

const mount = document.getElementById("app") as HTMLElement;
if (!mount) throw new Error("Missing mount point");
const patch = init([
  attributesModule,
  classModule,
  eventListenersModule,
  propsModule,
  styleModule,
]);
let node: VNode | Element = mount;
let model = initial;
let closeChat: (() => void) | undefined;
type TelegramLaunch = Awaited<ReturnType<typeof openTelegram>>;
let telegram: Extract<TelegramLaunch, { kind: "session" }> | undefined;
let lastView: Parameters<typeof render> | undefined;
function repaintDemo() {
  if (lastView) render(...lastView);
}
let demoOutbox: Outbox | undefined;
const morningDemo = demoAction(
  "/api/debug/live-morning",
  "демо: утро",
  "собираю сводку…",
  "Не удалось запустить утро. Подробности в журнале сервера.",
  repaintDemo,
  () => demoOutbox,
);
const meetingDemo = demoAction(
  "/api/debug/meeting-protocol",
  "демо: протокол",
  "готовлю черновик протокола…",
  "Не удалось подготовить протокол. Подробности в журнале сервера.",
  repaintDemo,
  () => demoOutbox,
  morningDemo.done,
);
const demoActions = [morningDemo, meetingDemo];

type Theme = "dark" | "light";
const themeKey = "cynosure-theme";
const root = document.documentElement;
document.addEventListener(
  "keydown",
  (event) => {
    if (event.key === "Tab") root.dataset.keyboardFocus = "";
  },
  true,
);
document.addEventListener(
  "pointerdown",
  () => {
    delete root.dataset.keyboardFocus;
    root.dataset.pointerPressed = "";
  },
  true,
);
document.addEventListener(
  "pointermove",
  (event) => {
    if (event.pointerType === "mouse" && event.buttons === 0)
      delete root.dataset.pointerPressed;
  },
  true,
);

function savedTheme(): Theme {
  try {
    if (localStorage.getItem(themeKey) === "light") return "light";
  } catch {
    // A denied storage permission should not prevent opening the app.
  }
  return "dark";
}
if (!inTelegram) root.dataset.theme = savedTheme();
function toggleTheme() {
  const next = root.dataset.theme === "dark" ? "light" : "dark";
  root.dataset.theme = next;
  try {
    localStorage.setItem(themeKey, next);
  } catch {
    // The theme still applies for this page when persistence is unavailable.
  }
}

function send(message: Message) {
  const [next, ...effects] = update(model, message);
  model = next;
  if (model.route.screen === "memory") {
    render(memoryView(model, send, model.route.entity), true);
  }
  for (const effect of effects) void effect().then(send);
}

function render(
  view: VNode,
  memory: boolean,
  settings?: VNode,
  name = "Cynosure",
  activity = "",
) {
  lastView = [view, memory, settings, name, activity];
  const actions = memory ? [] : demoActions;
  const busy =
    !memory &&
    (activity || actions.map((action) => action.busy()).find(Boolean));
  node = patch(
    node,
    h("div#app", { class: { "chat-app": !memory } }, [
      h("header", [
        h("div.top", [
          h("div.header-identity", [
            ...(memory ? [] : [assistantAvatar(32)]),
            h("div.header-label", [
              h("span.brand", name),
              ...(busy
                ? [
                    h("div.header-status", { attrs: { role: "status" } }, [
                      busy,
                      h(
                        "span.header-dots",
                        { attrs: { "aria-hidden": "true" } },
                        [h("span"), h("span"), h("span")],
                      ),
                    ]),
                  ]
                : []),
            ]),
          ]),
          ...(memory
            ? [
                h("nav", { attrs: { "aria-label": "Разделы" } }, [
                  h(
                    "a",
                    { attrs: { href: inTelegram ? "#chat" : "/" } },
                    "Чат",
                  ),
                ]),
              ]
            : [
                ...actions.map((action) => action.control() || null),
                settings ?? null,
              ]),
        ]),
        ...actions.map((action) => action.status() || null),
      ]),
      view,
    ]),
  );
}

function navigate() {
  const route = routeFromHash(location.hash);
  document.title = `${route.screen === "memory" ? "Память" : "Чат"} · Cynosure`;
  if (route.screen === "memory") {
    closeChat?.();
    closeChat = undefined;
    send({ type: "route", route });
    window.scrollTo(0, 0);
  } else if (!closeChat) {
    // Leave the debug route synchronously; its in-flight requests must not repaint chat.
    model = { ...model, route };
    closeChat = mountChat(
      (view, settings, name, busy) => render(view, false, settings, name, busy),
      inTelegram
        ? undefined
        : (repaint) =>
            h(
              "button.theme-toggle",
              {
                attrs: {
                  type: "button",
                  "aria-pressed": String(root.dataset.theme === "light"),
                },
                on: {
                  click: () => {
                    toggleTheme();
                    repaint();
                  },
                },
              },
              "Светлая тема",
            ),
      telegram && { ...telegram, onLoadAuthFailure: showTelegramRetry },
      {
        bind: (outbox) => {
          demoOutbox = outbox;
        },
        settled: () => {
          for (const action of demoActions) action.discover();
        },
      },
    );
  }
}
async function loadDisplayFonts() {
  // Match every served unicode range before mounting the UI. This keeps label
  // and chip geometry stable from the first render, including a cold cache.
  const text = "Cynosure Решения Ł Ґ Ҙ";
  try {
    await Promise.all(
      [500, 600].map((weight) =>
        document.fonts.load(`${weight} 16px Oswald`, text),
      ),
    );
  } catch {
    // Keep the fallback consistent when a bundled font cannot be loaded.
    root.classList.add("display-fallback");
  }
}

function showTelegramLaunch(
  launch: Exclude<TelegramLaunch, { kind: "session" }>,
) {
  const button = (label: string, click: (event: MouseEvent) => void) =>
    h(
      "button.telegram-launch-retry",
      { attrs: { type: "button" }, on: { click } },
      label,
    );
  let message: string;
  let action: VNode | undefined;
  switch (launch.kind) {
    case "not_admitted":
      message = "Чтобы открыть демо, отправьте боту код приглашения.";
      action = button("Вернуться в чат", launch.returnToChat);
      break;
    case "outside_telegram":
      message = "Откройте Cynosure из чата с ботом в Telegram.";
      break;
    case "retry":
      message = "Cynosure пока не открылся";
      action = button("Попробовать ещё раз", (event) => {
        const element = event.currentTarget as HTMLButtonElement;
        element.disabled = true;
        void start().finally(() => {
          element.disabled = false;
        });
      });
      break;
  }
  node = patch(
    node,
    h("div#app", [h("main.telegram-launch", [h("h1", message), action])]),
  );
}

function showTelegramRetry() {
  closeChat?.();
  closeChat = undefined;
  telegram?.close();
  telegram = undefined;
  showTelegramLaunch({ kind: "retry" });
}

function navigateIfReady() {
  if (!inTelegram || telegram) navigate();
}

async function start(firstOpen = false) {
  const fonts = loadDisplayFonts();
  if (inTelegram) {
    const launch = await openTelegram(firstOpen);
    if (launch.kind !== "session") {
      await fonts;
      showTelegramLaunch(launch);
      return;
    }
    telegram = launch;
  }
  await fonts;
  window.addEventListener("hashchange", navigateIfReady);
  navigate();
  if (!inTelegram) for (const action of demoActions) action.discover();
}
if (inTelegram) {
  window.addEventListener(
    "pagehide",
    () => {
      closeChat?.();
      telegram?.close();
    },
    { once: true },
  );
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) location.reload();
  });
}
void start(true);

// Best effort: registration failure must not prevent online use.
if (!inTelegram && "serviceWorker" in navigator)
  void navigator.serviceWorker.register("/offline-worker.js").catch(() => {});
