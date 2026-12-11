# Browser: one model call, one dsb request

`Browser` drives an already running dsb Playwright server from shared Rust core.
It needs neither Desktop, the Go executable, nor a second Playwright installation.

## Wire contract and discovery

`dsb/endpoint.go:213` resolves `--base-url`, `DSB_BASE_URL`, `--use` (named
target in `~/.dsb/config.json`), explicit `--host/--port`, then host and port
from `DSB_HOST`/`DSB_PORT`, config `host`/`port`, or `localhost:10049`.
Browser uses the no-flags discovery path. To share a non-default CLI target,
set the same `DSB_BASE_URL` for both clients. Do not accept a service URL or
headers from tool input. This protocol has no built-in authentication: use a
trusted service, e.g. via a local tunnel. Never forward provider credentials.
Unlike the CLI's `dsb/backend.go`, Browser does not discover jars, manage
processes, or retry a command to bring the service up.

`dsb/client.go:458` posts JSON to `/playwright/command`. The numeric task ID
can be encoded as a decimal string. `responseMode:"compact"` belongs beside
`id`, `method`, and `params`, **not** inside `params`. HTTP success does not
imply command success: inspect `ok`, `msg` and `data`. The skill's
`references/protocol.md` describes compact tabs, state text, snapshot versions,
and the diagnostic fields retained for failures or uncertain actions.

`dsb/commands.go:369` and `dsb/client.go:499` implement `batch` as method
`commands`, with `params.commands:[{"method_name":{...}}, ...]` and
`stopOnError`. The server executes in order and returns `count`, `planned`,
`failed`, `notExecuted` and `results`. The CLI also supports `async:true`, a
`jobId`, `get_job` and `cancel_job`. B1 only sends synchronous batches: no
detached jobs, raw batch wrappers or server administration. A transport
timeout (CLI default 300 seconds) does **not** prove the action stopped. Do
not replay; inspect page state or use dsb diagnostics before continuing.

## Model and host contract

- Supply either `{method, params}` (params defaults to `{}`) or `{steps,
  keep_going?}`. Validate the entire batch before sending anything; send it
  once. `keep_going` changes execution, not the truth of the result: any
  failing step still makes the tool fail, with the executed steps visible.
- Bind the endpoint and numeric task once per dcl session, including on
  resume. Use `DSB_TASK_ID` for a host binding or `task_id` on first use for
  an explicitly owned CLI `--id`. Reject conflicting IDs. With neither,
  explicit `start` gets a fresh ID, **not** the standalone CLI's shared 1001.
  Report the ID so `dsb --id ID` can continue after handoff. `DSB_SESSION`
  labels CLI recordings and is not an ownership credential. Do not run two
  controllers concurrently against one task. `close` releases only this task.
- Advertise on demand by default. A bounded, read-only health probe can make
  Browser resident; saved loading switches and mode/agent restrictions still
  apply. Probing/loading does not start a browser. Treat Browser like desktop
  control, not a read-only tool. The existing executor checks permission on
  the effective input before dispatch. Task IDs route commands; they do not
  isolate browser profiles, cookies, websites or untrusted server operators.
- Support an explicit set of page operations rather than forwarding unknown
  methods (the same protocol includes global `shutdown`). Keep backend compact
  fields, render plain text, and spill a large result to the runtime tool
  output cache with a bounded preview. No second request to recover output.
- `run_toolscript` connects QuickJS `tools.call` to `BridgeHandler` and then
  to the ordinary executor. Success resolves to result text; failure rejects
  the promise. Load Browser first if deferred. Use sequential `await` for
  one task, one batch for fixed steps, and branch between batches. No JS HTTP
  capability or alternate permission path is needed.

## Acceptance plan

| Requirement | Evidence to collect |
| --- | --- |
| Single command, binding, separate sessions, endpoint discovery | Mock HTTP request, ID on second call and rejection before POST on conflict |
| Steps and keep-going | Mock runs three steps in order, fails the middle one; inspect request count and returned results for both policies |
| Timeout and output | Delayed mock, no replay; compact state/error text and recoverable large output |
| Reachable/offline and permission | Health-only probe, effective catalog with overrides, denied nested call has no command side effect |
| Conditional script | Real QuickJS bridge calls Browser a second time based on the first response |
| Live compatibility | Explicit fresh task, about:blank, state, close; no restart or shared-browser shutdown |
| Regression and delivery | Exact-name H/tool-loading and SDK checks, diff check, rebased commit, release build and installed binary hash |

## Verification

The Linux mock tests in `crates/core/src/tools/browser/tests.rs` check the
actual POST bodies, task IDs, execution counts and saved text. The 4,000-character
preview is counted in characters, not bytes; transport rejects responses over
16 MiB before or after gzip decoding. A timeout returns an unknown outcome
without re-sending the command. The allowlist and the 64-step limit apply
before the first POST.

`browser_branch_and_denied_call_share_normal_dispatch` exercised the real
QuickJS bridge. `sdk_resident_browser_reaches_toolscript_worker` separately
exercised `dcl` and its private ToolScript worker: two requests reached the
mock with the same ID, and the conditional script returned `{ready:true}`.
These tests use no model provider credentials or browser profile.

Live Linux check: `cargo test --locked -p deepseek-code-core --lib
tools::browser::tests::live_owned_blank_page -- --ignored --exact --nocapture`.
The first, headed start returned `DISPLAY_UNAVAILABLE` without starting a
task. Headless start succeeded for new task `3885114622168966`; navigation
and state inspection ran in one batch and returned `about:blank`. Ordinary
`close` succeeded for the same ID. The check did not stop the service or close
the shared browser. No other task, authenticated website, or non-Linux host
was tested.
