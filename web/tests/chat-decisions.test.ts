import { expect, test } from "bun:test";
import type { DecisionPage } from "../generated/api";
import { openDecisionGroups } from "../src/chat-decisions";

function page(id: string, count = 0, time = 0): DecisionPage {
  return {
    id,
    revision: 1,
    kind: "exact_approval",
    card: {
      question: [],
      extra: null,
      draft: null,
      yes_label: "Yes",
      no_label: "No",
    },
    state: "pending",
    previous_drafts: [],
    undoable: false,
    ...(count ? { repeats: { count, latest_received_at: time } } : {}),
  };
}

test("open decisions lift repeats across decks without changing morning order", () => {
  const morning = [
    page("plain-a"),
    page("repeat-a", 1, 20),
    page("two", 2, 10),
  ];
  const standalone = [
    page("repeat-b", 1, 20),
    page("plain-b"),
    page("recent", 1, 30),
    { ...page("closed", 9, 50), state: "closed" as const },
  ];
  expect(
    openDecisionGroups([morning, standalone], (source) => source).flatMap(
      (group) => group.pages.map((p) => p.id),
    ),
  ).toEqual(["two", "recent", "repeat-a", "repeat-b", "plain-a", "plain-b"]);
  expect(morning.map((p) => p.id)).toEqual(["plain-a", "repeat-a", "two"]);
});
