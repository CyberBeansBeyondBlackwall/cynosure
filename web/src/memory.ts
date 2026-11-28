import { h } from "snabbdom";
import type { EntityDetail, HistoryEvent } from "../generated/api";
import { type Model, value } from "./model";
import {
  bindings,
  button,
  field,
  linkEntity,
  moment,
  muted,
  object,
  response,
  type Send,
  source,
} from "./ui";

function tagMarks(detail: EntityDetail) {
  const marks = object(detail.slots["memory.TagMarks"]?.value);
  const mark =
    marks?.kind === "record" ? object(object(marks.data)?.tags) : null;
  if (mark?.kind !== "list" || !Array.isArray(mark.data)) return [];
  return mark.data.flatMap((item) => {
    const ref = object(item);
    if (ref?.kind !== "entity_ref" || typeof ref.data !== "string") return [];
    const id = ref.data;
    return [
      h("li", { key: id }, [linkEntity(id, detail.tag_labels[id] ?? id)]),
    ];
  });
}

function history(
  item: HistoryEvent,
  detail: EntityDetail,
  m: Model,
  send: Send,
) {
  const change = object(item.change);
  const operation =
    typeof change?.operation === "string" ? change.operation : "";
  const label =
    new Map([
      ["create", "Создана сущность"],
      ["set", "Записан компонент"],
      ["remove", "Удалён компонент"],
      ["merge", "Объединены сущности"],
      ["merge_tag", "Объединены теги"],
      ["add_tag", "Добавлен тег"],
      ["undo_merge", "Отменено объединение"],
    ]).get(operation) ??
    (operation || "Изменение");
  const { operation: _, ...fields } = change ?? {};
  return h("li.card", { key: item.id }, [
    h(
      "h3",
      typeof change?.name === "string" ? `${label}: ${change.name}` : label,
    ),
    h("p.muted", [moment(item.at, detail.time_zone), ` · Событие ${item.id}`]),
    ...(item.run !== null
      ? [muted(`Запуск: ${item.run} · Вызов: ${item.invocation ?? "—"}`)]
      : []),
    ...item.deltas.map((delta) =>
      h(
        "div.history-delta",
        { key: JSON.stringify([delta.entity, delta.name]) },
        [
          h(
            "strong",
            delta.entity === detail.id
              ? delta.name
              : `${delta.entity}: ${delta.name}`,
          ),
          h("div.delta-values", [
            h("div", [field(delta.before, detail.tag_labels)]),
            h("span", { attrs: { "aria-label": "стало" } }, "→"),
            h("div", [field(delta.after, detail.tag_labels)]),
          ]),
        ],
      ),
    ),
    ...(!item.deltas.length && operation !== "create"
      ? [
          bindings(
            Object.fromEntries(
              Object.entries(fields).map(([name, data]) => [
                name,
                typeof data === "string"
                  ? (detail.tag_labels[data] ?? data)
                  : data,
              ]),
            ),
            detail.tag_labels,
          ),
        ]
      : []),
    source(m, send, item.source, `history:${item.id}`),
  ]);
}

function entityView(m: Model, send: Send, id: string) {
  const detail = value(m.detail);
  if (!detail)
    return response(m.detail, () => send({ type: "detail", after: null }));
  const chips = tagMarks(detail);
  const slots = Object.entries(detail.slots);
  return h("div", [
    h("h2", detail.id),
    ...(id === detail.id ? [] : [muted(`Открыто по псевдониму: ${id}`)]),
    h("section", [
      h("h2", "Теги"),
      chips.length ? h("ul.tags", chips) : muted("Нет тегов."),
    ]),
    h("section", [
      h("h2", "Текущие компоненты"),
      ...(!slots.length ? [muted("Нет компонентов.")] : []),
      ...slots.flatMap(([name, c]) =>
        c
          ? [
              h("article.card", { key: name }, [
                h("h3", `${name}: ${c.type_id}`),
                h("div.slot-value", [field(c.value, detail.tag_labels)]),
                h("p.muted", [
                  moment(c.at, detail.time_zone),
                  ` · Событие ${c.event}`,
                ]),
                source(m, send, c.source, `component:${name}`),
              ]),
            ]
          : [],
      ),
    ]),
    h("section", [
      h("h2", "История изменений"),
      button("Обновить историю", () => send({ type: "detail", after: null })),
      detail.history.length
        ? h(
            "ol.history",
            detail.history.map((item) => history(item, detail, m, send)),
          )
        : muted("Нет изменений на этой странице."),
      ...(detail.next_history_after !== null
        ? [
            button("Следующая страница истории", () =>
              send({ type: "detail", after: detail.next_history_after }),
            ),
          ]
        : []),
    ]),
  ]);
}

function browse(m: Model, send: Send) {
  const page = value(m.entities);
  const tags = value(m.tags);
  return h("div", [
    h(
      "form.filters",
      {
        on: {
          submit: (e: Event) => {
            e.preventDefault();
            const data = new FormData(e.currentTarget as HTMLFormElement);
            send({
              type: "filter",
              q: String(data.get("q") ?? "").trim(),
              tag: String(data.get("tag") ?? m.tag),
            });
          },
        },
      },
      [
        h("label", [
          "Поиск по памяти",
          h("input", {
            attrs: {
              type: "search",
              name: "q",
              placeholder: "Фраза из компонента или источника",
            },
            props: { value: m.q },
          }),
        ]),
        h("label", [
          "Тег",
          h(
            "select",
            {
              attrs: { name: "tag", disabled: !tags },
              props: { value: m.tag },
            },
            [
              h("option", { attrs: { value: "" } }, "Все теги"),
              ...(m.tag && !tags?.some((t) => t.id === m.tag)
                ? [h("option", { attrs: { value: m.tag } }, m.tag)]
                : []),
              ...(tags ?? []).map((t) =>
                h("option", { key: t.id, attrs: { value: t.id } }, t.label),
              ),
            ],
          ),
        ]),
        h("button.primary", { attrs: { type: "submit" } }, "Найти"),
      ],
    ),
    ...(!tags ? [response(m.tags, () => send({ type: "tags" }))] : []),
    h("section", [
      h("h2", "Сущности"),
      page
        ? page.ids.length
          ? h(
              "ul.entities",
              page.ids.map((id) => h("li", { key: id }, [linkEntity(id)])),
            )
          : muted("Ничего не найдено.")
        : response(m.entities, () => send({ type: "entities", after: null })),
      ...(page?.next_after != null
        ? [
            button("Следующая страница сущностей", () =>
              send({ type: "entities", after: page.next_after }),
            ),
            button("К первой странице", () =>
              send({ type: "entities", after: null }),
            ),
          ]
        : []),
    ]),
  ]);
}

export function memoryView(m: Model, send: Send, id: string | null) {
  return h("main#content", { key: "memory" }, [
    h("div.heading", [
      h("div", [
        h("h1", "Память"),
        muted("Сущности, источники и журнал изменений."),
      ]),
    ]),
    ...(id
      ? [
          h("p", [h("a", { attrs: { href: "#memory" } }, "← Все сущности")]),
          entityView(m, send, id),
        ]
      : [browse(m, send)]),
  ]);
}
