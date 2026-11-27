import { h, type VNode } from "snabbdom";
import "./slash-menu.css";

// Each command summons a fresh copy of a morning-summary widget into the
// thread; there are no separate permanent screens.
export const slashCommands = [
  ["/решения", "что ждёт вашего «Да / Нет»"],
  ["/задачи", "что сделать самому: почта и дела"],
  ["/списки", "по понедельникам, жду от других"],
  ["/день", "встречи сегодня"],
  ["/работа", "что ассистент сделал и сделает сегодня"],
  ["/сценарии", "по каким правилам работает ассистент"],
] as const;

export const slashMatches = (input: string) =>
  input.startsWith("/")
    ? slashCommands.filter(([command]) => command.startsWith(input.trim()))
    : [];

// Grows out of the input field like Telegram's menu: the same surface and
// frame without a gap, the command in bold and its hint in grey right after.
export function slashComposer(
  input: string,
  pick: (command: string) => void,
  disabled: boolean,
  field: VNode,
) {
  const matches = slashMatches(input);
  return h(
    "div.slash-composer",
    { class: { "slash-open": !!matches.length } },
    [
      ...(matches.length
        ? [
            h(
              "div.slash-menu",
              { attrs: { role: "menu", "aria-label": "Команды" } },
              matches.map(([command, hint]) =>
                h(
                  "button",
                  {
                    key: command,
                    attrs: { type: "button", role: "menuitem", disabled },
                    on: { click: () => pick(command) },
                  },
                  [h("b", command), h("span", hint)],
                ),
              ),
            ),
          ]
        : []),
      field,
    ],
  );
}
