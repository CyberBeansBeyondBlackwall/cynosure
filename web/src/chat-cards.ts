import { h, type VNode } from "snabbdom";
import type {
  ChatAnswer,
  ChatBody,
  ChatDraft,
  ChatEntityId,
  DecisionPage,
  TextPart,
} from "../generated/api";
import type { DecisionAction } from "./chat-decisions";
import { chatIcon } from "./chat-icon";
import { movesLabel } from "./decision-words";
import { scenarioGraph } from "./scenario-views";

export type OpenProfile = (id: ChatEntityId, label: string) => void;
export const plain = (parts: TextPart[]) =>
  parts.map((p) => (p.kind === "text" ? p.text : p.label)).join("");
export const rich = (
  parts: TextPart[],
  open: OpenProfile,
  openMail?: (sequence: string) => void,
) =>
  parts.map((part) => {
    if (part.kind === "text") return part.text;
    if (part.kind === "mail")
      return openMail
        ? h(
            "button.chat-inline.content-link",
            {
              attrs: { type: "button", "aria-haspopup": "dialog" },
              on: { click: () => openMail(part.sequence) },
            },
            part.label,
          )
        : part.label;
    return h(
      "button.chat-inline.person-link",
      {
        attrs: { type: "button" },
        on: { click: () => open(part.id, part.label) },
      },
      part.label,
    );
  });

// Saved cards can predate the stricter question and caption checks.
export function decisionQuestion(card: DecisionPage["card"]): TextPart[] {
  const [first, ...rest] = card.question;
  if (first?.kind !== "text") return card.question;
  if (first.text.startsWith("Отметить письмо для ручной проверки")) {
    const topic = card.draft && plain(card.draft.caption).split(" · ").at(-1);
    return [
      {
        kind: "text",
        text: topic
          ? `Подтвердить запрос по письму «${topic}»?`
          : "Подтвердить запрос по письму?",
      },
    ];
  }
  const text = first.text.replace(
    /^Подтверждаем(?:\s+ли)?(?=\s|[?…]|$)/iu,
    "Подтвердить",
  );
  return text === first.text
    ? card.question
    : [{ kind: "text", text }, ...rest];
}

const legacyPolicy =
  "Политика почты требует вашего подтверждения этого действия.";

const outcomes = {
  approved: "Одобрено",
  rejected: "Отклонено",
  revising: "На доработке",
  closed: "Закрыто",
};
export type CardActions = {
  profile: OpenProfile;
  select: (id: string) => void;
  discuss: (page: DecisionPage) => void;
  decide: (page: DecisionPage, answer: ChatAnswer | "undo" | "reopen") => void;
  edit: (page: DecisionPage) => void;
  when: (ms: number) => string;
  blocked: (page: DecisionPage, action: DecisionAction) => boolean;
  status: (page: DecisionPage) => string | undefined;
  /** The wait line of a repeated request, said from the message's time. */
  waiting: (page: DecisionPage) => string | undefined;
  /** What moves forward after the answer, each a link to its entity. */
  moves: (page: DecisionPage) => TextPart[][];
  openMoves: (page: DecisionPage, outcomes: TextPart[][]) => void;
};
function draft(d: ChatDraft, open: OpenProfile, edit?: VNode, edited = false) {
  if (d.scenario)
    return h("div.chat-scenario", [
      scenarioGraph(d.scenario, false),
      h("details.scenario-code", [
        h("summary", rich(d.caption, open)),
        h("div.chat-draft-text", d.text),
      ]),
    ]);
  return h("div.chat-draft", [
    h("div.chat-draft-meta", [
      h("small", rich(d.caption, open)),
      ...(edit ? [edit] : []),
    ]),
    ...(edited ? [h("small", "правка ваша")] : []),
    h("div.chat-draft-text", d.text),
  ]);
}
export function decisionOutcome(page: DecisionPage, when: CardActions["when"]) {
  const { card, state, receipt, change_until: due } = page;
  if (state === "pending") return "";
  if (card.draft?.scenario && state === "approved") return "Сценарий включён";
  if (card.draft?.scenario && state === "rejected") return "Сценарий отклонён";
  if (page.kind === "draft_review" && state === "approved")
    return "Черновик одобрен";
  if (
    page.kind !== "exact_approval" ||
    state === "revising" ||
    state === "closed"
  )
    return outcomes[state];
  if (receipt?.kind === "delayed") return "Выполню, как только смогу";
  if (receipt?.kind === "failed") return "Не удалось выполнить";
  if (receipt?.kind === "completed")
    return `Выполнено в ${when(receipt.at_ms)}`;
  const accepted = state === "approved";
  const fallback = accepted ? "Принято" : "Отклонено";
  if (due === undefined) return fallback;
  const authored = accepted ? card.yes_outcome : card.no_outcome;
  if (authored && authored !== fallback) return `${authored} в ${when(due)}`;
  if (!accepted) return fallback;
  const verb = card.yes_label === "Отправить" ? "Отправлю" : "Выполню";
  return `${verb} в ${when(due)}`;
}
function decision(page: DecisionPage, active: boolean, a: CardActions) {
  const { card, state, change_until: due } = page;
  const pending = state === "pending";
  const canChange =
    due !== undefined && (!page.receipt || page.receipt.kind === "delayed");
  const question = decisionQuestion(card);
  // Older approvals stored the review question in the draft field.
  const legacyQuestion =
    page.kind === "exact_approval" &&
    card.yes_label === "Подтвердить действие" &&
    !page.editable &&
    !plain(card.draft?.caption ?? []).includes("@");
  const extra =
    card.extra?.length && plain(card.extra).trim() !== legacyPolicy
      ? card.extra
      : undefined;
  const waiting = a.waiting(page);
  const moves = a.moves(page);
  const status = a.status(page);
  const subline = { class: { "chat-card-control-hidden": !pending } };
  return h(
    "div.chat-card",
    {
      key: page.id,
      attrs: {
        "data-state": state,
        "data-receipt": page.receipt?.kind ?? "none",
        "data-page": page.id,
        inert: !active,
        "aria-hidden": active ? false : "true",
      },
    },
    [
      h("div.chat-question", [
        h("h3", rich(question, a.profile)),
        ...(waiting ? [h("p.muted.chat-waiting", subline, waiting)] : []),
        ...(extra ? [h("p.muted", subline, rich(extra, a.profile))] : []),
        ...(moves.length
          ? [
              h(
                "button.chat-inline.content-link.chat-moves",
                {
                  class: { "chat-card-control-hidden": !pending },
                  attrs: { type: "button", disabled: !pending },
                  on: { click: () => a.openMoves(page, moves) },
                },
                movesLabel(moves.length),
              ),
            ]
          : []),
        ...(card.draft && !legacyQuestion
          ? [
              draft(
                card.draft,
                a.profile,
                page.editable
                  ? h(
                      "button.chat-inline.chat-draft-edit",
                      {
                        class: { "chat-card-control-hidden": !pending },
                        attrs: {
                          type: "button",
                          disabled: !pending || a.blocked(page, "edit"),
                        },
                        on: { click: () => a.edit(page) },
                      },
                      "редактировать",
                    )
                  : undefined,
                !!page.editable && page.previous_drafts.length > 0,
              ),
            ]
          : []),
        ...page.previous_drafts.map((d) =>
          h("div.chat-previous", [
            h("small", "Предыдущий черновик"),
            draft(d, a.profile),
          ]),
        ),
      ]),
      h("div.chat-answer-slot", [
        h(
          pending ? "div.chat-answer" : "div.chat-answer.chat-outcome",
          pending
            ? [
                h(
                  "button.primary",
                  {
                    attrs: {
                      type: "button",
                      disabled: a.blocked(page, "yes"),
                      title: card.yes_label,
                    },
                    on: { click: () => a.decide(page, "yes") },
                  },
                  "Да",
                ),
                h(
                  "button.chat-discuss",
                  {
                    attrs: { type: "button" },
                    on: { click: () => a.discuss(page) },
                  },
                  "Обсудить",
                ),
                h(
                  "button",
                  {
                    attrs: {
                      type: "button",
                      disabled: a.blocked(page, "no"),
                      title: card.no_label,
                    },
                    on: { click: () => a.decide(page, "no") },
                  },
                  "Нет",
                ),
              ]
            : [
                h("span", [
                  ...(state === "approved" && page.receipt?.kind !== "failed"
                    ? [chatIcon("check")]
                    : state === "rejected" || page.receipt?.kind === "failed"
                      ? [chatIcon("cross")]
                      : []),
                  decisionOutcome(page, a.when),
                  ...(canChange || page.undoable
                    ? [
                        " ",
                        h("span.chat-outcome-action", [
                          "· ",
                          h(
                            "button.chat-inline",
                            {
                              attrs: {
                                type: "button",
                                disabled: a.blocked(
                                  page,
                                  canChange ? "reopen" : "undo",
                                ),
                              },
                              on: {
                                click: () =>
                                  a.decide(page, canChange ? "reopen" : "undo"),
                              },
                            },
                            canChange ? "изменить" : "отменить",
                          ),
                        ]),
                      ]
                    : []),
                ]),
              ],
        ),
        ...(status
          ? [
              h(
                "small.chat-queue-status",
                { attrs: { role: "status" } },
                status,
              ),
            ]
          : []),
      ]),
    ],
  );
}

export function decisionDeck(
  pages: DecisionPage[],
  selected: string | undefined,
  a: CardActions,
) {
  const index = Math.max(
    0,
    pages.findIndex((p) => p.id === selected),
  );
  const go = (i: number) => {
    const page = pages[i];
    if (page) a.select(page.id);
  };
  const arrow = (label: string, icon: "left" | "right", i: number) =>
    h(
      "button",
      {
        attrs: { type: "button", "aria-label": label, disabled: !pages[i] },
        on: { click: () => go(i) },
      },
      [chatIcon(icon)],
    );
  return h("div.chat-deck", [
    ...(pages.length > 1
      ? [
          h("nav.chat-pager", { attrs: { "aria-label": "Страницы решений" } }, [
            arrow("Предыдущее", "left", index - 1),
            h(
              "span.chat-dots",
              pages.map((p, i) => {
                const question = plain(decisionQuestion(p.card));
                const state =
                  p.receipt?.kind === "failed" ? "rejected" : p.state;
                return h("span", {
                  key: p.id,
                  attrs: {
                    "data-state": state,
                    "aria-current": i === index ? "true" : false,
                    role: "img",
                    "aria-label": `${question} · ${p.receipt?.kind === "failed" || p.receipt?.kind === "delayed" ? decisionOutcome(p, a.when) : state === "pending" ? "Ждёт ответа" : outcomes[state]}`,
                    title: question,
                  },
                });
              }),
            ),
            arrow("Следующее", "right", index + 1),
          ]),
        ]
      : []),
    h(
      "div.chat-viewport",
      {
        attrs: { "data-index": index },
        hook: {
          insert: ({ elm }) => {
            swipe(elm as HTMLElement, (delta) => {
              // Read the current order from the patched track, not the insertion render.
              const next = (elm as HTMLElement).querySelectorAll<HTMLElement>(
                ".chat-card",
              )[Number((elm as HTMLElement).dataset.index) + delta];
              if (next?.dataset.page) a.select(next.dataset.page);
            });
          },
        },
      },
      [
        h(
          "div.chat-track",
          { style: { transform: `translateX(${-100 * index}%)` } },
          pages.map((p, i) => decision(p, i === index, a)),
        ),
      ],
    ),
  ]);
}

function swipe(view: HTMLElement, go: (delta: number) => void) {
  let gesture:
    | {
        id: number;
        x: number;
        y: number;
        t: number;
        dx: number;
        dragging: boolean;
      }
    | undefined;
  let blockClick = false;
  const track = () => view.firstElementChild as HTMLElement;
  view.addEventListener("pointerdown", (e) => {
    if (!e.isPrimary || e.button !== 0) return;
    blockClick = false;
    gesture = {
      id: e.pointerId,
      x: e.clientX,
      y: e.clientY,
      t: e.timeStamp,
      dx: 0,
      dragging: false,
    };
  });
  view.addEventListener("pointermove", (e) => {
    if (!gesture || e.pointerId !== gesture.id) return;
    const dx = e.clientX - gesture.x;
    const dy = e.clientY - gesture.y;
    if (!gesture.dragging) {
      if (Math.max(Math.abs(dx), Math.abs(dy)) < 10) return;
      if (Math.abs(dy) > Math.abs(dx)) {
        gesture = undefined;
        return;
      }
      view.setPointerCapture(e.pointerId);
      gesture.dragging = true;
      track().classList.add("dragging");
    }
    const i = Number(view.dataset.index);
    const edge = dx > 0 ? i === 0 : i === track().childElementCount - 1;
    gesture.dx = edge ? dx * 0.25 : dx;
    track().style.transform = `translateX(calc(${-i * 100}% + ${gesture.dx}px))`;
  });
  function end(e: PointerEvent) {
    if (!gesture || e.pointerId !== gesture.id) return;
    const g = gesture;
    gesture = undefined;
    if (!g.dragging) return;
    blockClick = true;
    track().classList.remove("dragging");
    if (
      e.type === "pointerup" &&
      (Math.abs(g.dx) > 70 ||
        Math.abs(g.dx) / Math.max(1, e.timeStamp - g.t) > 0.5)
    )
      go(g.dx < 0 ? 1 : -1);
    track().style.transform = `translateX(${-100 * Number(view.dataset.index)}%)`;
  }
  view.addEventListener("pointerup", end);
  view.addEventListener("pointercancel", end);
  view.addEventListener("lostpointercapture", (e) => {
    // Transferring implicit touch capture from a child also bubbles this event.
    if (e.target === view) end(e);
  });
  view.addEventListener(
    "click",
    (e) => {
      if (blockClick && e.detail !== 0) {
        e.stopPropagation();
        e.preventDefault();
        blockClick = false;
      }
    },
    true,
  );
}

type SectionRole = "decision" | "task" | "assistant" | "day";
export const sectionTitle = (
  text: string,
  role?: SectionRole,
  attention = false,
) =>
  h(
    "h2.chat-section-title",
    { attrs: { "data-section": role ?? false, "data-attention": attention } },
    text,
  );
// Interim addition while the producer's generated union is landing. A changed
// generated Contact shape will fail at the typed call in the body renderer.
type ContactShape = {
  kind: "contact";
  name: string;
  telegram: string | null;
  phone: string | null;
  email: string | null;
};
type GeneratedContact = Extract<ChatBody, { kind: "contact" }>;
export type Contact = [GeneratedContact] extends [never]
  ? ContactShape
  : GeneratedContact;
export function contactView(c: ContactShape) {
  return h("div.chat-contact", [
    h("h3", c.name),
    h(
      "dl",
      (
        [
          ["Telegram", c.telegram],
          ["Телефон", c.phone],
          ["Почта", c.email],
        ] as const
      ).flatMap(([key, val]) => (val ? [h("dt", key), h("dd", val)] : [])),
    ),
  ]);
}
