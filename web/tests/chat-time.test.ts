import { expect, test } from "bun:test";
import { chatTime } from "../src/chat-time";

test("relative labels follow the demo clock across Moscow midnight", () => {
  const calendar = chatTime("Europe/Moscow");
  const morning = Date.parse("2026-12-10T05:00:00Z");
  const afterMidnight = Date.parse("2026-12-10T21:01:00Z");
  expect(calendar.label(morning, morning)).toBe("Сегодня, 10 декабря 2026 г.");
  expect(calendar.label(morning, afterMidnight)).toBe(
    "Вчера, 10 декабря 2026 г.",
  );
  expect(calendar.time(morning)).toBe("08:00");
});
