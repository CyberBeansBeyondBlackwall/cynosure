import { expect, test } from "bun:test";
import type { ChatMessage } from "../generated/api";
import { chatLog, deepLink, href } from "../src/chat-data";

function msg(position: string, read_by_user = false): ChatMessage {
  return {
    id: position,
    position,
    read_by_user,
    reply_to: null,
    at_ms: "0",
    body: { kind: "assistant", text: [] },
  };
}

test("backfill and reconnect cannot move or roll back messages or pending count", () => {
  const log = chatLog();
  const old = msg("9007199254740992");
  const recent = msg("9007199254740993");
  log.start(recent.position);
  log.history({
    messages: [recent],
    next_before: recent.position,
    cursor: recent.position,
    pending_count: 4,
  });
  const through = log.cursor;
  const change = {
    message: { ...old, read_by_user: true },
    sequence: "9007199254740994",
    created: false,
    notification: null,
    pending_count: 3,
  };
  expect(log.change(change)).toBe(true);
  log.history({
    messages: [old],
    next_before: null,
    cursor: recent.position,
    pending_count: 4,
  });
  log.put(old, through);
  expect(log.change({ ...change, pending_count: 4 })).toBe(false);
  expect(log.ordered()).toEqual([change.message, recent]);
  expect(log.pendingCount).toBe(3);
});

test("a page reply and a Telegram link use the same message/page address", () => {
  const link = { message: "opaque/&", page: "page?1" };
  expect(
    deepLink(new URL(href(link), "https://example.invalid").search),
  ).toEqual(link);
});
