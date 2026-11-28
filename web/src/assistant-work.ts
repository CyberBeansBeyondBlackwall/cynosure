import { h, type VNode } from "snabbdom";
import type {
  AssistantWork,
  WorkConversation,
  WorkPerson,
  WorkReceipt,
  WorkRun,
  WorkScenario,
} from "../generated/api";
import { get, type Result, request } from "./api";
import { rich, sectionTitle } from "./chat-cards";
import { chatIcon } from "./chat-icon";
import { alert, button } from "./ui";
import "./assistant-work.css";

export const workApi = {
  report: (morning: string) =>
    get<AssistantWork>("assistant-work", { morning }),
  savedReport: (id: string) =>
    request<AssistantWork>(
      `/api/assistant-work/messages/${encodeURIComponent(id)}`,
    ),
  conversation: (source: string) =>
    request<WorkConversation>(
      `/api/assistant-work/conversation/${encodeURIComponent(source)}`,
    ),
};
type Profile = (id: string, label: string) => void;
export type WorkSheet =
  | { kind: "work-details"; row: WorkReceipt; mail?: Result<WorkConversation> }
  | { kind: "work-other"; report: AssistantWork }
  | { kind: "work-scenario"; scenario: WorkScenario };

const link = (label: string, click: () => void, person = false) =>
  h(
    person ? "button.work-link.work-person" : "button.work-link",
    {
      attrs: { type: "button" },
      on: { click },
    },
    label,
  );
const personLink = ({ id, name }: WorkPerson, profile: Profile) =>
  id ? link(name, () => profile(id, name), true) : name;
const subtitle = (text: string) => h("h3.work-label", text);
const archiveCount = (report: AssistantWork) =>
  Object.values(report.archived).reduce<number>(
    (n, count) => n + (count ?? 0),
    0,
  );
const countLabel = (count: number, forms: string[]) =>
  `${count} ${forms[new Intl.PluralRules("ru").select(count) === "one" ? 0 : new Intl.PluralRules("ru").select(count) === "few" ? 1 : 2]}`;

// Only a run the scheduler actually triggered is done. A run whose time has
// passed without a trigger did not happen and is shown as not done.
export function planMark(run: WorkRun): "done" | "missed" | "planned" {
  if (run.state === "triggered") return "done";
  return run.state === "due" ? "missed" : "planned";
}

export function workView(
  result: Result<AssistantWork> | undefined,
  profile: Profile,
  show: (sheet: WorkSheet) => void,
  retry: () => void,
) {
  const children: VNode[] = [sectionTitle("Работа ассистента", "assistant")];
  if (!result)
    children.push(
      h(
        "p.chat-section-empty.muted",
        { attrs: { role: "status" } },
        "Загрузка…",
      ),
    );
  else if (!result.ok)
    children.push(
      alert("Не удалось загрузить работу ассистента."),
      button("Повторить", retry),
    );
  else {
    const report = result.value;
    const group = (title: string, rows: WorkReceipt[]) =>
      h("div.work-group", [
        subtitle(title),
        ...rows.map((row) =>
          h("div.work-row", { key: row.id }, [
            h("span.work-mark", { attrs: { "aria-hidden": "true" } }, [
              chatIcon("check"),
            ]),
            h("div", [
              row.mail
                ? h("div", [
                    personLink(row.mail.person, profile),
                    " · ",
                    link(row.mail.subject, () =>
                      show({ kind: "work-details", row }),
                    ),
                  ])
                : link("Подробности", () =>
                    show({ kind: "work-details", row }),
                  ),
              h("div.work-note", rich(row.action, profile)),
            ]),
          ]),
        ),
      ]);
    if (report.mail.length)
      children.push(group("Сделано без вас · почта", report.mail));
    if (report.other.length)
      children.push(
        group("Сделано без вас · локальные действия", report.other),
      );
    const archived = archiveCount(report);
    const statuses = report.statuses.length;
    const folded = report.folded?.length ?? 0;
    if (statuses || archived || folded) {
      const summary = [
        folded
          ? countLabel(folded, ["письмо", "письма", "писем"]) + " по сценариям"
          : "",
        statuses
          ? countLabel(statuses, [
              "статус от команды",
              "статуса от команды",
              "статусов от команды",
            ])
          : "",
        archived
          ? `${countLabel(archived, ["письмо", "письма", "писем"])} — в архив`
          : "",
      ]
        .filter(Boolean)
        .join(", ");
      children.push(
        h("p.work-summary", [
          link("Остальное", () => show({ kind: "work-other", report })),
          `: ${summary}`,
        ]),
      );
    } else if (!(report.mail.length || report.other.length)) {
      children.push(
        h("p.chat-section-empty.muted", "Нет подтверждённых действий."),
      );
    }
    const time = new Intl.DateTimeFormat("ru", {
      timeZone: report.time_zone,
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    });
    children.push(
      h("div.work-group", [
        subtitle("Сделаю сегодня"),
        ...(report.plan.length
          ? report.plan.map((run) => {
              const mark = planMark(run);
              const past = mark === "done";
              const at = time.format(new Date(run.at));
              return h(
                "div.work-row.work-plan",
                {
                  key: run.id,
                  attrs: {
                    "data-past": past,
                    "data-missed": mark === "missed",
                  },
                },
                [
                  h(
                    "time.work-mark",
                    { attrs: { datetime: run.at, title: at } },
                    past ? [chatIcon("check")] : at,
                  ),
                  h("div", [
                    h("div", past ? run.done_label : run.label),
                    h("div.work-note", [
                      ...(mark === "missed" ? ["Запуск пропущен · "] : []),
                      link(run.scenario.title, () =>
                        show({ kind: "work-scenario", scenario: run.scenario }),
                      ),
                    ]),
                  ]),
                ],
              );
            })
          : [h("p.chat-section-empty.muted", "Нет запланированных запусков.")]),
      ]),
    );
  }
  return h("section.chat-section.assistant-work", children);
}

export function workSheet(
  open: WorkSheet,
  profile: Profile,
  show: (sheet: WorkSheet) => void,
  edit: () => void,
): { title: string; content: VNode[] } {
  switch (open.kind) {
    case "work-details": {
      const { row, mail } = open;
      return {
        title: row.mail?.subject ?? "Выполненное действие",
        content: [
          ...(mail?.ok
            ? [
                h("article.work-mail", [
                  h("div.work-note", [
                    h("strong", mail.value.sender),
                    ` · ${mail.value.received}`,
                  ]),
                  h("p.work-mail-body", mail.value.body),
                ]),
              ]
            : row.mail
              ? [
                  mail
                    ? alert("Письмо недоступно.")
                    : h("p.muted", { attrs: { role: "status" } }, "Загрузка…"),
                ]
              : []),
          ...(row.note.length
            ? [h("aside.work-silent-note.muted", rich(row.note, profile))]
            : []),
          h("details.work-disclosure.work-scenario-disclosure", [
            h("summary", ["Сценарий", chatIcon("right")]),
            link("Открыть сценарий", () =>
              show({ kind: "work-scenario", scenario: row.scenario }),
            ),
            ...(row.scenario.local_reminder ? [link("Изменить", edit)] : []),
          ]),
        ],
      };
    }
    case "work-other": {
      const rows = (statuses: AssistantWork["statuses"]) =>
        h(
          "ul.work-statuses",
          statuses.map(({ person, action }) =>
            h("li", { key: person.id ?? undefined }, [
              personLink(person, profile),
              " · ",
              ...rich(action, profile),
            ]),
          ),
        );
      const { statuses, archived } = open.report;
      const folded = open.report.folded ?? [];
      const types = Object.entries(archived);
      return {
        title: "Остальное",
        content: [
          ...(statuses.length
            ? [subtitle("Статусы от команды"), rows(statuses.slice(0, 3))]
            : []),
          ...(statuses.length > 3
            ? [
                h("details.work-disclosure", [
                  h("summary", `ещё ${statuses.length - 3}`),
                  rows(statuses.slice(3)),
                ]),
              ]
            : []),
          ...(folded.length
            ? [
                subtitle("Почта"),
                h(
                  "ul.work-statuses",
                  folded.map((row) =>
                    h("li", { key: row.id }, [
                      ...(row.mail
                        ? [personLink(row.mail.person, profile), " · "]
                        : []),
                      link(row.mail?.subject ?? "Подробности", () =>
                        show({ kind: "work-details", row }),
                      ),
                      h("div.work-note", rich(row.action, profile)),
                    ]),
                  ),
                ),
              ]
            : []),
          ...(types.length
            ? [
                subtitle("В архиве"),
                h(
                  "ul.work-statuses",
                  types.map(([name, count]) =>
                    h("li", { key: name }, `${name} · ${count}`),
                  ),
                ),
              ]
            : []),
        ],
      };
    }
    case "work-scenario": {
      const { scenario } = open;
      return {
        title: scenario.title,
        content: [
          h(
            "p",
            scenario.local_reminder
              ? "По расписанию проверяет поручения и сроки. Напоминание при расхождении записывается в локальную историю; письмо не отправляется."
              : scenario.rule_revision
                ? "Действие записано в журнале по этому сценарию."
                : "По расписанию собирает данные для утренней сводки.",
          ),
          ...(scenario.local_reminder ? [button("Изменить", edit)] : []),
        ],
      };
    }
  }
}
