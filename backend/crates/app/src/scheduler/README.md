# Opt-in scheduler

A trusted application composition can install the scheduler for a single
user by passing `scheduler::Config::new(iana_time_zone, events)?` to
`UserStorage::with_scheduler` before opening `UserHost`. The `events` map
associates each allowed event name with `None` (publish only) or `Some(flow)`.
A bound flow must declare `Trigger::PluginEvent` with plugin `scheduler` and
the matching event name. The existing host driver ticks the installed plugin
using the same injected clock as the user host. The ordinary CLI does not
install it. Installing the plugin does not create schedules.

Flow nodes under `scheduler`:

| Node | Inputs | Outputs |
| --- | --- | --- |
| `create` | `expression: Text`, `event: Text` | `schedule` |
| `change` | `schedule_id: Text`, `expression: Text`, `event: Text` | `schedule` |
| `delete` | `schedule_id: Text` | none |
| `list` | none | `schedules: List<Schedule>` |

A schedule record contains `schedule_id`, `expression`, `event`, `time_zone`
(all `Text`) and `next_at: Time`. For example, `30 8 * * 1-5` schedules
a named event for Monday through Friday at 08:30 in `Europe/Moscow`.
Only five-field cron is accepted. Croner's time zone rules apply: a fixed
wall-clock time in a DST gap fires at the first valid time after the gap,
and in a DST overlap it fires only on the first pass. Interval schedules
skip nonexistent times and fire in both passes through a repeated hour.
The configured zone is captured on create/change; use `change` to adopt a
new zone on an existing schedule. An event name cannot be removed while any
schedule refers to it.

Events supply `event: Record { schedule_id: Text, scheduled_at: Time }` to
the bound flow's entry, with `scheduled_at` in UTC. The scheduler commits
publication and advancement of the schedule together in the user database.
It drains overdue occurrences in scheduled-time order, breaking ties by
schedule ID. An edit applies after already-due occurrences are published;
new occurrences start strictly after the edit. The host commits its trigger
cursor with run creation, so restarting cannot launch a second run for the
same journal event. An unbound event stays in the journal; binding it later
does not replay events already passed by the host trigger cursor.

Schedules do not encode urgency, deduplicate a flow's own side effects, or
choose what the user sees. Those decisions are the flow's responsibility.

Authored scenarios can also declare `Trigger::Once` with an RFC 3339
timestamp and typed entry bindings. The host checks the timestamp using the
injected clock and requires approval of the exact scenario version before
the scheduled time. Creation of the due run and disabling the scenario commit
in the same database transaction. The run keeps its approved version after
the scenario is disabled, so it can finish after a restart.

The chat-authored meeting graph also supports `on_approval`. The request
timestamp is kept in the checked graph, and the approval timestamp is the
due time for the run and the start time sent to the worker.
