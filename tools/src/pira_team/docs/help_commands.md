# run
pira_team run — start a retained assignment

USAGE
  pira_team run --task TASK --completion-gate TEXT [OPTIONS]
  pira_team run --task-file FILE --completion-gate TEXT [OPTIONS]
  pira_team run [OPTIONS] -- TASK

OPTIONS
  --task TEXT             One quoted task; also --task=TEXT or one positional task.
  --task-file FILE        Input file, mutually exclusive with a task argument.
  --completion-gate TEXT  Required nonempty gate; also --completion-gate=TEXT.
  --cwd DIR              Worker directory (default: invoking directory).
  --store DIR            Team store; see help sessions for defaults and ownership.
  --model MODEL          Override the worker model independently of effort.
  --effort EFFORT        none|minimal|low|medium|high|xhigh|max|ultra.
  --service-tier standard|fast
                         Override the caller's Fast setting. Without a verified
                         preference, new workers default to standard.
  --label LABEL          Attach a session-scoped bookmark; also --label=LABEL.
  --output artifact|answer
                         Default artifact: JSON receipt. answer: exact handoff bytes.
  --format auto|markdown|text|json|csv
                         Default auto: worker declares the handoff format.
  --schema FILE          Local JSON schema, requires --format json. External references are disabled.
  --columns JSON_ARRAY   Ordered CSV headers, requires --format csv.
  --inject-review        Add review guidance.
  --inject-implement     Add implementation guidance.
  --inject-design        Add visual and audiovisual design guidance.
  --inject-write         Add scientific-writing guidance.
  --allow-subteam        Root-only grant for one coordinator level.
  --navigation nav|shell Default nav; shell is deprecated. Ctx/Nav/Dec stay injected.
  --code-review, --allow-fix
                         Deprecated compatibility flags; task instructions prevail.
  --host HOST            Automatic SSH setup and remote launch; see help remote.

Task and gate must be nonempty. -- ends option parsing and requires exactly one
following task. Only the task, gate, and label support local --name=VALUE forms.
Model/effort defaults use exact caller-model mappings and store overrides; see
help config. Canonical claude-* models launch Claude Code; other model identifiers
retain the Codex route. The selected CLI must already work on the execution host. Native
CLI errors are retained and returned; Team does not install or authenticate them.
Codex inherits only an allowlisted selected provider/file-or-environment auth projection
from persistent pira-team-worker.toml (or config.toml), not parent CLI/runtime overrides,
hooks, tools, prompts or permissions. Native file-login repair runs only during PIRA
setup/install; launch never logs in. Unsupported helpers/catalogs fail explicitly.
See help manual for setup selection, resume-route validation and private state.
Claude accepts low|medium|high|xhigh|max and standard service tier only. Native
sessions cannot switch backend family on resume. Execution permissions always
require verified caller context; Claude requires a current bypassPermissions turn
and a verified unsandboxed shell, including on the first command.
Guidance flags grant no edit authority. Select only required guidance. Combining
review and implementation on a fresh run creates a staged review/implementation
assignment. See help safety and help manual for retained guidance and constraints.

Run blocks without an execution deadline. --timeout is rejected. Await the original
invocation; use interrupt for a hung worker. Failure can leave partial edits.
Team follows an active Codex goal across turns. If no continuation starts within
five seconds and Codex is still idle, Team reports incomplete and retains the
goal for resume. This check does not limit a running turn.
The worker's handoff_path is a draft. Only the settling turn can submit its exact
bytes, including for a review checkpoint. An unsubmitted draft cannot publish or
start implementation. The JSON receipt contains run_id, status, run_root, and the
published handoff_path. At most one repair fixes a submitted draft's format, not
its substance. Checks do not verify findings or completion. needs_decision and
incomplete bypass schema/columns.
Final stdout delivery failure exits 1 after cleanup; the retained outcome and
handoff remain available through read. Warnings are best-effort on stderr.

EXAMPLES
  pira_team run --task 'Review src/parser.rs' --completion-gate 'Report actionable findings' --inject-review
  pira_team run --task-file assignment.txt --completion-gate 'Focused tests pass' --inject-implement --format markdown
  pira_team run --completion-gate 'Answer delivered' -- '-task starting with a dash'

EXIT STATUS
  0  Report delivered, including needs_decision/incomplete. Inspect status/handoff.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# goal
pira_team goal — explicitly control a retained native Codex goal

USAGE
  pira_team goal RUN set OBJECTIVE [--store DIR]
  pira_team goal RUN edit OBJECTIVE [--store DIR]
  pira_team goal RUN pause [--store DIR]
  pira_team goal RUN resume [--store DIR]
  pira_team goal RUN clear [--store DIR]

RUN is a retained handle or @bookmark, including an authenticated remote route.
Quote OBJECTIVE as one argument. Use -- before a dash-prefixed objective and
place --store DIR before --, for example: goal RUN set --store DIR -- '--help'.
Use the original store and current matching caller permissions. These actions
change only the native goal, not the assignment, gate, profile, or conversation.
On a settled run, set requires no goal and edit requires an existing goal. On a
live run, both submit the objective through the native operation, which can create
or update a goal. Report Codex’s resulting status and accounting; no atomic
existence check is available live. Pause/resume leave the objective and budget
unchanged. Clear removes only the goal; it does not delete or interrupt the run.
Pause and clear stop future automatic goal turns; an admitted turn may finish.

Live controls go through the existing owner. Settled set/resume that start work
retain exclusive supervised ownership and native continuation, with no extra
turn/start. Non-starting actions, including supported stopped-child changes, use
no model turn and do not replace a settled handoff.
Ordinary Team resume is unchanged and does not implicitly reactivate a goal.
Unsupported native APIs/backends fail explicitly before mutation. Remote goal
submission requires capability negotiation and signed owner/attempt binding.
If a prior remote goal is unresolved, Team checks its receipt first and reports
it as a prior request. It does not submit a different goal in that call. Inspect
the receipt before issuing a new goal. If the remote endpoint confirms the prior
request was never accepted, only its exact command and signed execution context
can retry the retained request.

EXAMPLES
  pira_team goal RUN_ID set 'Finish the assigned validation'
  pira_team goal @review pause
  pira_team goal RUN_ID resume --store /path/to/original/store

EXIT STATUS
  0  Requested native goal acknowledged, including an accepted matching prior goal.
  1  Invalid arguments, unsupported capability/backend, failed/unknown operation,
     or a different prior goal was reconciled without submitting the requested goal.

# resume
pira_team resume — continue a retained conversation

USAGE
  pira_team resume RUN_ID [OPTIONS]
  pira_team resume RUN_ID --task TASK --completion-gate TEXT [OPTIONS]

OPTIONS
  --store DIR            Use the original Team store. RUN_ID may be @LABEL.
  --task TEXT            Replacement task; also --task=TEXT or second positional.
  --task-file FILE       Replacement input, mutually exclusive with task text.
  --completion-gate TEXT Replacement gate; also --completion-gate=TEXT.
  --model MODEL          Override retained model.
  --effort EFFORT        Override retained effort.
  --service-tier standard|fast
                        Override retained tier.
  --output artifact|answer
                        Override retained output mode.
  --inject-review, --inject-implement, --inject-design, --inject-write
                        Add missing guidance, preserving retained selections.
  --allow-subteam       Explicit root grant for one coordinator level.
  --allow-fix           Deprecated compatibility continuation task; requires a gate.
  --                   End options; remaining arguments are positional.

A taskless resume continues the assignment and retains its gate. A replacement
task requires its own gate. Model/effort/output/tier retain stored values unless
overridden; caller defaults are not reapplied. Current verified caller permissions
still apply. Resume retains guidance and stage; standalone runs do not become
staged retroactively. Format, cwd, and label are not resume options.
Resume an active Codex goal without a replacement task or execution changes.
Resume uses a new draft and publishes to a new revision path; earlier handoffs
remain unchanged.
Concurrent resumes or unsettled running state fail closed. --timeout is rejected.
If Codex may have received a resume without confirming its thread and permissions,
inspect the attempt and external effects. Use --task and --completion-gate to
start replacement work, specifying any settings without confirmed defaults.
Pause or clear an active goal before replacing its task.
Inspect partial work and external effects before explicit resume. See help recovery
for guarded settlement and legacy migration, and help remote for retained routes.

EXAMPLES
  pira_team resume RUN_ID
  pira_team resume @parser --task 'Fix the reported defect' --completion-gate 'Regression passes' --inject-implement

EXIT STATUS
  0  Report delivered, including needs_decision/incomplete. Inspect status/handoff.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# steer
pira_team steer — send a live message or replace task and completion gate

USAGE
  pira_team steer RUN_ID TEXT [--store DIR]
  pira_team steer RUN_ID --task TASK --completion-gate TEXT [--store DIR]
  pira_team steer RUN_ID --task-file FILE --completion-gate TEXT [--store DIR]

OPTIONS
  --task TEXT            Also --task=TEXT or second positional task.
  --task-file FILE       Mutually exclusive with task text.
  --completion-gate TEXT Explicit assignment replacement; nonempty, also =TEXT.
  --store DIR            Original Team store. RUN_ID may be @LABEL.
  --                    End options; remaining arguments are positional.

Without --completion-gate, sends a message/question in the active Codex turn;
task, gate, goal and revision stay unchanged. Text must be nonblank, NUL-free,
and at most 8192 UTF-8 bytes. No interruption, restart or next-turn fallback.
Claude stream-json lacks a turn-fenced live message API: message-only steering
fails explicitly without sending input. Explicit task-and-gate steering retains
its existing backend behavior. An explicitly empty gate is always an error.

Steer accepts no injection flags and is unavailable during startup/format repair.
It requires the same represented execution policy as the active endpoint. To
change guidance or policy, interrupt, await settlement, inspect, then resume.
Control acceptance is not completion. Inspect receipts before any retry.
For remote request-ID controls, see help remote and help manual.

EXAMPLES
  pira_team steer @parser --task 'Focus on malformed input' --completion-gate 'Report verified parsing failures'

EXIT STATUS
  0  Control receipt delivered. Inspect acceptance and settlement separately.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# notify
pira_team notify — worker notification to its direct manager

USAGE
  pira_team notify TEXT
  pira_team notify -- TEXT

Only a live verified Team worker may send. Sender, revision and direct manager
come from the launch context, including ordinary children and remote workers.
No sender, recipient or store options. Text is worker-supplied data, not launcher
instructions: use a meaningful result, blocker, question or answer. Text must be
nonblank, NUL-free and at most 8192 UTF-8 bytes. Acceptance durably retains the
message, exits zero with empty stdout, and does not await a reply or start a turn.
A run retains up to 1 MiB encoded notification history; further sends fail clearly.

Managers receive pending records automatically before live updates/final receipts
through normal streaming run/resume and ordinary wait, including SSH routes.
Updates use stderr, never final stdout, and do not settle a worker. They go only
to the direct manager, never recursively to its ancestors. No subscription or
agent-managed cursor is needed. Retained records survive disconnection/settlement.
Delivery is at least once: output and acknowledgement cannot be atomic; a crash
after output but before durable acknowledgement may replay a sequence. A broken
output leaves records pending. An uncertain send must not be blindly retried.
After disconnect, use ordinary wait RUN_ID in the original store/session to
reattach without a model turn, including if the worker has already settled.
Restricted/read-only SSH observers display pending updates without cursor or lock
writes; they remember delivery only within that invocation and may replay on a
later reattach. Full-access observers retain durable acknowledgement.
Older active owners/SSH peers require an update; there is no migration/fallback.
Streaming display depends on the host forwarding stderr while the command runs.

EXAMPLES
  pira_team notify 'Parser rejects the boundary case; details in artifacts/repro.txt'
  pira_team notify 'Question: should the compatibility mode remain supported?'

EXIT STATUS
  0  Notification durably accepted; stdout empty.
  1  Invalid context/text, unsupported owner, full history or delivery failure.

# interrupt
pira_team interrupt — stop a target or settle its subtree

USAGE
  pira_team interrupt [-r|--recursive] RUN_ID [--store DIR]

OPTIONS
  -r, --recursive  Close subtree admission and request guarded settlement.
  --store DIR      Original Team store. RUN_ID may be @LABEL.
  --               End options; exactly one run reference follows.

Default interrupt is target-only and reports active_children_left_running.
Recursive interrupt confirms owner exit or reports explicit failures. Root
recursive control grants no descendant content access. Current verified identity
is required even after execution policy changes. A missing PID alone never
proves exit. No persisted PID/group is signalled for termination.
Await the original run/resume invocation, then inspect partial work and external
side effects before explicit resume. See help recovery for abandoned attempts.
Control success can deliver a receipt with unresolved settlement: inspect it.
For remote uncertain delivery, see help remote and help manual.

EXAMPLES
  pira_team interrupt -r RUN_ID

EXIT STATUS
  0  Control receipt delivered. Inspect settlement and any reported failures.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# tier
pira_team tier — publish a live local service tier

USAGE
  pira_team tier RUN_ID standard|fast [--store DIR]

OPTIONS
  --store DIR  Original Team store. RUN_ID may be @LABEL.

Requires a new-feature active local owner, including repair. It publishes settings
for subsequent captures in the current turn. Captured steps and frozen consumers
stay unchanged. It never interrupts, replays, restarts, injects input, or creates a
turn. Receipts distinguish desired publication from actual tier (unknown).
Only an applied acknowledgement updates retained intent. Rejected/unconfirmed
publication leaves future intent unchanged. Failed persistence reports unknown
durability. Inspect receipts and never blindly retry unknown delivery.
An inactive run or unsupported owner is an error. Remote live tier is unsupported;
remote run/resume --service-tier remains supported.

EXAMPLES
  pira_team tier @parser fast

EXIT STATUS
  0  Tier acknowledged as applied. Actual tier/billed speed remains unknown.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# read
pira_team read — retrieve managed handoff or diagnostic content

USAGE
  pira_team read RUN_ID [RELATIVE_FILE] [--store DIR]

OPTIONS
  --store DIR  Original Team store. RUN_ID may be @LABEL.

Without a filename, requires completed, needs_decision, or incomplete and reads
the handoff. manifest.json exposes usage, revisions, repairs, gate, and artifact/
log references. A coordinator manifest includes descendant summaries, not content.
Safe relative managed files are allowed; backend credentials/state are excluded.
Verified session ownership is required. Local reads launch no worker and require
no backend authentication. Normal remote reads use the retained route and return
raw UTF-8 handoffs up to 8 MiB, including retained historical revision handoffs;
other managed files remain limited to 2 MiB. See help remote for compatibility views.

EXAMPLES
  pira_team read @parser
  pira_team read RUN_ID manifest.json
  pira_team read RUN_ID revisions/000001/manifest.json

EXIT STATUS
  0  Managed content retrieved.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# path
pira_team path — locate a local managed artifact

USAGE
  pira_team path RUN_ID [RELATIVE_FILE] [--store DIR]

OPTIONS
  --store DIR  Original Team store. RUN_ID may be @LABEL.

Default is the handoff path, requiring completed, needs_decision, or incomplete.
Use . for the run root. Safe relative diagnostic/artifact files are allowed;
backend credentials/state are excluded. Verified session ownership is required.
This command launches no worker and requires no backend authentication.
Remote paths fail explicitly: retrieve remote content with read instead.

EXAMPLES
  pira_team path RUN_ID
  pira_team path @parser .

EXIT STATUS
  0  Local managed path returned.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# wait
pira_team wait — await retained settlement without a model turn

USAGE
  pira_team wait RUN_ID [--store DIR]

OPTIONS
  --store DIR  Original Team store. RUN_ID may be @LABEL.

Waits while retained status is running, then prints a JSON receipt. Inspect its
status for the outcome. Stopping the waiting client does not interrupt the worker.
Local wait requires verified session ownership; remote wait uses the retained
route. After a recognized transient SSH failure during an active wait, Team may
make one read-only reconnect attempt. Notifications arrive automatically on stderr
before the final receipt. After disconnect, wait RUN_ID reattaches with no model
turn; it also recovers pending updates if the worker settled while disconnected.
Restricted/read-only SSH observers create no cursor or lock state and may replay
unacknowledged updates on later reattach. For uncertain delivery, see help recovery.

EXAMPLES
  pira_team wait @parser

EXIT STATUS
  0  Retained status settled. Inspect the receipt for the worker outcome.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# bookmark
pira_team bookmark — assign or move a session-scoped label

USAGE
  pira_team bookmark RUN_REF --label LABEL [--store DIR]

OPTIONS
  --label LABEL Required exact, case-sensitive label, 1..128 UTF-8 bytes.
  --store DIR   Team store.
  --            End options; exactly one run reference follows.

RUN_REF is a literal run ID or @LABEL. A label has no edge whitespace, controls,
/ or backslash, leading @, or . / .. names. Assignment atomically adds/moves it;
the JSON receipt reports previous/current references and changed. Same-target
assignment is a no-write no-op. Metadata never enters worker input. See help
sessions for ownership, visibility, failure, and retention rules.

EXAMPLES
  pira_team bookmark RUN_ID --label parser

EXIT STATUS
  0  Mapping assigned, or already points to the target.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# unbookmark
pira_team unbookmark — remove only a label mapping

USAGE
  pira_team unbookmark LABEL [--store DIR]

OPTIONS
  --store DIR  Team store.
  --           End options; exactly one label follows.

Use the exact label without @. Absence is a no-op. Runs and artifacts remain.
Labels are main-session-scoped. See help bookmark for label syntax and help
sessions for ownership and visibility rules.

EXAMPLES
  pira_team unbookmark parser

EXIT STATUS
  0  Mapping removed, or already absent.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# bookmarks
pira_team bookmarks — list this main session's labels

USAGE
  pira_team bookmarks [--limit N] [--after LABEL] [--store DIR]

OPTIONS
  --limit N    Integer 1..1000 (default 20).
  --after LABEL  Continue strictly after this exact label (use next_after).
  --store DIR  Team store.

Returns JSON matches (label, run_id, run_root) and has_more, sorted by exact label
ascending. When has_more is true, pass next_after as --after to continue.
Each page uses current metadata, not a pinned snapshot. Inaccessible pointers are
hidden. Malformed/unreadable metadata fails visibly. Runs/logs are not searched. See help sessions for ownership and stores.

EXAMPLES
  pira_team bookmarks --limit 10

EXIT STATUS
  0  Visible labels listed.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# search
pira_team search — find visible retained runs by assignment, gate, handoff or label

USAGE
  pira_team search [input|gate|final|label] PATTERN [--limit N] [--fields FIELD,...] [--store DIR]

OPTIONS
  --limit N    Integer 1..1000 (default 10 distinct runs).
  --fields FIELDS  Comma-separated selection from run_id,label,revision,revision_at,status,excerpt.
                  All six fields are returned by default.
  --store DIR  Team store (otherwise the automatically selected store).
  --           End options; the remaining one or two arguments are positional.

One argument searches current labels. Two arguments select a field and a pattern.
PATTERN is nonblank case-insensitive literal text, at most 128 UTF-8 bytes, without
control characters. Quote patterns containing spaces. Search is observational:
no model launch, log search, credential reads, or remote content-download fan-out.

input searches the latest effective assignment, including accepted steering/resume;
gate searches its completion gate. Neither searches injected policy or diagnostics.
final searches the latest readable delivered handoff (completed, needs_decision or
incomplete), in any UTF-8 text format, not historical matches or review checkpoints.
A newer pending revision can return an older handoff; revision, revision_at and status
always describe the matching revision, not the pending one. Unbookmarked runs are
searchable by content. label returns the first matching label in exact lexical order;
other selectors return the first current label, or null.

JSON contains matches and has_more. Hits are ordered by recorded revision start time
(UTC) descending, then run_id ascending; older records without reliable timing have
revision_at:null and sort last. Unknown legacy revision numbers are null. Excerpts
include the first match with nearby text, capped at 240 characters. --fields changes
only the returned keys, not matching or order. No --after cursor: label-ordered paging
remains available through bookmarks, whose interface is unchanged.

Only caller-readable records in the selected store are searched. Retained remote
routes are batched by endpoint/authority; matching stays on the owning server, with
bounded returned hits. The limit applies after local/remote merging. Unavailable
routes (including older endpoints without retained-search support) return incomplete:true
and generic errors alongside any successful matches; this differs from zero hits.
Older endpoints can omit remote label matches as well as content matches from search.
Use bookmarks to list retained labels during mixed-version rollout; it remains available.
Search does not install or upgrade endpoints. See help sessions for authorization.

Use read RUN_ID manifest.json for full input/gate. For an earlier matching handoff,
read its retained revision manifest, then the artifact path named there.

EXAMPLES
  pira_team search parser
  pira_team search final "proof gap" --fields run_id,label,revision,excerpt
  pira_team search input "parser cleanup" --limit 20

EXIT STATUS
  0  Search returned JSON, possibly with incomplete:true; inspect errors in that case.
  1  Invalid arguments or store/identity failure.

# config
pira_team config — manage store-wide worker defaults and retention

USAGE
  pira_team config show [--store DIR]
  pira_team config set --main MODEL --model WORKER --effort EFFORT [--store DIR]
  pira_team config reset (--main MODEL | --all) [--store DIR]
  pira_team config retention show|set|reset [OPTIONS]  (see help config retention)

OPTIONS
  --main MODEL    Exact caller model to override/reset; required unless reset --all.
  --all           Reset every override; mutually exclusive with --main. Saves a backup.
  --model WORKER  Worker model; required for set.
  --effort EFFORT Worker effort; required for set.
  --store DIR     Team store (see help sessions).

Show prints JSON with bundled policy, overrides, and path. Set requires both model
and effort. Reset --main removes only that caller override. Reset --all recovers
malformed contents of a safe regular managed file, preserving the old file at the
backup path reported in JSON, then atomically restoring empty overrides. Effort accepts
none|minimal|low|medium|high|xhigh|max|ultra. Options take separate values and each
may appear once. Uses worker_defaults.json, needs no agent session or backend
authentication, and launches no worker. Backend-specific effort restrictions are
validated on set. Invalid config fails visibly without overwriting it; use explicit
reset --all recovery or restore the file. Fully explicit run profiles do not read defaults.

For new runs, gpt-6-astra and gpt-6.2-astra map to gpt-6.2-sol/high. Recognized gpt-6.1-sol,
gpt-6-sol, gpt-6-luna, gpt-5.6-sol, and all claude-* callers inherit model/effort. Unknown or missing
caller model identity falls back to gpt-6.1-sol/high. Exact config overrides take
precedence over bundled defaults. Explicit run --model and --effort independently
win over their fields. Missing inherited effort requires --effort. Caller execution
verification remains required. Resume retains stored fields unless overridden.

EXAMPLES
  pira_team config show
  pira_team config set --main gpt-6-astra --model gpt-6.1-sol --effort high
  pira_team config reset --main gpt-6-astra

EXIT STATUS
  0  Config shown, set, or reset.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# config-retention
pira_team config retention — manage store-wide cleanup thresholds

USAGE
  pira_team config retention show [--store DIR]
  pira_team config retention set [--max-age-days DAYS] [--target-gb GB] [--store DIR]
  pira_team config retention reset [--store DIR]

DAYS is an integer in 1..36500, each day exactly 24 hours. GB is an integer in
1..1000000, each GB exactly 1,000,000,000 bytes (not GiB). Bundled defaults are
30 days and a 50 GB soft target. Set requires at least one threshold and saves
both, preserving the other effective threshold. Reset clears the store override,
including recovery from malformed contents of a safe regular config file.
Options take separate values, once each. No hand-editing is required.

When remote setup chooses its own runs store, that store inherits the server's
default Team store policy unless it has a saved override. Changes to that default
apply to subsequent cleanups; reset returns the runs store to inheritance.
Explicit custom stores remain independent. Older automatic stores start inheriting
the next time they are bootstrapped without a custom store, unless overridden.

All actions print JSON with path, bundled policy, and effective policy, including
millisecond/byte conversions. Show is read-only and does not create a store.
Changes are locked and atomic, require no backend/session, and NEVER trigger cleanup.
Automatic cleanup and explicit cleanup (including --dry-run) snapshot the same saved
policy at startup; changes apply to subsequent cleanups, not an in-progress plan.
Cleanup text/JSON and automatic reports expose effective thresholds. Invalid config
blocks all cleanup before mutation; reset malformed settings at their source.
Pending retirement journals retain their existing recovery semantics. See help
cleanup for safety rules.

# resolve
pira_team resolve — recover an ordinary handle from a remote request ID

USAGE
  pira_team resolve REQUEST_ID [--store DIR]

OPTIONS
  --store DIR  Local Team store where the compatibility launch registered its route.

Requires the original verified root main session. Returns the retained ordinary
run handle without contacting the server or starting work. Its status is unknown
until read/wait observes the server. Use this if a compatibility launch lost its
stdout/run_id. See help remote and help manual for explicit request-ID transport.

EXAMPLES
  pira_team resolve REQUEST_ID
  pira_team read RUN_ID manifest.json

EXIT STATUS
  0  Retained handle returned. Server status remains unknown until observation.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# safety
pira_team — execution, guidance, and subteam safety

Execution inherits the matching caller session's latest verified context, including
on resume. Local Codex supports verified full access or representable legacy
workspace-write policies, both with approval-never. Required Team writes must fit
the caller's writable scope. Claude requires verified full access; see help remote
for remote requirements. Missing, malformed, ambiguous, read-only, or fine-grained
unrepresentable permissions fail closed. Team does not broaden caller permissions.
Full access does not expand task ownership. No rollback/merge is automatic.

Workers always receive main Ctx/Nav/Dec guidance. Optional review, implementation,
design, and writing guidance are independent; inject only what the task requires.
Flags grant no edit authority. Review protects source, tests, configuration, docs,
lockfiles, and expected outputs. Build outputs, authorized caches, scratch, and
managed handoffs remain permitted. Implementation authorizes only owned files.
No cache deletion is authorized. See help manual for build-root/environment rules.

Root-only --allow-subteam permits main -> coordinator -> ordinary children.
Children cannot delegate or select remote hosts. Native subagents are disabled.
Coordinator completion is rejected while children remain active. Recursive control
grants no descendant content access. These are Team-interface/instructional
boundaries, not OS isolation. See help sessions for
ownership, help recovery for settlement, and help manual for full safety details.

# recovery
pira_team — interruption and deliberate recovery

Run/resume block without an execution deadline. Await the original invocation,
rather than polling logs. To stop a live worker, use interrupt. To settle a subtree
or abandoned attempt, use interrupt -r RUN_ID. Controls acknowledge acceptance;
inspect receipts and await settlement before resume. Never blindly retry unknown
delivery. Interruption can leave partial edits and external effects.

Concurrent resumes and unsettled running state fail closed. Recovery requires an
exclusive owner lock, current-attempt identity evidence, verified launcher/backend
exit, and an empty owned process group or Windows job. Missing/stale evidence or
a missing PID alone is insufficient. No persisted PID/group is signalled for
termination. Recovered abandoned attempts are interrupted with incomplete usage,
never completed. Inspect diagnostics, accounting, and external effects before
explicit resume. Legacy ephemeral runs cannot resume. Retained legacy runs need
an explicit completion gate on first migration; their history is preserved.

Steer is unavailable during startup/repair and requires the active endpoint's
represented execution policy. For new guidance or changed policy, interrupt,
await the original invocation, inspect, then resume explicitly.

After remote network loss, use ordinary read RUN_ID manifest.json or wait RUN_ID
in the original local store/session. The server continues independently. Accepted
work is observed without replay. An absent pending resume is submitted only by
an explicit matching resume, never by read/wait. For request/operation IDs, signed
intent, uncertain controls, and policy-tightened observation, read help manual.

EXAMPLES
  pira_team interrupt -r RUN_ID
  pira_team read RUN_ID manifest.json
  pira_team resume RUN_ID

# sessions
pira_team — run ownership, labels, and stores

All run and bookmark operations require verified main caller identity. A run belongs
to its creating main session; workspace identity or a fresh unrelated session does
not claim it. Resume preserves the creator. Config is store-wide and session-free.
Same labels in different sessions are independent. Legacy global labels are hidden.
Ambiguous historical runs remain intact but inaccessible. These checks provide
Team-interface isolation, not OS/filesystem/process security.

STORE SELECTION
  --store DIR > PIRA_TEAM_DIR > persistent PIRA parent/team.
  macOS: HOME/Library/Application Support/PIRA.
  Linux: absolute nonempty XDG_DATA_HOME/pira, else HOME/.local/share/pira.
  Windows: LOCALAPPDATA/PIRA.
Ctx/Dec use ctx and decision under that parent; their environment overrides remain
supported. Use the same Team store on followups. Older temporary runs require
--store OLD_STORE or PIRA_TEAM_DIR. Retained absolute paths prevent simple moving/
merging of run directories. No automatic store migration occurs.

Use @LABEL for resume/steer/interrupt/tier/read/path/wait/bookmark references.
Aliases resolve once; literal run IDs never become labels. Missing labels fail
closed. Inaccessible pointers are hidden from listings and receipts. Labels never
enter worker input. A run --label is attached after the initial running manifest;
later failure retains it. Pre-run validation never moves it. Bookmark write failure
stops launch. Metadata has a 1 MiB bound with no pruning and a 5-second edit-lock
budget. Invalid metadata fails visibly. See help manual for durability details.

# remote
pira_team — opt-in remote execution and retained routes

USAGE
  pira_team run --host HOST --task TASK --completion-gate TEXT [OPTIONS]
  pira_team remote-keygen --authority-key LOCAL_ABS
  pira_team resolve REQUEST_ID [--store LOCAL_TEAM_STORE]

OPTIONS
  --host HOST              SSH alias/hostname, not shell syntax. Root main only.
  --remote-user USER       Optional actual-account assertion in automatic mode.
  --remote-endpoint-id PUBLIC_NONCE
                           Independently provisioned 64-hex public endpoint ID.
  --remote-exe ABS         Optional installed server Team executable; never copied/updated.
  --remote-backend ABS     Optional server Codex selection (default PATH/setup-managed).
  --remote-store ABS       Canonical absolute server store.
  --remote-cwd ABS         Server workspace (default actual account home); run only.
  --authority-key LOCAL_ABS Local private authority key; never sent to the server.
  --remote-state LOCAL_ABS Optional private controller location for normal launch.
  --store LOCAL_TEAM_STORE Local route/bookmark store for normal launch/followups.
  --label LABEL            Session label for normal launch.
  --detach                 Run/resume return durable acceptance before completion.
  --allow-subteam          Root grant for a host-local coordinator tree.
  --service-tier standard|fast
                           New Codex runs inherit the caller's Fast setting;
                           otherwise standard. Resumes retain their selection.

With working SSH, an installed compatible PIRA Team and logged-in server Codex,
automatic mode discovers Team on PATH or ~/.local/bin, then uses installed Rust
Team to resolve the actual account/backend and create private control metadata.
It never installs, downloads or updates binaries and requires no server Python.
Missing/incompatible Team yields setup/update guidance. Linux, OpenSSH signing,
and strict known host keys are required. Only PUBLIC enrollment data is sent;
server Codex login stays server-side. Setup-managed Codex is found without sourcing
interactive shell startup; setup checks OpenSSH -Y signing readiness on both hosts.
Control metadata uses the server's configured Team store or absolute XDG data root,
falling back to the actual account home. Existing public trust files are not changed.
Supplying --remote-endpoint-id selects the fully explicit pre-enrolled interface.
OpenSSH ssh/ssh-keygen with signing support is required. remote-keygen requires verified
root identity and full-access/approval-never. It generates a local key and prints
the PUBLIC allowed-signers enrollment line. Protect the private key locally. See
help manual for fixed trust files, endpoint descriptor, permissions, and enrollment.
Run/resume/steer require fresh full-access/approval-never. Remote paths grant no
local scope. Server paths exclude . and .. components. Server authentication remains server-side. All children stay on the
selected host; workers cannot make remote hops.

After setup, normal launch durably retains an ordinary run_id before submission.
Follow with ordinary read/resume/steer/interrupt/wait RUN_ID (or @LABEL), in the
same local store/session, without endpoint/key/controller options. Remote read
returns raw handoffs up to 8 MiB (bounded revision-pinned chunks); other files
are limited to 2 MiB. Receipt paths are null. Remote path, live tier,
and schema files are unsupported. --task-file is local input sent as task text.
Use --remote-cwd instead of --cwd. --service-tier on launch/resume stays supported.
After network loss use read/wait: observation never implicitly creates a model
turn. If the initial submission was not accepted, explicit resume RUN_ID without
changed task/options retries that same retained initial request. See help recovery.

LEGACY REQUEST-ID TRANSPORT
Explicit --request-id selects compatibility mode. Every invocation supplies all
endpoint options plus --remote-state LOCAL_ABS --authority-key LOCAL_ABS and
--request-id KEY. Local --cwd/--store/--schema/--label are rejected in this mode.
  run:          add --remote-cwd ABS --task TASK --completion-gate TEXT.
  resume:       NEW request ID plus --run-request ORIGINAL_REQUEST.
  attach:       reattach and receive notifications automatically on stderr;
                observe/wait without resuming or injecting a turn.
  read:         structured manifest; --artifact | --file RELATIVE_FILE |
                --operation-id KEY select content or a control receipt.
  steer:        --operation-id KEY --task TASK --completion-gate TEXT.
  interrupt:    --operation-id KEY [-r|--recursive].
  remote-check: availability probe; runs backend --version, not a model/auth test.
Attach uses the original request ID and endpoint options. Restricted/read-only
attach and ordinary wait display pending notifications without creating/updating
controller cursor or lock state; later reattach may replay unacknowledged updates.
Retry the SAME request ID and payload to reconcile uncertain submission. Unknown
controls require the SAME operation ID and intent. Read --operation-id observes
without resending. Acceptance is not owner exit: inspect result.status and
completion_confirmed, including failed_or_unknown/unknown. Dropping SSH means
unknown connectivity, not success/stoppage. No exactly-once task-effects guarantee.
Use help manual for complete compatibility syntax, signed scope, and recovery.

EXAMPLES
  pira_team help manual
  pira_team read RUN_ID manifest.json
  pira_team wait RUN_ID

EXIT STATUS
  0  Result/receipt delivered. Inspect status, errors, and completion confirmation.
  1  Invalid arguments or operation failure; inspect stderr and retained diagnostics.

# cleanup
pira_team cleanup — plan or execute store-wide automatic retention

USAGE
  pira_team cleanup [--dry-run] [--json] [--store DIR]

POLICY
  Delete inactive coordinator units older than 30 × 24 hours by default, then least recently
  active inactive units until estimated storage is below the configured soft target
  (default 50 decimal GB = 50,000,000,000 bytes). See help config retention.
  A unit includes its coordinator and all children. Its last activity is the maximum
  execution, resume, or completion activity of its members. Bookmarks give no exemption.
  New executions persist last_execution_activity_ms at start/resume and completion.
  Legacy records use persisted execution times, otherwise the latest revision's
  relevant run-log modification timestamps, including staged and repair attempts.
  Creation, directory modification, report reads, and bookmarks do not refresh activity.
  Missing/ambiguous timing, native liveness, relationships, or sizes protect a unit.
  Live units and unmanaged data count toward this soft target and can prevent it.
  Sizes estimate logical file bytes, without following symlink targets. Allocation,
  compression, sparse files, and hard links can make actual disk usage differ.

OPTIONS
  --dry-run    Read-only same-plan preview. No deletion, activity writes, bookmark
               edits, lock-file creation, interrupted-deletion recovery, or cleaner spawn.
  --json       Complete plan, member IDs, millisecond Unix activity times, estimates,
               effective age/size thresholds, age/storage reasons, skips, and summary. Default text shows 50 selections.
  --store DIR  Scope to this Team store (default: normal platform store).

AUTOMATIC CLEANUP
  New Team creation and settled execution trigger a detached finite-lived process.
  Foreground launch/return never scans, deletes, or waits for it. A nonblocking
  store lock admits one cleaner. Other triggers skip. Resume/start ownership and
  native backend liveness protect whole units. Interrupted payload deletion is recovered
  by the next mutating cleaner, without touching unrelated records or bookmarks.
  Explicit cleanup runs synchronously. Inspect outcomes for deletion errors.
  Automatic results replace .cleanup-report.json in the scoped store.
  OS spawn denial warns and leaves foreground work running. On Windows, an
  enclosing job must permit breakaway; cleanup never silently stays in that job.

EXAMPLES
  pira_team cleanup --dry-run
  pira_team cleanup --dry-run --json --store /private/team-store
  pira_team cleanup --store /private/team-store

EXIT STATUS
  0  Plan or cleanup finished. Inspect skips, recovery, and deletion outcomes.
  1  Invalid arguments or store inspection failed.
