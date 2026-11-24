//! User-authored tools written in Lua 5.4.
//!
//! A tool is one file in `$OSCAR_HOME/tools/` that returns a table:
//!
//! ```lua
//! return {
//!   name = "word_count",
//!   description = "Count the words in a workspace file.",
//!   parameters = { type = "object",
//!                  properties = { path = { type = "string" } },
//!                  required = { "path" } },
//!   capabilities = { "fs.read" },
//!   run = function(args)
//!     local n = 0
//!     for _ in oscar.fs.read(args.path):gmatch("%S+") do n = n + 1 end
//!     return tostring(n)
//!   end,
//! }
//! ```
//!
//! The boundary, stated plainly:
//! - Every call runs in a fresh VM with only `table`, `string`, `math`,
//!   `utf8` and `coroutine`. There is no `io`, `os`, `package`, `debug`,
//!   `require`, `load`, `dofile`, `loadfile` or `string.dump`, and only text
//!   chunks are accepted. A VM has no way to touch the machine on its own.
//! - The host API is a fixed table. `oscar.fs.read`/`oscar.fs.list` exist only
//!   with the `fs.read` capability and `oscar.fs.write` only with `fs.write`;
//!   they resolve paths with the same workspace check as the built-in file
//!   tools (lexical + realpath, symlink-safe) and never write inside `.git`.
//! - A tool that declares `fs.write` needs approval, through the same gate as
//!   every other tool, before its `run` is called.
//! - Each call has an instruction budget and a memory limit; exceeding either
//!   fails the call, not the agent.
//! - The model cannot create tools: `$OSCAR_HOME` is outside the workspace.
//!
//! `exec` and `http` capabilities are not offered yet; a tool asking for them
//! is refused at load. When `exec` arrives it must go through the jail.
//!
//! The same sandbox also runs scripts the model writes, through the
//! `execute_code` tool ([`execute`]): there the script's only reach is the
//! `tools` table, and every call through it is gated like a direct call.

#![forbid(unsafe_code)]

pub mod execute;

pub use execute::ExecuteCode;

use async_trait::async_trait;
use mlua::chunk::ChunkMode;
use mlua::{HookTriggers, Lua, LuaOptions, LuaSerdeExt, StdLib, Table, Value, VmState};
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Instructions one call may execute before it is stopped.
pub const INSTRUCTION_LIMIT: u64 = 50_000_000;
/// Bytes one VM may allocate.
pub const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
/// Largest file `oscar.fs.read` returns and `oscar.fs.write` accepts.
pub const FILE_LIMIT: usize = 1024 * 1024;
/// Largest tool file the loader accepts.
const SOURCE_LIMIT: u64 = 256 * 1024;

const HOOK_STEP: u32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    FsRead,
    FsWrite,
}

impl Capability {
    fn parse(name: &str) -> Result<Self, String> {
        match name {
            "fs.read" => Ok(Self::FsRead),
            "fs.write" => Ok(Self::FsWrite),
            "exec" | "http" => Err(format!("capability '{name}' is not supported yet")),
            other => Err(format!("unknown capability '{other}'")),
        }
    }
}

/// A tool file that could not be loaded, with the reason.
#[derive(Debug, Clone)]
pub struct LoadProblem {
    pub file: PathBuf,
    pub reason: String,
}

/// One loaded Lua tool. The source is captured at load time, so the spec the
/// approval gate saw and the code that runs cannot drift apart mid-session.
#[derive(Debug, Clone)]
pub struct LuaTool {
    spec: ToolSpec,
    source: Arc<str>,
    file: PathBuf,
    capabilities: Vec<Capability>,
    /// Read-only settings the tool sees as `oscar.config` (a plugin's
    /// settings; empty for the user's own tools).
    config: Arc<std::collections::BTreeMap<String, String>>,
}

impl LuaTool {
    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    /// The same tool as part of plugin `plugin`: its description says where
    /// it comes from, and `config` is what it reads as `oscar.config`.
    pub fn for_plugin(
        mut self,
        plugin: &str,
        config: std::collections::BTreeMap<String, String>,
    ) -> Self {
        self.spec.description = format!("(plugin {plugin}) {}", self.spec.description);
        self.config = Arc::new(config);
        self
    }

    /// Load and validate one tool file.
    pub fn load(file: &Path) -> Result<Self, String> {
        let meta = std::fs::metadata(file).map_err(|e| e.to_string())?;
        if meta.len() > SOURCE_LIMIT {
            return Err(format!("larger than {SOURCE_LIMIT} bytes"));
        }
        let source = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        Self::parse(file, &source)
    }

    /// Validate a tool's source without reading a file (`file` names it in
    /// messages): what an installer checks before anything is written.
    pub fn parse(file: &Path, source: &str) -> Result<Self, String> {
        if source.len() as u64 > SOURCE_LIMIT {
            return Err(format!("larger than {SOURCE_LIMIT} bytes"));
        }
        let chunk_name = chunk_name(file);
        let lua = sandbox(&[])?;
        let def: Table = lua
            .load(source)
            .set_name(&chunk_name)
            .set_mode(ChunkMode::Text)
            .eval()
            .map_err(|e| lua_message(&e))?;

        let name: String = def
            .get::<Option<String>>("name")
            .map_err(|_| "`name` must be a string".to_string())?
            .ok_or("missing `name`")?;
        if !valid_name(&name) {
            return Err(format!(
                "name '{name}' must be 1-64 characters of a-z, 0-9 and _, starting with a letter"
            ));
        }
        let description: String = def
            .get::<Option<String>>("description")
            .map_err(|_| "`description` must be a string".to_string())?
            .filter(|d| !d.trim().is_empty())
            .ok_or("missing `description`")?;
        let parameters: serde_json::Value = match def.get::<Value>("parameters") {
            Ok(Value::Nil) => serde_json::json!({"type": "object", "properties": {}}),
            Ok(Value::Table(t)) => lua
                .from_value(Value::Table(t))
                .map_err(|e| format!("`parameters` is not a JSON schema: {e}"))?,
            _ => return Err("`parameters` must be a table".into()),
        };
        if parameters.get("type").and_then(|t| t.as_str()) != Some("object") {
            return Err("`parameters.type` must be \"object\"".into());
        }
        let capabilities = match def.get::<Value>("capabilities") {
            Ok(Value::Nil) => Vec::new(),
            Ok(Value::Table(t)) => {
                let mut caps = Vec::new();
                for item in t.sequence_values::<String>() {
                    let item = item.map_err(|_| "`capabilities` must be a list of strings")?;
                    let cap = Capability::parse(&item)?;
                    if !caps.contains(&cap) {
                        caps.push(cap);
                    }
                }
                caps
            }
            _ => return Err("`capabilities` must be a list".into()),
        };
        match def.get::<Value>("run") {
            Ok(Value::Function(_)) => {}
            _ => return Err("missing `run` function".into()),
        }

        let needs_approval = capabilities.contains(&Capability::FsWrite);
        Ok(Self {
            spec: ToolSpec {
                name,
                description,
                parameters,
                needs_approval,
            },
            source: source.into(),
            file: file.to_path_buf(),
            capabilities,
            config: Arc::default(),
        })
    }

    /// Run the tool in a fresh VM. Blocking; call from a blocking thread.
    pub fn call(&self, args: &serde_json::Value, workspace: &Path) -> Result<String, String> {
        let lua = sandbox(&self.capabilities)?;
        let log: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        install_host(&lua, &self.capabilities, workspace, log.clone())?;
        if !self.config.is_empty() {
            let err = |e: mlua::Error| lua_message(&e);
            let oscar: Table = lua.globals().get("oscar").map_err(err)?;
            let config = lua.create_table().map_err(err)?;
            for (key, value) in self.config.iter() {
                config.set(key.as_str(), value.as_str()).map_err(err)?;
            }
            oscar.set("config", config).map_err(err)?;
        }
        let def: Table = lua
            .load(&*self.source)
            .set_name(chunk_name(&self.file))
            .set_mode(ChunkMode::Text)
            .eval()
            .map_err(|e| lua_message(&e))?;
        let run: mlua::Function = def.get("run").map_err(|e| lua_message(&e))?;
        let lua_args = lua
            .to_value(args)
            .map_err(|e| format!("arguments: {}", lua_message(&e)))?;
        let result: Value = run.call(lua_args).map_err(|e| lua_message(&e))?;

        let mut out = match result {
            Value::Nil => String::new(),
            Value::String(s) => s.to_string_lossy(),
            Value::Integer(i) => i.to_string(),
            Value::Number(n) => n.to_string(),
            Value::Boolean(b) => b.to_string(),
            table @ Value::Table(_) => {
                let json: serde_json::Value = lua
                    .from_value(table)
                    .map_err(|e| format!("result is not JSON-encodable: {e}"))?;
                json.to_string()
            }
            other => return Err(format!("`run` returned a {}", other.type_name())),
        };
        let printed = log.lock().map(|l| l.join("\n")).unwrap_or_default();
        if !printed.is_empty() {
            out = if out.is_empty() {
                printed
            } else {
                format!("{printed}\n{out}")
            };
        }
        Ok(out)
    }
}

#[async_trait]
impl Tool for LuaTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let tool = self.clone();
        let workspace = ctx.workspace.clone();
        let result = tokio::task::spawn_blocking(move || tool.call(&args, &workspace))
            .await
            .map_err(|e| ToolError::Failed(format!("lua tool stopped: {e}")))?;
        match result {
            Ok(text) => Ok(ToolOutput::ok(text)),
            Err(message) => Ok(ToolOutput::error(format!(
                "{} failed: {message}",
                self.spec.name
            ))),
        }
    }
}

/// Load every `*.lua` file in `dir`, sorted by file name. Names in `reserved`
/// (built-in tools) and duplicates are refused, never shadowed. A missing
/// directory is not an error.
pub fn load_dir(dir: &Path, reserved: &[String]) -> (Vec<LuaTool>, Vec<LoadProblem>) {
    let mut tools: Vec<LuaTool> = Vec::new();
    let mut problems = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (tools, problems);
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "lua") && p.is_file())
        .collect();
    files.sort();
    for file in files {
        match LuaTool::load(&file) {
            Ok(tool) if reserved.contains(&tool.spec.name) => problems.push(LoadProblem {
                file,
                reason: format!("'{}' is a built-in tool name", tool.spec.name),
            }),
            Ok(tool) if tools.iter().any(|t| t.spec.name == tool.spec.name) => {
                problems.push(LoadProblem {
                    file,
                    reason: format!("'{}' is already defined by another file", tool.spec.name),
                })
            }
            Ok(tool) => tools.push(tool),
            Err(reason) => problems.push(LoadProblem { file, reason }),
        }
    }
    (tools, problems)
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn chunk_name(file: &Path) -> String {
    format!(
        "@{}",
        file.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "tool.lua".into())
    )
}

/// The first line of a Lua error, without mlua's stack traceback.
fn lua_message(e: &mlua::Error) -> String {
    let text = match e {
        mlua::Error::CallbackError { cause, .. } => return lua_message(cause),
        mlua::Error::MemoryError(_) => "memory limit exceeded".to_string(),
        other => other.to_string(),
    };
    text.lines().next().unwrap_or("").trim().to_string()
}

/// A VM with the safe libraries only, the dangerous base functions removed,
/// and the instruction and memory limits set.
fn sandbox(_caps: &[Capability]) -> Result<Lua, String> {
    sandbox_with(None)
}

/// Checked by the instruction hook alongside the budget: `Some(reason)`
/// stops the script with that error (a deadline, a denied call).
pub(crate) type StopCheck = Box<dyn Fn() -> Option<String>>;

/// [`sandbox`], with an extra stop check run every `HOOK_STEP` instructions.
pub(crate) fn sandbox_with(stop: Option<StopCheck>) -> Result<Lua, String> {
    let libs = StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE;
    let lua = Lua::new_with(libs, LuaOptions::default()).map_err(|e| lua_message(&e))?;
    lua.set_memory_limit(MEMORY_LIMIT)
        .map_err(|e| lua_message(&e))?;
    let spent = Arc::new(AtomicU64::new(0));
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(HOOK_STEP),
        move |_lua, _debug| {
            let total =
                spent.fetch_add(u64::from(HOOK_STEP), Ordering::Relaxed) + u64::from(HOOK_STEP);
            if total > INSTRUCTION_LIMIT {
                return Err(mlua::Error::runtime("instruction limit exceeded"));
            }
            match stop.as_ref().and_then(|check| check()) {
                Some(reason) => Err(mlua::Error::runtime(reason)),
                None => Ok(VmState::Continue),
            }
        },
    )
    .map_err(|e| lua_message(&e))?;
    let g = lua.globals();
    for name in [
        "dofile",
        "loadfile",
        "load",
        "require",
        "collectgarbage",
        "print",
    ] {
        g.set(name, Value::Nil).map_err(|e| lua_message(&e))?;
    }
    if let Ok(string) = g.get::<Table>("string") {
        string
            .set("dump", Value::Nil)
            .map_err(|e| lua_message(&e))?;
    }
    Ok(lua)
}

fn install_host(
    lua: &Lua,
    caps: &[Capability],
    workspace: &Path,
    log: Arc<std::sync::Mutex<Vec<String>>>,
) -> Result<(), String> {
    let err = |e: mlua::Error| lua_message(&e);
    let oscar = lua.create_table().map_err(err)?;
    let fs = lua.create_table().map_err(err)?;
    let root = workspace.to_path_buf();

    if caps.contains(&Capability::FsRead) {
        let ws = root.clone();
        fs.set(
            "read",
            lua.create_function(move |_, path: String| {
                let resolved = resolve(&ws, &path)?;
                let meta = std::fs::metadata(&resolved).map_err(io_err(&path))?;
                if meta.len() as usize > FILE_LIMIT {
                    return Err(mlua::Error::runtime(format!(
                        "{path} is larger than {FILE_LIMIT} bytes"
                    )));
                }
                let bytes = std::fs::read(&resolved).map_err(io_err(&path))?;
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            })
            .map_err(err)?,
        )
        .map_err(err)?;
        let ws = root.clone();
        fs.set(
            "list",
            lua.create_function(move |_, path: Option<String>| {
                let path = path.unwrap_or_else(|| ".".into());
                let resolved = resolve(&ws, &path)?;
                let mut names: Vec<String> = std::fs::read_dir(&resolved)
                    .map_err(io_err(&path))?
                    .filter_map(Result::ok)
                    .map(|e| {
                        let mut name = e.file_name().to_string_lossy().into_owned();
                        if e.file_type().is_ok_and(|t| t.is_dir()) {
                            name.push('/');
                        }
                        name
                    })
                    .collect();
                names.sort();
                Ok(names)
            })
            .map_err(err)?,
        )
        .map_err(err)?;
    } else {
        for name in ["read", "list"] {
            fs.set(name, not_granted(lua, "fs.read")?).map_err(err)?;
        }
    }

    if caps.contains(&Capability::FsWrite) {
        let ws = root.clone();
        fs.set(
            "write",
            lua.create_function(move |_, (path, text): (String, mlua::LuaString)| {
                let bytes = text.as_bytes();
                if bytes.len() > FILE_LIMIT {
                    return Err(mlua::Error::runtime(format!(
                        "content is larger than {FILE_LIMIT} bytes"
                    )));
                }
                let resolved = resolve(&ws, &path)?;
                if oscar_tools::has_git_component(&resolved) {
                    return Err(mlua::Error::runtime(
                        "refusing to write inside .git: git configuration is executed by the host",
                    ));
                }
                std::fs::write(&resolved, &bytes[..]).map_err(io_err(&path))?;
                Ok(())
            })
            .map_err(err)?,
        )
        .map_err(err)?;
    } else {
        fs.set("write", not_granted(lua, "fs.write")?)
            .map_err(err)?;
    }
    oscar.set("fs", fs).map_err(err)?;
    oscar.set("json", json_table(lua)?).map_err(err)?;

    // `print` is collected into the tool's output instead of the terminal.
    let print_log = log.clone();
    lua.globals()
        .set(
            "print",
            lua.create_function(move |_, parts: mlua::Variadic<Value>| {
                let line: Vec<String> = parts
                    .iter()
                    .map(|v| match v {
                        Value::String(s) => s.to_string_lossy(),
                        other => format!("{other:?}"),
                    })
                    .collect();
                if let Ok(mut l) = print_log.lock()
                    && l.len() < 1000
                {
                    l.push(line.join("\t"));
                }
                Ok(())
            })
            .map_err(err)?,
        )
        .map_err(err)?;
    lua.globals().set("oscar", oscar).map_err(err)?;
    Ok(())
}

/// `oscar.json`: `encode(value)` and `decode(text)`.
pub(crate) fn json_table(lua: &Lua) -> Result<Table, String> {
    let err = |e: mlua::Error| lua_message(&e);
    let json = lua.create_table().map_err(err)?;
    json.set(
        "encode",
        lua.create_function(|lua, value: Value| {
            let v: serde_json::Value = lua.from_value(value)?;
            Ok(v.to_string())
        })
        .map_err(err)?,
    )
    .map_err(err)?;
    json.set(
        "decode",
        lua.create_function(|lua, text: String| {
            let v: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| mlua::Error::runtime(format!("invalid JSON: {e}")))?;
            lua.to_value(&v)
        })
        .map_err(err)?,
    )
    .map_err(err)?;
    Ok(json)
}

fn resolve(workspace: &Path, path: &str) -> mlua::Result<PathBuf> {
    oscar_tools::resolve_in_workspace(workspace, path)
        .map_err(|e| mlua::Error::runtime(e.to_string()))
}

fn io_err(path: &str) -> impl Fn(std::io::Error) -> mlua::Error + '_ {
    move |e| mlua::Error::runtime(format!("{path}: {e}"))
}

fn not_granted(lua: &Lua, cap: &'static str) -> Result<mlua::Function, String> {
    lua.create_function(move |_, _: mlua::MultiValue| -> mlua::Result<()> {
        Err(mlua::Error::runtime(format!(
            "capability '{cap}' not granted: add it to the tool's `capabilities`"
        )))
    })
    .map_err(|e| lua_message(&e))
}
