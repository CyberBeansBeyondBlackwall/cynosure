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

The bootstrap sends raw `Telegram.WebApp.initData` only in the JSON body
`{"init_data":"…"}` of a same-origin `POST /telegram/session`. The response is
`{"start_param":null}` or a signed `m_<32hex>[_p_<32hex>]` navigation target.
The Telegram shell uses the `same-origin` referrer policy in its HTTP header and
HTML metadata so the webview sends a valid Origin on this POST and on later
same-origin writes. Cross-origin resources receive no referrer.
Ignore the unsigned URL launch hint. Targets do not grant access to resources.
Everything at `/telegram/api` and `/telegram/api/*`, including streams and
unknown routes, requires the separate host-only `Secure`, `HttpOnly`,
`SameSite=Lax` session cookie scoped to `/telegram`. The browser API does not
use this cookie. Clients that cannot store same-site cookies are not supported.

A proof is valid for five minutes, with up to 30 seconds of future clock skew.
Within that window only its original session cookie can retry the exchange;
the retry does not extend the one-hour session. Reopen from Telegram when the
launch proof or session has expired. Sessions and redemptions are bounded,
in-memory and local to one process. Use one replica; restart ends sessions and
clears replay history, so still-fresh proofs can be redeemed again after restart.

## Notification links

The standalone notification worker keeps using `CYNOSURE_TELEGRAM_WEB_ORIGIN`
by default. For Mini App links, register a [direct-link Mini App](https://core.telegram.org/bots/webapps#direct-link-mini-apps)
on the sending bot in BotFather, with the same HTTPS `/telegram/` target.
Then set `CYNOSURE_TELEGRAM_BOT_USERNAME` (without `@`) and
`CYNOSURE_TELEGRAM_APP_SHORT_NAME` together on that worker. Registering a menu
button alone does not register the short name. This changes only the link format
to `https://t.me/<bot>/<short_name>?startapp=m_<32hex>[_p_<32hex>]`; the opted-in
notification selection, approved recipient and delivery behavior are unchanged.
