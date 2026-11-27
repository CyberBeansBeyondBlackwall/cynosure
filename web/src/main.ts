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
          h("nav", { attrs: { "aria-label": "Разделы" } }, [
            h(
              "a",
              { attrs: { href: "/", "aria-current": memory ? false : "page" } },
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
window.addEventListener("hashchange", navigate);
navigate();
