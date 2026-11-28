import type {
  ApiError,
  EntityDetail,
  EntityPage,
  Source,
  Tag,
  TagPage,
} from "../generated/api";
import { apiPath, inTelegram } from "./web-context";

export type Result<T> =
  | { ok: true; value: T; headers?: Headers }
  | { ok: false; status: number; message: string; headers?: Headers };
export const failure = (status: number, message: string): Result<never> => ({
  ok: false,
  status,
  message,
});

// Only the same-origin Rust app produces these DTOs. Dynamic JSON values stay
// JSON throughout rendering; no response is ever inserted as HTML.
export async function request<T>(
  path: `/api/${string}`,
  body?: object,
  options?: Pick<RequestInit, "signal" | "headers">,
): Promise<Result<T>> {
  try {
    const r = await fetch(apiPath(path), {
      ...(inTelegram && { mode: "same-origin", redirect: "error" }),
      cache: "no-store",
      signal: options?.signal,
      headers: options?.headers,
      ...(body && {
        method: "POST",
        headers: { "Content-Type": "application/json", ...options?.headers },
        body: JSON.stringify(body),
      }),
    });
    if (!r.ok) {
      const error: Partial<ApiError> | null = inTelegram
        ? null
        : await r.json().catch(() => null);
      const message = inTelegram
        ? r.status === 401 || r.status === 403
          ? "Не удалось подтвердить доступ к приложению."
          : "Не удалось выполнить запрос. Попробуйте ещё раз."
        : typeof error?.error === "string"
          ? error.error
          : `HTTP ${r.status}`;
      return {
        ok: false,
        status: r.status,
        message,
        headers: r.headers,
      };
    }
    return {
      ok: true,
      headers: r.headers,
      value: r.status === 204 ? undefined : await r.json(),
    };
  } catch (error) {
    return failure(
      error instanceof SyntaxError ? 502 : 0,
      "Не удалось получить ответ от приложения.",
    );
  }
}

export function get<T>(
  path: string,
  values: Record<string, string | null>,
  options?: Parameters<typeof request>[2],
) {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(values))
    if (value !== null && value !== "") params.set(key, value);
  return request<T>(`/api/${path}?${params}`, undefined, options);
}

export const api = {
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
};
