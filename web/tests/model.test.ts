import { expect, test } from "bun:test";
import type { Inbox } from "../generated/api";
import { initial, update, value } from "../src/model";

const empty: Inbox = {
  approvals: [],
  asks: [],
  morning_digest: null,
  digest_questions: [],
  questions: [],
  next_question_after: null,
};
const cursor = { ...empty, next_question_after: "opaque" };

test("a live snapshot replaces the page and an older HTTP response cannot overwrite it", () => {
  const [live] = update(initial, { type: "snapshot", inbox: cursor });
  const [loading] = update(live, { type: "inbox", after: "opaque" });
  const [snapshot] = update(loading, { type: "snapshot", inbox: empty });
  const [late] = update(snapshot, {
    type: "inboxLoaded",
    id: loading.serial,
    result: { ok: true, value: cursor },
  });
  expect(late).toBe(snapshot);
  expect(value(late.inbox)).toBe(empty);
});

test("409 drops stale buttons and asks for only a refresh; repeated clicks are ignored while pending", () => {
  const [live] = update(initial, { type: "snapshot", inbox: empty });
  const message = {
    type: "decide",
    decision: {
      kind: "approval",
      run: "run",
      invocation: "opaque",
      verdict: "approved",
    },
  } as const;
  const [sending] = update(live, message);
  expect(update(sending, message)).toEqual([sending]);
  const [refreshing, ...effects] = update(sending, {
    type: "decided",
    id: sending.serial,
    result: { ok: false, status: 409, message: "stale" },
  });
  expect(refreshing.decision).toBeNull();
  expect(value(refreshing.inbox)).toBeNull();
  expect(refreshing.feedback?.error).toBe(true);
  expect(effects).toHaveLength(1);
});
