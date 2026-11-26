import {
  attributesModule,
  classModule,
  eventListenersModule,
  h,
  init,
  propsModule,
  type VNode,
} from "snabbdom";
import type { Inbox, Notification } from "../generated/api";
import { inboxView } from "./inbox";
import { memoryView } from "./memory";
import { initial, type Message, routeFromHash, update } from "./model";

const mount = document.getElementById("app");
if (!mount) throw new Error("Missing mount point");
const patch = init([
  attributesModule,
  classModule,
  eventListenersModule,
  propsModule,
]);
let node: VNode | Element = mount;
let model = initial;
function send(message: Message) {
  const [next, ...effects] = update(model, message);
  if (next !== model) {
    model = next;
    const screen = model.route.screen;
    node = patch(
      node,
      h("div#app", [
        h("header", [
          h("div.top", [
            h("span.brand", "Cynosure"),
            h("nav", { attrs: { "aria-label": "Разделы" } }, [
              h(
                "a",
                {
                  attrs: {
                    href: "#inbox",
                    "aria-current": screen === "inbox" ? "page" : false,
                  },
                },
                "Входящие",
              ),
              h(
                "a",
                {
                  attrs: {
                    href: "#memory",
                    "aria-current": screen === "memory" ? "page" : false,
                  },
                },
                "Память",
              ),
            ]),
          ]),
        ]),
        model.route.screen === "inbox"
          ? inboxView(model, send)
          : memoryView(model, send, model.route.entity),
      ]),
    );
  }
  for (const effect of effects) void effect().then(send);
}
function navigate() {
  const route = routeFromHash(location.hash);
  document.title = `${route.screen === "inbox" ? "Входящие" : "Память"} · Cynosure`;
  send({ type: "route", route });
  window.scrollTo(0, 0);
}
window.addEventListener("hashchange", navigate);
navigate();

const events = new EventSource("/api/events");
function consume<T>(event: MessageEvent, message: (data: T) => Message) {
  try {
    const data: T = JSON.parse(event.data);
    send(message(data));
  } catch (error) {
    console.error("Invalid Cynosure event", error);
    send({ type: "connection", state: "offline" });
  }
}
events.addEventListener("inbox", (e) =>
  consume<Inbox>(e, (inbox) => ({ type: "snapshot", inbox })),
);
events.addEventListener("notification", (e) =>
  consume<Notification>(e, (note) => ({ type: "notice", note })),
);
events.addEventListener("error", () =>
  send({ type: "connection", state: "offline" }),
);
