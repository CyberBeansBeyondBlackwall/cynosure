import { h } from "snabbdom";
import type { ChatDay } from "../generated/api";
import { get, type Result } from "./api";
import { sectionTitle } from "./chat-cards";
import {
  type DaySource,
  dayGroup,
  groupCount,
  hour,
  layoutDay,
  meetingNote,
  minute,
  px,
} from "./day-layout";
import type { MeetingTuple } from "./entity-sheet";
import { alert } from "./ui";

export type DayDetails = {
  title: string;
  interval: string;
  zone: string;
  group?: string;
  // The agent's note before the meeting, when it changes what to do.
  note?: string;
  meeting?: MeetingTuple;
};
export type { DaySource };
export function dayView(
  source: DaySource,
  open: (details: DayDetails) => void,
) {
  const meetings = source.day.filter((entry) => entry.kind === "meeting");
  if (!meetings.length) return h("p.chat-section-empty.muted", "Встреч нет.");

  const clock = new Intl.DateTimeFormat("ru", {
    timeZone: source.time_zone,
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
  const detailed = new Intl.DateTimeFormat("ru", {
    timeZone: source.time_zone,
    day: "numeric",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
    timeZoneName: "shortOffset",
  });
  const first = Math.min(...meetings.map((m) => Date.parse(m.start)));
  const last = Math.max(...meetings.map((m) => Date.parse(m.end)));
  // Start at the local hour before the first meeting.
  const offset = Number(
    clock.formatToParts(first).find((p) => p.type === "minute")?.value,
  );
  const origin = Math.floor(first / minute) * minute - offset * minute;
  const blocks = layoutDay(source.day, origin);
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
  const columns = Math.max(1, ...blocks.map((b) => b.lanes));
  const height = Math.max(
    px(last - origin),
    ...blocks.map((b) => b.top + b.height),
  );
  const groups = (source.day_groups ?? []).slice(0, groupCount);
  const used = new Set(
    meetings.map((m) => dayGroup(source, m)).filter((g) => g !== undefined),
  );
  const legend = used.size
    ? [
        h(
          "ul.chat-day-legend",
          { attrs: { role: "list", "aria-label": "Группы встреч" } },
          groups.flatMap((group, index) =>
            used.has(index)
              ? [
                  h("li", { attrs: { "data-group": index } }, [
                    h("i", { attrs: { "aria-hidden": "true" } }),
                    group.label,
                  ]),
                ]
              : [],
          ),
        ),
      ]
    : [];
  return h("div.chat-day-widget", [
    ...legend,
    h("div.chat-day-scroll", [
      h(
        "div.chat-day",
        {
          style: {
            minWidth: `${34 + columns * 74}px`,
            height: `${height}px`,
          },
        },
        [
          h("div.chat-day-axis", { attrs: { "aria-hidden": "true" } }, ticks),
          h(
            "ul.chat-day-entries",
            {
              attrs: {
                role: "list",
                "aria-label": `Встречи · ${source.date} · ${source.time_zone}`,
              },
            },
            blocks.map(({ meeting, start, end, top, height, lane, lanes }) => {
              const group = dayGroup(source, meeting);
              const label =
                group === undefined ? undefined : groups[group]?.label;
              const details: DayDetails = {
                title: meeting.title,
                interval: `${detailed.format(start)} — ${detailed.format(end)}`,
                zone: source.time_zone,
                group: label,
                note: meetingNote(source, meeting),
                meeting: {
                  title: meeting.title,
                  start: meeting.start,
                  end: meeting.end,
                },
              };
              return h(
                "li.chat-day-entry",
                {
                  attrs: { "data-group": group ?? false },
                  style: {
                    top: `${top}px`,
                    left: `${(100 * lane) / lanes}%`,
                    width: `${100 / lanes}%`,
                    height: `${height}px`,
                  },
                },
                [
                  h(
                    "button.chat-day-label",
                    {
                      attrs: {
                        type: "button",
                        title: meeting.title,
                        "aria-label": [meeting.title, details.interval, label]
                          .filter(Boolean)
                          .join(", "),
                      },
                      on: { click: () => open(details) },
                    },
                    [
                      h(
                        "time",
                        { attrs: { datetime: meeting.start } },
                        clock.format(start),
                      ),
                      " ",
                      meeting.title,
                    ],
                  ),
                ],
              );
            }),
          ),
        ],
      ),
    ]),
  ]);
}

// A meeting without an entity still shows when it is and its group.
export const meetingFallback = (details: DayDetails) => [
  h(
    "p.entity-meta",
    [details.interval, details.group].filter(Boolean).join(" · "),
  ),
  h("p.muted", details.zone),
  ...(details.note ? [h("p.entity-note", details.note)] : []),
];

export const dayApi = {
  latest: () => get<ChatDay>("chat/day", {}),
};

// `/день` shows a fresh copy of the morning's widget.
export function dayCommandView(
  day: Result<ChatDay> | undefined,
  open: (details: DayDetails) => void,
) {
  return h("section.chat-section", [
    sectionTitle("День", "day"),
    day?.ok
      ? dayView(day.value, open)
      : day
        ? day.status === 404
          ? h("p.chat-section-empty.muted", "Утренней сводки ещё не было.")
          : alert(day.message)
        : h("p.muted", { attrs: { role: "status" } }, "Загрузка…"),
  ]);
}
