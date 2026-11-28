import { h, type VNode } from "snabbdom";
import type { SlotEntry } from "../generated/api";
import type { Message, Model } from "./model";
import { entityHref, value } from "./model";

export type Send = (message: Message) => void;
type Json = SlotEntry["value"] | undefined;
export const button = (
  text: string | VNode[],
  click: () => void,
  disabled = false,
  primary = false,
) =>
  typeof text === "string"
    ? h(
        "button",
        {
          attrs: { type: "button", disabled },
          class: { primary },
          on: { click },
        },
        text,
      )
    : h(
        "button",
        {
          attrs: { type: "button", disabled },
          class: { primary },
          on: { click },
        },
        text,
      );
export const linkEntity = (id: string, label = id) =>
  h("a", { attrs: { href: entityHref(id) } }, label);
export const muted = (text: string) => h("p.muted", text);
export const alert = (text: string) =>
  h("p.feedback.error", { attrs: { role: "alert" } }, text);
export type LoadState = number | "opening" | "retrying";
type LoadContext = { open?: boolean; missing?: string };
function loadMessage(state: LoadState, context: LoadContext) {
  if (state === "opening") return "Открываю…";
  const action = context.open ? "открыть" : "загрузить";
  if (state === "retrying") return `Не получилось ${action}, пробую ещё раз…`;
  if (state === 401 || state === 403)
    return "Не удалось подтвердить доступ к приложению.";
  if (state === 404 && context.missing) return context.missing;
  return `Не получилось ${action}. Попробуйте ещё раз.`;
}
export const loadFeedback = (state: LoadState, context: LoadContext = {}) =>
  h("p.muted", { attrs: { role: "status" } }, loadMessage(state, context));

export function response(
  remote:
    | Model["entities"]
    | Model["detail"]
    | Model["tags"]
    | NonNullable<Model["source"]>["result"],
  retry?: () => void,
): VNode {
  if (remote && "ok" in remote && !remote.ok)
    return h("div", [
      loadFeedback(remote.status, { missing: "Запись не найдена." }),
      ...(retry ? [button("Повторить загрузку", retry)] : []),
    ]);
  return h("p.muted", { attrs: { role: "status" } }, "Загрузка…");
}

export const object = (
  data: Json,
): Exclude<
  Json,
  undefined | null | string | number | boolean | Json[]
> | null =>
  data && typeof data === "object" && !Array.isArray(data) ? data : null;

export function field(
  data: Json,
  tags: Partial<Record<string, string>> = {},
): VNode | string {
  if (Array.isArray(data))
    return h(
      "ul.values",
      data.map((item) => h("li", [field(item, tags)])),
    );
  const obj = object(data);
  if (obj) {
    if (obj.kind === "entity_ref" && typeof obj.data === "string")
      return linkEntity(obj.data, tags[obj.data] ?? obj.data);
    if (typeof obj.kind === "string" && Object.hasOwn(obj, "data"))
      return field(obj.data, tags);
    return bindings(obj, tags);
  }
  return typeof data === "boolean"
    ? data
      ? "Да"
      : "Нет"
    : data == null
      ? "—"
      : String(data);
}

export function bindings(
  data: Record<string, Json>,
  tags: Partial<Record<string, string>> = {},
): VNode {
  return h(
    "dl.fields",
    Object.entries(data).map(([name, v]) =>
      h("div", { key: name }, [h("dt", name), h("dd", [field(v, tags)])]),
    ),
  );
}
export function source(
  m: Model,
  send: Send,
  id: string,
  anchor: string,
): VNode {
  const open = m.source?.ref.anchor === anchor ? m.source : null;
  const found = open && value(open.result);
  return h("div.source", [
    h(
      "button",
      {
        attrs: { type: "button", "aria-expanded": String(Boolean(open)) },
        on: { click: () => send({ type: "source", ref: { id, anchor } }) },
      },
      open ? `Скрыть источник: ${id}` : `Источник: ${id}`,
    ),
    ...(open
      ? [
          found
            ? h("pre.source-text", found.text)
            : response(open.result, () => {
                send({ type: "closeSource" });
                send({ type: "source", ref: { id, anchor } });
              }),
        ]
      : []),
  ]);
}
export function moment(at: string, timeZone: string): VNode {
  const instant = new Date(at);
  const label = new Intl.DateTimeFormat("ru", {
    timeZone,
    dateStyle: "medium",
    timeStyle: "medium",
  }).format(instant);
  return h(
    "time",
    { attrs: { datetime: at, title: timeZone } },
    `${label} · ${timeZone}`,
  );
}
