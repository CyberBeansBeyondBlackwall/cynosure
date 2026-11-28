# Authored workflow host adapters

These Rust interfaces are for trusted app composition, not chat or model tools.
On Unix, opt in on the resolved user's storage before opening `UserHost`:

- `UserStorage::with_workflow_repo(self, actor: String, trusted_git: &Path,
  capabilities: HashMap<NodeKey, Capability>) -> Result<Self>` opens the private
  repo beside that user's database. Use an absolute, host-provisioned Git path.
  The installed plugins and component catalog supply descriptors; policy comes
  from the host allowlist. The repo-backed setup doesn't supply slot facts.
- `UserHost::write_workflow(&self, request: WriteRequest, change: &ChatChange)
  -> Result<WriteOutcome>` checks a draft and returns the commit when checked.
  Use host-verified provenance for `ChatChange`. The commit has no runtime effect.
- `UserHost::workflow_history(&self, command: GitCommand, change: Option<&ChatChange>)
  -> Result<GitOutcome>` exposes only the typed [history operations](../backend/crates/app/src/workflow_repo/README.md).
  Revert needs provenance. Do not pass through CLI arguments or Git paths.
- `UserHost::try_workflow(&self, version: &WorkflowVersion, cases: Vec<Case>,
  sandbox: Sandbox<'_>) -> Result<WorkflowTrial>` is async. Use a trusted scratch
  directory and audited simulation adapters only. No live command dispatch,
  journal, transport, or approval handle goes into the trial. This is not an
  OS sandbox for arbitrary Rust code. Keep the full report private.
- `UserHost::propose_workflow_with_trial(&self, version: WorkflowVersion,
  reply_to: Option<ChatLink>, trial: Option<&WorkflowTrial>) -> Result<ChatLink>`
  is async. Without a trial, `propose_workflow(version, reply_to)` is equivalent.
  With a trial, the name, full commit and SHA-256 of the original document bytes
  must all agree or no proposal is published. Only aggregate counts appear on
  the card; trial evidence isn't an approval.

For trial, proposal, approval, and manual start, the full commit selects the
blob. The publication ref only verifies repository membership; neither it
nor any draft selects the bytes. The approval path rechecks the exact document
shown on the card and is the only way to first enable a version. Profile restore
can only select a previously approved version. The trusted manual start uses
that approved pin. The event dispatcher only accepts installed event routes.

Chat authoring can also compose a daily mail statistics scenario when the host
has provisioned a scheduler time zone. The checked graph records that zone and
the local time. Approval enables the shown commit. Scheduled occurrences and
explicit chat requests both start that commit through the executor. The run
records the end of the 24-hour reporting window, so a delayed executor poll
does not shift the window. The counting step reads completed mail receipts,
letters still awaiting a decision (including attached repeats), and open mail
reply tasks. The trial uses a synthetic message to check the delivery path.

With a provisioned meeting worker and scheduler, chat authoring also supports
one capture at an absolute time in the account's time zone. The host checks the
fixed graph and the literal join inputs. The trial checks that the scheduled
run reaches the join approval gate. The proposal's approval authorizes that
exact invocation when the schedule fires. The scheduler disables the scenario
in the same transaction that starts the run. The worker publishes the completed
package to that run, and the gist links to a meeting sheet with source-backed
transcript segments.
