import { expect, test } from "bun:test";
import type { VNode } from "snabbdom";
import type {
  ScenarioChange,
  ScenarioGraph,
  ScenarioStep,
} from "../generated/api";
import { type GraphRow, layoutScenario } from "../src/scenario-graph";

const step = (
  kind: string,
  text: string,
  routes: ScenarioStep["routes"] = [],
  extra: Partial<ScenarioStep> = {},
): ScenarioStep => ({
  kind,
  text,
  protected: null,
  changed: false,
  routes,
  ...extra,
});
const next = (to: number, changed = false) => ({ to, label: null, changed });
const lane = (label: string, to: number, changed = false) => ({
  to,
  label,
  changed,
});

// The same shape the backend sends for its synthetic fixture: a yes/no
// choice, a timer that loops back to the start, and a protected action.
const graph: ScenarioGraph = {
  trigger: "По запросу",
  entry: 0,
  steps: [
    step("Ассистент", "Решаю: да или нет", [next(1)]),
    step("Если", "Да или нет?", [lane("Да", 2), lane("Нет", 4)]),
    step("Ассистент", "Выбираю: confirm или wait", [next(3)]),
    step("Если", "Какой вариант?", [lane("confirm", 5), lane("wait", 4)]),
    step("Пауза", "2 минуты", [next(0)], { changed: true }),
    step("Ваше решение", "fixture · confirm", [], {
      protected: "обязательства перед клиентом",
    }),
  ],
};

const lanes = (rows: GraphRow[]) =>
  rows.filter(
    (r): r is Extract<GraphRow, { kind: "lane" }> => r.kind === "lane",
  );

test("graph lays out top-down with lanes, a loop note and a protected step", () => {
  const rows = layoutScenario(graph, true);
  expect(rows.map((r) => r.kind)).toEqual([
    "step",
    "step",
    "step",
    "lane",
    "lane",
  ]);
  expect(rows[0]).toMatchObject({
    kind: "step",
    step: { kind: "Когда", text: "По запросу" },
  });
  const [yes, no] = lanes(rows);
  expect(yes?.label).toBe("Да");
  expect(no?.label).toBe("Нет");
  const [confirm, wait] = lanes(yes?.rows ?? []);
  expect(confirm?.rows[0]).toMatchObject({
    kind: "step",
    step: { kind: "Ваше решение", protected: "обязательства перед клиентом" },
  });
  // Back to the start from inside the lane: drawn as ↺, not as a copy.
  expect(wait?.rows).toEqual([
    { kind: "step", step: graph.steps[4] as ScenarioStep, changed: false },
    { kind: "loop", target: "Решаю: да или нет" },
  ]);
  // The timer is already drawn in the other lane: a short note, no copy.
  expect(no?.rows).toEqual([{ kind: "join", target: "2 минуты" }]);
});

test("the mark sits on the lane touched by today's change, once", () => {
  const [yes, no] = lanes(layoutScenario(graph, true));
  const [, wait] = lanes(yes?.rows ?? []);
  expect(wait?.changed).toBe(true);
  expect(wait?.rows[0]).toMatchObject({ kind: "step", changed: false });
  expect(yes?.changed).toBe(false);
  expect(no?.changed).toBe(false);
  // An edge change marks its lane even when the steps stayed the same.
  const edge = structuredClone(graph);
  for (const s of edge.steps) s.changed = false;
  (edge.steps[3] as ScenarioStep).routes[0] = lane("confirm", 5, true);
  const [inner] = lanes(lanes(layoutScenario(edge, true))[0]?.rows ?? []);
  expect(inner?.changed).toBe(true);
  // A change from an earlier day is not news.
  const old = layoutScenario(graph, false);
  expect(lanes(old).some((l) => l.changed)).toBe(false);
});

test("a changed step on the spine carries its own mark", () => {
  const spine: ScenarioGraph = {
    trigger: "По запросу",
    entry: 0,
    steps: [step("Действие", "web · notify", [], { changed: true })],
  };
  expect(layoutScenario(spine, true)[1]).toMatchObject({ changed: true });
});

const change = (revision: string, latest: boolean): ScenarioChange => ({
  name: "Контроль поручений",
  revision,
  at_ms: "0",
  latest,
  viewed: true,
  enabled: true,
});

test("every change reads the same, but only the latest opens the sheet", async () => {
  // snabbdom's entry module reads `window` on load.
  Object.assign(globalThis, { window: globalThis });
  const { scenarioLine } = await import("../src/scenario-views");
  let opened = 0;
  const lines = [change("1", false), change("2", false), change("3", true)].map(
    (c) => scenarioLine(c, () => opened++),
  );
  const text = (parts: (string | VNode)[]) =>
    parts.map((p) => (typeof p === "string" ? p : p.text)).join("");
  for (const line of lines)
    expect(text(line)).toBe("Изменён сценарий «Контроль поручений»");
  const target = (parts: (string | VNode)[]) => parts[1] as VNode;
  expect(lines.map((l) => target(l).sel)).toEqual([
    "b",
    "b",
    "button.scenario-link",
  ]);
  (target(lines[2] ?? []).data?.on?.click as () => void)();
  expect(opened).toBe(1);
});

test("saved scenario service lines use the current spelling and agreement", async () => {
  Object.assign(globalThis, { window: globalThis });
  const { scenarioServiceText } = await import("../src/scenario-views");
  expect(
    scenarioServiceText([
      { kind: "text", text: "Изменен сценарии «Перенос внутренних встреч»" },
    ]),
  ).toEqual([
    { kind: "text", text: "Изменён сценарий «Перенос внутренних встреч»" },
  ]);
});
