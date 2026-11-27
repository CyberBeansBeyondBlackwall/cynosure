# Telegram Mini App frontend

The web build emits a data-free entry `dist/telegram/index.html` with its own
public asset paths under `/telegram/`. Serve the directory at that prefix and
route `POST /telegram/session` and `/telegram/api/*` (including the chat SSE
stream) to the Mini App backend, on the exact same origin. The entry loads
Telegram's official bridge from `https://telegram.org`; the ordinary browser
entry does not. No frontend credentials or runtime settings are needed.

The server validates the signed launch data and issues the path-scoped HttpOnly
cookie. Protected requests start only after the exchange succeeds. Only the
server-returned `start_param` selects the initial chat message/card. Telegram
has no offline shell and does not read or write the browser outbox. A pending
send/decision can retry while the chat stays mounted, but is lost if the chat
is closed or the page reloads. Ordinary browser offline behavior is unchanged.

The synthetic Playwright tests stub the bridge and API; they require no
Telegram account. Run them against the local `just serve-web-synthetic` URL via
`just test-web-browser URL`.
