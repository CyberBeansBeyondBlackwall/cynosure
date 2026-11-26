import type {
  ApiError,
  Choice,
  Decision,
  EntityDetail,
  EntityPage,
  Inbox,
  Source,
  SynonymPreview,
  Tag,
  TagPage,
} from "../generated/api";

export type Result<T> =
  | { ok: true; value: T }
  | { ok: false; status: number; message: string };
export const failure = (status: number, message: string): Result<never> => ({
  ok: false,
  status,
  message,
});

// Only the same-origin Rust app produces these DTOs. Dynamic JSON values stay
// JSON throughout rendering; no response is ever inserted as HTML.
async function request<T>(
  path: string,
  body?: Decision | SynonymPreview,
): Promise<Result<T>> {
  try {
    const r = await fetch(path, {
      cache: "no-store",
      ...(body && {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      }),
    });
    if (!r.ok) {
      const error: Partial<ApiError> | null = await r.json().catch(() => null);
      return failure(
        r.status,
        typeof error?.error === "string" ? error.error : `HTTP ${r.status}`,
      );
    }
    return { ok: true, value: r.status === 204 ? undefined : await r.json() };
  } catch {
    return failure(0, "Не удалось получить ответ от приложения.");
  }
}

function get<T>(path: string, values: Record<string, string | null>) {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(values))
    if (value !== null && value !== "") params.set(key, value);
  return request<T>(`/api/${path}?${params}`);
}

export const api = {
  inbox: (after: string | null) => get<Inbox>("inbox", { after }),
  entities: (q: string, tag: string, after: string | null) =>
    get<EntityPage>("memory/entities", { q, tag, after }),
  entity: (id: string, after: string | null) =>
    get<EntityDetail>("memory/entity", { id, after }),
  source: (id: string) => get<Source>("memory/source", { id }),
  tags: async (): Promise<Result<Tag[]>> => {
    const tags: Tag[] = [];
    let after: string | null = null;
    do {
      const r: Result<TagPage> = await get<TagPage>("memory/tags", { after });
      if (!r.ok) return r;
      tags.push(...r.value.tags);
      after = r.value.next_after;
    } while (after !== null);
    return { ok: true, value: tags };
  },
  decide: (decision: Decision) => request<void>("/api/decisions", decision),
  preview: (preview: SynonymPreview) =>
    request<Choice>("/api/decisions/synonym-preview", preview),
};
