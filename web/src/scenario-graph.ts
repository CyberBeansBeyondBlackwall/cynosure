import type { ScenarioGraph, ScenarioStep } from "../generated/api";

// A top-down layout for a phone. A branch becomes labelled lanes, a route back
// to a step on the current path becomes a loop note, and a route to a step
// already drawn elsewhere becomes a short "дальше" note instead of a copy.
export type GraphRow =
  | {
      kind: "step";
      step: Pick<ScenarioStep, "kind" | "text" | "protected">;
      changed: boolean;
    }
  | { kind: "lane"; label: string; changed: boolean; rows: GraphRow[] }
  | { kind: "loop"; target: string }
  | { kind: "join"; target: string };

export const stepTitle = (step: Pick<ScenarioStep, "kind" | "text">) =>
  step.text ?? step.kind;

// `changedToday` gates every mark: a change from an earlier day is not news.
export function layoutScenario(
  graph: ScenarioGraph,
  changedToday: boolean,
): GraphRow[] {
  const drawn = new Set<number>();
  const path = new Set<number>();
  // Inside a marked lane, steps don't repeat the mark.
  function walk(index: number, marked: boolean): GraphRow[] {
    const step = graph.steps[index];
    if (!step || step.terminal) return [];
    const target = stepTitle(step);
    if (path.has(index)) return [{ kind: "loop", target }];
    if (drawn.has(index)) return [{ kind: "join", target }];
    drawn.add(index);
    path.add(index);
    const rows: GraphRow[] = [
      {
        kind: "step",
        step,
        changed: changedToday && step.changed && !marked,
      },
    ];
    for (const route of step.routes) {
      if (route.label === null) {
        rows.push(...walk(route.to, marked));
        continue;
      }
      const destination = graph.steps[route.to];
      const edge =
        changedToday &&
        (route.changed ||
          (destination?.terminal === true && destination.changed));
      const inner = walk(route.to, marked || edge);
      // Mark the innermost lane whose own steps or entry edge changed.
      const lane =
        !marked && (edge || inner.some((r) => r.kind === "step" && r.changed));
      rows.push({
        kind: "lane",
        label: route.label,
        changed: lane,
        // The lane carries the mark; don't repeat it on its steps.
        rows: lane ? inner.map(unmark) : inner,
      });
    }
    path.delete(index);
    return rows;
  }
  return [
    {
      kind: "step",
      step: { kind: "Когда", text: graph.trigger, protected: null },
      changed: false,
    },
    ...walk(graph.entry, false),
  ];
}

function unmark(row: GraphRow): GraphRow {
  if (row.kind === "step") return { ...row, changed: false };
  if (row.kind === "lane")
    return { ...row, changed: false, rows: row.rows.map(unmark) };
  return row;
}
