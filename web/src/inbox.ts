import { h } from "snabbdom";
import type {
  Approval,
  Ask,
  AskDecision,
  Choice,
  Decision,
  Question,
} from "../generated/api";
import { calendarReschedule } from "./calendar-reschedule";
import { type Model, value } from "./model";
import { morningDigest } from "./morning-digest";
import {
  alert,
  button,
  linkEntity,
  muted,
  response,
  type Send,
  source,
} from "./ui";

const labels: Record<Choice["action"], string> = {
  approve_tag: "Утвердить тег",
  reject_tag: "Отклонить тег",
  merge_synonym: "Объединить теги",
  confirm_match: "Подтвердить совпадение",
  keep_separate: "Оставить раздельно",
};
function approval(item: Approval, send: Send, busy: boolean) {
  const decide = (
    verdict: Extract<Decision, { kind: "approval" }>["verdict"],
  ) =>
    send({
      type: "decide",
      decision: {
        kind: "approval",
        run: item.run,
        invocation: item.invocation,
        verdict,
      },
    });
  return h(
    "article.card",
    { key: JSON.stringify([item.run, item.invocation]) },
    [
      h("h3", item.title),
      muted(item.reason),
      ...(item.recipient ? [h("p", `Кому: ${item.recipient}`)] : []),
      ...(item.subject ? [h("p", `Тема: ${item.subject}`)] : []),
      h("p.message-text", item.text),
      h("div.actions", [
        button("Одобрить", () => decide("approved"), busy, true),
        button("Отклонить", () => decide("denied"), busy),
      ]),
    ],
  );
}
function ask(item: Ask, send: Send, busy: boolean) {
  const decide = (decision: AskDecision) =>
    send({
      type: "decide",
      decision: { kind: "ask", token: item.token, decision },
    });
  return h("article.card.message-draft", { key: `ask:${item.token}` }, [
    h(
      "h3",
      item.calendar ? "Согласовать перенос встречи" : "Черновик сообщения",
    ),
    ...(item.calendar
      ? [
          calendarReschedule(item.calendar),
          h("h4", "Черновик ответа · только имитация"),
        ]
      : []),
    h("p.recipient", `Кому: ${item.draft.recipient}`),
    h("p.message-text", item.draft.text),
    h("div.actions", [
      button(
        item.calendar ? "Одобрить перенос" : "Одобрить",
        () => decide({ action: "approve" }),
        busy,
        true,
      ),
      button("Отклонить", () => decide({ action: "reject" }), busy),
    ]),
    h(
      "form",
      {
        on: {
          submit: (e: Event) => {
            e.preventDefault();
            if (busy) return;
            const form = e.currentTarget as HTMLFormElement;
            const comment = form.elements.namedItem(
              "comment",
            ) as HTMLTextAreaElement;
            const text = comment.value.trim();
            comment.setCustomValidity(text ? "" : "Введите комментарий.");
            if (comment.reportValidity()) decide({ action: "comment", text });
          },
        },
      },
      [
        h("label", [
          "Комментарий",
          h("textarea", {
            attrs: {
              name: "comment",
              rows: 2,
              required: true,
              maxlength: 4096,
              disabled: busy,
            },
            on: {
              input: (e: Event) =>
                (e.target as HTMLTextAreaElement).setCustomValidity(""),
            },
          }),
        ]),
        h(
          "button",
          { attrs: { type: "submit", disabled: busy } },
          "Вернуть с комментарием",
        ),
      ],
    ),
  ]);
}
function question(item: Question, m: Model, send: Send) {
  const frozen = Boolean(m.decision);
  const approve = item.choices.find((c) => c.action === "approve_tag");
  const preview = m.preview?.input.event === item.event ? m.preview : null;
  const choice = preview && value(preview.result);
  const tags = value(m.tags);
  const decide = (key: string, target: string | null) =>
    send({
      type: "decide",
      decision: { kind: "structure", event: item.event, key, target },
    });
  return h("article.card", { key: item.event }, [
    h(
      "h3",
      item.question.kind === "phantom_tag"
        ? `Новый тег: ${item.question.label}`
        : "Возможное совпадение",
    ),
    ...(item.question.kind === "uncertain_match"
      ? [
          h("p", [
            linkEntity(item.question.from),
            " → ",
            linkEntity(item.question.into),
          ]),
        ]
      : []),
    source(m, send, item.evidence, `question:${item.event}`),
    h(
      "div.actions",
      item.choices.map((c) =>
        button(
          labels[c.action],
          () => decide(c.key, null),
          frozen,
          c.action === "approve_tag" || c.action === "confirm_match",
        ),
      ),
    ),
    ...(approve
      ? [
          h(
            "details",
            {
              on: {
                toggle: (e: Event) => {
                  if (
                    e.target instanceof HTMLDetailsElement &&
                    e.target.open &&
                    !m.tags
                  )
                    send({ type: "tags" });
                },
              },
            },
            [
              h("summary", "Объединить с утверждённым тегом"),
              tags
                ? tags.length
                  ? h("label", [
                      "Целевой тег",
                      h(
                        "select",
                        {
                          attrs: { disabled: frozen },
                          props: { value: preview?.input.target ?? "" },
                          on: {
                            change: (e: Event) => {
                              const target = (e.target as HTMLSelectElement)
                                .value;
                              send(
                                target
                                  ? {
                                      type: "preview",
                                      input: {
                                        event: item.event,
                                        key: approve.key,
                                        target,
                                      },
                                    }
                                  : { type: "cancelPreview" },
                              );
                            },
                          },
                        },
                        [
                          h("option", { attrs: { value: "" } }, "Выберите тег"),
                          ...tags.map((t) =>
                            h(
                              "option",
                              { key: t.id, attrs: { value: t.id } },
                              t.label,
                            ),
                          ),
                        ],
                      ),
                    ])
                  : muted("Нет утверждённых тегов.")
                : response(m.tags, () => send({ type: "tags" })),
              ...(preview
                ? choice?.endpoints
                  ? [
                      h("p", [
                        linkEntity(choice.endpoints[0]),
                        " → ",
                        linkEntity(choice.endpoints[1]),
                      ]),
                      button(
                        "Подтвердить объединение",
                        () => decide(choice.key, preview.input.target),
                        frozen,
                        true,
                      ),
                    ]
                  : [
                      response(preview.result, () =>
                        send({ type: "preview", input: preview.input }),
                      ),
                    ]
                : []),
            ],
          ),
        ]
      : []),
  ]);
}

export function inboxView(m: Model, send: Send) {
  const inbox = value(m.inbox);
  const busy = Boolean(m.decision);
  return h("main#content", { key: "inbox" }, [
    h("div.heading", [
      h("div", [
        h("h1", "Входящие"),
        h("p.muted", "Запросы и вопросы, которые ждут вашего решения."),
      ]),
      h(
        "span.connection",
        { attrs: { role: "status" } },
        {
          live: "Обновляется автоматически",
          offline: "Связь прервана · переподключение",
          connecting: "Подключение…",
        }[m.connection],
      ),
    ]),
    h("div.actions", [
      button(
        "Обновить входящие",
        () => send({ type: "inbox", after: null }),
        busy,
      ),
    ]),
    ...(m.feedback
      ? [
          m.feedback.error
            ? alert(m.feedback.text)
            : h("p.feedback", { attrs: { role: "status" } }, m.feedback.text),
        ]
      : []),
    ...(inbox
      ? [
          ...(inbox.morning_digest
            ? [
                morningDigest(
                  inbox.morning_digest,
                  inbox,
                  inbox.digest_questions.map((q) => question(q, m, send)),
                ),
              ]
            : []),
          h("section#pending-decisions", [
            h("h2", "Запросы на подтверждение"),
            ...inbox.asks.map((item) => ask(item, send, busy)),
            ...inbox.approvals.map((a) => approval(a, send, busy)),
            ...(!inbox.approvals.length && !inbox.asks.length
              ? [muted("Нет запросов на подтверждение.")]
              : []),
          ]),
          h("section", [
            h("h2", "Вопросы о структуре"),
            ...inbox.questions.map((q) => question(q, m, send)),
            ...(!inbox.questions.length
              ? [muted("Нет вопросов на этой странице.")]
              : []),
            ...(inbox.next_question_after !== null
              ? [
                  button(
                    "Следующая страница вопросов",
                    () =>
                      send({ type: "inbox", after: inbox.next_question_after }),
                    busy,
                  ),
                ]
              : []),
          ]),
        ]
      : [response(m.inbox, () => send({ type: "inbox", after: null }))]),
    ...(m.notes.length
      ? [
          h("section", [
            h("h2", "Последние уведомления"),
            h(
              "ul.notices",
              m.notes.map((n) => h("li", { key: n.sequence }, n.message)),
            ),
          ]),
        ]
      : []),
  ]);
}
