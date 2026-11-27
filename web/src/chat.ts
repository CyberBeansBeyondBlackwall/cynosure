import { h, type VNode } from "snabbdom";
import type {
  ChatAnswer,
  ChatChange,
  ChatLink,
  ChatMessage,
  DecisionPage,
  DoneWithoutYou,
  EntityProfile,
} from "../generated/api";
import type { Result } from "./api";
import {
  type Contact,
  contactView,
  dayView,
  decisionDeck,
  doneRow,
  plain,
  profileDetails,
  rich,
  sectionTitle,
} from "./chat-cards";
import {
  chatApi,
  chatLog,
  deepLink,
  href,
  pages,
  pendingLabel,
  unread,
} from "./chat-data";
import { alert, button } from "./ui";

type Sheet =
  | { kind: "entity"; label: string; data?: Result<EntityProfile> }
  | { kind: "action"; item: DoneWithoutYou }
  | { kind: "assistant" };
const views = [
  ["/ждут", "решения для вас"],
  ["/должны", "кто мне что должен"],
  ["/сегодня", "день по времени"],
] as const;
const localDay = new Intl.DateTimeFormat("ru", { dateStyle: "long" });
const localTime = new Intl.DateTimeFormat("ru", { timeStyle: "short" });
const instant = (m: ChatMessage) => new Date(Number(m.at_ms));

export function mountChat(paint: (v: VNode) => void) {
  const log = chatLog();
  const selected = new Map<string, string>();
  const reading = new Set<string>();
  const deciding = new Set<string>();
  let openedFrom: HTMLElement | null = null;
  let sheet: Sheet | null = null;
  let stream: EventSource | undefined;
  let observer: IntersectionObserver | undefined;
  let thread: HTMLElement | undefined;
  let reply: ChatLink | null = null;
  let input = "";
  let sending = false;
  let active = true;
  let offline = false;
  let ready = false;
  let backlogError: string | null = null;
  let error: string | null = null;
  let before: string | null = null;
  const entryLink = deepLink(location.search);

  const end = () => {
    if (thread) thread.scrollTop = thread.scrollHeight;
  };
  const atEnd = () =>
    !!thread &&
    thread.scrollHeight - thread.scrollTop - thread.clientHeight < 40;
  const anchor = (id: string) => document.getElementById(`chat-${id}`);
  const composer = () =>
    document.querySelector<HTMLInputElement>(".chat-compose input");
  function jump(link: ChatLink) {
    if (link.page) selected.set(link.message, link.page);
    render();
    const target = anchor(link.message);
    (link.page
      ? (target?.querySelector(".chat-deck") ?? target)
      : target
    )?.scrollIntoView({ block: "start" });
  }
  function firstPending() {
    for (const message of log.ordered()) {
      const page = pages(message.body).find((p) => p.state === "pending");
      if (page) return { message: message.id, page: page.id };
    }
    return null;
  }
  function jumpPending() {
    const link = firstPending();
    if (link) jump(link);
  }
  function watch() {
    observer?.disconnect();
    if (!ready || !thread) return;
    observer = new IntersectionObserver(
      (entries) => {
        if (document.visibilityState !== "visible" || sheet) return;
        for (const entry of entries) {
          if (!entry.isIntersecting || entry.intersectionRect.height < 1)
            continue;
          const id = (entry.target as HTMLElement).dataset.message;
          const message = id && log.get(id);
          if (message && unread(message)) void markRead(message.id);
        }
      },
      { root: thread, threshold: 0.01 },
    );
    for (const element of thread.querySelectorAll("[data-unread]"))
      observer.observe(element);
  }
  async function markRead(id: string) {
    if (reading.has(id)) return;
    reading.add(id);
    const through = log.cursor;
    const r = await chatApi.read(id);
    reading.delete(id);
    if (r.ok) {
      log.put(r.value, through);
      render();
    }
  }
  function connect(cursor: string) {
    log.start(cursor);
    stream = new EventSource(
      `/api/chat/events?after=${encodeURIComponent(cursor)}`,
    );
    stream.addEventListener("chat", (e: MessageEvent<string>) => {
      const change: ChatChange = JSON.parse(e.data);
      const follow = change.created && atEnd();
      if (log.change(change)) {
        render();
        if (follow) end();
      }
    });
    stream.addEventListener("open", () => {
      offline = false;
      render();
    });
    stream.addEventListener("error", () => {
      offline = true;
      render();
    });
  }
  async function load() {
    backlogError = null;
    render();
    // The API has no unread or pending locator. Walk all keyset pages before
    // choosing the initial anchor, including decisions far behind the tail.
    do {
      const result = await chatApi.history(before);
      if (!active) return;
      if (!result.ok) {
        backlogError = result.message;
        render();
        return;
      }
      log.history(result.value);
      if (!stream) connect(result.value.cursor);
      before = result.value.next_before;
    } while (before !== null);
    let target = entryLink;
    if (target) {
      const through = log.cursor;
      const found = await chatApi.message(target);
      if (!active) return;
      if (found.ok) log.put(found.value, through);
      else {
        error =
          found.status === 404 || found.status === 400
            ? "Сообщение или карточка не найдены."
            : found.message;
        target = null;
      }
    }
    const first = log.ordered().find(unread);
    ready = true;
    if (target) jump(target);
    else if (first) jump({ message: first.id, page: null });
    else {
      render();
      end();
    }
    watch();
  }
  async function answer(
    message: ChatMessage,
    page: DecisionPage,
    answer: ChatAnswer | "undo",
  ) {
    if (deciding.has(page.id)) return;
    deciding.add(page.id);
    error = null;
    render();
    const target = {
      message: message.id,
      page: page.id,
      revision: page.revision,
    };
    const r =
      answer === "undo"
        ? await chatApi.undo(target)
        : await chatApi.decide({ target, answer });
    if (!active) return;
    const through = log.cursor;
    // Never infer a decision (or an external effect) from the POST. A stale
    // tab fetches the entire current message, including other pages.
    const fresh = await chatApi.message({ message: message.id, page: null });
    if (fresh.ok) log.put(fresh.value, through);
    if (!r.ok)
      error = r.status === 409 ? "Карточка уже изменилась." : r.message;
    if (!fresh.ok) error = fresh.message;
    deciding.delete(page.id);
    render();
  }
  function discuss(link: ChatLink) {
    reply = link;
    render();
    composer()?.focus({ preventScroll: true });
  }
  async function submit(text: string) {
    if (!text || sending || !ready) return;
    if (text === "/ждут" && !reply) {
      input = "";
      const field = composer();
      if (field) field.value = "";
      render();
      jumpPending();
      return;
    }
    error = null;
    sending = true;
    const respondingTo = reply;
    const through = log.cursor;
    render();
    const r = await chatApi.send({ text, reply_to: respondingTo });
    if (!active) return;
    sending = false;
    if (!r.ok) {
      error = r.message;
      render();
      return;
    }
    log.put(r.value, through);
    if (reply === respondingTo) reply = null;
    input = "";
    const field = composer();
    if (field) field.value = "";
    render();
    end();
  }
  function show(next: Sheet) {
    if (!sheet) openedFrom = document.activeElement as HTMLElement;
    sheet = next;
    render();
    const modal = document.querySelector<HTMLDialogElement>(".chat-sheet");
    if (modal && !modal.open) modal.showModal();
  }
  function dismiss() {
    document.querySelector<HTMLDialogElement>(".chat-sheet")?.close();
    sheet = null;
    render();
    openedFrom?.focus({ preventScroll: true });
    openedFrom = null;
  }
  async function profile(id: string, label: string) {
    const opening: Sheet = { kind: "entity", label };
    show(opening);
    const data = await chatApi.profile(id);
    if (sheet === opening) {
      sheet = { ...opening, data };
      render();
    }
  }
  function sheetView(open: Sheet) {
    let title: string;
    let content: VNode[];
    switch (open.kind) {
      case "entity":
        title = open.data?.ok ? open.data.value.name.text : open.label;
        content = open.data?.ok
          ? profileDetails(open.data.value)
          : open.data
            ? [
                alert(
                  open.data.status === 404
                    ? "Профиль недоступен."
                    : open.data.message,
                ),
              ]
            : [h("p.muted", { attrs: { role: "status" } }, "Загрузка…")];
        break;
      case "action":
        title = plain(open.item.action);
        content = [
          h("p.muted", rich(open.item.reason, profile)),
          sectionTitle("По правилу"),
          h("p", open.item.rule),
        ];
        break;
      case "assistant": {
        title = "Cynosure";
        const used = [
          ...new Set(
            log
              .ordered()
              .flatMap((m) =>
                m.body.kind === "morning" ? m.body.done.map((d) => d.rule) : [],
              ),
          ),
        ];
        content = [
          sectionTitle("Правила"),
          used.length
            ? h("div", [
                h("p.muted", "Правила, указанные у выполненных действий"),
                h(
                  "ul",
                  used.map((rule) => h("li", rule)),
                ),
              ])
            : h("p.muted", "Нет доступных сведений о правилах."),
        ];
        break;
      }
    }
    return h(
      "dialog.chat-sheet",
      {
        attrs: { "aria-labelledby": "chat-sheet-title" },
        on: {
          cancel: (e: Event) => {
            e.preventDefault();
            dismiss();
          },
          click: (e: MouseEvent) => {
            if (e.target === e.currentTarget) dismiss();
          },
        },
      },
      [
        h("div.chat-sheet-content", [
          h("div.chat-sheet-head", [
            h("h2#chat-sheet-title", title),
            button("Закрыть", dismiss),
          ]),
          ...content,
        ]),
      ],
    );
  }
  function quote(link: ChatLink) {
    const m = log.get(link.message);
    const page =
      link.page && m && pages(m.body).find((p) => p.id === link.page);
    if (page) return plain(page.card.question);
    if (link.page || !m) return "сообщение";
    const body = m.body as typeof m.body | Contact;
    if (body.kind === "user") return body.text;
    if (body.kind === "assistant" || body.kind === "service")
      return plain(body.text);
    if (body.kind === "contact") return body.name;
    return body.kind === "morning" ? "Утренняя сводка" : "Решения";
  }
  function messageView(message: ChatMessage) {
    const { id } = message;
    const body: typeof message.body | Contact = message.body as
      | typeof message.body
      | Contact;
    const isUser = body.kind === "user";
    const isService = body.kind === "service";
    const deck = () =>
      decisionDeck(pages(message.body), selected.get(id), {
        profile,
        select: (page) => {
          selected.set(id, page);
          render();
        },
        discuss: (page) => discuss({ message: id, page: page.id }),
        decide: (page, selection) => void answer(message, page, selection),
        blocked: (page) => deciding.has(page.id),
      });
    const decisionSection = () =>
      h("div.chat-section", [
        sectionTitle(
          "Решения",
          pages(message.body).some((p) => p.state === "pending")
            ? "pending"
            : undefined,
        ),
        deck(),
      ]);
    let content: VNode;
    switch (body.kind) {
      case "decisions":
        content = decisionSection();
        break;
      case "morning":
        content = h("div.chat-morning", [
          ...(body.pages.length ? [decisionSection()] : []),
          ...(body.done.length
            ? [
                h("div.chat-section", [
                  sectionTitle(
                    "Сделано без вас",
                    unread(message) ? "review" : undefined,
                  ),
                  ...body.done.map((item, i) =>
                    doneRow(
                      item,
                      i,
                      () => show({ kind: "action", item }),
                      profile,
                    ),
                  ),
                ]),
              ]
            : []),
          h("div.chat-section", [sectionTitle("День"), dayView(body)]),
        ]);
        break;
      case "assistant":
      case "service":
        content = h("div.chat-text", rich(body.text, profile));
        break;
      case "user":
        content = h("div.chat-text", [
          body.text,
          ...(body.reaction ? [h("span.chat-reaction", body.reaction)] : []),
        ]);
        break;
      case "contact":
        content = contactView(body);
        break;
    }
    const linked = message.reply_to;
    const widget = body.kind === "morning" || body.kind === "decisions";
    return h(
      "article.chat-message",
      {
        key: id,
        attrs: {
          id: `chat-${id}`,
          "data-message": id,
          "data-unread": unread(message),
        },
        class: { "chat-user": isUser, "chat-service": isService },
      },
      [
        h("div.chat-bubble", { class: { "chat-widget": widget } }, [
          ...(linked
            ? [
                h(
                  "a.chat-quote",
                  {
                    attrs: { href: href(linked) },
                    on: {
                      click: (e: MouseEvent) => {
                        if (
                          !e.ctrlKey &&
                          !e.metaKey &&
                          !e.shiftKey &&
                          !e.altKey &&
                          log.get(linked.message)
                        ) {
                          e.preventDefault();
                          jump(linked);
                        }
                      },
                    },
                  },
                  `↩ ${quote(linked)}`,
                ),
              ]
            : []),
          content,
        ]),
        h("div.chat-meta", [
          h(
            "time",
            { attrs: { datetime: instant(message).toISOString() } },
            localTime.format(instant(message)),
          ),
          ...(unread(message)
            ? [
                h("span.chat-unread", {
                  attrs: { "aria-label": "Непрочитано", role: "img" },
                }),
              ]
            : []),
          ...(isUser
            ? [h("span", body.read_by_assistant ? "прочитано" : "доставлено")]
            : []),
          ...(!isUser && !isService && !widget
            ? [button("Ответить", () => discuss({ message: id, page: null }))]
            : []),
        ]),
      ],
    );
  }
  function render() {
    if (!active) return;
    const rows: VNode[] = [];
    let lastDay = "";
    for (const m of ready ? log.ordered() : []) {
      const day = localDay.format(instant(m));
      if (day !== lastDay) {
        lastDay = day;
        rows.push(h("div.chat-date", { key: `date-${m.id}` }, day));
      }
      rows.push(messageView(m));
    }
    const count = log.pendingCount;
    paint(
      h("main.chat", [
        h("div.chat-bar", [
          button("Профиль ассистента", () => show({ kind: "assistant" })),
          ...(offline
            ? [
                h(
                  "span.muted",
                  { attrs: { role: "status" } },
                  "Переподключение…",
                ),
              ]
            : []),
        ]),
        h(
          "div.chat-thread",
          {
            attrs: { "aria-label": "Лента чата", tabindex: 0 },
            hook: {
              insert: ({ elm }) => {
                thread = elm as HTMLElement;
              },
            },
          },
          [
            ...(!ready
              ? [
                  backlogError
                    ? alert(backlogError)
                    : h("p.muted", { attrs: { role: "status" } }, "Загрузка…"),
                  ...(backlogError
                    ? [button("Повторить загрузку", () => void load())]
                    : []),
                ]
              : []),
            ...(ready && !rows.length
              ? [h("p.muted", "В чате пока нет сообщений.")]
              : []),
            ...rows,
          ],
        ),
        h(
          "form.chat-compose",
          {
            on: {
              submit: (e: SubmitEvent) => {
                e.preventDefault();
                void submit(input.trim());
              },
            },
          },
          [
            ...(error ? [alert(error)] : []),
            ...(ready && count
              ? [
                  h("div", [
                    button(pendingLabel(count), jumpPending, !firstPending()),
                  ]),
                ]
              : []),
            ...(reply
              ? [
                  h("div.chat-reply", [
                    h("span", `↩ ${quote(reply)}`),
                    button("Убрать ответ", () => {
                      reply = null;
                      render();
                    }),
                  ]),
                ]
              : []),
            ...(!reply && input.startsWith("/")
              ? [
                  h(
                    "div.chat-views",
                    views
                      .filter(([command]) => command.startsWith(input))
                      .map(([command, desc]) =>
                        button(
                          `${command} · ${desc}`,
                          () => void submit(command),
                          sending || !ready,
                        ),
                      ),
                  ),
                ]
              : []),
            h("div.chat-input", [
              h("input", {
                attrs: {
                  placeholder: "Сообщение",
                  "aria-label": "Сообщение",
                  readonly: sending,
                },
                on: {
                  input: (e: Event) => {
                    input = (e.target as HTMLInputElement).value;
                    render();
                  },
                },
              }),
              h(
                "button.primary",
                {
                  attrs: {
                    type: "submit",
                    disabled: sending || !ready || !input.trim(),
                  },
                },
                "Отправить",
              ),
            ]),
          ],
        ),
        ...(sheet ? [sheetView(sheet)] : []),
      ]),
    );
    watch();
  }
  document.addEventListener("visibilitychange", watch);
  void load();
  return () => {
    active = false;
    stream?.close();
    observer?.disconnect();
    document.removeEventListener("visibilitychange", watch);
  };
}
