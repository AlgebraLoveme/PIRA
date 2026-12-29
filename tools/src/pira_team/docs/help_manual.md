pira_team — retained technical artifact workers for review and implementation
Usage: pira_team run --task TASK --completion-gate TEXT [--inject-review] [--inject-implement] [--inject-design] [--inject-write] [OPTIONS]
       pira_team resume RUN_ID [--inject-review] [--inject-implement] [--inject-design] [--inject-write] [--task TASK --completion-gate TEXT] [OPTIONS]
       pira_team goal RUN set|edit OBJECTIVE [--store DIR]
       pira_team goal RUN pause|resume|clear [--store DIR]
       pira_team tier RUN_ID standard|fast [--store DIR]
       pira_team steer RUN_ID TEXT [--completion-gate TEXT] [--store DIR]
       pira_team notify TEXT
       pira_team interrupt [-r|--recursive] RUN_ID [--store DIR]
       pira_team read|path RUN_ID [RELATIVE_FILE] [--store DIR]
       pira_team wait RUN_ID [--store DIR]
       pira_team resolve REQUEST_ID [--store DIR]
       pira_team bookmark RUN_REF --label LABEL [--store DIR]
       pira_team unbookmark LABEL [--store DIR]
       pira_team bookmarks [--limit N] [--after LABEL] [--store DIR]
       pira_team search [input|gate|final|label] PATTERN [--limit N] [--fields FIELD,...] [--store DIR]
       pira_team config show [--store DIR]
       pira_team config set --main MODEL --model WORKER --effort EFFORT [--store DIR]
       pira_team config reset (--main MODEL | --all) [--store DIR]
       pira_team config retention show|set|reset [OPTIONS]

Use one quoted --task (also --task=TEXT) or --task-file FILE; the file is INPUT.
Root-only --allow-subteam on run/resume authorizes one coordinator level; children cannot delegate.
Run options: --cwd DIR --store DIR --model MODEL --effort EFFORT --label LABEL
             --format auto|markdown|text|json|csv --schema FILE --columns JSON_ARRAY
             --output artifact|answer
New Codex workers inherit the caller's selected Fast setting at launch, including
remote workers. If the setting is missing or unrecognized, Team uses standard.
Resume retains the worker's tier. Use --service-tier standard|fast on run or resume
to override it. Later changes to the caller do not switch existing workers.
Use pira_team tier RUN_ID standard|fast to change a live local Codex worker, including repair.
This publishes settings for subsequent captures in the current turn without interrupting,
replaying, restarting, injecting input or creating a turn. Captured steps and frozen consumers are unchanged.
Receipts distinguish desired tier/publication from actual tier (unknown), not billed speed.
Only an applied acknowledgement updates run intent; failed persistence reports unknown durability.
Rejected/unconfirmed publication leaves future intent unchanged. Never blindly retry unknown delivery.
No active turn or unsupported owner is an error; no migration or automatic next-turn fallback.
Resume can override model/effort/output. Taskless resume retains the assignment's gate.
A replacement task on resume requires its dedicated --completion-gate; no semantic gate
validation is performed. Completed means the worker reports the gate satisfied.
Needs_decision and incomplete are distinct outcomes, not accepted completion.

Goal controls change only the retained native Codex goal. On a settled run, set
requires no goal and edit requires one. On a live run, both are native objective
updates that can create or replace a goal; inspect the returned native accounting.
Pause/resume leave the objective and budget unchanged. Clear removes only the goal.
Pause/clear stop future automatic turns, not an admitted turn. Ordinary Team
resume does not reactivate goals.
Live controls use the existing owner; settled set/resume retain exclusive supervised
native continuation with no extra turn/start. Non-starting actions do not generate
work or replace a settled handoff, including supported stopped-child changes.
Native schema support, matching current policy,
and signed remote goal capability/owner/attempt checks are required for submission.
Team checks an unresolved remote goal's receipt before any new mutation. An exact
retry with matching execution context can resend only the retained request and
only when the remote endpoint confirms absence. See help goal for focused usage.

Workers always receive main guidance including ctx/nav/dec.
Select only optional guidance directly required by the assigned task; never blanket-inject all policies. Keep applicable quality requirements intact.
--inject-review, --inject-implement, --inject-design and --inject-write independently add guidance on run/resume.
--inject-design adds visual and audiovisual design guidance only. --inject-write adds scientific-writing guidance
for explicitly assigned scientific writing and human-facing technical prose, including writing-only tasks.
No injection flag grants edit authority.
Combining --inject-review and --inject-implement on a fresh run reviews first, then
automatically appends implementation guidance in the same thread only after a successful
internal checkpoint; --inject-design and --inject-write do not change these stages.
Resume continues the retained stage; standalone runs do not retroactively become staged.
Resume retains guidance and adds
only missing selections without replacing the cached base prefix.
`steer` without a gate sends a live Codex message and preserves task/gate/goal/revision; Claude message-only steering fails without sending input because its stream-json input has no turn fence. An explicit valid gate retains task-and-gate replacement; it accepts no injection flags. To add required guidance during active work, interrupt, await the original invocation to finish, inspect partial work, then resume with the missing injection flags. Format repair retains selected guidance and accepts no new policy selection; steering is unavailable during repair. Native subagents and
global/project PIRA loading are disabled. All phases inherit verified caller execution permissions; REVIEW assignments protect
project artifacts, including tests, configuration, docs, lockfiles and expected outputs, by instruction.
Build/test outputs, authorized cache updates, scratch and managed handoffs remain permitted;
commands rewriting protected artifacts require check-only mode or a disposable copy. IMPLEMENTATION assignments authorize only their owned files. Fixes are implementation.
Secrets exclusion and file ownership are instructional, not hard read/file-level boundaries.
No rollback/merge is automatic; failure/interruption may leave partial edits.
--code-review and --allow-fix are deprecated aliases with no permission/eligibility gate;
explicit task instructions prevail. --navigation nav remains accepted; shell is deprecated.

The worker writes to a draft in artifacts/. For final handoffs and review checkpoints,
the settling turn must submit the draft's SHA-256 in its control response. It may
explicitly select unchanged bytes; an interim draft alone is never eligible. Team
publishes a separate snapshot of the validated bytes. Each resume uses a new draft
and a new publication path, preserving earlier handoffs. Default stdout is a JSON receipt with
only run_id, status, run_root and handoff_path. --output answer prints exact
handoff bytes. Nothing is automatically published into the project workspace.
If final stdout delivery fails, run/resume exits 1 after owner cleanup without
changing the retained outcome or handoff. Stderr diagnostics are best-effort.
read RUN_ID manifest.json retrieves usage, revisions, repairs, format, completion gate and
artifact/log references; path RUN_ID manifest.json returns its path. Earlier revision metadata
is available at revisions/NNNNNN/manifest.json. Repair and incomplete-accounting warnings
remain on stderr; routine diagnostic metadata stays in manifests.
path RUN_ID returns the handoff; path RUN_ID . returns the run root for scripts.
read/path allow safe relative diagnostic/artifact files and exclude backend credentials/state.
read without a relative filename requires a completed, needs_decision or incomplete outcome.
Store: --store > PIRA_TEAM_DIR > persistent PIRA parent/team.
Parent: macOS HOME/Library/Application Support/PIRA; Linux absolute, nonempty
XDG_DATA_HOME/pira or HOME/.local/share/pira; Windows LOCALAPPDATA/PIRA. Ctx and Dec default to ctx and
decision under the same parent; their explicit environment overrides remain supported.
Older temporary-store runs require --store OLD_STORE or PIRA_TEAM_DIR until explicitly
migrated. Retained runs embed absolute paths: do not simply move/merge run directories.
Use the same store across commands. Read/path never launch a worker.
Bookmarks are optional management metadata, never worker input. Labels are exact,
case-sensitive, main-session-scoped names (1..128 UTF-8 bytes, no edge whitespace,
control characters, / or \; no leading @ or . / .. names). --label attaches after
creation of the initial running manifest; later startup/worker failures retain the
bookmark on that failed/interrupted run. Pre-run validation never moves a bookmark.
Bookmark write failure fails the new run before worker launch. Errors before atomic
replacement preserve prior mappings; a later directory-sync error reports replacement.
The managed bookmarks.json index is bounded to 1 MiB; no automatic pruning is done.
Contended edits wait up to 5 seconds for the metadata lock, then fail busy; readers
observe complete snapshots. This budget never limits worker startup/inference.
bookmark RUN_REF --label LABEL atomically adds/moves a label; its JSON receipt reports
previous/current run references and changed. Same-target assignment is a no-write no-op.
unbookmark LABEL removes only the mapping, never runs/artifacts; absence is a no-op.
bookmarks lists labels as JSON matches (label, run_id, run_root) and has_more, ordered
by exact label ascending, with --limit 1..1000 (default 20). When has_more is true,
pass next_after as --after LABEL. Pages reflect current metadata, not a pinned snapshot.
Invalid/unreadable bookmark metadata fails visibly, never resets. Ownership is verified
before listing; inaccessible pointers are hidden, but own dangling mappings may be removed.

search [input|gate|final|label] PATTERN finds distinct retained runs. One argument
searches labels; two select latest effective assignment, its gate, latest readable
delivered handoff, or current labels. Matching is case-insensitive literal text;
patterns must be nonblank, control-free and at most 128 UTF-8 bytes. Content selectors
include unbookmarked runs, not injected policies, logs, review checkpoints or attachments.
Search returns matches and has_more, newest matching revision first, then run_id ascending.
The default is ten hits (--limit 1..1000). Each hit has run_id,label,revision,revision_at
(UTC),status,excerpt; --fields selects those keys without changing hits or order.
Excerpts include the first match and nearby text, capped at 240 characters. Labels use
the first exact lexical matching name (or first current name for content); absent labels
are null. Legacy unknown revision/time is null; unknown times sort last. A pending newer
revision can return an older handoff with that delivered revision's exact provenance.
Read the matching revision manifest for its artifact path. Search has no --after cursor.
Retained remote routes use existing signed authorization, batched by endpoint/authority;
matching stays on the owning server, with bounded hits and the limit applied after merging.
No model, new setup, automatic upgrades, or per-run content downloads. Unavailable routes
(including older endpoints without retained-search support) yield incomplete:true and errors,
separately from successful zero matches. Older endpoints can omit remote label matches
as well as content matches from search; bookmarks remains available to list retained
labels during mixed-version rollout. See help search for examples and details.
Use @LABEL as RUN_REF for resume/steer/interrupt/read/path/bookmark. Aliases resolve once
at invocation; plain run IDs are never interpreted as labels. Missing labels fail closed.
All run and bookmark operations require verified main caller identity, including literal
IDs and explicit stores. A run belongs to its creating main session, not workspace or
worker native thread. Resume preserves that creator. Same labels in different sessions
are independent; no global fallback. Read/path and metadata operations launch no workers
and require no backend authentication. Config remains store-wide and session-free.
Codex caller lookup first queries its native v5 thread index (CODEX_SQLITE_HOME, or
CODEX_HOME), selecting only the current thread's rollout path. The pinned regular file
must match its recorded identity; ambiguous/inconsistent metadata fails closed. If the
index is unavailable, a bounded native YYYY/MM/DD fallback ignores unrelated subtrees.
Only the selected home/session root or indexed transcript's parent alias is resolved;
directory discovery never follows links in unrelated subtrees or matching transcript
files, and never reads other conversations. The pinned native identity is still verified.
Legacy global bookmarks are preserved but hidden. Legacy runs require immutable creator
metadata or an original first revision snapshot; an actively locked initial revision is
also recognized. Ambiguous historical runs remain intact but inaccessible. Ownership
checks provide Team-interface isolation only, not OS/filesystem/process security.

--format auto lets the worker declare markdown/text/json/csv for its extensionless handoff.
Explicit formats assign a matching extension. --schema requires json; --columns requires csv
and a JSON array of ordered headers. External schema references are disabled. Validation
checks file delivery and format only, not findings or the completion gate. Decision/incomplete
outcomes bypass the report schema/columns. One file-format repair at most, preserving context
and substantive work; failure exits nonzero with diagnostic paths. Repair keeps current caller permissions
but is instructed to edit only the handoff. Invalid file candidates are retained in repair logs.

Run/resume block without an execution deadline. Stream stderr for run_id and active-turn
notice; await the original invocation, not log polling. A live hung worker can be interrupted.
Controls acknowledge acceptance, not completion; never blindly retry unknown delivery.
Steering is unavailable during startup/repair. Normal interruption retains the conversation.
Steering validates current caller permissions and requires the same represented sandbox policy
as the active endpoint; changed or unverifiable policies require interrupt then explicit resume.
Interruption remains available with verified caller identity even if execution policy changes.
Concurrent resumes and unsettled running state fail closed; resume never replays an
abandoned attempt automatically. Use interrupt -r RUN_ID for guarded settlement,
then inspect retained diagnostics and external side effects before deliberate resume.
Recovery requires the exclusive owner lock, current-attempt identity evidence, verified
launcher/backend exit and an empty owned process group or Windows job. Missing or stale
evidence (including a crash before backend binding) fails closed. An unavailable endpoint
or missing PID alone is insufficient. No persisted PID/group is signalled for termination.
Recovered abandoned attempts are interrupted, never completed, with incomplete usage.
Legacy ephemeral runs cannot resume.
Legacy retained runs need an explicit completion gate on first migration; their history is kept.
The original base prefix is retained; current worker instructions are directly injected on
migration, and current handoff/gate are supplied each turn. Cache hits are not guaranteed.

Execution permissions always inherit the matching caller session's latest recorded context,
including on resume; explicit model/effort do not bypass permission verification. Missing,
malformed or unrepresentable policies fail closed. Local Codex supports verified full
access and representable legacy workspace-write policies with approval-never. All required
Team writes must fit caller writable scope; no roots are added. Claude requires full access;
remote requirements are described separately. Read-only, interactive approvals and
unrepresentable fine-grained profiles are unsupported. Team does not add filesystem/network
authority. Full access does not expand task ownership.
On new runs, both gpt-6-astra and gpt-6.2-astra callers (at any effort) map to gpt-6.2-sol/high.
Recognized callers gpt-6.1-sol, gpt-6-sol, gpt-6-luna and gpt-5.6-sol inherit model/effort
unchanged. Unknown or missing caller model identity falls back to gpt-6.1-sol/high, not the
caller's effort. These bundled defaults apply unless config supplies an exact caller-model
override; no aliases or network discovery are used. Config show displays bundled policy,
overrides and their file path. Set requires both fields; reset removes only that caller's
override. Explicit reset --all instead resets every override, including malformed contents
of a safe regular file, preserving the old file at the backup path reported in JSON.
Config uses worker_defaults.json in the selected Team store, needs no agent
session, and launches no worker. Invalid config fails visibly without being overwritten;
use reset --all recovery or restore the file. Fully explicit profiles do not read defaults.
Backend-specific effort restrictions are validated on set. Caller discovery for execution
requires a matching native Codex or Claude session and verified execution context.
Observation and interrupt require verified session identity and ownership, not a fully
flushed current turn; run/resume/steer and tier changes retain fresh-policy checks.
Claude identities are namespaced separately from Codex IDs.
Claude mains must have a current bypassPermissions turn and verified non-sandboxed
execution. The current shell is checked directly; no prior tool-result record is
required. Unsupported or missing permission evidence fails without elevation.
Explicit --model and --effort independently override their respective fields, including
partial overrides. Resume retains stored model/effort unless explicitly overridden; it does
not reapply caller defaults. Missing effort for a recognized caller requires --effort;
missing or ambiguous caller execution context always fails, even with explicit profile flags.
Canonical claude-* model identifiers select the installed Claude Code CLI; every
other identifier retains the Codex route, including custom Codex providers. There
is no model-release inventory or alias guessing. Claude callers inherit their
model/effort unless configured or explicitly overridden. Claude uses native
stream-json, retained sessions, and normal CLI authentication. Its workspace
customizations, hooks, plugins and native agents are disabled; only assigned Team
guidance is supplied. No Node bridge or SDK dependency is added. The selected CLI is
assumed installed and authenticated; their native failures are returned rather
than triggering setup or login. Claude currently accepts standard service tier
and low|medium|high|xhigh|max effort. Resuming across backend families is rejected.

The Codex transport requires Codex CLI 0.179.0 or newer with the native app-server protocol and strict-config support,
plus existing local file auth or CODEX_API_KEY. Preflight generates native schemas without an execution deadline;
missing required API fields/methods fail before model work. Live tier updates are optional:
backends without their request/response contract can run tasks, but live tier controls
are rejected without changing the active workload. Sent requests are schema-validated.
Direct stdio is separate from the interactive shared daemon; its version/features are not
Team compatibility evidence. This checks published API inventory and outgoing request shapes,
not model access, notification semantics or actual shell sandbox behavior. Authentication
is launcher-managed and detached after each invocation. All raw logs remain tool-managed.
For Codex, Team selects persistent CODEX_HOME/pira-team-worker.toml when present;
otherwise it uses CODEX_HOME/config.toml (default ~/.codex/config.toml). The worker file
is a complete selected route, not a merge with the main config. Only the selected
provider/connection/auth fields and typed capability metadata are projected; models,
effort, prompts, hooks, tools, permissions and other providers are not imported.
A legacy in-file profile is supported. Team's projection does not discover parent
CLI/runtime overrides, separate native profile overlays or project/system layers. Use the explicit worker
file when workers need a different supported provider. Missing/invalid selected files
fail closed instead of silently choosing OpenAI. Source config is bounded to 1 MiB.
Provider configuration is digest-bound in private launcher state at launch; resume rejects changed connection
settings (restore them or start a new run). Credentials may rotate in place. Legacy
runs bind the currently selected persistent route once, with a diagnostic; their old
connection settings were not retained.

The isolated app-server reuses a persistent native file login or explicit CODEX_API_KEY;
it never launches login. Run PIRA setup/install to repair missing/unusable authentication.
Setup verifies native file login through an isolated credential symlink and checks target
refresh-write access on the selected Team store. It does not claim model access.
Existing valid selected file login needs no new user login. Native keyring/auto/process-only
login cannot be directly reused by this isolated transport. Setup may instead run native
Codex file-storage login into CODEX_HOME/pira-team-auth, recording the non-secret private
selection in CODEX_HOME/pira-team-auth.json. Main config and keyring remain unchanged;
an auto/keyring selector never silently chooses a leftover main auth.json. Auto file
reuse requires native keyring status to report no login, followed by isolated file
verification and an explicit recorded Team file selection.
Use setup_pira_tools.py --auth-only --codex-login browser (or device) for auth repair
without release lookup, tool installation, PATH changes or store migration; --verify
--codex-login skip checks prepared auth without user login. This auth-only mode checks
the installed native protocol, not installed PIRA tool versions. If upstream rejects a
cached login despite successful offline status, explicitly use --auth-only --reauth
--codex-login browser/device to renew through native login. Normal setup still reuses
accepted file login without prompting; verify/skip never renew. Explicit API-key/custom
provider selection must be repaired in its own launcher configuration, not overwritten
by native file login. Deploy matching Team
runtime/setup changes together; older Team binaries do not read the new selection.
All user login is setup-only: auto offers browser login only in a terminal; explicit
--codex-login browser/device permits the chosen official flow; skip/verify/dry-run never
start login and missing auth is reported incomplete. Setup passes auth constraints to
the isolated native login, never copies/parses credential contents, and withholds status
output. Native refresh owns file replacement; the temporary credential alias is detached
on completion/failure. Windows uses a file symlink, never a hard link or token copy.
Missing symlink privilege/filesystem support is an access-mode limitation: enable the
required support and rerun setup; another login alone does not fix it. Different runtime
--store filesystems can still reject links even after setup's configured-store check.

Capability metadata does not enable Team-disabled tools or broaden caller permissions.
Executable/AWS/gateway helpers, additional credential loaders and selected model catalogs
(including local/profile catalogs and provider catalog URLs) fail explicitly before model
work; no alternate provider or catalog is silently substituted. Custom environment/header
auth continues to use the selected safe projection, not this native-login fallback.
The projected config is private backend state (mode 600 on Unix), never a public artifact
or read/path target. It may contain sensitive provider values: do not read it as worker
input. Team detaches it on normal completion and handled failure; abrupt process death
can leave private backend state for guarded recovery. Team does not serialize provider
values into tasks, argv, manifests or RPC/control logs. Referenced credential variables
also stay out of worker shells, including arbitrary env_key/env_http_headers names.
Child provider configuration and referenced environment values are coordinator-selected
through the existing private peer-verified handoff; child environment overrides cannot
replace them. A root resume rereads and validates its persistent worker route.
Worker shells inherit the invoking environment on launch/resume, except session/store identity,
authentication sockets and named credential patterns. Team supplies its own handoff/guard/stores.
Worker shell PATH starts with the canonical invoking Team launcher's directory, so bare
pira_team child commands use that same launcher, including staged local coordinators.
Other inherited PATH entries retain their order. Backend process PATH and the selected
backend executable/provider remain unchanged; executable-equality authentication is retained.
Temporary work and disposable downloads use a private per-run directory under the invoking host's
platform temp directory, never Team records. TMPDIR, TMP, TEMP, zsh TMPPREFIX, and the assignment's
scratch path agree for both backend and worker shells, including resume and repair. Temp paths
inside the active/configured/default Team store or an identifiable retained run are rejected,
including physical aliases. If inherited temp points there, Team tries /tmp on Unix or
LOCALAPPDATA/Temp on Windows; an unavailable or unauthorized outside location fails with setup guidance.
Caller sandbox roots, temp-exclusion flags, network policy and credential exclusions are unchanged;
Team grants no extra write roots. Restricted callers must already permit the selected temporary
workspace explicitly or through their existing implicit temp grants.
The per-run name is stable for the same launcher, run and temp base. Missing directories are
recreated on resume; changed temp configuration or launcher hashing can select a fresh workspace.
Temporary contents are not durable inputs. Team does not delete or migrate existing scratch/records,
and its record retention does not manage these external temp directories. Explicitly retained
downloads must be written to a designated project location outside Team records; managed handoffs
and supporting evidence remain separate retained artifacts.
Unknown variables pass through; this is not a secret detector. Existing absolute directories in
CARGO_HOME, CARGO_TARGET_DIR, PIP_CACHE_DIR, UV_CACHE_DIR, PYTHONPYCACHEPREFIX, MYPY_CACHE_DIR,
npm_config_cache, NPM_CONFIG_CACHE, YARN_CACHE_FOLDER, GOCACHE, GOMODCACHE, GRADLE_USER_HOME,
CCACHE_DIR, SCCACHE_DIR and XDG_CACHE_HOME are used for build/cache writes only within caller writable scope.
PIRA_TEAM_BUILD_ROOTS adds a JSON array of existing absolute directories for other build systems.
Invalid or out-of-scope explicit roots fail; unusable or out-of-scope ambient roots
are omitted without widening the sandbox. Filesystem roots are excluded;
physical paths are deduplicated. Run/resume/repair use current invoking configuration and record
build_roots in manifests. Other inherited variables grant no extra writes. No cache deletion is
authorized; task/ownership constraints still apply. Unix cancellation excludes detached descendants.
Subteams: exactly main -> coordinator -> ordinary children. Authorization is retained and
bound to the retained run, launch attempt, and matching native session.
A coordinator cannot grant --allow-subteam or change config, escape its retained store,
or access siblings, ancestors or root runs. Tags and child content belong to the immediate
parent only. Root read of a coordinator manifest includes descendant activity/usage summaries,
not content. usage is own cumulative usage; descendants.usage is separate, summed once per
retained child across resumes (usage_complete remains explicit).
interrupt is target-only and reports active_children_left_running; -r/--recursive closes a
subtree admission gate before stopping and confirms owner exit or reports explicit failures.
Root recursive interrupt may control descendants but grants no read/tag access. A later
explicit root resume clears the gate only after all owners settle; old children cannot clear
it. A crashed owner with an unconfirmed backend is an explicit failure, never a PID-only kill.
Coordinators must integrate and finish required child work; completed is rejected while any
child remains active. Incomplete/needs_decision preserve child lifecycle visibility.
Legacy runs gain no subteam permission without an explicit root grant. Original cached policy
prefixes are preserved; migration injects current rules. These are Team-interface controls,
not filesystem isolation.
Windows backend scopes use owned job handles; child launchers explicitly break away from
the coordinator job without escaping caller-owned outer jobs. Backend authentication for
children uses a local OS-peer-verified, one-time launcher handoff and remains in launcher
memory/backend environments only. It is never a shell setting, task, policy, artifact or
control/event-log value; file-backed authentication and shell exclusions are preserved.
Delegated backend executable and provider/proxy/loader selectors remain coordinator-selected;
a worker cannot redirect its inherited authentication through environment overrides. Ordinary
task/build variables remain inherited.


Remote execution (opt-in)
Only a verified root main chooses --host. It may launch an individual worker or a
complete --allow-subteam coordinator tree on one Linux machine. All children stay
on that host and use native server-local admission, ownership, usage and recursive
controls. Coordinators/ordinary workers cannot select a host or make remote hops.
Default local commands, stores and old runs keep their existing semantics; no
local run is automatically migrated. Remote filesystem paths grant no local scope.

Normal remote launch selects the endpoint ONCE:
  pira_team run --host HOST --task TASK --completion-gate TEXT [--allow-subteam] \
    [--remote-cwd ABS] [--store LOCAL_TEAM_STORE] [--label LABEL] [--detach]
The existing SSH alias must work with known host keys. Supported servers are Linux
with compatible installed PIRA Team, OpenSSH signing tools and logged-in Codex.
Minimal shell discovery checks PATH and ~/.local/bin; installed Rust Team resolves
the actual UID/account (including native NSS/domain names), canonical account home
and Codex backend. PATH and setup's ~/.local/bin/.pira-codex/bin/codex selection are
checked without sourcing interactive startup. PIRA setup prechecks existing OpenSSH
ssh-keygen -Y signing/verification; launch never provisions signing dependencies.
Only private control metadata and PUBLIC key enrollment are provisioned over SSH.
No Team binary is installed, copied, updated or downloaded; no server Python is
required. Missing/incompatible Team gives actionable setup/update guidance.
An explicit --remote-exe selects an installed canonical Team executable. Existing
public launcher trust and other root enrollments remain untouched. Private enrolled
endpoints retain fixed nonces, exact executable/account binding and signature checks.
No local credentials are forwarded; no separate server Codex parent is needed.
Default workspace is the actual remote account home; --remote-cwd selects another.
Default remote store and controller metadata are managed automatically. Server
PIRA_TEAM_DIR selects private .remote-control-v2 metadata; otherwise absolute
XDG_DATA_HOME selects pira-team-control-v2, then the actual account home is the
fallback. Setup and signed lookup validate the same root; older account-home
metadata remains readable. Existing owner/ancestor checks and private modes apply.
Authentication
remains server-side; no separate server Codex parent is needed. Native credential
stores unsupported by Team still require a Team-compatible server login.
Supplying --remote-endpoint-id retains the fully explicit pre-enrolled interface.
After setup, the launcher durably retains a signed request and ordinary run_id before
submission; stderr prints that ID before submission. Request IDs are automatic.
After launch use ordinary read/resume/steer/interrupt/wait RUN_ID (or @LABEL),
without endpoint, key or controller options. Use the same local Team store as at
launch. Explicit --remote-state remains a private transport controller location;
it does not change the ordinary route store or require that option on followups.
Bookmarks/list/search use the same main-session-scoped local index as local runs.

read RUN_ID returns raw handoff bytes; read RUN_ID manifest.json returns the raw
manifest, including descendant summaries; read RUN_ID artifacts/report.md returns
that raw UTF-8 file. Ordinary reads retrieve accepted UTF-8 handoffs up to 8 MiB in revision-pinned
chunks; other remote file reads remain limited to 2 MiB. wait RUN_ID waits for
retained settlement without starting a model turn, for local or remote runs.
Normal remote receipts have run_id/status/run_root/handoff_path; the two path
fields are null because server files are not local filesystem paths. Remote path
fails explicitly: use read to retrieve files. Live remote tier control and remote
schema files are unsupported; launch/resume --service-tier remains supported.

After network loss, use ordinary read RUN_ID manifest.json or wait RUN_ID.
The server worker continues independently, stops normally and retains results.
An accepted operation is observed, not replayed. Reads/waits never submit work.
For an absent initial submission, explicit resume RUN_ID [--detach] without changed
task/options retries its exact retained allocation/request under current equivalent
execution authority; this is the initial turn, not an additional resume turn. An absent pending resume is NOT submitted by read/wait;
only an explicit matching resume may submit it. Pending controls/resumes bind
stable IDs, payload and target epoch before transport; changed uncertain intent
fails closed. A successful full-access observation settles accepted uncertain
resume delivery. It can separately retire an old control when the native epoch
has changed, retaining its signed identity and unknown outcome, not claiming an
acknowledgement or reissuing it. Reads remain available after policy tightening; no implicit
model turn is created to recover a result. No notification or app wakeup is
required for recovery, and the hosting app may not wake an offline MAIN.
Routes and authority remain bound to the original verified root main session;
an unrelated fresh session cannot claim a job. Local routing records are private
launcher metadata, never fabricated native manifests or worker input.

Explicit request-ID compatibility transport is retained below. Its launch also
registers an ordinary run_id in the default local Team store BEFORE submission,
even with an explicit --remote-state. If stdout/run_id is lost, public
  pira_team resolve REQUEST_ID [--store LOCAL_TEAM_STORE]
returns the retained ordinary handle without contacting the server or starting
work. Its status is unknown until read/wait observes the server. MAIN never needs
to inspect private routing records or reconstruct endpoint options to recover.

Lower-level compatibility transport (explicit --request-id; structured views):
Usage: pira_team remote-keygen --authority-key LOCAL_ABS
       pira_team run REMOTE --remote-cwd ABS --task TASK --completion-gate TEXT [--allow-subteam] [--detach]
       pira_team resume REMOTE --run-request ORIGINAL_REQUEST [--allow-subteam] [--detach] [--task TASK --completion-gate TEXT]
       pira_team attach REMOTE
       pira_team read REMOTE [--artifact | --file RELATIVE_FILE | --operation-id KEY]
       pira_team steer REMOTE --operation-id KEY --task TASK --completion-gate TEXT
       pira_team interrupt REMOTE --operation-id KEY [-r|--recursive]
       pira_team remote-check REMOTE
REMOTE means all of:
  --host HOST --remote-user USER --remote-endpoint-id PUBLIC_NONCE
  --remote-exe ABS --remote-backend ABS
  --remote-store ABS --remote-state LOCAL_ABS --authority-key LOCAL_ABS --request-id KEY
HOST is an SSH alias/hostname, not shell syntax; USER explicitly selects the SSH
account. Remote executable/backend/store/cwd are explicit absolute canonical Linux
paths, without . or .. components. --remote-exe is the actual candidate binary,
not a wrapper; --remote-backend selects the existing server-side Codex executable.
Claude models select `claude` from the server launcher PATH and retain that
executable before launch; changing --model does not require new endpoint options.
Candidate/backend directories enter the supervisor PATH for server-local tools.
Remote workers inherit the server launcher environment, not the local client's.
--remote-endpoint-id is the independently provisioned 64-hex PUBLIC endpoint nonce,
not a credential; use a different nonce for each independent host/candidate enrollment.
--remote-state and --authority-key are local launcher-private paths, never remote
workspace paths. --task-file is local input sent as task text; -- TASK is supported.
Lower-level --cwd/--store/--schema/--label are rejected. Remote run/resume accept --service-tier standard|fast with the same default/retention
rules as local runs. Live tier changes via --host are unsupported; no remote tier
control operation is defined. Endpoint-side bookmarks, config and path are unsupported. Lower-level read defaults to a structured manifest view; --artifact or --file
adds UTF-8 content up to 2 MiB; larger accepted handoffs return a chunk descriptor.
Use ordinary read RUN_ID to retrieve these fully. Never credentials/backend state. --operation-id reads
a retained control receipt instead. Root cannot read grandchildren's
content; a coordinator's root-visible manifest retains descendant summaries only.

Provision trust separately, before submission: remote-keygen verifies the local
root identity and full-access/approval-never context, generates an Ed25519 key via
ssh-keygen, and prints the PUBLIC allowed-signers enrollment line. A trusted
operator/root installs only that public line in the fixed sibling file
<actual-remote-executable>.allowed-signers, owned by OS root/the SSH account with
safe ancestors and no group/other writes. Submit cannot enroll a key or choose a
trust file. Enroll ONE exact root principal per candidate; same-principal key
rotation is allowed, but wildcard/CSV/multiple-root enrollment is rejected.
Separately provision <actual-remote-executable>.remote-endpoint.json:
{"version":2,"endpoint_id":"64hex public nonce","user":"SSH username","exe":"canonical candidate path"}.
The server checks this fixed descriptor, not just a caller-supplied host alias.
Never send the private key, local sessions or credentials to the server,
task, environment or logs. Protect the unencrypted private authority key locally.
OpenSSH ssh and ssh-keygen signing/verification support are required. Transport
uses strict host-key checks, batch mode, no PTY and no agent forwarding; no public
listener or system service is installed. Backend authentication stays server-side
and launcher-managed. remote-check reports availability, not model/auth validity.
remote-check executes the selected backend's --version and requires fresh
full-access/approval-never. Before effects, clients separately negotiate signed
protocol/scope/capabilities using policy-agnostic metadata reads: these do not
probe the backend, allocate runs, or write controller state. Missing required
capabilities or protocol/scope mismatch fails before submission/control effects.
Resume checks authenticated retained topology, including coordinator promotion by
an earlier resume; omitting --allow-subteam later does not remove its capability requirement.

Signed protocol v2 grants bind root principal, host/user/executable/backend/store,
operation, request/run, task/argv and execution policy, with bounded validity.
The trust boundary is a protected trusted launcher/signing key and trusted SSH
endpoint, not remote attestation of a local process. Task data is untrusted; same
OS user is not isolation from reading/modifying private stores or key material.
Run/resume/steer require fresh full-access/approval-never; restricted filesystem
policy translation is unsupported, never elevated. Verified same-root read, attach
and interrupt remain available after caller policy tightening without local state
writes, including notification cursor/lock state. Pending notifications still appear
on stderr; observers remember delivery only within the invocation, so a later
reattach may replay updates they could not acknowledge. Full-access observers
retain durable acknowledgement. Steer must match the active execution policy. Only the root can grant
--allow-subteam; children cannot inherit delegation authority for another level.

Submission persists its request identity before acknowledgement. Retry the SAME
--request-id and identical payload to reconcile uncertain delivery; a different
payload under that ID rejects. Resume uses a NEW --request-id plus --run-request
for the original submission. Attach/read never resume or inject a model turn.
Distinct request IDs share a controller directory without a global client lock.
Same-ID concurrent persistence can fail busy; its immutable signed request and
server ownership/deduplication rules remain unchanged. No network effect is retried
automatically, and server lifetime ownership locks are not relaxed.
--run-request must select that original run request, never another resume.
--detach returns durable acceptance, not worker completion; otherwise attach waits.
Lower-level results are structured JSON views/receipts, not local filesystem paths.
Dropping SSH/attach means unknown connectivity, not worker success or stoppage.
The detached supervisor retains state independently; the SSH server must permit
retained same-user processes. No system-service/cgroup-policy bypass is attempted.
Partial records/crashed claims fail closed without automatic replay; accepted
expired requests may reconcile only. Inspect history, errors, artifacts, usage and
external effects before deliberate resume; crash accounting can remain incomplete.
No exactly-once guarantee is made for arbitrary task side effects. Controls bind
one revision/turn epoch. After unknown control delivery, reconcile the SAME
--operation-id; do not reissue an effect under a new ID. A stale control cannot
act on a later resumed turn. The client reads the retained operation receipt first;
changed intent/epoch under the same operation ID rejects. Use read --operation-id
to inspect unknown delivery without resending an effect.
Acknowledgement is acceptance, not owner exit: await
settlement before resume. Control command exit success delivers a receipt; inspect
result.status and completion_confirmed, including failed_or_unknown/unknown states.
Remote interrupt targets only the authorized scope;
-r/--recursive applies the native host-local subtree boundary.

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

pira_team config retention — manage store-wide cleanup thresholds

USAGE
  pira_team config retention show [--store DIR]
  pira_team config retention set [--max-age-days DAYS] [--target-gb GB] [--store DIR]
  pira_team config retention reset [--store DIR]

DAYS is an integer in 1..36500, each day exactly 24 hours. GB is an integer in
1..1000000, each GB exactly 1,000,000,000 bytes (not GiB). Bundled defaults are
30 days and a 50 GB soft target. Set requires at least one threshold and preserves
the other. Reset restores both bundled defaults, including recovery from malformed
contents of a safe regular config file. Store in retention_policy.json is managed
by this CLI; no hand-editing is required. Options take separate values, once each.

All actions print JSON with path, bundled policy, and effective policy, including
millisecond/byte conversions. Show is read-only and does not create a store.
Changes are locked and atomic, require no backend/session, and NEVER trigger cleanup.
Automatic cleanup and explicit cleanup (including --dry-run) snapshot the same saved
policy at startup; changes apply to subsequent cleanups, not an in-progress plan.
Cleanup text/JSON and automatic reports expose effective thresholds. Invalid config
blocks all cleanup before mutation; use reset to restore defaults. Pending retirement
journals retain their existing recovery semantics. See help cleanup for safety rules.

Worker communication: notify TEXT accepts bounded worker-supplied data from the
verified live context, durably retained for the direct manager only. It returns
zero with empty stdout and never starts a model turn or waits for a reply.
Normal run/resume/wait automatically deliver pending then live updates on stderr,
including retained SSH observations and messages pending at disconnected settlement.
Use ordinary wait RUN_ID in the original store/session after disconnection, not
resume to create another turn. Compatibility attach uses the original request ID
and endpoint options and also delivers notifications automatically.
No subscription or agent-managed cursor. Output precedes durable acknowledgement,
so a crash in between can replay an update (at-least-once). Sequence numbers identify
replays. Updates never replace final receipts/status. Streaming requires the host
to forward stderr live. See help notify for text/history bounds and older peers.
