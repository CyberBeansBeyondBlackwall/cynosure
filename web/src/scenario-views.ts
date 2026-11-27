import { h, type VNode } from "snabbdom";
import type {
  ScenarioChange,
  ScenarioDetail,
  ScenarioGraph,
  ScenarioState,
} from "../generated/api";
import { type Result, request } from "./api";
import { type GraphRow, layoutScenario } from "./scenario-graph";
import { alert, button } from "./ui";
import "./scenario-views.css";

const path = (revision: string) =>
  `/api/workflows/changes/${encodeURIComponent(revision)}`;
export const scenarioApi = {
  changes: () => request<ScenarioChange[]>("/api/workflows/changes"),
  detail: (revision: string) => request<ScenarioDetail>(path(revision)),
  viewed: (revision: string) => request<void>(path(revision), {}),
};

// "change" is opened from the latest service line and offers a revert;
// "flow" is opened from the scenario list and only shows the current scheme.
export type ScenarioSheet = {
  kind: "scenario";
  name: string;
  mode: "change" | "flow";
};

export const scenarioStatus = (enabled: boolean) =>
  enabled ? "Включён" : "Выключен";
const day = new Intl.DateTimeFormat("ru", { day: "numeric", month: "long" });
const time = new Intl.DateTimeFormat("ru", { timeStyle: "short" });
const sameDay = (a: number, b: number) =>
  new Date(a).toDateString() === new Date(b).toDateString();
const changedAt = (change: ScenarioChange, now: number) => {
  const at = Number(change.at_ms);
  return sameDay(at, now)
    ? `изменён сегодня в ${time.format(at)}`
    : `изменён ${day.format(at)}`;
};

// Every change, a revert included, reads the same. Only the latest line per
// scenario opens the sheet, so a tap never asks "which state will this undo".
export function scenarioLine(change: ScenarioChange, open: () => void) {
  const name = `«${change.name}»`;
  return [
    "Изменён сценарий ",
    change.latest
      ? h(
          "button.scenario-link",
          { attrs: { type: "button" }, on: { click: open } },
          name,
        )
      : h("b", name),
  ];
}

// Drawn, not a font glyph: cap height and letter weight with square ends.
export const downArrow = () =>
  h(
    "svg.scenario-arrow",
    {
      attrs: {
        viewBox: "0 0 10 12",
        "aria-hidden": "true",
        focusable: "false",
      },
    },
    [
      h("path", {
        attrs: {
          d: "M5 0.5V10.5M1 6.5L5 10.5L9 6.5",
          fill: "none",
          stroke: "currentColor",
          "stroke-width": "1.8",
          "stroke-linecap": "square",
          "stroke-linejoin": "miter",
        },
      }),
    ],
  );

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
        ["Сценарий изменён", downArrow()],
      ),
    ],
  );
}

export function scenarioList(
  changes: ScenarioChange[] | undefined,
  error: string | null,
  open: (name: string) => void,
) {
  if (error) return [alert(error)];
  if (!changes) return [h("p.muted", "Загрузка…")];
  const latest = changes.filter((c) => c.latest);
  const now = Date.now();
  return [
    ...(latest.length
      ? latest.map((c) =>
          h("div.scenario-list-row", { key: c.name }, [
            h(
              "button.scenario-link",
              { attrs: { type: "button" }, on: { click: () => open(c.name) } },
              c.name,
            ),
            h("small.muted", [
              scenarioStatus(c.enabled),
              ...(sameDay(Number(c.at_ms), now)
                ? [h("span.scenario-updated", " · изменён сегодня")]
                : [` · ${changedAt(c, now)}`]),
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

const note = () =>
  h(
    "p.scenario-note.muted",
    "Поменять сценарий — попросите в чате: покажу новую схему и включу после вашего «Да».",
  );

export function scenarioDetails(
  sheet: ScenarioSheet,
  change: ScenarioChange,
  result: Result<ScenarioDetail> | undefined,
  busy: boolean,
  revert: () => void,
  disable: () => void,
) {
  if (!result) return [h("p.muted", "Загрузка…")];
  if (!result.ok) return [alert(result.message)];
  const { current, prior, now_ms } = result.value;
  const now = Number(now_ms);
  const today = sameDay(Number(change.at_ms), now);
  const sub = h("p.scenario-sub.muted", changedAt(change, now));
  if (sheet.mode === "flow")
    return [
      sub,
      ...stateView(current, today),
      note(),
      ...(current.enabled
        ? [
            h("div.scenario-actions", [
              button("Выключить сценарий", disable, busy),
            ]),
          ]
        : []),
    ];
  return [
    sub,
    h("section.scenario-version", [
      h("h3.scenario-label", "Сейчас"),
      ...stateView(current, today),
    ]),
    h("details.scenario-version", [
      h("summary.scenario-label", "До этого"),
      ...stateView(prior, false),
    ]),
    h("div.scenario-actions", [button("Вернуть как было", revert, busy)]),
  ];
}
