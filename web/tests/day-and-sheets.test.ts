import { expect, test } from "bun:test";
import type { DayEntry } from "../generated/api";
import { dayGroup, hourHeight, layoutDay } from "../src/day-layout";
import { foldSplit } from "../src/list-fold";

const at = (time: string) => `2026-12-10T${time}:00Z`;
const meeting = (from: string, to: string, group?: number): DayEntry => ({
  kind: "meeting",
  title: `${from}–${to}`,
  start: at(from),
  end: at(to),
  ...(group === undefined ? {} : { group }),
});
const origin = Date.parse(at("09:00"));

test("the day draws only meetings, a half hour is a finger-sized target", () => {
  const blocks = layoutDay(
    [
      meeting("10:00", "10:30"),
      { kind: "free", start: at("10:30"), end: at("11:00") },
      meeting("11:00", "11:45"),
    ],
    origin,
  );
  expect(blocks.map((b) => b.meeting.title)).toEqual([
    "10:00–10:30",
    "11:00–11:45",
  ]);
  expect(blocks[0]?.top).toBe(hourHeight);
  expect(blocks[0]?.height).toBe(36);
  expect(blocks[1]?.height).toBe(48);
  expect(blocks.every((b) => b.lanes === 1)).toBe(true);
});

test("overlapping and very short meetings share lanes by drawn height", () => {
  const blocks = layoutDay(
    [
      meeting("10:00", "10:10"),
      meeting("10:15", "10:45"),
      meeting("12:00", "13:00"),
    ],
    origin,
  );
  // A ten-minute meeting still takes a 36px target, so the next one at 10:15
  // (16px lower) goes to a second lane rather than under it.
  expect(blocks.map((b) => [b.lane, b.lanes])).toEqual([
    [0, 2],
    [1, 2],
    [0, 1],
  ]);
  expect(blocks[0]?.height).toBe(36);
});

test("a meeting is coloured only by a group the legend can show", () => {
  const source = {
    date: "2026-12-10",
    time_zone: "UTC",
    day: [],
    day_groups: [{ label: "нужны вы" }, { label: "можно поручить" }],
  };
  const m = (group?: number) =>
    meeting("10:00", "10:30", group) as Extract<DayEntry, { kind: "meeting" }>;
  expect(dayGroup(source, m(1))).toBe(1);
  expect(dayGroup(source, m(2))).toBeUndefined();
  expect(dayGroup(source, m())).toBeUndefined();
  expect(dayGroup({ ...source, day_groups: undefined }, m(0))).toBeUndefined();
});

test("a list property folds past three items but never a single one", () => {
  expect(foldSplit([1, 2, 3])).toEqual([[1, 2, 3], []]);
  expect(foldSplit([1, 2, 3, 4])).toEqual([[1, 2, 3, 4], []]);
  expect(foldSplit([1, 2, 3, 4, 5])).toEqual([
    [1, 2, 3],
    [4, 5],
  ]);
});
