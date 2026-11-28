import { h, type VNode } from "snabbdom";
import type {
  MorningSummary,
  TodoLetter,
  TodoRow,
  TodoStatus,
  TodoView,
} from "../generated/api";
import { get, type Result, request } from "./api";
import { sectionTitle } from "./chat-cards";
import { chatIcon } from "./chat-icon";
import { entityLink } from "./entity-sheet";
import "./chat-todo.css";

export const todoApi = {
  view: () => request<TodoView>("/api/todo"),
  letter: (id: string) => get<TodoLetter>("todo/letter", { id }),
  update: (id: string, from: TodoStatus, to: TodoStatus) =>
    request<void>("/api/todo", { id, from, to }),
};

export type TodoSheet =
  | { kind: "todo-lists"; message: string }
  | {
      kind: "todo-detail";
      row: TodoRow;
      message: string;
      letter?: Result<TodoLetter>;
      // The morning agent's note on this task.
      note?: string;
    };

type Actions = {
  show: (row: TodoRow) => void;
  sender: (row: TodoRow) => void;
  update: (row: TodoRow, to: TodoStatus) => void;
  busy: boolean;
};

export function activeLabel(count: number) {
  const n = count % 100;
  const ending =
    n >= 11 && n <= 14
      ? "дел"
      : n % 10 === 1
        ? "дело"
        : n % 10 >= 2 && n % 10 <= 4
          ? "дела"
          : "дел";
  return `${count} ${ending}`;
}

export const todoLink = (text: string, click: () => void, person = false) =>
  h(
    `button.chat-inline.todo-link${person ? ".todo-person" : ""}`,
    { attrs: { type: "button" }, on: { click } },
    text,
  );

function rowView(row: TodoRow, a: Actions, mutable: boolean) {
  const { content, status } = row;
  const text =
    content.kind === "mail"
      ? [
          h("b", [
            content.person
              ? entityLink(content.sender || content.email, true, () =>
                  a.sender(row),
                )
              : content.sender || content.email,
          ]),
          " · ",
          todoLink(content.subject || "Без темы", () => a.show(row)),
        ]
      : [todoLink(content.title, () => a.show(row))];
  return h("div.todo-row", { key: row.id, attrs: { "data-state": status } }, [
    ...(mutable
      ? [
          h(
            "button.todo-box",
            {
              attrs: {
                type: "button",
                disabled: a.busy,
                role: status === "dropped" ? false : "checkbox",
                "aria-checked":
                  status === "dropped" ? false : String(status === "done"),
                "aria-label":
                  status === "dropped"
                    ? "Вернуть"
                    : status === "open"
                      ? "Отметить сделанным"
                      : "Снять отметку",
              },
              on: {
                click: () => a.update(row, status === "open" ? "done" : "open"),
              },
            },
            status === "open"
              ? []
              : [chatIcon(status === "done" ? "check" : "cross")],
          ),
        ]
      : []),
    h("div.todo-body", [
      h("div.todo-text", text),
      h("small.todo-why", [row.carried, row.why].filter(Boolean).join(" · ")),
    ]),
    // The drop button keeps its place in every state so ticking a row never rewraps it.
    ...(mutable
      ? [
          h(
            "button.todo-drop",
            {
              class: { "todo-drop-hidden": status !== "open" },
              attrs: {
                type: "button",
                disabled: a.busy || status !== "open",
                "aria-hidden": status !== "open" ? "true" : false,
                tabindex: status !== "open" ? -1 : false,
                "aria-label": "Убрать",
              },
              on: { click: () => a.update(row, "dropped") },
            },
            [chatIcon("cross")],
          ),
        ]
      : []),
  ]);
}

function group(
  title: string,
  rows: TodoRow[],
  a: Actions,
  description?: string,
  mutable: (r: TodoRow) => boolean = () => true,
) {
  return h("div.todo-group", [
    h("h3.todo-label", title),
    ...(description ? [h("small.todo-why", description)] : []),
    ...(rows.length
      ? rows.map((row) => rowView(row, a, mutable(row)))
      : [h("p.chat-section-empty.muted", "Пока пусто.")]),
  ]);
}

export function todoWidget(
  view: TodoView | undefined,
  a: Actions,
  lists: () => void,
  message: string,
  error: string | null,
  retry: () => void,
) {
  return h(
    "section.chat-section.todo-widget",
    { attrs: { id: `todo-${message}`, "data-todo": "tasks" } },
    [
      sectionTitle("Задачи", "task", Boolean(view?.active)),
      ...(error
        ? [
            h("p.muted", { attrs: { role: "status" } }, [
              error,
              " ",
              todoLink("Обновить", retry),
            ]),
          ]
        : []),
      ...(view
        ? [
            ...(view.mail.length ? [group("Почта", view.mail, a)] : []),
            ...(view.actions.length ? [group("Дела", view.actions, a)] : []),
            ...(!view.mail.length && !view.actions.length
              ? [h("p.chat-section-empty.muted", "Нет задач.")]
              : []),
            h("p.todo-lists-summary", [
              todoLink("Списки", lists),
              `: по понедельникам ${view.monday.length} · жду от других ${view.waiting.length}`,
            ]),
          ]
        : !error
          ? [h("p.muted", "Загрузка…")]
          : []),
    ],
  );
}

// «Задачи» as the morning's agent selected them: every letter, the chosen
// open actions in its order (carried-over first), and closed rows as they are.
export function morningTodos(
  view: TodoView,
  summary: MorningSummary | undefined,
): { view: TodoView; hidden: number } {
  if (!summary) return { view, hidden: 0 };
  const rank = (row: TodoRow) => summary.tasks.indexOf(row.id);
  const shown = view.actions.filter(
    (row) => row.status !== "open" || rank(row) >= 0,
  );
  shown.sort(
    (a, b) =>
      Number(Boolean(b.carried)) - Number(Boolean(a.carried)) ||
      rank(a) - rank(b),
  );
  return {
    view: { ...view, actions: shown },
    hidden: view.actions.length - shown.length,
  };
}

export const hiddenNote = (count: number) =>
  h("p.todo-why", `Ещё ${count} подождут — /задачи.`);

export const overflowNote = (count: number) =>
  h("p.todo-why", `Не добавлено дел из-за лимита: ${count}.`);

export function todoLists(view: TodoView | undefined, a: Actions): VNode[] {
  if (!view) return [h("p.muted", "Списки пока недоступны.")];
  const admitted = new Set(view.actions.map((row) => row.id));
  return [
    group(
      "По понедельникам",
      view.monday,
      a,
      "Крупные дела поднимаются по расписанию",
      (row) => admitted.has(row.id),
    ),
    group(
      "Жду от других",
      view.waiting,
      a,
      "Поручения из сценария напоминаний",
      () => false,
    ),
  ];
}

export function todoDetails(
  open: Extract<TodoSheet, { kind: "todo-detail" }>,
  actions: {
    profile: (id: string, label: string) => void;
    sender: () => void;
    discuss: () => void;
  },
) {
  const { content, why } = open.row;
  const entity = content.kind === "action" ? content.entity : null;
  const note = open.note ? [h("p.entity-note", open.note)] : [];
  if (content.kind === "action")
    return [
      h("p", why),
      ...note,
      ...(entity
        ? [
            todoLink("Связанная запись", () =>
              actions.profile(entity, content.title),
            ),
          ]
        : []),
    ];
  return [
    h("p.todo-why", [
      content.person
        ? entityLink(content.sender || content.email, true, actions.sender)
        : content.sender || content.email,
      ` · ${content.email}`,
    ]),
    ...note,
    open.letter?.ok
      ? h("p.todo-letter", open.letter.value.body)
      : h("p.muted", open.letter?.message ?? "Загрузка письма…"),
    ...(content.reply_url
      ? [
          h(
            "a.todo-external",
            {
              attrs: {
                href: content.reply_url,
                target: "_blank",
                rel: "noreferrer",
              },
            },
            "Ответить в почте ↗",
          ),
        ]
      : []),
    todoLink("Обсудить с ассистентом", actions.discuss),
  ];
}
