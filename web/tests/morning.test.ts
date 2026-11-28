import { expect, test } from "bun:test";
import type { TodoRow, TodoView, WorkRun } from "../generated/api";
import { planMark } from "../src/assistant-work";
import { morningTodos } from "../src/chat-todo";

const run = (state: WorkRun["state"]): WorkRun => ({
  id: state,
  at: "2026-12-10T11:50:00Z",
  label: "Проверю поручения и сроки",
  done_label: "Проверил поручения и сроки",
  state,
  scenario: {
    title: "Контроль поручений",
    rule_revision: null,
    name: "deadline-control",
  },
});

test("only a triggered run is done; a due run that never ran is not", () => {
  expect(planMark(run("triggered"))).toBe("done");
  expect(planMark(run("due"))).toBe("missed");
  expect(planMark(run("planned"))).toBe("planned");
});

const action = (id: string, carried: string | null = null): TodoRow => ({
  id,
  source: "synthetic",
  why: "Только вы",
  content: { kind: "action", title: id, entity: null },
  status: "open",
  carried,
});

test("the morning shows the agent's actions in order, carried first, mail untouched", () => {
  const mail: TodoRow = {
    ...action("mail"),
    content: {
      kind: "mail",
      sender: "S",
      email: "s@example.test",
      subject: "Тема",
      reply_url: null,
      person: null,
    },
  };
  const view: TodoView = {
    active: 4,
    mail: [mail],
    actions: [action("a"), action("b"), action("c", "со вчера")],
    monday: [],
    waiting: [],
    overflow: 0,
  };
  const { view: shown, hidden } = morningTodos(view, {
    decisions: [],
    tasks: ["b", "c"],
    task_limit: 2,
    folded: [],
    notes: [],
  });
  expect(shown.actions.map((r) => r.id)).toEqual(["c", "b"]);
  expect(shown.mail).toEqual([mail]);
  expect(hidden).toBe(1);
  expect(morningTodos(view, undefined).view).toBe(view);
});
