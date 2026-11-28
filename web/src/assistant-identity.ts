import { h } from "snabbdom";
import { request } from "./api";
import { entryStatus, type Outbox } from "./chat-outbox";
import { loadFeedback, muted } from "./ui";
import { inTelegram } from "./web-context";

export const defaultAssistantName = "Сайя";

export function assistantAvatar(size: number, label = "") {
  return h("img.assistant-avatar", {
    attrs: {
      src: `${inTelegram ? "/telegram" : ""}/src/avatar-saya.svg`,
      width: size,
      height: size,
      alt: label,
    },
  });
}

const endpoint = "/api/assistant-name";
type Name = { name: string };

export function assistantIdentity(
  repaint: () => void,
  headers: () => Record<string, string>,
  outbox: () => Outbox | undefined,
) {
  let name = defaultAssistantName;
  let loaded = false;
  let loading = false;
  let draft: string | undefined;
  let error: number | undefined;
  let version = 0;
  const entry = () => outbox()?.latest("name");
  const shown = () => {
    const action = entry();
    return action?.kind === "name" && !action.failed ? action.body.name : name;
  };
  async function refresh() {
    if (loading) return;
    const read = version;
    loading = true;
    const result = await request<Name>(endpoint, undefined, {
      headers: headers(),
      signal: AbortSignal.timeout(10_000),
    });
    loading = false;
    if (read !== version) return;
    if (result.ok) {
      name = result.value.name;
      loaded = true;
      error = undefined;
    } else {
      error = result.status;
    }
    repaint();
  }
  async function save(next: string) {
    if (await outbox()?.enqueue({ kind: "name", body: { name: next } })) {
      draft = undefined;
      repaint();
    }
  }

  return {
    name: shown,
    refresh,
    saved(next: string) {
      version++;
      name = next;
      loaded = true;
    },
    editor: () => {
      const action = entry();
      const pending = Boolean(action && !action.failed);
      const status = action && entryStatus(action);
      if (!loaded)
        return error !== undefined
          ? [
              loadFeedback(error),
              h(
                "button",
                {
                  attrs: { type: "button" },
                  on: { click: () => void refresh() },
                },
                "Повторить загрузку имени",
              ),
            ]
          : [muted("Загрузка имени…")];

      const next = draft?.trim();
      const invalid =
        !next ||
        [...next].length > 40 ||
        /[\p{Cc}\u2028\u2029]/u.test(next) ||
        next === shown();
      return [
        h(
          "form.assistant-name-form",
          {
            on: {
              submit: (event: Event) => {
                event.preventDefault();
                if (!pending && !invalid) void save(next);
              },
            },
          },
          [
            h("label", { attrs: { for: "assistant-name" } }, "Имя ассистента"),
            h("input#assistant-name", {
              attrs: { type: "text", autocomplete: "off", readonly: pending },
              props: { value: pending ? shown() : (draft ?? shown()) },
              on: {
                input: (event: Event) => {
                  draft = (event.target as HTMLInputElement).value;
                  repaint();
                },
              },
            }),
            h(
              "button",
              { attrs: { type: "submit", disabled: pending || invalid } },
              "Сохранить имя",
            ),
          ],
        ),
        ...(status
          ? [h("p.muted.action-status", { attrs: { role: "status" } }, status)]
          : []),
      ];
    },
  };
}

export const activityLabels = {
  idle: "",
  mail: "разбираю почту…",
  summary: "собираю сводку…",
  reply: "отвечаю…",
} as const;
