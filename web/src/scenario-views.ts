import { h, type VNode } from "snabbdom";
import type {
  ScenarioChange,
  ScenarioDetail,
  ScenarioGraph,
  ScenarioState,
} from "../generated/api";
import { type Result, request } from "./api";
import { alert, button } from "./ui";
import "./scenario-views.css";

const path = (revision: string) =>
  `/api/workflows/changes/${encodeURIComponent(revision)}`;
export const scenarioApi = {
  changes: () => request<ScenarioChange[]>("/api/workflows/changes"),
  detail: (revision: string) => request<ScenarioDetail>(path(revision)),
  viewed: (revision: string) => request<void>(path(revision), {}),
};

export const scenarioLabel = (change: ScenarioChange) =>
  `Изменён сценарий «${change.name}»`;
export const scenarioStatus = (enabled: boolean) =>
  enabled ? "Включён" : "Выключен";
export type ScenarioSheet = { kind: "scenario"; name: string };

export function scenarioList(
  changes: ScenarioChange[] | undefined,
  error: string | null,
  open: (name: string) => void,
) {
  if (error) return [alert(error)];
  if (!changes) return [h("p.muted", "Загрузка…")];
  const latest = changes.filter((c) => c.latest);
  if (!latest.length) return [h("p.muted", "Нет принятых сценариев.")];
  return latest.map((c) =>
    h("div.scenario-list-row", { key: c.name }, [
      h(
        "button.scenario-link",
        { attrs: { type: "button" }, on: { click: () => open(c.name) } },
        c.name,
      ),
      h("span.muted", scenarioStatus(c.enabled)),
    ]),
  );
}

export function scenarioGraph(
  graph: ScenarioGraph,
  changedToday: boolean,
): VNode {
  const visited = new Set<number>();
  const path = new Set<number>();
  const changed = (flag: boolean) =>
    flag && changedToday
      ? [h("small.scenario-updated", "изменено сегодня")]
      : [];
  function walk(index: number): VNode[] {
    const step = graph.steps[index];
    if (!step) return [];
    const title = `${step.kind} · ${index + 1}`;
    if (visited.has(index))
      return [
        h(
          "p.scenario-reference",
          `${path.has(index) ? "↺" : "↪"} → «${title}»`,
        ),
      ];
    visited.add(index);
    path.add(index);
    const card = h("div.scenario-step", { attrs: { "data-step": step.kind } }, [
      h("strong", title),
      ...(step.action ? [h("span", step.action)] : []),
      ...(step.approval
        ? [h("small.scenario-approval", "только с вашего одобрения")]
        : []),
      ...changed(step.changed),
    ]);
    const next = step.routes.flatMap((route) =>
      route.label === null
        ? [...changed(route.changed), ...walk(route.to)]
        : [
            h("div.scenario-lane", [
              h("strong", `Если: ${route.label}`),
              ...changed(route.changed),
              ...walk(route.to),
            ]),
          ],
    );
    path.delete(index);
    return [card, ...next];
  }
  return h("div.scenario-graph", [
    h("div.scenario-step", [h("strong", "Когда"), h("span", graph.trigger)]),
    ...walk(graph.entry),
  ]);
}

export function scenarioDetails(
  change: ScenarioChange,
  result: Result<ScenarioDetail> | undefined,
  busy: boolean,
  revert: () => void,
  disable: () => void,
) {
  if (!result) return [h("p.muted", "Загрузка…")];
  if (!result.ok) return [alert(result.message)];
  const { current, prior, now_ms } = result.value;
  const today =
    new Date(Number(change.at_ms)).toDateString() ===
    new Date(Number(now_ms)).toDateString();
  function state(value: ScenarioState | null, mark: boolean) {
    return value
      ? [
          h("p.muted", scenarioStatus(value.enabled)),
          value.graph
            ? scenarioGraph(value.graph, mark)
            : h("p.muted", "Схема недоступна."),
        ]
      : [h("p.muted", "Сценарий ещё не был включён.")];
  }
  return [
    h("section.scenario-version", [
      h("h3", "Сейчас"),
      ...state(current, today),
    ]),
    h("details.scenario-version", [
      h("summary", "До этого"),
      ...state(prior, false),
    ]),
    h("div.scenario-actions", [
      button("Вернуть как было", revert, busy),
      ...(current.enabled ? [button("Выключить сценарий", disable, busy)] : []),
    ]),
  ];
}
