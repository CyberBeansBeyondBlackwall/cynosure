// The URL, not the presence of a bridge object or unsigned launch fields,
// determines the API and cookie context for the entire document.
export const inTelegram =
  typeof location !== "undefined" &&
  (location.pathname === "/telegram" ||
    location.pathname.startsWith("/telegram/"));

export function apiPath(path: `/api/${string}`) {
  return inTelegram ? `/telegram${path}` : path;
}
