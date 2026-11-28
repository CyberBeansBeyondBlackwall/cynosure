import { h, type VNode } from "snabbdom";
import type {
  ScenarioChange,
  ScenarioDetail,
  ScenarioGraph,
  ScenarioState,
  TextPart,
} from "../generated/api";
import { type Result, request } from "./api";
import { chatIcon } from "./chat-icon";
import type { chatTime } from "./chat-time";
import { type GraphRow, layoutScenario } from "./scenario-graph";
import { button, loadFeedback } from "./ui";
import "./scenario-views.css";

const path = (revision: string): `/api/${string}` =>
  `/api/workflows/changes/${encodeURIComponent(revision)}`;
export const scenarioApi = {
  changes: () => request<ScenarioChange[]>("/api/workflows/changes"),
  detail: (revision: string) => request<ScenarioDetail>(path(revision)),
};

// "change" is opened from the latest service line and offers a revert;
// "flow" is opened from the scenario list and only shows the current scheme.
export type ScenarioSheet = {
  kind: "scenario";
  name: string;
  mode: "change" | "flow";
};

const starterTitles: ReadonlyMap<string, string> = new Map([
  ["mail-triage", "Разбор почты"],
  ["internal-meeting-moves", "Перенос внутренних встреч"],
  ["morning-digest", "Утренняя сводка"],
  ["deadline-control", "Контроль поручений"],
]);
export const scenarioTitle = (name: string, title?: string) =>
  name.startsWith("mail-stats-")
    ? (title ?? "Статистика по почте")
    : (starterTitles.get(name) ?? title ?? name);

export const scenarioStatus = (enabled: boolean) =>
  enabled ? "Включён" : "Выключен";
const changedAt = (
  change: ScenarioChange,
  now: number,
  calendar: ReturnType<typeof chatTime>,
) => {
  const at = Number(change.at_ms);
  return calendar.day(at) === calendar.day(now)
    ? `изменён сегодня в ${calendar.time(at)}`
    : `изменён ${calendar.shortDate(at)}`;
};

const scenarioChanged = "Изменён сценарий ";

// Older service messages can contain the original wording in saved text.
export function scenarioServiceText(parts: TextPart[]): TextPart[] {
  const [first, ...rest] = parts;
  if (first?.kind !== "text") return parts;
  const text = first.text.replace(/^Изменен сценарии (?=«)/u, scenarioChanged);
  return text === first.text ? parts : [{ kind: "text", text }, ...rest];
}

const scenarioActions: Record<ScenarioChange["action"], string> = {
  added: "Добавлен сценарий ",
  edited: scenarioChanged,
  disabled: "Выключен сценарий ",
  enabled: "Включён сценарий ",
};

// Only the latest line per scenario opens the sheet.
export function scenarioLine(change: ScenarioChange, open: () => void) {
  const name = `«${scenarioTitle(change.name, change.title)}»`;
  return [
    scenarioActions[change.action],
    change.latest
      ? h(
          "button.scenario-link",
          { attrs: { type: "button" }, on: { click: open } },
          name,
        )
      : h("b", name),
  ];
}

export function scenarioChip(jump: () => void) {
  return h(
    "div.chat-pending.scenario-chip",
    { attrs: { "data-section": "assistant" } },
    [
      h(
        "button",
        {
          attrs: { type: "button", "aria-label": "Сценарий изменён" },
          on: { click: jump },
        },
        [h("span", "Сценарий изменён"), chatIcon("down")],
      ),
    ],
  );
}

export function scenarioList(
  changes: ScenarioChange[] | undefined,
  error: number | null,
  open: (name: string) => void,
  now: number,
  calendar: ReturnType<typeof chatTime>,
) {
  if (error !== null) return [loadFeedback(error)];
  if (!changes) return [h("p.muted", "Загрузка…")];
  const latest = changes.filter((c) => c.latest);
  return [
    ...(latest.length
      ? latest.map((c) =>
          h("div.scenario-list-row", { key: c.name }, [
            h(
              "button.scenario-link",
              { attrs: { type: "button" }, on: { click: () => open(c.name) } },
              scenarioTitle(c.name, c.title),
            ),
            h("small.muted", [
              scenarioStatus(c.enabled),
              ...(calendar.day(Number(c.at_ms)) === calendar.day(now)
                ? [h("span.scenario-updated", " · изменён сегодня")]
                : [` · ${changedAt(c, now, calendar)}`]),
            ]),
          ]),
        )
      : [h("p.muted", "Нет принятых сценариев.")]),
    h(
      "p.scenario-note.muted",
      "Новый сценарий — просто опишите в чате, что и когда делать.",
    ),
  ];
}

function laneView(row: Extract<GraphRow, { kind: "lane" }>) {
  return h("div.scenario-lane", [
    h("div.scenario-when", [
      h("span.muted", "если "),
      row.label,
      ...(row.rows.length ? [] : [" — ничего"]),
      ...(row.changed
        ? [h("span.scenario-updated", " · изменено сегодня")]
        : []),
    ]),
    ...rowsView(row.rows),
  ]);
}

function rowView(row: Exclude<GraphRow, { kind: "lane" }>): VNode {
  switch (row.kind) {
    case "step":
      return h("div.scenario-step", { attrs: { "data-step": row.step.kind } }, [
        h("div.scenario-kind", row.step.kind),
        ...(row.step.text ? [h("div", row.step.text)] : []),
        ...(row.step.protected
          ? [
              h(
                "div.scenario-approval",
                `только с вашего одобрения — ${row.step.protected}`,
              ),
            ]
          : []),
        ...(row.changed ? [h("div.scenario-updated", "изменено сегодня")] : []),
      ]);
    case "loop":
      return h("div.scenario-loop", [
        "↺ снова",
        h("span.muted", ` → «${row.target}»`),
      ]);
    case "join":
      return h("div.scenario-loop", [
        "↪ дальше",
        h("span.muted", ` → «${row.target}»`),
      ]);
  }
}

// Consecutive lanes after a branch hang off its "Если" card as one block.
function rowsView(rows: GraphRow[]): VNode[] {
  const out: VNode[] = [];
  let lanes: VNode[] = [];
  const close = () => {
    if (lanes.length) out.push(h("div.scenario-lanes", lanes));
    lanes = [];
  };
  for (const row of rows) {
    if (row.kind === "lane") lanes.push(laneView(row));
    else {
      close();
      out.push(rowView(row));
    }
  }
  close();
  return out;
}

export const scenarioGraph = (graph: ScenarioGraph, changedToday: boolean) =>
  h("div.scenario-graph", rowsView(layoutScenario(graph, changedToday)));

function stateView(value: ScenarioState | null, mark: boolean) {
  return value
    ? [
        h("p.scenario-status.muted", scenarioStatus(value.enabled)),
        value.graph
          ? scenarioGraph(value.graph, mark)
          : h("p.muted", "Схема недоступна."),
      ]
    : [h("p.muted", "Сценарий ещё не был включён.")];
}

export function scenarioDetails(
  sheet: ScenarioSheet,
  change: ScenarioChange,
  result: Result<ScenarioDetail> | undefined,
  now: number,
  calendar: ReturnType<typeof chatTime>,
  busy: boolean,
  revert: () => void,
  disable: () => void,
  enable: (commit: string) => void,
  edit: () => void,
) {
  if (!result) return [h("p.muted", "Загрузка…")];
  if (!result.ok) return [loadFeedback(result.status, { open: true })];
  const { current, prior, runs } = result.value;
  const today = calendar.day(Number(change.at_ms)) === calendar.day(now);
  const sub = h("p.scenario-sub.muted", changedAt(change, now, calendar));
  const actions = h("div.scenario-actions", [
    button("Изменить", edit, busy),
    ...(current.enabled
      ? [button("Выключить сценарий", disable, busy)]
      : current.restore_commit
        ? [
            button(
              "Включить сценарий",
              () => enable(current.restore_commit as string),
              busy,
            ),
          ]
        : []),
  ]);
  const statuses: Record<string, string> = {
    completed: "Завершён",
    denied: "Отклонён",
    failed: "Ошибка",
    active: "Выполняется",
  };
  const history = h("details.scenario-version", [
    h("summary.scenario-label", "История запусков"),
    ...(runs?.length
      ? [
          h(
            "ul",
            runs.map((run) =>
              h("li", { key: run.id }, [
                run.at
                  ? `${calendar.shortDate(Date.parse(run.at))} в ${calendar.time(Date.parse(run.at))} · `
                  : "",
                statuses[run.status] ?? run.status,
                h(
                  "small.muted",
                  { attrs: { title: run.commit } },
                  ` · ${run.commit.slice(0, 7)}`,
                ),
              ]),
            ),
          ),
        ]
      : [h("p.muted", "Запусков пока нет.")]),
  ]);
  if (sheet.mode === "flow")
    return [sub, actions, ...stateView(current, today), history];
  return [
    sub,
    actions,
    h("section.scenario-version", [
      h("h3.scenario-label", "Сейчас"),
      ...stateView(current, today),
    ]),
    h("details.scenario-version", [
      h("summary.scenario-label", "До этого"),
      ...stateView(prior, false),
    ]),
    history,
    ...(prior
      ? [h("div.scenario-actions", [button("Вернуть как было", revert, busy)])]
      : []),
  ];
}
