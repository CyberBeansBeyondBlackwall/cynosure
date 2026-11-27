import type { EntityDetail, EntityPage, Source, Tag } from "../generated/api";
import { api, type Result } from "./api";

type Remote<T> = { loading: number } | Result<T> | null;
export const value = <T>(remote: Remote<T>) =>
  remote && "ok" in remote && remote.ok ? remote.value : null;
const pending = (remote: Remote<unknown>, id: number) =>
  remote && "loading" in remote && remote.loading === id;

type Route = { screen: "chat" } | { screen: "memory"; entity: string | null };
type SourceRef = { id: string; anchor: string };
export type Model = {
  route: Route;
  serial: number;
  q: string;
  tag: string;
  entities: Remote<EntityPage>;
  detail: Remote<EntityDetail>;
  tags: Remote<Tag[]>;
  source: { ref: SourceRef; result: Remote<Source> } | null;
};
export const initial: Model = {
  route: { screen: "chat" },
  serial: 0,
  q: "",
  tag: "",
  entities: null,
  detail: null,
  tags: null,
  source: null,
};
export function routeFromHash(hash: string): Route {
  const [page, query] = hash.split("?", 2);
  return page === "#memory"
    ? {
        screen: "memory",
        entity: new URLSearchParams(query).get("entity") || null,
      }
    : { screen: "chat" };
}
export const entityHref = (entity: string) =>
  `#memory?${new URLSearchParams({ entity })}`;

type Loaded<T, K> = { type: K; id: number; result: Result<T> };
export type Message =
  | { type: "route"; route: Route }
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
export function update(m: Model, msg: Message): Transition {
  switch (msg.type) {
    case "route": {
      const next = { ...m, route: msg.route, source: null };
      if (msg.route.screen === "chat") return [next];
      const [withTags, ...effects] = tags(next);
      const [withPage, ...pageEffects] = msg.route.entity
        ? detail(withTags, msg.route.entity, null)
        : entities(withTags, null);
      return [withPage, ...effects, ...pageEffects];
    }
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
