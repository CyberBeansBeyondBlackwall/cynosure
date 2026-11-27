# Assistant work

The web work widget reads an app-scoped report independently of the shared
chat payload. `GET /api/assistant-work?morning=<message>` uses the morning's
local date and publication cutoff; without `morning` it uses the provisioned
clock and zone. Both include receipts from the previous local day onward.
The `/работа` command inserts a fresh view in the current browser session.

Only a verified automation receipt enters completed work. The assignment
outbox pins its evidence before the local write, and the report uses the
imported mail source for the subject and conversation. Older receipts work
without evidence. Status and archive buckets require explicitly classified
receipts; the offline local-reminder flow does not produce these.

The plan reads next times and cron from the scheduler and uses the inbound
scheduler journal for dispatched occurrences. Dispatch does not confirm an
effect. No work endpoint can reverse an effect; decision actions and rule
configuration remain in their existing routes.

The offline archive preview also accepts optional `plan_local_check`, a local
ISO datetime after the morning on the same date. It creates a real scheduler
entry without waiting for it to fire. Do not commit archive inputs or captures.
