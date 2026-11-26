# Meeting protocol flow

The `meeting_protocol` composition is opt-in and does not change the ordinary
server. Its mock meeting plugin publishes `meeting.ended` from an already
finished transcript. Each segment is stored independently and cited by archive
member and one-based segment number, with the timecode shown for navigation.
The model receives only numbered transcript text; revision also receives the
previous protocol and the current review comment. The archive reader does not
read the accompanying summaries.

A comment returns a new `web.ask` card. Accepting a card does not authorize
mail: the separately registered simulation capability requires an independent
trusted approval of the exact rendered protocol. It uses a fixed `.invalid`
recipient and records a journal result only; it has no mail transport. After
both approvals the flow records tasks with their transcript evidence and keeps
unknown owners and conditional deadlines explicit. The review and approval
checks are local demo policy, not production authentication.

## Offline acceptance

From the repository root:

```sh
cargo test --manifest-path backend/Cargo.toml --locked -p cynosure-app --lib meeting_protocol
```

Synthetic cases cover archive filtering, source resolution, a relative
working-day range with a triggering condition but no calendar date,
comment/revision, stale card rejection, explicit approval, independent denial,
and evidence-backed task creation. No provider or credentials are needed.

## Opt-in ChatGPT evaluation and local comparison

Only run this on an authorized machine with an existing Cynosure ChatGPT
subscription login. Replace `ARCHIVE` with the local ZIP path. Do not copy
private transcripts or artifacts into a tracked directory.

```sh
umask 077
mkdir -p tmp
CYNOSURE_LLM_MODEL=gpt-6.2-sol CYNOSURE_LLM_REASONING_EFFORT=medium \
  cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app \
  --example meeting_protocol_eval -- --allow-private-transcripts-to-chatgpt ARCHIVE
```

The evaluator uses only the subscription adapter, with no model fallback or
memory tools. It creates one private local database per meeting and reports
monotonic trigger-publication-to-visible-draft latency, excluding archive
import. It uses the loopback inbox endpoints for one reproducible comment and
never accepts a private draft or authorizes simulated mail. It exits nonzero
if a draft or the comment cycle fails, while continuing the other meetings.

Compare the initial drafts against the paired summaries on the same machine,
using the private artifact directory printed by the evaluator:

```sh
uv run --no-project recipes/meeting_protocol_compare.py ARCHIVE ARTIFACT_DIR
```

The comparison emits only counts. It matches list items against draft
statements using shared word prefixes; headings, prose, ownership and timing
are not scored. This is a lexical audit aid, not a semantic accuracy or recall
score: assess paraphrases, unmatched items and source support locally before
making factual coverage claims. Keep the summaries out of all model requests,
logs and screenshots.
