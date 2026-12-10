//! Persistent QuickJS REPL session running on a dedicated worker thread.
//!
//! Preserves top-level bindings across `eval` calls until `reset()` is invoked
//! or an evaluation times out / is cancelled (in which case the VM is torn down
//! and rebuilt cleanly).

use crate::{Cancellation, ToolCallHandler, ToolScriptError, ToolScriptLimits};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

use crate::boundary::js_to_json;
use crate::host::HostState;
use rquickjs::context::EvalOptions;
use rquickjs::convert::Coerced;
use rquickjs::prelude::{Async, Func};
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, CaughtError, Ctx, Promise, Value as JsValue};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Result of a single REPL evaluation.
#[derive(Clone, Debug)]
pub struct ReplOutcome {
    /// Optional explicit return value from the evaluated snippet.
    pub value: Value,
    /// Explicit text written via `nodeRepl.write(...)` / `log(...)` / `console.log(...)`.
    pub output: Vec<String>,
    /// Number of host tool calls made during this evaluation.
    pub tool_calls: u64,
    /// True if the VM had been freshly initialized or reset before this eval.
    pub fresh_vm: bool,
}

enum ReplCommand {
    Eval {
        source: String,
        timeout: Option<Duration>,
        cancellation: Cancellation,
        reply: oneshot::Sender<Result<ReplOutcome, ToolScriptError>>,
    },
    Reset {
        reply: oneshot::Sender<Result<(), ToolScriptError>>,
    },
}

/// Thread-safe handle to a persistent QuickJS REPL worker.
#[derive(Clone)]
pub struct ReplSession {
        tx: mpsc::Sender<ReplCommand>,
}

impl ReplSession {
    /// Spawns a new persistent QuickJS REPL session with an optional extra JS prelude
    /// (evaluated on every fresh VM initialization, e.g. to bind `cua.*` helpers).
    pub fn new(
        handler: Arc<dyn ToolCallHandler>,
        limits: ToolScriptLimits,
        extra_prelude: Option<String>,
    ) -> Result<Self, ToolScriptError> {
        limits.validate()?;
        {
            let (tx, rx) = mpsc::channel::<ReplCommand>(16);
            std::thread::Builder::new()
                .name("toolscript-repl".to_string())
                .stack_size(16 * 1024 * 1024)
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("toolscript repl runtime");
                    let local = tokio::task::LocalSet::new();
                    local.block_on(&rt, repl_worker_loop(rx, handler, limits, extra_prelude));
                })
                .map_err(|e| ToolScriptError::Engine {
                    message: format!("failed to spawn toolscript repl thread: {e}"),
                })?;
            Ok(Self { tx })
        }
    }

    pub async fn eval(
        &self,
        source: impl Into<String>,
        timeout: Option<Duration>,
        cancellation: Cancellation,
    ) -> Result<ReplOutcome, ToolScriptError> {
        {
            let (reply_tx, reply_rx) = oneshot::channel();
            self.tx
                .send(ReplCommand::Eval {
                    source: source.into(),
                    timeout,
                    cancellation,
                    reply: reply_tx,
                })
                .await
                .map_err(|_| ToolScriptError::Engine {
                    message: "toolscript repl worker is closed".into(),
                })?;
            reply_rx.await.map_err(|_| ToolScriptError::Engine {
                message: "toolscript repl worker dropped reply".into(),
            })?
        }
    }

    pub async fn reset(&self) -> Result<(), ToolScriptError> {
        {
            let (reply_tx, reply_rx) = oneshot::channel();
            self.tx
                .send(ReplCommand::Reset { reply: reply_tx })
                .await
                .map_err(|_| ToolScriptError::Engine {
                    message: "toolscript repl worker is closed".into(),
                })?;
            reply_rx.await.map_err(|_| ToolScriptError::Engine {
                message: "toolscript repl worker dropped reply".into(),
            })?
        }
    }
}

const REPL_PRELUDE_JS: &str = r#"
(() => {
  const parse = JSON.parse;
  const rawCall = __repl_host_call;
  const rawWrite = __repl_host_write;
  delete globalThis.__repl_host_call;
  delete globalThis.__repl_host_write;

  async function callTool(name, args) {
    if (typeof name !== 'string' || name.length === 0) {
      throw new Error('tools.call requires a non-empty tool name');
    }
    const replyText = await rawCall(name, args === undefined ? {} : args);
    const reply = parse(replyText);
    if (reply && reply.ok === true) {
      return reply.value;
    }
    const info = (reply && reply.error) || {};
    const err = new Error(info.message || 'tool call failed');
    err.code = info.code || 'tool_error';
    if (info.details !== undefined) err.details = info.details;
    throw err;
  }

  function formatPart(v) {
    if (typeof v === 'string') return v;
    if (v === undefined) return 'undefined';
    try { return JSON.stringify(v); } catch (_) { return String(v); }
  }

  function write(...parts) {
    rawWrite(parts.map(formatPart).join(' '));
  }

  globalThis.tools = Object.freeze({ call: callTool });
  globalThis.nodeRepl = Object.freeze({ write });
  globalThis.log = write;
  globalThis.console = Object.freeze({
    log: write,
    info: write,
    warn: write,
    error: write,
    debug: write,
  });
})();
"#;

struct SharedEvalState {
    host: Mutex<Option<Arc<HostState>>>,
    output: Mutex<Vec<String>>,
    max_log_bytes: usize,
    log_bytes: Mutex<usize>,
    interrupt_flag: AtomicBool,
    deadline: Mutex<Option<Instant>>,
    cancellation: Mutex<Cancellation>,
}

impl SharedEvalState {
    fn new(max_log_bytes: usize) -> Self {
        Self {
            host: Mutex::new(None),
            output: Mutex::new(Vec::new()),
            max_log_bytes,
            log_bytes: Mutex::new(0),
            interrupt_flag: AtomicBool::new(false),
            deadline: Mutex::new(None),
            cancellation: Mutex::new(Cancellation::new()),
        }
    }

    fn begin_eval(&self, host: Arc<HostState>, deadline: Instant, cancellation: Cancellation) {
        *self.host.lock().unwrap() = Some(host);
        self.output.lock().unwrap().clear();
        *self.log_bytes.lock().unwrap() = 0;
        *self.deadline.lock().unwrap() = Some(deadline);
        *self.cancellation.lock().unwrap() = cancellation;
        self.interrupt_flag.store(false, Ordering::SeqCst);
    }

    fn end_eval(&self) -> (Vec<String>, u64) {
        *self.deadline.lock().unwrap() = None;
        let host = self.host.lock().unwrap().take();
        let calls = host
            .map(|h| h.calls_started.load(Ordering::SeqCst))
            .unwrap_or(0);
        let out = std::mem::take(&mut *self.output.lock().unwrap());
        (out, calls)
    }

    fn should_interrupt(&self) -> bool {
        if self.interrupt_flag.load(Ordering::Relaxed) {
            return true;
        }
        if self.cancellation.lock().unwrap().is_cancelled() {
            return true;
        }
        if let Some(dl) = *self.deadline.lock().unwrap() {
            if Instant::now() >= dl {
                return true;
            }
        }
        false
    }
}

struct LiveVm {
    _runtime: AsyncRuntime,
    context: AsyncContext,
    shared: Arc<SharedEvalState>,
}

async fn build_vm(
    limits: &ToolScriptLimits,
    extra_prelude: Option<&str>,
) -> Result<LiveVm, ToolScriptError> {
    let runtime = AsyncRuntime::new().map_err(|e| ToolScriptError::Engine {
        message: format!("cannot create QuickJS repl runtime: {e}"),
    })?;
    runtime.set_memory_limit(limits.memory_limit_bytes).await;
    runtime
        .set_max_stack_size(limits.max_stack_size_bytes)
        .await;
    runtime
        .set_gc_threshold((limits.memory_limit_bytes / 4).max(1024 * 1024))
        .await;

    let shared = Arc::new(SharedEvalState::new(limits.max_log_bytes));
    let interrupt_shared = shared.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || interrupt_shared.should_interrupt())))
        .await;

    let context = AsyncContext::full(&runtime)
        .await
        .map_err(|e| ToolScriptError::Engine {
            message: format!("cannot create QuickJS repl context: {e}"),
        })?;

    let shared_for_init = shared.clone();
    let max_depth = limits.max_boundary_depth;
    let max_args_bytes = limits.max_args_bytes;
    let extra = extra_prelude.map(ToOwned::to_owned);

    context
        .with(|ctx| -> Result<(), ToolScriptError> {
            let globals = ctx.globals();

            let call_shared = shared_for_init.clone();
            let host_call = Func::new(Async(move |name: Coerced<String>, js_args: JsValue<'_>| {
                let name = name.0;
                let parsed = {
                    let ctx = js_args.ctx().clone();
                    ctx.eval::<JsValue<'_>, _>("Object.prototype")
                        .map_err(|e| format!("Object.prototype lookup failed: {e}"))
                        .and_then(|proto| {
                            js_to_json(js_args, &proto, max_depth, max_args_bytes)
                                .map_err(|e| format!("{e:?}"))
                        })
                };
                let host = call_shared.host.lock().unwrap().clone();
                async move {
                    let Some(host) = host else {
                        return serde_json::json!({
                            "ok": false,
                            "error": { "code": "no_active_eval", "message": "no active REPL evaluation" }
                        })
                        .to_string();
                    };
                    match parsed {
                        Ok(args) => host.host_call(name, args).await,
                        Err(err) => serde_json::json!({
                            "ok": false,
                            "error": { "code": "invalid_args", "message": err }
                        })
                        .to_string(),
                    }
                }
            }));
            globals
                .set("__repl_host_call", host_call)
                .map_err(|e| ToolScriptError::Engine {
                    message: format!("failed to bind __repl_host_call: {e}"),
                })?;

            let write_shared = shared_for_init.clone();
            let host_write = Func::new(move |text: Coerced<String>| {
                let line = text.0;
                let mut bytes = write_shared.log_bytes.lock().unwrap();
                let next = bytes.saturating_add(line.len());
                if next <= write_shared.max_log_bytes {
                    *bytes = next;
                    write_shared.output.lock().unwrap().push(line);
                }
            });
            globals
                .set("__repl_host_write", host_write)
                .map_err(|e| ToolScriptError::Engine {
                    message: format!("failed to bind __repl_host_write: {e}"),
                })?;

            eval_script_checked(&ctx, REPL_PRELUDE_JS, "repl-prelude.js")?;
            if let Some(extra_js) = extra.as_deref() {
                eval_script_checked(&ctx, extra_js, "repl-extra-prelude.js")?;
            }
            Ok(())
        })
        .await?;

    Ok(LiveVm {
        _runtime: runtime,
        context,
        shared,
    })
}

fn eval_script_checked<'js>(
    ctx: &Ctx<'js>,
    source: &str,
    filename: &str,
) -> Result<(), ToolScriptError> {
    let mut options = EvalOptions::default();
    options.filename = Some(filename.to_string());
    ctx.eval_with_options::<JsValue<'js>, _>(source, options)
        .catch(ctx)
        .map(|_| ())
        .map_err(|err| format_caught_error(err))
}

fn format_caught_error(err: CaughtError<'_>) -> ToolScriptError {
    match err {
        CaughtError::Exception(ex) => ToolScriptError::Script {
            message: ex.message().unwrap_or_else(|| ex.to_string()),
            name: "Error".to_string(),
            stack: ex.stack(),
            code: None,
            tool: None,
            call_id: None,
        },
        CaughtError::Value(v) => ToolScriptError::Script {
            message: format!("{v:?}"),
            name: "Error".to_string(),
            stack: None,
            code: None,
            tool: None,
            call_id: None,
        },
        CaughtError::Error(e) => ToolScriptError::Engine {
            message: e.to_string(),
        },
    }
}

/// Promotes top-level `var name = ...` / `let name = ...` / `const name = ...`
/// declarations onto `globalThis` so bindings persist across sequential async
/// REPL calls. "Top level" means outside any bracket, so several declarations
/// on one line (`var a = 1; var b = 2;`) all persist, while a `for (let i = 0;`
/// or a declaration inside a block stays local. Strings, template literals,
/// comments and regular expression literals are skipped.
fn hoist_top_level_bindings(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len() + 64);
    let mut copied = 0;
    let mut depth = 0usize;
    // The last significant byte outside strings and comments, to tell a
    // regular expression from a division.
    let mut previous: Option<u8> = None;
    let mut previous_word = String::new();
    let mut index = 0;
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b'\'' | b'"' | b'`' => {
                index += 1;
                while index < bytes.len() && bytes[index] != byte {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                index += 1;
                previous = Some(byte);
                previous_word.clear();
                continue;
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                continue;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index += 2;
                continue;
            }
            b'/' if previous.is_none_or(|p| b"(,=:[!&|?{};+-*%<>~^".contains(&p))
                || matches!(
                    previous_word.as_str(),
                    "return" | "typeof" | "case" | "in" | "of"
                ) =>
            {
                index += 1;
                let mut class = false;
                while index < bytes.len() && bytes[index] != b'\n' {
                    match bytes[index] {
                        b'\\' => index += 1,
                        b'[' => class = true,
                        b']' => class = false,
                        b'/' if !class => break,
                        _ => {}
                    }
                    index += 1;
                }
                index += 1;
                while index < bytes.len() && ident(bytes[index]) {
                    index += 1;
                }
                previous = Some(b'/');
                previous_word.clear();
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ if ident(byte) => {
                let begin = index;
                while index < bytes.len() && ident(bytes[index]) {
                    index += 1;
                }
                let word = &source[begin..index];
                let after_dot = begin > 0 && bytes[begin - 1] == b'.';
                if depth == 0 && !after_dot && matches!(word, "var" | "let" | "const") {
                    let rest = &source[index..];
                    let name_start = index + (rest.len() - rest.trim_start().len());
                    let mut name_end = name_start;
                    while name_end < bytes.len() && ident(bytes[name_end]) {
                        name_end += 1;
                    }
                    let after = source[name_end..].trim_start();
                    if name_end > name_start
                        && !bytes[name_start].is_ascii_digit()
                        && after.starts_with('=')
                        && !after.starts_with("==")
                    {
                        out.push_str(&source[copied..begin]);
                        out.push_str("globalThis.");
                        out.push_str(&source[name_start..name_end]);
                        copied = name_end;
                        index = name_end;
                        previous = Some(b'a');
                        previous_word.clear();
                        continue;
                    }
                }
                previous = Some(b'a');
                previous_word = word.to_owned();
                continue;
            }
            _ => {}
        }
        if !byte.is_ascii_whitespace() {
            previous = Some(byte);
            previous_word.clear();
        }
        index += 1;
    }
    out.push_str(&source[copied.min(source.len())..]);
    out.push('\n');
    out
}

#[cfg(test)]
mod hoist_tests {
    use super::hoist_top_level_bindings as hoist;

    #[test]
    fn every_top_level_declaration_on_a_line_is_hoisted() {
        assert_eq!(
            hoist("var a=1; var b = a+1; const c=await f(); nodeRepl.write(c);"),
            "globalThis.a=1; globalThis.b = a+1; globalThis.c=await f(); nodeRepl.write(c);\n"
        );
        assert_eq!(
            hoist("  let x = 2\nvar y = x"),
            "  globalThis.x = 2\nglobalThis.y = x\n"
        );
    }

    #[test]
    fn nested_quoted_and_commented_declarations_stay_local() {
        let source = "for (let i = 0; i < 2; i++) { var inner = i; }\nvar s = 'var q = 1; {'; // var c = 1\n/* var d = 2 */ var e = `var t = ${1}`;\nvar r = s.replace(/'|\\//g, ''); var after = 1;\nobj.var = 3; var n == 1;";
        let hoisted = hoist(source);
        for local in [
            "let i = 0",
            "var inner = i",
            "'var q = 1; {'",
            "// var c = 1",
            "/* var d = 2 */",
            "`var t = ${1}`",
            "obj.var = 3",
            "var n == 1",
        ] {
            assert!(hoisted.contains(local), "{local} changed:\n{hoisted}");
        }
        for global in [
            "globalThis.s = ",
            "globalThis.e = ",
            "globalThis.r = ",
            "globalThis.after = 1",
        ] {
            assert!(hoisted.contains(global), "{global} missing:\n{hoisted}");
        }
    }
}

async fn repl_worker_loop(
    mut rx: mpsc::Receiver<ReplCommand>,
    handler: Arc<dyn ToolCallHandler>,
    limits: ToolScriptLimits,
    extra_prelude: Option<String>,
) {
    let mut vm: Option<LiveVm> = None;

    while let Some(cmd) = rx.recv().await {
        match cmd {
            ReplCommand::Reset { reply } => {
                vm = None;
                let _ = reply.send(Ok(()));
            }
            ReplCommand::Eval {
                source,
                timeout,
                cancellation,
                reply,
            } => {
                if source.len() > limits.max_source_bytes {
                    let _ = reply.send(Err(ToolScriptError::SourceTooLarge {
                        limit: limits.max_source_bytes,
                        actual: source.len(),
                    }));
                    continue;
                }
                if cancellation.is_cancelled() {
                    let _ = reply.send(Err(ToolScriptError::Cancelled));
                    continue;
                }

                let fresh_vm = vm.is_none();
                if vm.is_none() {
                    match build_vm(&limits, extra_prelude.as_deref()).await {
                        Ok(new_vm) => vm = Some(new_vm),
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            continue;
                        }
                    }
                }

                let effective_timeout = timeout
                    .map(|t| t.min(limits.execution_timeout))
                    .unwrap_or(limits.execution_timeout);
                let started = Instant::now();
                let deadline = started + effective_timeout;
                let host = Arc::new(HostState::new(
                    handler.clone(),
                    limits.clone(),
                    cancellation.clone(),
                    started,
                ));

                let hoisted = hoist_top_level_bindings(&source);
                let wrapped = format!("(async () => {{\n{hoisted}\n}})()");
                let max_depth = limits.max_boundary_depth;
                let max_result_bytes = limits.max_script_result_bytes;

                let live = vm.as_ref().unwrap();
                live.shared.begin_eval(host, deadline, cancellation.clone());

                let eval_fut = live.context.async_with(async |ctx| {
                    let mut opts = EvalOptions::default();
                    opts.filename = Some("repl-eval.js".to_string());
                    let promise = ctx
                        .eval_with_options::<Promise, _>(wrapped, opts)
                        .catch(&ctx)
                        .map_err(format_caught_error)?;
                    let resolved: JsValue<'_> = promise
                        .into_future::<JsValue<'_>>()
                        .await
                        .catch(&ctx)
                        .map_err(format_caught_error)?;
                    if resolved.is_undefined() {
                        Ok(Value::Null)
                    } else {
                        let proto = ctx.eval::<JsValue<'_>, _>("Object.prototype").map_err(|e| {
                            ToolScriptError::Engine {
                                message: format!("Object.prototype lookup failed: {e}"),
                            }
                        })?;
                        js_to_json(resolved, &proto, max_depth, max_result_bytes).map_err(|e| {
                            ToolScriptError::Script {
                                message: format!("invalid return value: {e:?}"),
                                name: "TypeError".to_string(),
                                stack: None,
                                code: Some("invalid_result".to_string()),
                                tool: None,
                                call_id: None,
                            }
                        })
                    }
                });

                let eval_result = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => Err(ToolScriptError::Cancelled),
                    timed = tokio::time::timeout(effective_timeout, eval_fut) => match timed {
                        Ok(r) => r,
                        Err(_) => Err(ToolScriptError::Timeout(effective_timeout)),
                    }
                };

                let (output, tool_calls) = live.shared.end_eval();

                match eval_result {
                    Ok(value) => {
                        let _ = reply.send(Ok(ReplOutcome {
                            value,
                            output,
                            tool_calls,
                            fresh_vm,
                        }));
                    }
                    Err(err) => {
                        let mapped_err = if cancellation.is_cancelled() {
                            ToolScriptError::Cancelled
                        } else if Instant::now() >= deadline {
                            ToolScriptError::Timeout(effective_timeout)
                        } else {
                            err
                        };
                        // Reset VM on timeout or cancellation so subsequent calls start clean.
                        if matches!(
                            mapped_err,
                            ToolScriptError::Timeout(_) | ToolScriptError::Cancelled
                        ) {
                            live.shared.interrupt_flag.store(true, Ordering::SeqCst);
                            vm = None;
                        }
                        let _ = reply.send(Err(mapped_err));
                    }
                }
            }
        }
    }
    drop(vm);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ToolCallError, ToolCallRequest};
    use serde_json::json;

    struct EchoHandler;

    #[async_trait::async_trait]
    impl ToolCallHandler for EchoHandler {
        async fn call(
            &self,
            request: ToolCallRequest,
            _cancellation: Cancellation,
        ) -> Result<Value, ToolCallError> {
            Ok(json!({ "echo_tool": request.name, "echo_args": request.args }))
        }
    }

    #[tokio::test]
    async fn repl_persists_bindings_and_resets_cleanly() {
        let session = ReplSession::new(Arc::new(EchoHandler), ToolScriptLimits::default(), None)
            .expect("spawn repl");

        let first = session
            .eval(
                "var answer = 6 * 7; nodeRepl.write(String(answer)); return answer;",
                None,
                Cancellation::new(),
            )
            .await
            .unwrap();
        assert!(first.fresh_vm);
        assert_eq!(first.value, json!(42));
        assert_eq!(first.output, vec!["42"]);

        let second = session
            .eval(
                "var next = answer + 8; nodeRepl.write(next); return next;",
                None,
                Cancellation::new(),
            )
            .await
            .unwrap();
        assert!(!second.fresh_vm);
        assert_eq!(second.value, json!(50));
        assert_eq!(second.output, vec!["50"]);

        // Every declaration of a one-line script persists, not just the first.
        session
            .eval(
                "var head = 1; var tail = head + 1;",
                None,
                Cancellation::new(),
            )
            .await
            .unwrap();
        let tail = session
            .eval("return tail;", None, Cancellation::new())
            .await
            .unwrap();
        assert_eq!(tail.value, json!(2));

        session.reset().await.unwrap();
        let after_reset = session
            .eval(
                "return typeof answer;",
                None,
                Cancellation::new(),
            )
            .await
            .unwrap();
        assert!(after_reset.fresh_vm);
        assert_eq!(after_reset.value, json!("undefined"));
    }

    #[tokio::test]
    async fn repl_calls_async_host_tools_and_recovers_from_timeout() {
        let mut limits = ToolScriptLimits::default();
        limits.execution_timeout = Duration::from_millis(500);
        limits.call_timeout = Duration::from_millis(250);
        let session = ReplSession::new(Arc::new(EchoHandler), limits, None).unwrap();

        let call_res = session
            .eval(
                "var r = await tools.call('list_apps', { ok: true }); return r.echo_tool;",
                None,
                Cancellation::new(),
            )
            .await
            .unwrap();
        assert_eq!(call_res.value, json!("list_apps"));
        assert_eq!(call_res.tool_calls, 1);

        // Infinite loop must time out and trigger VM rebuild on next eval.
        let timed = session
            .eval("while (true) {}", Some(Duration::from_millis(120)), Cancellation::new())
            .await
            .unwrap_err();
        assert!(matches!(timed, ToolScriptError::Timeout(_)));

        let recovered = session
            .eval("return 1 + 2;", None, Cancellation::new())
            .await
            .unwrap();
        assert!(recovered.fresh_vm);
        assert_eq!(recovered.value, json!(3));
    }
}
