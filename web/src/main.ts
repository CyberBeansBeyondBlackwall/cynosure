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
import { mountChat } from "./chat";
import { memoryView } from "./memory";
import { initial, type Message, routeFromHash, update } from "./model";

const mount = document.getElementById("app");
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
root.dataset.theme = savedTheme();
function toggleTheme(event: Event) {
  const next = root.dataset.theme === "dark" ? "light" : "dark";
  root.dataset.theme = next;
  (event.currentTarget as HTMLButtonElement).setAttribute(
    "aria-pressed",
    String(next === "light"),
  );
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

function render(view: VNode, memory: boolean, profile?: VNode) {
  node = patch(
    node,
    h("div#app", { class: { "chat-app": !memory } }, [
      h("header", [
        h("div.top", [
          h("div", [
            h("span.brand", "Cynosure"),
            ...(profile ? [profile] : []),
          ]),
          h("div.top-controls", [
            h("nav", { attrs: { "aria-label": "Разделы" } }, [
              h(
                "a",
                {
                  attrs: { href: "/", "aria-current": memory ? false : "page" },
                },
                "Чат",
              ),
              h(
                "a",
                {
                  attrs: {
                    href: "#memory",
                    "aria-current": memory ? "page" : false,
                  },
                },
                "Память",
              ),
            ]),
            h(
              "button.theme-toggle",
              {
                attrs: {
                  type: "button",
                  "aria-pressed": String(root.dataset.theme === "light"),
                },
                on: { click: toggleTheme },
              },
              "Светлая тема",
            ),
          ]),
        ]),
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
    closeChat = mountChat((view, profile) => render(view, false, profile));
  }
}
async function start() {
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
}
void start();

// Best effort: registration failure must not prevent online use.
if ("serviceWorker" in navigator)
  void navigator.serviceWorker.register("/offline-worker.js").catch(() => {});
