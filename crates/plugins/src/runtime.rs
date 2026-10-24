//! The sandbox: one wasmtime engine, a fresh store and instance per call, 256 MB of memory,
//! about 10 s of CPU (fuel) and 30 s of wall time (epochs for running code; host calls that wait,
//! clock sleeps and http-fetch, end by the deadline themselves), WASI linked with no files,
//! network, environment or arguments, and only the host imports the manifest declares.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Ctx};
use wasmtime::component::{Component, HasSelf, Linker, Resource, ResourceTable};
use wasmtime::{Config, Engine, Store, Trap};
use wasmtime_wasi::clocks::WasiClocksView as _;
use wasmtime_wasi::p2::DynPollable;
use wasmtime_wasi::p2::bindings::clocks::monotonic_clock;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::host::Sandbox;

wasmtime::component::bindgen!({ world: "plugin", path: "../../wit/agentsuite-plugin.wit" });

pub(crate) use self::Plugin as Bindings;
pub use self::ToolSpec as Spec;

/// Most linear memory one call may hold, all memories of the component together.
pub const MEMORY_MAX: usize = 256 << 20;
/// Fuel per call (about one unit per wasm instruction): roughly 10 s of CPU on a current x86-64
/// core, measured with a busy loop (`tests/sandbox.rs`).
pub const FUEL: u64 = 10_000_000_000;
/// Wall-clock limit per call (host calls such as http-fetch and sleeps use no fuel).
pub const WALL: Duration = Duration::from_secs(30);
/// How often the epoch ticks; the wall limit is counted in ticks.
const TICK: Duration = Duration::from_millis(100);
/// What stdout and stderr together may hold per call; writing more traps.
const STDIO_MAX: usize = 1 << 20;

/// The engine shared by every plugin, with its epoch ticker.
pub struct Runtime {
    pub(crate) engine: Engine,
}

impl Runtime {
    /// The engine (fuel and epochs on) and a thread that ticks its epoch until it is dropped.
    pub fn new() -> wasmtime::Result<Runtime> {
        let mut c = Config::new();
        c.wasm_component_model(true).consume_fuel(true).epoch_interruption(true);
        let engine = Engine::new(&c)?;
        let weak = engine.weak();
        std::thread::Builder::new()
            .name("agentsuite-plugin-epoch".into())
            .spawn(move || {
                while let Some(e) = weak.upgrade() {
                    e.increment_epoch();
                    drop(e);
                    std::thread::sleep(TICK);
                }
            })
            .map_err(|e| wasmtime::format_err!("cannot start the epoch thread: {e}"))?;
        Ok(Runtime { engine })
    }

    /// Compiles a component (seconds for the big Python and JS ones).
    pub fn compile(&self, wasm: &[u8]) -> wasmtime::Result<Component> {
        Component::from_binary(&self.engine, wasm)
    }

    /// Loads `plugin.cwasm` if this engine wrote it, else compiles `plugin.wasm` (and rewrites
    /// the cache).
    pub fn load(&self, dir: &Path) -> wasmtime::Result<Component> {
        let cwasm = dir.join("plugin.cwasm");
        if cwasm.is_file() {
            // SAFETY: plugin.cwasm is our own compilation output, written by `save` into the
            // daemon's home next to brain.db (the same trust as the database); wasmtime checks
            // that it matches this engine's version and settings and refuses it otherwise.
            match unsafe { Component::deserialize_file(&self.engine, &cwasm) } {
                Ok(c) => return Ok(c),
                Err(e) => tracing::info!("{}: recompiling: {e}", cwasm.display()),
            }
        }
        let c = self.compile(&std::fs::read(dir.join("plugin.wasm"))?)?;
        if let Err(e) = c.serialize().and_then(|b| Ok(std::fs::write(&cwasm, b)?)) {
            tracing::warn!("{}: not cached: {e}", cwasm.display());
        }
        Ok(c)
    }

    /// A linker with inert WASI (its monotonic clock cut at the call's deadline) and the host
    /// imports `sandbox` declares, nothing else.
    pub(crate) fn linker(&self, sandbox: &Sandbox) -> wasmtime::Result<Linker<Host>> {
        let mut l = Linker::new(&self.engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut l)?;
        l.allow_shadowing(true);
        wasmtime_wasi::p2::bindings::clocks::monotonic_clock::add_to_linker::<Host, HasSelf<Host>>(&mut l, |h| h)?;
        l.allow_shadowing(false);
        use crate::Cap;
        use agentsuite::plugin as p;
        for cap in &sandbox.caps {
            match cap {
                Cap::BrainSearch => p::brain_search::add_to_linker::<Host, HasSelf<Host>>(&mut l, |h| h)?,
                Cap::BrainRemember => p::brain_remember::add_to_linker::<Host, HasSelf<Host>>(&mut l, |h| h)?,
                Cap::FilesRead => p::files_read::add_to_linker::<Host, HasSelf<Host>>(&mut l, |h| h)?,
                Cap::FilesWrite => p::files_write::add_to_linker::<Host, HasSelf<Host>>(&mut l, |h| h)?,
                Cap::HttpFetch => p::http_fetch::add_to_linker::<Host, HasSelf<Host>>(&mut l, |h| h)?,
                Cap::Log => p::log::add_to_linker::<Host, HasSelf<Host>>(&mut l, |h| h)?,
            }
        }
        Ok(l)
    }

    /// Runs `f` on a fresh instance under the limits, with `ctx` lent to the host imports for
    /// the call (and given back, whatever happens).
    pub(crate) fn run<R>(
        &self,
        pre: &PluginPre<Host>,
        sandbox: &Arc<Sandbox>,
        brain: &Brain,
        ctx: &mut Ctx,
        f: impl FnOnce(&mut Store<Host>, &Bindings) -> wasmtime::Result<R>,
    ) -> Outcome<R> {
        let out = MemoryOutputPipe::new(STDIO_MAX);
        // No preopens, no inherited env or args, empty stdin, no sockets: WASI that reaches
        // nothing. stdout and stderr are kept only to explain a failure.
        let wasi = WasiCtxBuilder::new().stdout(out.clone()).stderr(out.clone()).build();
        let host = Host {
            wasi,
            table: ResourceTable::new(),
            memory: 0,
            logs: Vec::new(),
            brain: brain.clone(),
            ctx: std::mem::take(ctx),
            sandbox: sandbox.clone(),
            deadline: Instant::now() + WALL,
            cut: false,
        };
        let mut store = Store::new(&self.engine, host);
        store.limiter(|h| h as &mut dyn wasmtime::ResourceLimiter);
        let res = store
            .set_fuel(FUEL)
            .and_then(|()| {
                store.set_epoch_deadline((WALL.as_millis() / TICK.as_millis()) as u64);
                store.epoch_deadline_trap();
                let plugin = pre.instantiate(&mut store)?;
                f(&mut store, &plugin)
            })
            .map_err(classify);
        let host = store.into_data();
        // A sleep cut at the deadline that ran to it: the call would have run past the limit,
        // whatever the guest did once it woke.
        let res = if host.cut && Instant::now() >= host.deadline { Err(Failure::Wall) } else { res };
        *ctx = host.ctx;
        Outcome { res, logs: host.logs, stdio: String::from_utf8_lossy(&out.contents()).into_owned() }
    }
}

/// What one run did: the result, the plugin's log lines and what it printed.
pub(crate) struct Outcome<R> {
    pub res: Result<R, Failure>,
    pub logs: Vec<String>,
    pub stdio: String,
}

/// Why a run stopped.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Failure {
    /// The fuel ran out: about 10 s of CPU.
    Cpu,
    /// The wall-clock limit passed.
    Wall,
    /// It asked for more than [`MEMORY_MAX`].
    Memory,
    /// A trap or a host error: wasmtime's words, and the top wasm frames.
    Crash { reason: String, frames: String },
}

/// What the memory limiter returns when a call would go over [`MEMORY_MAX`].
#[derive(Debug)]
struct OverMemory;

impl std::fmt::Display for OverMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the plugin went over its {} MB memory limit", MEMORY_MAX >> 20)
    }
}

impl std::error::Error for OverMemory {}

fn classify(e: wasmtime::Error) -> Failure {
    if e.downcast_ref::<OverMemory>().is_some() {
        return Failure::Memory;
    }
    match e.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => Failure::Cpu,
        Some(Trap::Interrupt) => Failure::Wall,
        _ => {
            let bt = e.downcast_ref::<wasmtime::WasmBacktrace>().map(|b| b.to_string()).unwrap_or_default();
            let frames = bt.lines().skip(1).take(8).collect::<Vec<_>>().join("\n");
            Failure::Crash { reason: e.root_cause().to_string(), frames }
        }
    }
}

/// The store's data: WASI's (empty) state, the limiter's count, what the plugin logged and
/// printed, and what its host imports act with: the brain and the calling agent's context.
pub(crate) struct Host {
    wasi: WasiCtx,
    table: ResourceTable,
    /// Bytes of linear memory the instance holds, over all its memories.
    memory: usize,
    pub logs: Vec<String>,
    pub brain: Brain,
    pub ctx: Ctx,
    pub sandbox: Arc<Sandbox>,
    /// When the call's wall-clock limit is up. Epochs cannot interrupt a blocking host call, so
    /// the host calls that wait (clock sleeps, http-fetch) stop by this themselves.
    pub deadline: Instant,
    /// A clock sleep was cut at `deadline`.
    cut: bool,
}

impl WasiView for Host {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

/// WASI's monotonic clock with every sleep (`subscribe-*`, then `poll`) ending by the deadline.
impl monotonic_clock::Host for Host {
    fn now(&mut self) -> wasmtime::Result<u64> {
        monotonic_clock::Host::now(&mut self.clocks())
    }

    fn resolution(&mut self) -> wasmtime::Result<u64> {
        monotonic_clock::Host::resolution(&mut self.clocks())
    }

    fn subscribe_instant(&mut self, when: u64) -> wasmtime::Result<Resource<DynPollable>> {
        let now = monotonic_clock::Host::now(&mut self.clocks())?;
        monotonic_clock::Host::subscribe_duration(self, when.saturating_sub(now))
    }

    fn subscribe_duration(&mut self, nanos: u64) -> wasmtime::Result<Resource<DynPollable>> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        let d = Duration::from_nanos(nanos);
        self.cut |= d > left;
        monotonic_clock::Host::subscribe_duration(&mut self.clocks(), d.min(left).as_nanos() as u64)
    }
}

impl wasmtime::ResourceLimiter for Host {
    fn memory_growing(&mut self, current: usize, desired: usize, _max: Option<usize>) -> wasmtime::Result<bool> {
        let total = self.memory + desired.saturating_sub(current);
        if total > MEMORY_MAX {
            return Err(wasmtime::Error::new(OverMemory));
        }
        self.memory = total;
        Ok(true)
    }

    fn table_growing(&mut self, _current: usize, desired: usize, _max: Option<usize>) -> wasmtime::Result<bool> {
        Ok(desired <= 1_000_000)
    }
}

impl Host {
    /// Keeps a log line (at most 200 per call, 500 chars each).
    pub fn push_log(&mut self, line: &str) {
        if self.logs.len() < 200 {
            self.logs.push(agentsuite_core::truncate(line, 500));
        }
    }
}
