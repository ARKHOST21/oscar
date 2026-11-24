//! `execute_code`: a Lua script that calls Oscar's tools, for batching many
//! tool calls (with logic between them) into one step.
//!
//! The script runs in the same sandbox as Lua tools: a fresh VM per call,
//! the safe libraries only, the same instruction and memory limits. It gets:
//! - `tools`: `tools.read_file{path = "x"}` runs a tool and returns its
//!   output as a string, or raises an error carrying the tool's message;
//! - `print`, collected into the result;
//! - `oscar.json.encode` / `oscar.json.decode`.
//!
//! Every call from a script takes the path a direct call takes
//! ([`oscar_core::gate`]): validated against the tool's schema, decided by
//! the same policy, and put to the same approver, so a script can never run
//! what the model could not run directly, and dangerous commands still ask a
//! human. A call that is denied (by policy or by the human) stops the script.
//! `execute_code` and `task` are not callable from a script.
//!
//! Limits: a wall-clock budget (default 300 s; time spent waiting for a human
//! to answer an approval does not count), a cap on tool calls per script
//! (default 50), and a cap on the output returned (default 50 000 bytes).

#![forbid(unsafe_code)]

use async_trait::async_trait;
use mlua::chunk::ChunkMode;
use mlua::{Lua, LuaSerdeExt, Value};
use oscar_core::gate::{authorize, execute};
use oscar_core::{Approver, Tool, ToolCall, ToolContext, ToolError, ToolOutput, ToolSpec, Toolbox};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default wall-clock budget for one script.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);
/// Default number of tool calls one script may make.
pub const DEFAULT_MAX_TOOL_CALLS: usize = 50;
/// Default size of the output handed back, in bytes.
pub const DEFAULT_OUTPUT_LIMIT: usize = 50_000;
/// Tools a script may not call: a script cannot start another script or a
/// helper agent.
pub const NOT_FROM_SCRIPTS: [&str; 2] = ["execute_code", "task"];

/// The Lua side of `tools`: unknown names fail with the list of known ones,
/// and a call returns the output or raises the message at the script's line.
const PRELUDE: &str = r#"
local call, names, refused = ...
local available = table.concat(names, ", ")
local known = {}
for _, name in ipairs(names) do known[name] = true end
tools = setmetatable({}, {
  __index = function(_, name)
    if refused[name] then
      error("'" .. tostring(name) .. "' cannot be called from a script", 2)
    end
    if not known[name] then
      error("no tool named '" .. tostring(name) .. "' (available: " .. available .. ")", 2)
    end
    return function(args)
      local ok, out = call(name, args)
      if ok then return out end
      error(out, 2)
    end
  end,
  __newindex = function() error("tools is read-only", 2) end,
})
"#;

pub struct ExecuteCode {
    /// The tools scripts may call. Must not contain this tool or `task`;
    /// both are refused by name in any case.
    toolbox: Arc<dyn Toolbox>,
    approver: Arc<dyn Approver>,
    timeout: Duration,
    max_tool_calls: usize,
    output_limit: usize,
}

impl ExecuteCode {
    pub fn new(toolbox: Arc<dyn Toolbox>, approver: Arc<dyn Approver>) -> Self {
        Self {
            toolbox,
            approver,
            timeout: DEFAULT_TIMEOUT,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
            output_limit: DEFAULT_OUTPUT_LIMIT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_max_tool_calls(mut self, limit: usize) -> Self {
        self.max_tool_calls = limit;
        self
    }

    pub fn with_output_limit(mut self, bytes: usize) -> Self {
        self.output_limit = bytes.max(64);
        self
    }

    /// Names a script can call, sorted.
    fn callable(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .toolbox
            .specs()
            .into_iter()
            .map(|s| s.name)
            .filter(|n| !NOT_FROM_SCRIPTS.contains(&n.as_str()))
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

/// Wall-clock budget that does not count time spent waiting for a human.
struct Clock {
    start: Instant,
    budget: Duration,
    /// Nanoseconds spent in approvals.
    waited: AtomicU64,
}

impl Clock {
    fn used(&self) -> Duration {
        self.start
            .elapsed()
            .saturating_sub(Duration::from_nanos(self.waited.load(Ordering::Relaxed)))
    }

    fn remaining(&self) -> Duration {
        self.budget.saturating_sub(self.used())
    }

    fn expired(&self) -> bool {
        self.used() >= self.budget
    }

    fn exclude(&self, waited: Duration) {
        self.waited
            .fetch_add(waited.as_nanos() as u64, Ordering::Relaxed);
    }
}

/// What one script run shares between the VM and its tool calls.
struct Run {
    toolbox: Arc<dyn Toolbox>,
    approver: Arc<dyn Approver>,
    ctx: ToolContext,
    runtime: tokio::runtime::Handle,
    clock: Clock,
    calls: AtomicUsize,
    max_calls: usize,
    timed_out: AtomicBool,
    /// Set when a call was denied: the script is stopped.
    denied: Mutex<Option<String>>,
    output: Mutex<Output>,
}

impl Run {
    fn timeout_message(&self) -> String {
        let budget = self.clock.budget;
        if budget >= Duration::from_secs(1) {
            format!("script timed out after {}s", budget.as_secs())
        } else {
            format!("script timed out after {}ms", budget.as_millis())
        }
    }

    /// Why the script must stop now, if it must.
    fn stop_reason(&self) -> Option<String> {
        if let Some(reason) = self.denied.lock().ok().and_then(|d| d.clone()) {
            return Some(format!("script stopped: {reason}"));
        }
        if self.clock.expired() {
            self.timed_out.store(true, Ordering::Relaxed);
            return Some(self.timeout_message());
        }
        None
    }

    /// One tool call from the script: `Ok(output)` or `Err(message)`.
    fn call(&self, name: &str, arguments: serde_json::Value) -> Result<String, String> {
        if NOT_FROM_SCRIPTS.contains(&name) {
            return Err(format!("'{name}' cannot be called from a script"));
        }
        if let Some(reason) = self.stop_reason() {
            return Err(reason);
        }
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        if n >= self.max_calls {
            return Err(format!(
                "tool call limit reached: a script may make at most {} tool calls",
                self.max_calls
            ));
        }
        let call = ToolCall {
            id: format!("script-{}", n + 1),
            name: name.to_string(),
            arguments,
        };

        // The same validation, gate and approver as a direct call. Time a
        // human spends deciding is not charged to the script.
        let asked = Instant::now();
        let cleared = self.runtime.block_on(authorize(
            self.toolbox.as_ref(),
            self.approver.as_ref(),
            &call,
            &self.ctx,
        ));
        self.clock.exclude(asked.elapsed());
        if let Err(rejection) = cleared {
            if rejection.is_denial()
                && let Ok(mut denied) = self.denied.lock()
            {
                *denied = Some(rejection.message.clone());
            }
            return Err(rejection.message);
        }

        let remaining = self.clock.remaining();
        let ran = self.runtime.block_on(async {
            tokio::time::timeout(remaining, execute(self.toolbox.as_ref(), &call, &self.ctx)).await
        });
        match ran {
            Err(_) => {
                self.timed_out.store(true, Ordering::Relaxed);
                Err(format!(
                    "{}: {name} was still running",
                    self.timeout_message()
                ))
            }
            Ok((content, true)) => Ok(content),
            Ok((content, false)) => Err(content),
        }
    }
}

/// Printed output, bounded in memory however much is printed: the first
/// lines (up to 2/5 of the limit) and a rolling window of the last ones (up
/// to 3/5); what falls between is only counted.
struct Output {
    head: String,
    head_cap: usize,
    tail: std::collections::VecDeque<String>,
    tail_bytes: usize,
    tail_cap: usize,
    total: usize,
    dropped: usize,
}

impl Output {
    fn new(limit: usize) -> Self {
        Self {
            head: String::new(),
            head_cap: limit * 2 / 5,
            tail: Default::default(),
            tail_bytes: 0,
            tail_cap: limit - limit * 2 / 5,
            total: 0,
            dropped: 0,
        }
    }

    fn push(&mut self, line: &str) {
        let entry = format!("{line}\n");
        self.total += entry.len();
        if self.tail.is_empty() && self.head.len() + entry.len() <= self.head_cap {
            self.head.push_str(&entry);
            return;
        }
        self.tail_bytes += entry.len();
        self.tail.push_back(entry);
        while self.tail_bytes > self.tail_cap && self.tail.len() > 1 {
            let gone = self.tail.pop_front().unwrap_or_default();
            self.tail_bytes -= gone.len();
            self.dropped += gone.len();
        }
    }

    /// The text, and whether some of it was left out (with a note saying
    /// how much, between the head and the tail).
    fn finish(self) -> (String, bool) {
        let mut tail: String = self.tail.into_iter().collect();
        if self.dropped == 0 && tail.len() <= self.tail_cap {
            return (self.head + &tail, false);
        }
        // One line longer than the whole tail window keeps its end.
        if tail.len() > self.tail_cap {
            tail = tail[ceil_boundary(&tail, tail.len() - self.tail_cap)..].to_string();
        }
        let omitted = self.total - self.head.len() - tail.len();
        (
            format!(
                "{}… [{omitted} of {} bytes of output left out] …\n{tail}",
                self.head, self.total
            ),
            true,
        )
    }
}

fn ceil_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Text for a printed or returned Lua value.
fn show(lua: &Lua, value: &Value) -> String {
    match value {
        Value::Nil => "nil".into(),
        Value::String(s) => s.to_string_lossy(),
        Value::Integer(i) => i.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Table(_) => lua
            .from_value::<serde_json::Value>(value.clone())
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "<table>".into()),
        other => format!("<{}>", other.type_name()),
    }
}

/// Run `code` in a fresh sandbox. Blocking: call on a blocking thread.
/// `Ok(())` when the script finished, `Err(message)` when it raised.
fn run_script(code: &str, run: &Arc<Run>, names: Vec<String>) -> Result<(), String> {
    let stop: super::StopCheck = {
        let run = run.clone();
        Box::new(move || run.stop_reason())
    };
    let lua = super::sandbox_with(Some(stop))?;
    let err = |e: mlua::Error| super::lua_message(&e);

    let oscar = lua.create_table().map_err(err)?;
    oscar.set("json", super::json_table(&lua)?).map_err(err)?;
    lua.globals().set("oscar", oscar).map_err(err)?;

    let printer = run.clone();
    lua.globals()
        .set(
            "print",
            lua.create_function(move |lua, parts: mlua::Variadic<Value>| {
                let line: Vec<String> = parts.iter().map(|v| show(lua, v)).collect();
                if let Ok(mut output) = printer.output.lock() {
                    output.push(&line.join("\t"));
                }
                Ok(())
            })
            .map_err(err)?,
        )
        .map_err(err)?;

    let caller = run.clone();
    let call = lua
        .create_function(move |lua, (name, args): (String, Value)| {
            let arguments = match args {
                Value::Nil => json!({}),
                Value::Table(_) => match lua.from_value::<serde_json::Value>(args) {
                    // An empty Lua table reads as an empty list.
                    Ok(serde_json::Value::Array(a)) if a.is_empty() => json!({}),
                    Ok(value) => value,
                    Err(e) => {
                        return Ok((false, format!("{name}: arguments are not JSON: {e}")));
                    }
                },
                other => {
                    return Ok((
                        false,
                        format!(
                            "{name}: arguments must be a table, like tools.{name}{{key = value}}, not a {}",
                            other.type_name()
                        ),
                    ));
                }
            };
            Ok(match caller.call(&name, arguments) {
                Ok(out) => (true, out),
                Err(message) => (false, message),
            })
        })
        .map_err(err)?;
    let refused = lua.create_table().map_err(err)?;
    for name in NOT_FROM_SCRIPTS {
        refused.set(name, true).map_err(err)?;
    }
    lua.load(PRELUDE)
        .set_name("=prelude")
        .set_mode(ChunkMode::Text)
        .call::<()>((call, names, refused))
        .map_err(err)?;

    let result: mlua::MultiValue = lua
        .load(code)
        .set_name("=script")
        .set_mode(ChunkMode::Text)
        .eval()
        .map_err(err)?;
    let returned: Vec<String> = result
        .iter()
        .filter(|v| !v.is_nil())
        .map(|v| show(&lua, v))
        .collect();
    if !returned.is_empty()
        && let Ok(mut output) = run.output.lock()
    {
        output.push(&returned.join("\t"));
    }
    Ok(())
}

#[async_trait]
impl Tool for ExecuteCode {
    fn spec(&self) -> ToolSpec {
        let names = self.callable();
        ToolSpec {
            name: "execute_code".into(),
            description: format!(
                "Run a Lua 5.4 script that calls tools, to batch many tool calls with logic \
                 between them in one step: loops over files or pages, filtering large output \
                 before it reaches you, retries. Use direct calls for a single call, or when \
                 you need to read a result in full. In the script, `tools.<name>{{...}}` runs \
                 a tool and returns its output as a string, or raises an error with its \
                 message (catch with pcall); `print` output and the script's return value \
                 come back to you; `oscar.json.encode`/`decode` handle JSON. Each call is \
                 approved exactly as a direct call would be, and a denied call stops the \
                 script. Fresh VM each time (no state between scripts, no io/os/require). \
                 Limits: {}s, {} tool calls, {} bytes of output. Callable: {}.",
                self.timeout.as_secs(),
                self.max_tool_calls,
                self.output_limit,
                if names.is_empty() {
                    "(none)".to_string()
                } else {
                    names.join(", ")
                }
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "Lua source. Example: for _, f in ipairs({\"a.txt\", \"b.txt\"}) do print(f, #tools.read_file{path = f}) end"
                    }
                },
                "required": ["code"],
                "additionalProperties": false
            }),
            // The script may call tools that ask; each of those is gated
            // again when it runs.
            needs_approval: true,
        }
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let code = args
            .get("code")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArgs {
                tool: "execute_code".into(),
                message: "missing 'code' (Lua source)".into(),
            })?
            .to_string();
        let run = Arc::new(Run {
            toolbox: self.toolbox.clone(),
            approver: self.approver.clone(),
            ctx: ctx.clone(),
            runtime: tokio::runtime::Handle::current(),
            clock: Clock {
                start: Instant::now(),
                budget: self.timeout,
                waited: AtomicU64::new(0),
            },
            calls: AtomicUsize::new(0),
            max_calls: self.max_tool_calls,
            timed_out: AtomicBool::new(false),
            denied: Mutex::new(None),
            output: Mutex::new(Output::new(self.output_limit)),
        });
        let names = self.callable();
        let script = run.clone();
        let outcome = tokio::task::spawn_blocking(move || run_script(&code, &script, names))
            .await
            .map_err(|e| ToolError::Failed(format!("script stopped: {e}")))?;

        let duration = (run.clock.start.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        let calls = run.calls.load(Ordering::Relaxed).min(run.max_calls);
        let denied = run.denied.lock().ok().and_then(|d| d.clone());
        let timed_out = run.timed_out.load(Ordering::Relaxed);
        let output = std::mem::replace(
            &mut *run
                .output
                .lock()
                .map_err(|_| ToolError::Failed("output lost".into()))?,
            Output::new(0),
        );
        let (text, truncated) = output.finish();

        let (status, error) = match (&denied, timed_out, outcome) {
            (Some(reason), _, _) => ("denied", Some(format!("{reason}; the script was stopped"))),
            (None, true, _) => ("timeout", Some(run.timeout_message())),
            (None, false, Err(message)) => ("error", Some(message)),
            (None, false, Ok(())) => ("success", None),
        };
        let mut body = json!({
            "status": status,
            "output": text,
            "tool_calls_made": calls,
            "duration_seconds": duration,
        });
        if let Some(error) = error {
            body["error"] = json!(error);
        }
        if truncated {
            body["output_truncated"] = json!(true);
        }
        Ok(if status == "success" {
            ToolOutput::ok(body.to_string())
        } else {
            ToolOutput::error(body.to_string())
        })
    }
}
