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
import { liveMorning } from "./live-morning";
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
let telegram: Awaited<ReturnType<typeof openTelegram>> = null;
let lastView: Parameters<typeof render> | undefined;
const demo = liveMorning(() => {
  if (lastView) render(...lastView);
});

type Theme = "dark" | "light";
const themeKey = "cynosure-theme";
const root = document.documentElement;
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
  const busy = !memory && (activity || demo.busy());
  const demoStatus = !memory && demo.status();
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
            : [demo.control() || null, settings ?? null]),
        ]),
        ...(demoStatus ? [demoStatus] : []),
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
      telegram ?? undefined,
    );
  }
}
async function start() {
  if (inTelegram) {
    telegram = await openTelegram();
    if (!telegram) {
      mount.textContent =
        "Не удалось открыть Cynosure. Откройте приложение из бота в Telegram.";
      return;
    }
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
  window.addEventListener("hashchange", navigate);
  navigate();
  if (!inTelegram) demo.discover();
}
void start();

// Best effort: registration failure must not prevent online use.
if (!inTelegram && "serviceWorker" in navigator)
  void navigator.serviceWorker.register("/offline-worker.js").catch(() => {});
