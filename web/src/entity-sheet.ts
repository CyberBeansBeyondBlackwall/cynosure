import { h, type VNode } from "snabbdom";
import type {
  EntityProfile,
  ProfileContext,
  ProfileField,
  ProfileIdentity,
  ProfileRow,
} from "../generated/api";
import { get } from "./api";

export type EntityHeading = { timeZone?: string; group?: { label: string } };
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

export function entityLink(label: string, person: boolean, open: () => void) {
  return h(
    `button.chat-inline.${person ? "person-link" : "content-link"}`,
    {
      attrs: { type: "button" },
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
  const clock = new Intl.DateTimeFormat("ru", {
    timeZone: heading?.timeZone,
    dateStyle: "medium",
    timeStyle: "short",
  });
  return [
    h("p.entity-meta", [
      h(
        "time",
        { attrs: { datetime: profile.start.text } },
        clock.format(new Date(profile.start.text)),
      ),
      " — ",
      h(
        "time",
        { attrs: { datetime: profile.end.text } },
        clock.format(new Date(profile.end.text)),
      ),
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
  return [
    sheetHeading(label),
    list(rows.slice(0, 3)),
    ...(rows.length > 3
      ? [
          h("details.entity-more", [
            h("summary", `ещё ${rows.length - 3}`),
            list(rows.slice(3)),
          ]),
        ]
      : []),
  ];
}

export function entityBody(
  profile: EntityProfile,
  request: EntityOpen,
  open: (ref: EntityOpen) => void,
) {
  const subtitle = [profile.role?.text, profile.relationship?.text]
    .filter(Boolean)
    .join(" · ");
  const related = (kind: EntityProfile["related"][number]["kind"]) =>
    profile.related
      .filter((item) => item.kind === kind)
      .map((item) => {
        if (item.kind === "mail" || item.kind === "request")
          return h("span", item.title.text);
        return entityLink(item.title.text, item.kind === "person", () =>
          open({
            id: item.id,
            label: item.title.text,
            context: request.context,
            heading: request.heading?.timeZone
              ? { timeZone: request.heading.timeZone }
              : undefined,
          }),
        );
      });
  const details = [
    ...profile.details.map((row) =>
      h("section", { key: row.field }, [
        sheetHeading(fields[row.field]),
        h("p", rowText(row)),
      ]),
    ),
    ...foldList(
      "Что известно",
      profile.facts.map(({ text }) => h("span", text)),
    ),
    ...foldList(
      profile.kind === "meeting" ? "Участники" : "Люди",
      related("person"),
    ),
    ...foldList("Встречи", related("meeting")),
    ...foldList("Задачи", related("task")),
    ...foldList("Письма", related("mail")),
    ...foldList("Запросы", related("request")),
    ...(profile.related_truncated
      ? [h("p.entity-meta", "Показана часть связанных записей.")]
      : []),
  ];
  return [
    ...meetingHeading(profile, request.heading),
    ...(subtitle ? [h("p.entity-meta", subtitle)] : []),
    ...(profile.email ? [h("p", [emailLink(profile.email.text)])] : []),
    ...profile.focus.map((row) =>
      h("p.entity-focus", { key: row.field }, [
        h("span.entity-meta", `${fields[row.field]} · `),
        rowText(row),
      ]),
    ),
    ...(profile.agent_note
      ? [
          h("aside.entity-note", [
            sheetHeading("Заметка агента"),
            h("p", profile.agent_note.text),
          ]),
        ]
      : []),
    ...(details.length
      ? [h("details.entity-details", [h("summary", "Подробнее"), ...details])]
      : []),
  ];
}
