import { expect, test } from "bun:test";
import type { DecisionPage } from "../generated/api";
import {
  canFollowDecision,
  openDecisionGroups,
  projectDecision,
} from "../src/chat-decisions";
import type { Entry } from "../src/chat-outbox";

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

test("a replacement answer follows the reopened revision across acknowledgments", () => {
  const original = page("approval");
  const target = { message: "message", page: original.id, revision: 1 };
  const first: Entry = {
    id: "first",
    kind: "decision",
    body: { target, answer: "no" },
    due: 200,
  };
  const reopen: Entry = {
    id: "reopen",
    kind: "revise",
    body: { action: "reopen", target: { ...target, revision: 2 } },
    after: first.id,
  };
  const second: Entry = {
    id: "second",
    kind: "decision",
    body: { target: { ...target, revision: 3 }, answer: "yes" },
    due: 300,
    after: reopen.id,
  };

  expect(canFollowDecision("reopen", first)).toBe(true);
  expect(canFollowDecision("yes", first)).toBe(false);
  expect(canFollowDecision("yes", reopen)).toBe(true);
  expect(canFollowDecision("no", reopen)).toBe(true);
  const rejected = projectDecision(original, [first]);
  expect(rejected).toMatchObject({
    revision: 2,
    state: "rejected",
    change_until: 200,
  });
  const pending = projectDecision(original, [first, reopen]);
  expect(pending).toMatchObject({
    revision: 3,
    state: "pending",
    change_until: undefined,
  });
  for (const server of [original, rejected, pending]) {
    expect(projectDecision(server, [first, reopen, second])).toMatchObject({
      revision: 4,
      state: "approved",
      change_until: 300,
    });
  }
  expect(
    projectDecision(rejected, [first, { ...reopen, failed: "stale" }, second]),
  ).toEqual(rejected);
});
