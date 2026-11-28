import { h, type VNode } from "snabbdom";
import type {
  EntityProfile,
  ProfileContext,
  ProfileField,
  ProfileIdentity,
  ProfileRelated,
  ProfileRelatedKind,
  ProfileRow,
} from "../generated/api";
import { get } from "./api";
import { chatIcon } from "./chat-icon";
import { chatTime } from "./chat-time";
import { foldSplit } from "./list-fold";

export type EntityHeading = {
  timeZone?: string;
  group?: { label: string };
  // The morning agent's note before a meeting.
  note?: string;
};
export type EntityOpen = {
  id: string;
  label: string;
  context?: ProfileContext;
  focus?: readonly ProfileField[];
  heading?: EntityHeading;
};
export type OpenEntitySheet = (request: EntityOpen) => void;
export type MeetingTuple = { title: string; start: string; end: string };
export const entityApi = {
  load: ({ id, context, focus }: EntityOpen) =>
    get<EntityProfile>("entity-profile", {
      id,
      context: context ?? null,
      focus: focus?.join(",") ?? null,
    }),
  // Legacy entries carry no UUID. 404 means missing or ambiguous, not a match by title.
  meeting: (meeting: MeetingTuple) =>
    get<ProfileIdentity>("entity-profile/meeting", meeting),
  sender: (source: string) =>
    get<ProfileIdentity>("entity-profile/sender", { source }),
};

export function entityLink(
  label: string,
  person: boolean,
  open: () => void,
  accessibleLabel?: string,
) {
  return h(
    `button.chat-inline.${person ? "person-link" : "content-link"}`,
    {
      attrs: { type: "button", "aria-label": accessibleLabel ?? false },
      on: { click: open },
    },
    label,
  );
}

export function emailLink(email: string) {
  return h(
    "a.entity-email",
    {
      attrs: {
        href: `mailto:${encodeURIComponent(email).replace("%40", "@")}`,
      },
    },
    email,
  );
}

export function meetingHeading(
  profile: EntityProfile,
  heading?: EntityHeading,
) {
  if (!profile.start || !profile.end) return [];
  const zone = heading?.timeZone;
  const date = new Intl.DateTimeFormat("ru", {
    timeZone: zone,
    day: "numeric",
    month: "short",
  });
  const time = new Intl.DateTimeFormat("ru", {
    timeZone: zone,
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
  const start = new Date(profile.start.text);
  const end = new Date(profile.end.text);
  // One date when the meeting ends the same local day: «10 дек., 10:00–10:30».
  const sameDay = date.format(start) === date.format(end);
  return [
    h("p.entity-meta", [
      `${date.format(start)}, `,
      h(
        "time",
        { attrs: { datetime: profile.start.text } },
        time.format(start),
      ),
      sameDay ? "–" : " — ",
      ...(sameDay ? [] : [`${date.format(end)}, `]),
      h("time", { attrs: { datetime: profile.end.text } }, time.format(end)),
      ...(heading?.group ? [` · ${heading.group.label}`] : []),
    ]),
  ];
}

export const sheetHeading = (title: string) =>
  h("h3.entity-section-title", title);
const fields: Record<ProfileField, string> = {
  about: "О встрече",
  agenda: "К обсуждению",
  context: "Контекст",
  status: "Статус",
  due: "Срок",
};
function rowText(row: ProfileRow) {
  if (row.field !== "due") return row.value.text;
  const [year, month, day] = row.value.text.slice(0, 10).split("-");
  return `${day}.${month}.${year}`;
}
function foldList(label: string, rows: VNode[]) {
  if (!rows.length) return [];
  const list = (items: VNode[]) =>
    h(
      "ul.entity-list",
      { attrs: { role: "list" } },
      items.map((item) => h("li", [item])),
    );
  const [shown, folded] = foldSplit(rows);
  return [
    sheetHeading(label),
    list(shown),
    ...(folded.length
      ? [
          h("details.entity-more", [
            h("summary", [
              h("span", `ещё ${folded.length}`),
              chatIcon("right"),
            ]),
            list(folded),
          ]),
        ]
      : []),
  ];
}

// What a meeting or task sheet keeps in view; a person keeps only the
// agent's `focus`. Everything else goes under «Подробнее».
const visible: Record<
  EntityProfile["kind"],
  { fields: ProfileField[]; related: ProfileRelatedKind[] }
> = {
  meeting: { fields: ["about", "agenda"], related: ["person"] },
  task: { fields: ["context"], related: ["person", "meeting"] },
  person: { fields: [], related: [] },
};
const relatedLabel = (kind: EntityProfile["kind"]) =>
  ({
    person: kind === "meeting" ? "Участники" : "Люди",
    meeting: "Встречи",
    task: "Задачи",
    mail: "Письма",
    request: "Запросы",
  }) satisfies Record<ProfileRelatedKind, string>;

function relatedMeetingDates(
  related: readonly ProfileRelated[],
  timeZone?: string,
) {
  const date = new Intl.DateTimeFormat("ru", {
    dateStyle: "short",
    timeZone,
  });
  const { time } = chatTime(timeZone);
  const perDay = new Map<string, number>();
  const meetings = related.flatMap(({ id, kind, start }) => {
    if (kind !== "meeting" || !start) return [];
    const at = Date.parse(start.text);
    if (!Number.isFinite(at)) return [];
    const day = date.format(at);
    perDay.set(day, (perDay.get(day) ?? 0) + 1);
    return [{ id, at, day }];
  });
  return new Map(
    meetings.map(({ id, at, day }) => [
      id,
      (perDay.get(day) ?? 0) > 1 ? `${day}, ${time(at)}` : day,
    ]),
  );
}

export function entityBody(
  profile: EntityProfile,
  request: EntityOpen,
  open: (ref: EntityOpen) => void,
  chatTimeZone?: string,
) {
  const subtitle = [profile.role?.text, profile.relationship?.text]
    .filter(Boolean)
    .join(" · ");
  const timeZone = request.heading?.timeZone ?? chatTimeZone;
  const meetingDates =
    profile.kind === "person"
      ? relatedMeetingDates(profile.related, timeZone)
      : undefined;
  const related = (kind: ProfileRelatedKind) =>
    profile.related
      .filter((item) => item.kind === kind)
      .map((item) => {
        if (item.kind === "mail" || item.kind === "request")
          return h("span", item.title.text);
        const date = meetingDates?.get(item.id);
        const link = entityLink(
          item.title.text,
          item.kind === "person",
          () =>
            open({
              id: item.id,
              label: item.title.text,
              context: request.context,
              heading: timeZone ? { timeZone } : undefined,
            }),
          date ? `${item.title.text}, ${date}` : undefined,
        );
        return date && item.start
          ? h("span", [
              link,
              h(
                "time.entity-meta.entity-related-date",
                { attrs: { datetime: item.start.text, "aria-hidden": true } },
                date,
              ),
            ])
          : link;
      });
  const rows = [...profile.focus, ...profile.details];
  const keep = visible[profile.kind];
  const labels = relatedLabel(profile.kind);
  const section = (row: ProfileRow) =>
    h("section", { key: row.field }, [
      sheetHeading(fields[row.field]),
      h("p", rowText(row)),
    ]);
  const inView = (field: ProfileField) => keep.fields.includes(field);
  // Meeting: «О встрече», «Участники», «К обсуждению»; task: «Контекст», people, meetings.
  const [lead, ...rest] = keep.fields;
  const fieldSections = (wanted: ProfileField[]) =>
    wanted.flatMap((field) =>
      rows.filter((row) => row.field === field).map(section),
    );
  const fixed = [
    ...fieldSections(lead ? [lead] : []),
    ...keep.related.flatMap((kind) => foldList(labels[kind], related(kind))),
    ...fieldSections(rest),
  ];
  const details = [
    ...profile.details.filter((row) => !inView(row.field)).map(section),
    ...foldList(
      "Что известно",
      profile.facts.map(({ text }) => h("span", text)),
    ),
    ...(["person", "meeting", "task", "mail", "request"] as const)
      .filter((kind) => !keep.related.includes(kind))
      .flatMap((kind) => foldList(labels[kind], related(kind))),
    ...(profile.related_truncated
      ? [h("p.entity-meta", "Показана часть связанных записей.")]
      : []),
  ];
  return [
    ...meetingHeading(profile, { ...request.heading, timeZone }),
    ...(subtitle ? [h("p.entity-meta", subtitle)] : []),
    ...(profile.email ? [h("p", [emailLink(profile.email.text)])] : []),
    ...profile.focus
      .filter((row) => !inView(row.field))
      .map((row) =>
        h("p.entity-focus", { key: row.field }, [
          h("span.entity-meta", `${fields[row.field]} · `),
          rowText(row),
        ]),
      ),
    ...fixed,
    ...(profile.transcript?.length
      ? [
          h("details.entity-details.entity-transcript", [
            h("summary", [h("span", "Расшифровка"), chatIcon("right")]),
            h(
              "ol",
              { attrs: { role: "list" } },
              profile.transcript.map(({ offset, text, source }) =>
                h("li", { key: source }, [
                  h("span.entity-meta", offset),
                  h("p", text),
                ]),
              ),
            ),
          ]),
        ]
      : []),
    ...(profile.agent_note
      ? [h("p.entity-note", profile.agent_note.text)]
      : request.heading?.note
        ? [h("p.entity-note", request.heading.note)]
        : []),
    ...(details.length
      ? [
          h("details.entity-details", [
            h("summary", [h("span", "Подробнее"), chatIcon("right")]),
            ...details,
          ]),
        ]
      : []),
  ];
}
