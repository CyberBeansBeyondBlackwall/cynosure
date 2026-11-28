import { h } from "snabbdom";
import { request } from "./api";
import { alert, muted } from "./ui";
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
) {
  let name = defaultAssistantName;
  let loaded = false;
  let pending = false;
  let draft: string | undefined;
  let error: string | undefined;

  async function update(next?: string) {
    if (pending) return;
    pending = true;
    error = undefined;
    repaint();
    const result = await request<Name>(
      endpoint,
      next === undefined ? undefined : { name: next },
      { headers: headers(), signal: AbortSignal.timeout(10_000) },
    );
    pending = false;
    if (result.ok) {
      name = result.value.name;
      loaded = true;
      if (next !== undefined || draft?.trim() === name) draft = undefined;
    } else {
      error = result.message;
    }
    repaint();
  }

  return {
    name: () => name,
    refresh: () => update(),
    editor: () => {
      if (!loaded)
        return error
          ? [
              alert(error),
              h(
                "button",
                {
                  attrs: { type: "button" },
                  on: { click: () => void update() },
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
        next === name;
      return [
        h(
          "form.assistant-name-form",
          {
            on: {
              submit: (event: Event) => {
                event.preventDefault();
                if (!pending && !invalid) void update(next);
              },
            },
          },
          [
            h("label", { attrs: { for: "assistant-name" } }, "Имя ассистента"),
            h("input#assistant-name", {
              attrs: { type: "text", autocomplete: "off", readonly: pending },
              props: { value: draft ?? name },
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
        ...(error ? [alert(error)] : []),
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
