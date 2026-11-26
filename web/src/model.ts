import type {
  Choice,
  Decision,
  EntityDetail,
  EntityPage,
  Inbox,
  Notification,
  Source,
  SynonymPreview,
  Tag,
} from "../generated/api";
import { api, type Result } from "./api";

type Remote<T> = { loading: number } | Result<T> | null;
export const value = <T>(remote: Remote<T>) =>
  remote && "ok" in remote && remote.ok ? remote.value : null;
const pending = (remote: Remote<unknown>, id: number) =>
  remote && "loading" in remote && remote.loading === id;

type Route = { screen: "inbox" } | { screen: "memory"; entity: string | null };
type SourceRef = { id: string; anchor: string };
type Preview = { input: SynonymPreview; result: Remote<Choice> };
export type Model = {
  route: Route;
  serial: number;
  inbox: Remote<Inbox>;
  connection: "connecting" | "live" | "offline";
  decision: { id: number } | null;
  feedback: { text: string; error: boolean } | null;
  notes: readonly Notification[];
  q: string;
  tag: string;
  entities: Remote<EntityPage>;
  detail: Remote<EntityDetail>;
  tags: Remote<Tag[]>;
  source: { ref: SourceRef; result: Remote<Source> } | null;
  preview: Preview | null;
};
export const initial: Model = {
  route: { screen: "inbox" },
  serial: 0,
  inbox: null,
  connection: "connecting",
  decision: null,
  feedback: null,
  notes: [],
  q: "",
  tag: "",
  entities: null,
  detail: null,
  tags: null,
  source: null,
  preview: null,
};
export function routeFromHash(hash: string): Route {
  const [page, query] = hash.split("?", 2);
  return page === "#memory"
    ? {
        screen: "memory",
        entity: new URLSearchParams(query).get("entity") || null,
      }
    : { screen: "inbox" };
}
export const entityHref = (entity: string) =>
  `#memory?${new URLSearchParams({ entity })}`;

type Loaded<T, K> = { type: K; id: number; result: Result<T> };
export type Message =
  | { type: "route"; route: Route }
  | { type: "connection"; state: Model["connection"] }
  | { type: "snapshot"; inbox: Inbox }
  | { type: "notice"; note: Notification }
  | { type: "inbox"; after: string | null }
  | Loaded<Inbox, "inboxLoaded">
  | { type: "decide"; decision: Decision }
  | Loaded<void, "decided">
  | { type: "preview"; input: SynonymPreview }
  | Loaded<Choice, "previewed">
  | { type: "cancelPreview" }
  | { type: "filter"; q: string; tag: string }
  | { type: "entities"; after: string | null }
  | Loaded<EntityPage, "entitiesLoaded">
  | { type: "detail"; after: string | null }
  | Loaded<EntityDetail, "detailLoaded">
  | { type: "tags" }
  | Loaded<Tag[], "tagsLoaded">
  | { type: "source"; ref: SourceRef }
  | Loaded<Source, "sourceLoaded">
  | { type: "closeSource" };

type Effect = () => Promise<Message>;
type Transition = readonly [Model, ...Effect[]];
function read<T>(
  m: Model,
  set: (r: { loading: number }) => Partial<Model>,
  load: () => Promise<Result<T>>,
  message: (id: number, result: Result<T>) => Message,
): Transition {
  const id = m.serial + 1;
  return [
    { ...m, ...set({ loading: id }), serial: id },
    async () => message(id, await load()),
  ];
}
function inbox(m: Model, after: string | null): Transition {
  return read(
    { ...m, preview: null, source: null },
    (loading) => ({ inbox: loading }),
    () => api.inbox(after),
    (id, result) => ({ type: "inboxLoaded", id, result }),
  );
}
function entities(m: Model, after: string | null): Transition {
  return read(
    m,
    (loading) => ({ entities: loading }),
    () => api.entities(m.q, m.tag, after),
    (id, result) => ({ type: "entitiesLoaded", id, result }),
  );
}
function detail(m: Model, entity: string, after: string | null): Transition {
  return read(
    { ...m, source: null },
    (loading) => ({ detail: loading }),
    () => api.entity(entity, after),
    (id, result) => ({ type: "detailLoaded", id, result }),
  );
}
function tags(m: Model): Transition {
  return read(
    m,
    (loading) => ({ tags: loading }),
    api.tags,
    (id, result) => ({ type: "tagsLoaded", id, result }),
  );
}
function stale(m: Model): Transition {
  // Discard old buttons immediately, including previews; never replay a choice.
  return inbox(
    {
      ...m,
      decision: null,
      feedback: {
        error: true,
        text: "Запрос изменился или уже обработан. Проверьте обновлённые входящие.",
      },
    },
    null,
  );
}

export function update(m: Model, msg: Message): Transition {
  switch (msg.type) {
    case "route": {
      const next = { ...m, route: msg.route, source: null, preview: null };
      if (msg.route.screen === "inbox")
        return m.inbox ? [next] : inbox(next, null);
      const [withTags, ...effects] = tags(next);
      const [withPage, ...pageEffects] = msg.route.entity
        ? detail(withTags, msg.route.entity, null)
        : entities(withTags, null);
      return [withPage, ...effects, ...pageEffects];
    }
    case "connection":
      return [{ ...m, connection: msg.state }];
    case "snapshot": {
      // Snapshots replace the first page, invalidating in-flight cursor reads.
      const preview = m.preview;
      const stillCurrent =
        preview &&
        msg.inbox.questions.some(
          (q) =>
            q.event === preview.input.event &&
            q.choices.some((c) => c.key === preview.input.key),
        );
      return [
        {
          ...m,
          connection: "live",
          inbox: { ok: true, value: msg.inbox },
          preview: stillCurrent ? preview : null,
        },
      ];
    }
    case "notice":
      return m.notes.some((n) => n.sequence === msg.note.sequence)
        ? [m]
        : [{ ...m, notes: [msg.note, ...m.notes].slice(0, 10) }];
    case "inbox":
      return inbox({ ...m, feedback: null }, msg.after);
    case "inboxLoaded":
      return [pending(m.inbox, msg.id) ? { ...m, inbox: msg.result } : m];
    case "decide":
      if (m.decision || !value(m.inbox)) return [m];
      return read(
        { ...m, feedback: null, preview: null },
        (r) => ({ decision: { id: r.loading } }),
        () => api.decide(msg.decision),
        (id, result) => ({ type: "decided", id, result }),
      );
    case "decided": {
      if (m.decision?.id !== msg.id) return [m];
      if (!msg.result.ok)
        return msg.result.status === 409
          ? stale(m)
          : [
              {
                ...m,
                decision: null,
                feedback: { error: true, text: msg.result.message },
              },
            ];
      const [next, ...effects] = inbox(
        {
          ...m,
          decision: null,
          feedback: { error: false, text: "Решение принято." },
        },
        null,
      );
      if (!m.tags) return [next, ...effects];
      const [refreshed, ...tagEffects] = tags(next);
      return [refreshed, ...effects, ...tagEffects];
    }
    case "preview":
      if (m.decision) return [m];
      return read(
        { ...m, feedback: null },
        (r) => ({ preview: { input: msg.input, result: r } }),
        () => api.preview(msg.input),
        (id, result) => ({ type: "previewed", id, result }),
      );
    case "previewed":
      if (!m.preview || !pending(m.preview.result, msg.id)) return [m];
      if (!msg.result.ok && msg.result.status === 409) return stale(m);
      return [{ ...m, preview: { ...m.preview, result: msg.result } }];
    case "cancelPreview":
      return [{ ...m, preview: null }];
    case "filter":
      return entities({ ...m, q: msg.q, tag: msg.tag }, null);
    case "entities":
      return entities(m, msg.after);
    case "entitiesLoaded":
      return [pending(m.entities, msg.id) ? { ...m, entities: msg.result } : m];
    case "detail":
      return m.route.screen === "memory" && m.route.entity
        ? detail(m, m.route.entity, msg.after)
        : [m];
    case "detailLoaded":
      return [pending(m.detail, msg.id) ? { ...m, detail: msg.result } : m];
    case "tags":
      return tags(m);
    case "tagsLoaded":
      return [pending(m.tags, msg.id) ? { ...m, tags: msg.result } : m];
    case "source":
      if (
        m.source?.ref.anchor === msg.ref.anchor &&
        m.source.ref.id === msg.ref.id
      )
        return [{ ...m, source: null }];
      return read(
        m,
        (r) => ({ source: { ref: msg.ref, result: r } }),
        () => api.source(msg.ref.id),
        (id, result) => ({ type: "sourceLoaded", id, result }),
      );
    case "sourceLoaded":
      return [
        m.source && pending(m.source.result, msg.id)
          ? { ...m, source: { ...m.source, result: msg.result } }
          : m,
      ];
    case "closeSource":
      return [{ ...m, source: null }];
  }
}
