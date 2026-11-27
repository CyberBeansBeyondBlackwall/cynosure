# Private workflow history

The host opens `UserStorage::open_workflow_repo(trusted_git)` after resolving
an authenticated user. It places the store alongside that user's database,
appending `.workflows` to the complete database filename. Provision distinct
local database paths under service-controlled directories; the database parent
must be a canonical absolute path without symlinks. Pass a trusted absolute
path to a maintained Git installation (Git 2.36+ on Unix). Do not point this API
at a user-provided checkout, allow direct filesystem access under the service
UID, or run Git maintenance against this store. The private `0700` root holds
atomic draft files and an application-managed loose-object bare repository.
There is no Git worktree or index: a commit replaces only the validated file
in the previous tree. Unrecognized repository layout fails closed.

`WriteRequest` replaces the whole draft or one nonempty literal fragment at
exactly one occurrence (including overlapping hits). Failed admission leaves
the draft editable and the history ref unchanged. The successful response
contains the checked graph, the commit and its path-scoped diff. When the
bytes already match history, it returns the existing last change instead of
creating a redundant commit. The host supplies `ChatChange` independently of
tool input. If the Git transaction fails after writing a draft, that draft is
not a committed version; read history to recover the published state. Draft
and history are separate files, not a cross-filesystem transaction.

`GitCommand` is a closed request enum: named `log`, `show`, `diff`, `revert`
and `restore_file` (equivalent to `checkout -- <name>.json`). Nothing accepts
shell text, raw arguments or revision expressions. `show` exposes the patch
for a change to that file; `diff` compares that file in two committed trees.
History output is capped at 32 KiB, and log returns at most 100 entries. Revert
adds a commit only if the named file still matches the selected change and
its draft is clean. It undoes an initial addition by deleting the file, or
rechecks restored bytes against the current registry before publishing.
Restore-file only resets one draft from current history. Neither operation
starts runs, updates a schedule or changes which revision is enabled.

For trial/proposal, call `WorkflowRepo::load_version(name, commit, registry)`
on the authenticated user's store. It resolves a full lowercase commit ID
reachable from that store's history, checks the selected blob's exact bytes,
and re-runs raw JSON admission against current trusted capabilities. Bind any
trial report and approval to this name, commit and document, never to a draft
or current HEAD. At a legitimate start, pass `WorkflowVersion::into_flow()`
to the executor. The durable checkpoint contains the exact `Flow`, not a Git
lookup; a resumed run does not need this store. If provenance must be queried
later, the proposal/start layer must durably bind the selected name and commit
to the run ID in its own metadata and coordinate retries with `Executor::start`.
That metadata and activation authority do not belong to the authoring store.

## Assistant profile

On Unix, `--profile-git /absolute/path/to/git` opts the loopback host into
assistant preferences. Hosts already provisioned with a private workflow repo
reuse that repo. `user-instructions.txt` and `learned-rules.txt` sit beside the
scenario JSON files, but cannot be named or executed as workflow documents.
The profile has separate revision checks and path-scoped history for both files;
restoring old content publishes a new commit. The limits are 1,500 and 1,000
Unicode scalar values respectively, including separators. Identical saves do
not create extra revisions. The Git commit is authoritative; the corresponding
chat notice is stored in the chat journal and keyed by commit, but the two stores
do not have a shared transaction.

Ordinary prose preferences are appended at the host's Think boundary, below
task and widget policy. The learning classifier is for unlinked, explicit,
standing chat-style feedback. Repeated rules are normalized for case,
punctuation and whitespace. At capacity it can fold textually covered clauses
but will not evict unrelated preferences. Linked corrections stay in the
existing checked scenario proposal and approval path where supported.
