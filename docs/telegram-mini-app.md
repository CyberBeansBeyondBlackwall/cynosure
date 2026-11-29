# Telegram Mini App server

Without production configuration the browser server still binds to loopback and
accepts local same-origin requests. In production, Caddy terminates HTTPS and
uses Authelia for the browser shell and root `/api` routes. Only Caddy may reach
the upstream listener: do not publish its port or share its private network
with untrusted workloads. Rust does not authenticate Authelia users itself.
Keep the original public Host and path at the proxy. Rust checks the exact
configured HTTPS authority and any Origin (required on writes), without using
forwarded headers as proof of either. Do not log exchange bodies or cookies.

| Variable | Value |
| --- | --- |
| `CYNOSURE_PUBLIC_ORIGIN` | Canonical HTTPS origin such as `https://app.example.test`, no trailing slash or path. |
| `CYNOSURE_LISTEN_ADDR` | Explicit upstream socket, e.g. `0.0.0.0:8080` **only in an isolated container network with no published port**. Do not combine with `--port`. |
| `CYNOSURE_TELEGRAM_USER_MAP` | Nonempty JSON object from positive Telegram IDs to exact, already-provisioned Cynosure IDs. For the stand, configure one entry privately. The binary provisions its usual single host from `--profile` or `--db`/`--user`; an unknown mapping is a startup error. |
| `CYNOSURE_TELEGRAM_BOT_TOKEN` **or** `CYNOSURE_TELEGRAM_TOKEN_FILE` | Supply the same bot's token in the environment or via an explicit absolute path outside the published asset directory. Keep it outside Git (the repository ignores `.tg_token`). No implicit file lookup. |

Set both production settings together. To enable Telegram, also set both the
user map and one token source. Serve the compiled Mini App bootstrap and public
assets in the `telegram/` subdirectory of the configured asset directory
(default `web/dist`). Proxy `/telegram/` and its children to Rust without
Authelia or a path rewrite; do not expose more of the browser routes. Set the
[bot menu button](https://core.telegram.org/bots/webapps#launching-mini-apps-from-the-menu-button)
URL to `CYNOSURE_PUBLIC_ORIGIN` followed by `/telegram/` on the same bot.

The bootstrap sends raw Telegram launch data and a random per-document launch
key only in the JSON body `{"init_data":"…","launch_key":"…"}` of a same-origin
`POST /telegram/session`. Clients can omit the launch key. The response is
`{"start_param":null}` or a signed `m_<32hex>[_p_<32hex>]` navigation target.
The Telegram launch URL fragment can supply proof before the SDK finishes
loading. The app attaches SDK features when the bridge becomes available.
The Telegram shell uses the `same-origin` referrer policy in its HTTP header and
HTML metadata so the webview sends a valid Origin on this POST and on later
same-origin writes. Cross-origin resources receive no referrer.
The bootstrap rereads the SDK launch data on each attempt within a ten-second
window and allows up to five seconds for each exchange. It retries missing
data, signed proofs past their validity window, and transient network or
upstream failures. The retry button starts a new attempt
window in the same webview and reads the SDK again. Session error responses
contain a machine-readable `code` of `not_admitted`, `stale_init_data`,
`invalid_init_data`, `session_unavailable`, or `session_rejected`.
`not_admitted` applies only to an account identified by a valid proof.

The Mini App sends a same-origin JSON beacon to `POST /telegram/launch-failure`
for each failed bootstrap attempt. `telegram_launch_failure` records contain
the failure stage, attempt number, Telegram platform and version when available,
and the status for HTTP failures. `telegram_session_rejected` records contain
the server rejection stage, HTTP status, and the Telegram ID when available.
An invalid signature can produce a `claimed_telegram_id`, which is unverified.
Time-based rejections include `skew_seconds` (server time minus `auth_date`).

Serve the Telegram shell and assets with `Cache-Control: no-store` at the
proxy and upstream so a fresh open gets the current shell and its asset URLs.
Ignore the unsigned URL launch hint. Targets do not grant access to resources.
Everything at `/telegram/api` and `/telegram/api/*`, including streams and
unknown routes, requires the separate host-only `Secure`, `HttpOnly`,
`SameSite=Lax` session cookie scoped to `/telegram`. The browser API does not
use this cookie. Clients that cannot store same-site cookies are not supported.

A proof is valid for five minutes, with up to 30 seconds of future clock skew.
Within that window, a matching session cookie can retry the exchange. If the
first response was lost, a retry with the original proof and launch key can
recover the same cookie for the active session and workspace, including when
it still carries the retired cookie that the lost response replaced. It keeps the
remaining session lifetime. Reopen from Telegram when the launch proof or
session has expired. Sessions and redemptions are bounded,
in-memory and local to one process. Use one replica; restart ends sessions and
clears replay history, so still-fresh proofs can be redeemed again after restart.

The chat and open sheets share Telegram's live viewport height. A sheet's
detent stays relative to that height through minimize and reopen. The app
reapplies the swipe setting on activation and requests a fresh viewport report
when the webview resumes or resizes.

## Notification links

The standalone notification worker keeps using `CYNOSURE_TELEGRAM_WEB_ORIGIN`
by default. For Mini App links, register a [direct-link Mini App](https://core.telegram.org/bots/webapps#direct-link-mini-apps)
on the sending bot in BotFather, with the same HTTPS `/telegram/` target.
Then set `CYNOSURE_TELEGRAM_BOT_USERNAME` (without `@`) and
`CYNOSURE_TELEGRAM_APP_SHORT_NAME` together on that worker. Registering a menu
button alone does not register the short name. This changes only the link format
to `https://t.me/<bot>/<short_name>?startapp=m_<32hex>[_p_<32hex>]`; the opted-in
notification selection, approved recipient and delivery behavior are unchanged.

## Jury demo

Prepare the private snapshot with `just jury-snapshot REPLAY_DB SNAPSHOT_DB`.
Use the database after the regular-day replay and after the 10 December
morning message has been published. The command captures the committed SQLite
state once and refuses to overwrite an existing snapshot. Keep the adjacent
`SNAPSHOT_DB.workflows` directory with the database when it is present. The app
copies it into each reviewer workspace so the published scenarios retain their
Git history. Mount both read-only and keep them outside Git and the web asset
directory.

Keep the usual Mini App origin, token and static team mapping. Enable jury
mode on one app process per bot with the following private runtime settings.

| Setting | Value |
| --- | --- |
| `CYNOSURE_JURY_STATE` | Persistent absolute directory, mode 0700, writable by the app. |
| `CYNOSURE_JURY_SNAPSHOT` | Absolute path to the prepared read-only snapshot. |
| `CYNOSURE_JURY_CODES_FILE` | Absolute path to a private JSON array of objects with unique `label` and `code` strings. Labels use 1–32 lowercase ASCII letters, digits, underscores or hyphens. Codes use 8–64 ASCII letters, digits, underscores or hyphens. |
| `CYNOSURE_JURY_EXPIRES` | RFC3339 timestamp, at the latest `2026-12-16T00:00:00+03:00` (end of 15 December Moscow time). |
| `CYNOSURE_JURY_CALLS_PER_HOUR` | Positive maximum number of OpenRouter requests per account in any rolling hour. |
| `CYNOSURE_JURY_GIT` | Absolute executable path for private per-reviewer workflow history. |
| `CYNOSURE_JURY_MEETING_PACKAGE` | Absolute path to the private complete Meeting Packet JSON used when a reviewer sends «Протокол встречи». |
| `CYNOSURE_LLM_MODEL`, `CYNOSURE_LLM_API_KEY` | An OpenRouter model that supports structured output and tools, and a capped OpenRouter API key. The stand uses that OpenRouter key and medium reasoning effort for team and reviewer model calls. |

An unadmitted account that sends `/start` receives a prompt to paste a code.
Share an invitation privately as a message or the payload in
`https://t.me/<bot>?start=<code>`. Remove or rotate an entry and restart to
revoke that invitation for new reviewers. An empty array disables all new
admissions. Existing admissions and their labels persist. After
five failed attempts per Telegram account in ten minutes, further attempts
are ignored while that window remains full. Invite verification uses wall
time, independent of the reviewer's demo clock.

The bot reads private chat messages using long polling. Run only one
`getUpdates` consumer and use a bot without a webhook. The reply keyboard opens
the Mini App, resets the demo, or shows help. Reset opens a fresh snapshot
and starts its clock at 08:30 Moscow time on 10 December. The bot confirms
after it switches workspaces and ends streams for the previous copy. Invited
accounts reset their own copies. Mapped Telegram accounts and the browser
share the team workspace, so resetting it switches all those entry points.
The configured team database remains on disk. After the first team reset,
the active team copy is recorded in the jury registry and survives restarts.
The Mini App reloads on a generation change and discards the previous
generation's pending actions. The service removes retired copies at its
next start. The
bot menu and command registration require no writes for this flow. The
Telegram path continues to use signed Mini App sessions and the regular
browser entry point continues through the existing stand proxy.

### OpenRouter spend

Set `CYNOSURE_USAGE_THRESHOLDS` to comma-separated remaining-key amounts in
USD, such as `5,2,1`. Cynosure polls the [OpenRouter key endpoint](https://openrouter.ai/docs/api/api-reference/api-keys/get-current-api-key)
every five minutes. A low-balance alert goes to the stand
administrator (Telegram ID `462192004`) once per key and threshold, including
after restart. The administrator must have an open private chat with the bot.
A short report for the previous Moscow day goes out on the first successful
poll at or after 09:00 Moscow time. The bot handles `/usage` in the admin's
private chat. It lists the last OpenRouter balance and key spend, local totals,
spend by user, invitation label and step, and the five most expensive calls today.

The registry records each HTTP attempt before it leaves the server and
fills in token counts and billed cost from the completion response. Failed
or interrupted calls with missing billing data appear separately in the
summary. The shared OpenRouter key cap controls spending. Keep the registry
persistent across deploys. Alerts are claimed before sending because Telegram
cannot deduplicate a lost response. A failed delivery is logged and stays
claimed.

<a id="local-dev-bot"></a>
## Локальный бот для разработки

`just dev-bot [PORT]` на `dev` запускает отдельный `@cynosure_dev_agent`.
Токен берётся исключительно из `.tg_token_dev` в корне, до любых изменений
Bot API `getMe` обязан подтвердить имя dev-бота. Запуск снимает только его
webhook (сбрасывая накопившиеся updates), настраивает меню dev-бота на
`https://cynosure-dev.amenocturne.space/telegram/` и читает `getUpdates`
через long polling. На `/start` и другие сообщения в личном чате владелец
получает inline-кнопку «Открыть», посторонние — короткий отказ без ссылки;
группы и сообщения ботов игнорируются.

Сервер получает фиксированное сопоставление `462192004 → local-dev` и
пустую при первом запуске базу `tmp/dev-bot/workspace.sqlite`. Проверка
подписанного `initData` и сессий действует и здесь: другие аккаунты не
допускаются, коды приглашений и jury-режим не включаются. Наследуемые
`CYNOSURE_*`, proxy-переменные и настройки воркера не передаются серверу.
Из пользовательского окружения для модели берётся только
`OPENROUTER_API_KEY`: OpenRouter `openai/gpt-6.2-sol`, иначе ChatGPT
`gpt-6.2-sol` с сохранённым локальным входом `just chatgpt-login`.
Чтения `.openrouter_prod`, `.tg_token`, снимков или соединения со стендом нет.

HTTPS терминируется существующим Caddy на вашем node-2 (`193.149.129.84`)
с wildcard-сертификатом `*.amenocturne.space`. DNS, proxy rule и выделенный
forward-only аккаунт `cynosure_dev_tunnel` управляются Ansible в `vps-config`,
как описано в его `docs/services.md`. Это отдельный аккаунт от Señal de Vida
и homelab. Его ключ разрешает только обратный forward на серверный
`127.0.0.1:18095`, без shell, PTY, agent forwarding или публичного listener.
Mac инициирует SSH, входящий порт на Mac не нужен.

Ключ `vps-config/tmp/cynosure-dev-tunnel/id_ed25519` и проверенный
`known_hosts` лежат вне Git. Путь к соседнему репозиторию вычисляется от
общего Git-каталога, поэтому рецепт работает и из worktree. Используются
`StrictHostKeyChecking=yes`, `IdentitiesOnly=yes`, отключённые пользовательский
SSH config и agent. Туннель направлен на локальный loopback-прокси, который
пропускает исключительно `/telegram` и `/telegram/*`, сохраняя Origin,
сессионные cookies и потоковые ответы. Browser API и worker routes публично
возвращают 404. Rust слушает отдельный OS-chosen loopback-порт; заданный
PORT относится к прокси и при занятости запуск завершается ошибкой.

Ctrl-C или завершение SSH останавливают локальный сервер и туннель. Без
туннеля публичный root отвечает 404; приложение доступно только при
работающем Mac. База сохраняется между запусками. Lock `tmp/dev-bot/running`
исключает параллельный запуск; после аварии удаляйте его лишь убедившись,
что старые процессы остановлены. `just check-dev-bot` проверяет живой HTTPS,
подписанный вход владельца, отказ другому ID, закрытые browser/worker routes
и ответ на mocked `/start`, не отправляя сообщений в Telegram и не вызывая модель.
Allowlist, подмена отправителя, запрет production-токена и изоляция окружения
проверяются в `just` (`just test-dev-bot`); Rust suite проверяет подписи Mini App.
На телефоне откройте dev-бота, отправьте `/start` и нажмите «Открыть».
