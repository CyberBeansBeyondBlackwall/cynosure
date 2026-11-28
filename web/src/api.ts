import type {
  EntityDetail,
  EntityPage,
  Source,
  Tag,
  TagPage,
} from "../generated/api";
import { apiPath, inTelegram } from "./web-context";

export type Result<T> =
  | { ok: true; value: T; headers?: Headers }
  | { ok: false; status: number; headers?: Headers };
export const failure = (status: number, headers?: Headers): Result<never> => ({
  ok: false,
  status,
  headers,
});

export const retryable = (status: number) =>
  status === 0 ||
  status === 408 ||
  status === 425 ||
  status === 429 ||
  status >= 500;
export const retryDelay = (attempt: number) =>
  Math.min(30_000, 1000 * 2 ** attempt);

type RequestOptions = Pick<RequestInit, "signal" | "headers"> & {
  readOnly?: boolean;
  onRetry?: () => void;
};

// Only the same-origin Rust app produces these DTOs. Dynamic JSON values stay
// JSON throughout rendering; no response is ever inserted as HTML.
async function fetchResult<T>(
  path: string,
  body?: object,
  options?: RequestOptions,
): Promise<Result<T>> {
  try {
    const r = await fetch(path, {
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
    if (!r.ok) return failure(r.status, r.headers);
    return {
      ok: true,
      headers: r.headers,
      value: r.status === 204 ? undefined : await r.json(),
    };
  } catch (error) {
    return failure(error instanceof SyntaxError ? 502 : 0);
  }
}

export async function request<T>(
  path: `/api/${string}`,
  body?: object,
  options?: RequestOptions,
): Promise<Result<T>> {
  const url = apiPath(path);
  // The durable outbox owns write retries and preserves the action ID on replay.
  if (body && !options?.readOnly) return fetchResult<T>(url, body, options);
  const read = () =>
    fetchResult<T>(url, body, {
      ...options,
      signal: options?.signal ?? AbortSignal.timeout(10_000),
    });
  let result = await read();
  for (
    let attempt = 0;
    attempt < 2 && !result.ok && retryable(result.status);
    attempt++
  ) {
    if (options?.signal?.aborted) break;
    options?.onRetry?.();
    await new Promise((resolve) => setTimeout(resolve, retryDelay(attempt)));
    if (options?.signal?.aborted) break;
    result = await read();
  }
  return result;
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
