//! The WebAssembly module that evaluates, and one call of it.
use crate::{Error, Limit};
use std::sync::OnceLock;
use wasmi::{
    Config, Engine, Extern, Global, Instance, Memory, MemoryType, Module, Store, TrapCode, Val,
};

static MODULE: &[u8] = include_bytes!("guest.wasm");

// The limits of one call. The module counts its own work and stack.
const WORK: i64 = 65_000_000;
const STACK: i64 = 200_000;
/// 64 KiB pages, 8 MiB in all.
const PAGES: u32 = 128;
/// The longest request that fits in that memory beside the module's own data.
pub(crate) const REQUEST_BYTES: usize = 6_815_692;
// The interpreter's own stack, larger than the module's count lets a call reach.
const FRAMES: usize = 65_536;
const STACK_BYTES: usize = 1 << 20;

/// Run one request in a new instance. The request and the response are the JSON of
/// [`crate::wire`].
pub(crate) fn call(request: &[u8], now: Option<i64>) -> Result<Vec<u8>, Error> {
    // Reading and checking the module is the one cost calls share.
    static READ: OnceLock<Module> = OnceLock::new();
    let module = READ.get_or_init(|| {
        let mut config = Config::default();
        config
            .set_max_recursion_depth(FRAMES)
            .set_max_stack_height(STACK_BYTES);
        Module::new(&Engine::new(&config), MODULE).expect("the module is fixed and valid")
    });
    let mut run = Run::new(module)?;
    run.call(request, now)
}

struct Run {
    store: Store<()>,
    instance: Instance,
    memory: Memory,
    work: Global,
    stack: Global,
}

impl Run {
    fn new(module: &Module) -> Result<Self, Error> {
        let mut store = Store::new(module.engine(), ());
        let import = module
            .imports()
            .next()
            .and_then(|i| i.ty().memory().copied());
        let least = import.and_then(|memory| u32::try_from(memory.minimum()).ok());
        let least = least.expect("the module imports its memory");
        let memory = Memory::new(&mut store, MemoryType::new(least, Some(PAGES)))
            .map_err(|_| Error::Limit(Limit::Memory))?;
        let instance = Instance::new(&mut store, module, &[Extern::Memory(memory)])
            .map_err(|_| Error::Limit(Limit::Memory))?;
        let global = |name| instance.get_global(&store, name).expect(EXPORT);
        Ok(Self {
            work: global("ob_gas_left"),
            stack: global("ob_stack_left"),
            instance,
            memory,
            store,
        })
    }

    fn call(&mut self, request: &[u8], now: Option<i64>) -> Result<Vec<u8>, Error> {
        let length = i32::try_from(request.len()).map_err(|_| Error::Limit(Limit::Memory))?;
        self.allow(i64::MAX, i64::MAX);
        let at = self
            .instance
            .get_typed_func::<i32, i32>(&self.store, "ob_alloc")
            .expect(EXPORT)
            .call(&mut self.store, length)
            .map_err(|_| Error::Limit(Limit::Memory))?;
        if at == 0 {
            return Err(Error::Limit(Limit::Memory));
        }
        self.memory
            .write(&mut self.store, at as u32 as usize, request)
            .map_err(|_| Error::Failed)?;
        let evaluate = self
            .instance
            .get_typed_func::<(i32, i32, i32, i64, i64), i64>(&self.store, "ob_eval")
            .expect(EXPORT);
        self.allow(WORK, STACK);
        // The clock's flag says whether the time is given.
        let clock = (i32::from(now.is_some()), now.unwrap_or(0));
        let response = evaluate
            .call(&mut self.store, (at, length, clock.0, clock.1, seed()))
            .map_err(|trap| self.stopped(trap.as_trap_code()))?;
        // A pointer in the high half and a length in the low half. The instance ends with
        // this call, so neither buffer is freed.
        let (at, length) = ((response as u64 >> 32) as usize, response as u32 as usize);
        self.memory
            .data(&self.store)
            .get(at..)
            .and_then(|rest| rest.get(..length))
            .map(<[u8]>::to_vec)
            .ok_or(Error::Failed)
    }

    /// Why an evaluation stopped without a response.
    fn stopped(&mut self, trap: Option<TrapCode>) -> Error {
        let left = |store: &Store<()>, counter: &Global| counter.get(store).i64().unwrap_or(0);
        let (work, stack) = (
            left(&self.store, &self.work),
            left(&self.store, &self.stack),
        );
        self.allow(i64::MAX, i64::MAX);
        let refused = self
            .instance
            .get_typed_func::<(), i64>(&self.store, "ob_oom")
            .expect(EXPORT);
        if work < 0 {
            Error::Limit(Limit::Work)
        } else if stack < 0 || trap == Some(TrapCode::StackOverflow) {
            Error::Limit(Limit::Depth)
        } else if refused.call(&mut self.store, ()).is_ok_and(|size| size > 0) {
            Error::Limit(Limit::Memory)
        } else {
            Error::Failed
        }
    }

    fn allow(&mut self, work: i64, stack: i64) {
        for (counter, value) in [(&self.work, work), (&self.stack, stack)] {
            counter
                .set(&mut self.store, Val::I64(value))
                .expect("the counters are mutable");
        }
    }
}

const EXPORT: &str = "the module has this export";

/// Where `$random` and `$shuffle` start. Nothing secret depends on it.
fn seed() -> i64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(()) as i64
}
