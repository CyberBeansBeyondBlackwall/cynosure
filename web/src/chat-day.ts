import { h } from "snabbdom";
import type { ChatBody } from "../generated/api";

type Morning = Extract<ChatBody, { kind: "morning" }>;

import type { MeetingTuple } from "./entity-sheet";
export type DayDetails = {
  title: string;
  interval: string;
  zone: string;
  meeting?: MeetingTuple;
};
const minute = 60_000;
const hour = 60 * minute;
const hourHeight = 26;
const labelHeight = 18;
const px = (ms: number) => (ms / hour) * hourHeight;

export function dayView(body: Morning, open: (details: DayDetails) => void) {
  const entries = body.day
    .map((entry) => ({
      entry,
      start: Date.parse(entry.start),
      end: Date.parse(entry.end),
    }))
    .sort((a, b) => a.start - b.start || b.end - a.end);
  const earliest = entries[0];
  if (!earliest)
    return h("p.chat-section-empty.muted", "Нет событий в расписании.");

  const clock = new Intl.DateTimeFormat("ru", {
    timeZone: body.time_zone,
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
  const detailed = new Intl.DateTimeFormat("ru", {
    timeZone: body.time_zone,
    day: "numeric",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
    timeZoneName: "shortOffset",
  });
  const first = earliest.start;
  const last = Math.max(...entries.map(({ end }) => end));
  const offset = Number(
    clock.formatToParts(first).find((p) => p.type === "minute")?.value,
  );
  const origin = Math.floor(first / minute) * minute - (offset || 60) * minute;
  const ticks = [];
  // Use elapsed time for geometry; local hours can skip or repeat at a DST change.
  // Sampling minutes also finds local :00 ticks after half-hour offset changes.
  for (let t = origin; t <= last + hour; t += minute) {
    const label = clock.format(t);
    if (!label.endsWith(":00")) continue;
    ticks.push(
      h("div.chat-day-tick", { style: { top: `${px(t - origin)}px` } }, [
        h("span", label.slice(0, 2).replace(/^0(?=\d)/, "")),
      ]),
    );
    if (t >= last) break;
  }

  // A short event still needs a legible label. Pack by the larger of its label
  // and interval, but draw the calendar bar at its actual duration.
  const groups: {
    until: number;
    lanes: number[];
    blocks: { entry: (typeof entries)[number]; lane: number }[];
  }[] = [];
  for (const entry of entries) {
    const { start, end } = entry;
    const y = px(start - origin);
    const until = Math.max(y + labelHeight, px(end - origin));
    let group = groups.at(-1);
    if (!group || group.until <= y) {
      group = { until, lanes: [], blocks: [] };
      groups.push(group);
    }
    const available = group.lanes.findIndex((bottom) => bottom <= y);
    const lane = available < 0 ? group.lanes.length : available;
    group.lanes[lane] = until;
    group.blocks.push({ entry, lane });
    group.until = Math.max(group.until, until);
  }
  const columns = Math.max(...groups.map((group) => group.lanes.length));
  const height = Math.max(
    px(last - origin) + hourHeight,
    groups.at(-1)?.until ?? 0,
  );
  let meeting = 0;
  return h("div.chat-day-scroll", [
    h(
      "div.chat-day",
      { style: { minWidth: `${34 + columns * 74}px`, height: `${height}px` } },
      [
        h("div.chat-day-axis", { attrs: { "aria-hidden": "true" } }, ticks),
        h(
          "ul.chat-day-entries",
          {
            attrs: {
              role: "list",
              "aria-label": `Расписание · ${body.date} · ${body.time_zone}`,
            },
          },
          groups.flatMap(({ lanes, blocks }) =>
            blocks.map(({ entry: { entry, start, end }, lane }) => {
              const title = entry.kind === "meeting" ? entry.title : "Свободно";
              const details = {
                title,
                interval: `${detailed.format(start)} — ${detailed.format(end)}`,
                zone: body.time_zone,
                meeting:
                  entry.kind === "meeting"
                    ? { title, start: entry.start, end: entry.end }
                    : undefined,
              };
              return h(
                "li.chat-day-entry",
                {
                  attrs: {
                    "data-kind": entry.kind,
                    "data-tone":
                      entry.kind === "meeting" ? meeting++ % 3 : false,
                  },
                  style: {
                    top: `${px(start - origin)}px`,
                    left: `${(100 * lane) / lanes.length}%`,
                    width: `${100 / lanes.length}%`,
                    height: `${px(end - start)}px`,
                  },
                },
                [
                  h(
                    "button.chat-day-label",
                    {
                      attrs: {
                        type: "button",
                        title,
                        "aria-label": `${title}, ${details.interval}`,
                      },
                      style: { minHeight: `${labelHeight}px` },
                      on: { click: () => open(details) },
                    },
                    [
                      ...(entry.kind === "meeting"
                        ? [
                            h(
                              "time",
                              { attrs: { datetime: entry.start } },
                              clock.format(start),
                            ),
                            " ",
                          ]
                        : []),
                      title,
                    ],
                  ),
                ],
              );
            }),
          ),
        ),
      ],
    ),
  ]);
}
