import type { DayEntry, DayGroup, MorningSummary } from "../generated/api";

// The morning body and `/день` share this shape.
export type DaySource = {
  date: string;
  time_zone: string;
  day: DayEntry[];
  day_groups?: DayGroup[];
  summary?: MorningSummary;
};
export const minute = 60_000;
export const hour = 60 * minute;
// 64px an hour, as in the prototype: a 30-minute meeting is 32px of time.
export const hourHeight = 64;
// Shorter meetings still get a target this tall and are packed by it.
const targetHeight = 36;
export const px = (ms: number) => (ms / hour) * hourHeight;
// The legend has room for four groups; the backend rejects more.
export const groupCount = 4;

type Meeting = Extract<DayEntry, { kind: "meeting" }>;
export type DayBlock = {
  meeting: Meeting;
  start: number;
  end: number;
  top: number;
  height: number;
  lane: number;
  lanes: number;
};

// Only meetings are drawn; free time needs no label. Overlapping meetings
// share a row of lanes, packed by their drawn height.
export function layoutDay(day: readonly DayEntry[], origin: number) {
  const meetings = day
    .filter((entry): entry is Meeting => entry.kind === "meeting")
    .map((meeting) => ({
      meeting,
      start: Date.parse(meeting.start),
      end: Date.parse(meeting.end),
    }))
    .sort((a, b) => a.start - b.start || b.end - a.end);
  const clusters: { until: number; lanes: number[]; blocks: DayBlock[] }[] = [];
  for (const { meeting, start, end } of meetings) {
    const top = px(start - origin);
    const height = Math.max(px(end - start), targetHeight);
    let cluster = clusters.at(-1);
    if (!cluster || cluster.until <= top) {
      cluster = { until: top + height, lanes: [], blocks: [] };
      clusters.push(cluster);
    }
    const free = cluster.lanes.findIndex((bottom) => bottom <= top);
    const lane = free < 0 ? cluster.lanes.length : free;
    cluster.lanes[lane] = top + height;
    cluster.until = Math.max(cluster.until, top + height);
    cluster.blocks.push({ meeting, start, end, top, height, lane, lanes: 0 });
  }
  return clusters.flatMap(({ lanes, blocks }) =>
    blocks.map((block) => ({ ...block, lanes: lanes.length })),
  );
}

// The agent's note before a meeting, by its place among the day's meetings.
export function meetingNote(source: DaySource, meeting: Meeting) {
  const index = source.day
    .filter((entry) => entry.kind === "meeting")
    .indexOf(meeting);
  return source.summary?.notes.find(
    ({ target }) => target.kind === "meeting" && target.index === index,
  )?.text;
}

// A group index the legend can show, or nothing.
export function dayGroup(source: DaySource, meeting: Meeting) {
  const group = meeting.group;
  return group !== undefined &&
    group < Math.min(source.day_groups?.length ?? 0, groupCount)
    ? group
    : undefined;
}
