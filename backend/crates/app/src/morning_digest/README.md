# Morning digest

Bind `morning_digest::flow()` to `morning_digest::EVENT` in a user scheduler
configuration. Binding only installs the flow; schedules are created or edited
through the scheduler. The normal CLI does not opt in. The offline example
uses the cadence and zone passed by the operator, creates a schedule only if
none exists for this event, and never changes an existing schedule. Use a
private scratch database for replay.

The scheduled instant (not process wake-up time) chooses the local date and
ends the since-yesterday interval. Meeting rows overlap the half-open local
day. The activity counts are distinct inbound messages by receive time and
calendar meetings whose end falls in that interval; they do not imply triage
or transcription completed. The task import represents date-only deadlines;
tasks due today are not overdue. On a catch-up run, rows use current memory,
not a reconstructed historical snapshot.

The inbox displays the newest scheduled digest and uses the live inbox for
pending decisions and the first three open curation questions. It reuses the
existing decision endpoint and shows no synthetic question for an empty queue.
The optional private draft in the example exercises that same inbox without
installing a sending adapter or a model.
