use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};
use std::time::Duration;

use rquickjs::prelude::{Func as QjsFunc, Opt};
use rquickjs::{
    qjs, Array, ArrayBuffer, BigInt, Ctx, Error as QjsError, Function, Object, Persistent,
    Result as QjsResult, TypedArray, Value,
};
use wasmtime::{
    Config, Engine, ExternType, Func, Instance, Memory, MemoryType, Module, Ref, Store, Trap, Val, ValType,
};

use crate::limits::Fault;
use crate::qjs::{throw_err, throw_range, throw_type, val_to_bool, val_to_f64, val_to_str};

struct CompiledModule(Module);

struct FunctionReference {
    function: Func,
    owner: usize,
}

struct RunningInstance {
    id: usize,
    store: Rc<RefCell<Store<Option<HostCall>>>>,
    instance: Instance,
    memory: Option<Memory>,
}

#[derive(Clone)]
struct RealmStore {
    id: usize,
    store: Rc<RefCell<Store<Option<HostCall>>>>,
}

struct MemoryReference {
    realm: RealmStore,
    memory: Memory,
}

#[derive(Default)]
struct WasmRegistry {
    next_id: u32,
    modules: HashMap<u32, CompiledModule>,
    functions: HashMap<u32, FunctionReference>,
    instances: HashMap<u32, RunningInstance>,
    memories: HashMap<u32, MemoryReference>,
    realms: HashMap<usize, RealmStore>,
}

impl WasmRegistry {
    fn alloc_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }
}

thread_local! {
    static WASM: RefCell<WasmRegistry> = RefCell::new(WasmRegistry::default());
}

fn make_handle<'js>(ctx: &Ctx<'js>, id: u32) -> QjsResult<Value<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("__wasm_id", id)?;
    Ok(obj.into_value())
}

fn handle_id<'js>(ctx: &Ctx<'js>, val: &Value<'js>, label: &str) -> QjsResult<u32> {
    let Some(obj) = val.as_object() else {
        return Err(throw_err(ctx, label));
    };
    obj.get::<_, u32>("__wasm_id")
        .map_err(|_| throw_err(ctx, label))
}

fn realm_store<'js>(ctx: &Ctx<'js>) -> QjsResult<RealmStore> {
    let existing: Option<usize> = ctx.globals().get("__ract_wasm_realm_id").ok().flatten();
    if let Some(id) = existing {
        if let Some(realm) = WASM.with(|w| w.borrow().realms.get(&id).cloned()) {
            return Ok(realm);
        }
    }
    static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let realm = RealmStore {
        id,
        store: Rc::new(RefCell::new(Store::new(engine(), None))),
    };
    WASM.with(|w| {
        w.borrow_mut().realms.insert(id, realm.clone());
    });
    ctx.globals().set("__ract_wasm_realm_id", id)?;
    Ok(realm)
}

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        // Wasm runs no QuickJS interrupt handler, so the turn limit reaches it through the engine's epoch.
        let mut config = Config::new();
        config.epoch_interruption(true);
        Engine::new(&config).expect("the default Wasm engine with epoch interruption")
    })
}

/// How often the epoch advances, which is how far past its turn Wasm may run.
const EPOCH_TICK: Duration = Duration::from_millis(100);

/// Gives the next run in `store` what is left of the running turn.
fn set_deadline(ctx: &Ctx<'_>, store: &mut Store<Option<HostCall>>) {
    let Some(left) = crate::limits::of(ctx).and_then(|watch| watch.time_left()) else {
        store.set_epoch_deadline(u64::MAX / 2);
        return;
    };
    static TICKER: Once = Once::new();
    TICKER.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(EPOCH_TICK);
            engine().increment_epoch();
        });
    });
    store.set_epoch_deadline((left.as_millis() / EPOCH_TICK.as_millis()) as u64 + 1);
}

fn bytes_from_val<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> QjsResult<Vec<u8>> {
    let ta = TypedArray::<u8>::from_value(val.clone())
        .map_err(|_| throw_type(ctx, "Expected a Uint8Array"))?;
    Ok(unsafe { ta.as_bytes() }
        .ok_or_else(|| throw_err(ctx, "Detached Uint8Array"))?
        .to_vec())
}

fn ab_slice_mut<'a>(ab: &'a ArrayBuffer<'_>) -> Option<&'a mut [u8]> {
    let mut raw = ab.as_raw()?;
    Some(unsafe { raw.as_mut() })
}

fn ab_slice<'a>(ab: &'a ArrayBuffer<'_>) -> Option<&'a [u8]> {
    unsafe { ab.as_bytes() }
}

fn ab_detach<'js>(ctx: &Ctx<'js>, ab: &ArrayBuffer<'js>) {
    unsafe {
        qjs::JS_DetachArrayBuffer(ctx.as_raw().as_ptr(), ab.as_value().as_raw());
    }
}

struct HostCall {
    ctx_raw: NonNull<qjs::JSContext>,
    callbacks: Persistent<Array<'static>>,
    exception: Option<Persistent<Value<'static>>>,
    error_msg: Option<String>,
    memory: Option<(Memory, Persistent<ArrayBuffer<'static>>)>,
}

fn run_with_host<'js, T>(
    store: &mut Store<Option<HostCall>>,
    ctx: &Ctx<'js>,
    callbacks: Array<'js>,
    memory: Option<(Memory, ArrayBuffer<'js>)>,
    linking: bool,
    run: impl FnOnce(&mut Store<Option<HostCall>>) -> wasmtime::Result<T>,
) -> QjsResult<T> {
    set_deadline(ctx, store);
    if callbacks.len() == 0 {
        return run(store).map_err(|err| wasm_error(ctx, err, linking));
    }
    let ctx_raw = ctx.as_raw();
    let callbacks_p = Persistent::save(ctx, callbacks);
    let memory_p = memory.map(|(m, ab)| (m, Persistent::save(ctx, ab)));
    *store.data_mut() = Some(HostCall {
        ctx_raw,
        callbacks: callbacks_p,
        exception: None,
        error_msg: None,
        memory: memory_p,
    });
    let outcome = run(store);
    let host = store.data_mut().take().expect("active Wasm host call");
    if let Some(exc_p) = host.exception {
        if let Ok(exc) = exc_p.restore(ctx) {
            return Err(ctx.throw(exc));
        }
    }
    if let Some(msg) = host.error_msg {
        return Err(throw_err(ctx, msg));
    }
    outcome.map_err(|err| wasm_error(ctx, err, linking))
}

fn wasm_error<'js>(ctx: &Ctx<'js>, err: wasmtime::Error, linking: bool) -> QjsError {
    // The epoch ran out. The error below is one the app can catch, so the runtime is faulted here.
    if matches!(err.downcast_ref::<Trap>(), Some(Trap::Interrupt)) {
        if let Some(watch) = crate::limits::of(ctx) {
            watch.trip(Fault::Turn);
        }
    }
    let name = if linking && !err.is::<Trap>() {
        "LinkError"
    } else {
        "RuntimeError"
    };
    let result: QjsResult<Value<'js>> = (|| {
        let ns: Object<'js> = ctx.globals().get("WebAssembly")?;
        let ctor: Function<'js> = ns.get(name)?;
        ctor.call((err.to_string(),))
    })();
    match result {
        Ok(value) => ctx.throw(value),
        Err(_) => throw_err(ctx, err.to_string()),
    }
}

fn new_memory<'js>(
    ctx: Ctx<'js>,
    initial_val: Value<'js>,
    maximum_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let initial = val_to_f64(&initial_val).unwrap_or(f64::NAN).trunc();
    let maximum = match maximum_val.0 {
        None => None,
        Some(ref v) if v.is_undefined() => None,
        Some(ref v) => Some(val_to_f64(v).unwrap_or(f64::NAN).trunc()),
    };
    if !(0.0..=65536.0).contains(&initial)
        || maximum.is_some_and(|m| !(initial..=65536.0).contains(&m))
    {
        return Err(throw_range(&ctx, "Invalid Wasm memory limits"));
    }
    let realm = realm_store(&ctx)?;
    let memory = Memory::new(
        &mut *realm
            .store
            .try_borrow_mut()
            .map_err(|_| throw_err(&ctx, "Wasm realm is running"))?,
        MemoryType::new(initial as u32, maximum.map(|v| v as u32)),
    )
    .map_err(|e| throw_err(&ctx, e.to_string()))?;
    let id = WASM.with(|w| {
        let mut reg = w.borrow_mut();
        let id = reg.alloc_id();
        reg.memories.insert(id, MemoryReference { realm, memory });
        id
    });
    make_handle(&ctx, id)
}

fn validate<'js>(ctx: Ctx<'js>, val: Value<'js>) -> QjsResult<bool> {
    let bytes = bytes_from_val(&ctx, &val)?;
    Ok(Module::validate(engine(), &bytes).is_ok())
}

fn compile<'js>(ctx: Ctx<'js>, val: Value<'js>) -> QjsResult<Value<'js>> {
    let bytes = bytes_from_val(&ctx, &val)?;
    let module = Module::new(engine(), bytes).map_err(|e| throw_err(&ctx, e.to_string()))?;
    if std::env::var_os("RACT_DEBUG").is_some() {
        eprintln!(
            "[RACT_DEBUG][WASM_COMPILED] imports={} exports={}",
            module.imports().len(),
            module.exports().len()
        );
    }
    let id = WASM.with(|w| {
        let mut reg = w.borrow_mut();
        let id = reg.alloc_id();
        reg.modules.insert(id, CompiledModule(module));
        id
    });
    make_handle(&ctx, id)
}

fn extern_kind(ty: &ExternType) -> &'static str {
    match ty {
        ExternType::Func(_) => "function",
        ExternType::Global(_) => "global",
        ExternType::Table(_) => "table",
        ExternType::Memory(_) => "memory",
        _ => "tag",
    }
}

fn describe<'js>(
    ctx: Ctx<'js>,
    module_val: Value<'js>,
    is_imports: Opt<Value<'js>>,
    include_arity: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let mod_id = handle_id(&ctx, &module_val, "Expected a WebAssembly.Module")?;
    let arr = Array::new(ctx.clone())?;
    let want_imports = is_imports.0.as_ref().is_some_and(val_to_bool);
    let want_arity = include_arity.0.as_ref().is_some_and(val_to_bool);
    WASM.with(|w| -> QjsResult<()> {
        let reg = w.borrow();
        let module = reg
            .modules
            .get(&mod_id)
            .ok_or_else(|| throw_err(&ctx, "Expected a WebAssembly.Module"))?;
        if want_imports {
            for (i, import) in module.0.imports().enumerate() {
                let desc = Object::new(ctx.clone())?;
                desc.set("module", import.module())?;
                desc.set("name", import.name())?;
                desc.set("kind", extern_kind(&import.ty()))?;
                arr.set(i, desc)?;
            }
        } else {
            for (i, export) in module.0.exports().enumerate() {
                let desc = Object::new(ctx.clone())?;
                desc.set("name", export.name())?;
                desc.set("kind", extern_kind(&export.ty()))?;
                if want_arity {
                    if let ExternType::Func(ty) = export.ty() {
                        desc.set("arity", ty.params().len() as u32)?;
                    }
                }
                arr.set(i, desc)?;
            }
        }
        Ok(())
    })?;
    Ok(arr.into_value())
}

fn scalar(ty: &ValType) -> bool {
    matches!(
        ty,
        ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64
    )
}

fn instantiate<'js>(
    ctx: Ctx<'js>,
    module_val: Value<'js>,
    callbacks_val: Value<'js>,
    offset_val: Opt<Value<'js>>,
    exchange_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let mod_id = handle_id(&ctx, &module_val, "Expected a WebAssembly.Module")?;
    let module = WASM
        .with(|w| w.borrow().modules.get(&mod_id).map(|m| m.0.clone()))
        .ok_or_else(|| throw_err(&ctx, "Expected a WebAssembly.Module"))?;

    let mut memory_name = None;
    for export in module.exports() {
        let supported = match export.ty() {
            ExternType::Func(ty) => {
                ty.params().all(|ty| scalar(&ty)) && ty.results().all(|ty| scalar(&ty))
            }
            ExternType::Memory(ty) if !ty.is_shared() && !ty.is_64() && memory_name.is_none() => {
                memory_name = Some(export.name().to_owned());
                true
            }
            ExternType::Table(ty) => ty.element().heap_type().is_func(),
            _ => false,
        };
        if !supported {
            return Err(throw_err(
                &ctx,
                format!(
                    "Unsupported Wasm export {} ({})",
                    export.name(),
                    extern_kind(&export.ty())
                ),
            ));
        }
    }

    let callbacks = callbacks_val
        .into_array()
        .ok_or_else(|| throw_type(&ctx, "Expected an array of callbacks"))?;
    let offset = offset_val.0.as_ref().and_then(val_to_f64).unwrap_or(0.0) as u32;
    let RealmStore {
        id,
        store: shared_store,
    } = realm_store(&ctx)?;
    let mut store = shared_store
        .try_borrow_mut()
        .map_err(|_| throw_err(&ctx, "Wasm realm is running"))?;

    let mut imports = Vec::new();
    let mut imported_memory = None;
    for (index, import) in module.imports().enumerate() {
        let index = (offset + index as u32) as usize;
        if matches!(import.ty(), ExternType::Memory(_)) {
            let entry: Value<'js> = callbacks.get(index)?;
            let mem_id = handle_id(&ctx, &entry, "Expected a WebAssembly.Memory import")?;
            let (mem_realm_id, mem) = WASM
                .with(|w| {
                    w.borrow()
                        .memories
                        .get(&mem_id)
                        .map(|r| (r.realm.id, r.memory))
                })
                .ok_or_else(|| throw_err(&ctx, "Expected a WebAssembly.Memory import"))?;
            if mem_realm_id != id || imported_memory.is_some() || memory_name.is_some() {
                return Err(throw_err(
                    &ctx,
                    "Only one Wasm memory is supported per instance",
                ));
            }
            imported_memory = Some(mem);
            imports.push(mem.into());
            continue;
        }
        let ExternType::Func(ty) = import.ty() else {
            return Err(throw_err(
                &ctx,
                format!(
                    "Unsupported Wasm import {}.{}",
                    import.module(),
                    import.name()
                ),
            ));
        };
        if !ty.params().all(|ty| scalar(&ty)) || !ty.results().all(|ty| scalar(&ty)) {
            return Err(throw_err(
                &ctx,
                format!(
                    "Unsupported Wasm import signature for {}.{}",
                    import.module(),
                    import.name()
                ),
            ));
        }
        let cb_val: Value<'js> = callbacks.get(index)?;
        if !cb_val.is_function() {
            return Err(throw_err(
                &ctx,
                format!(
                    "Wasm import {}.{} requires a function",
                    import.module(),
                    import.name()
                ),
            ));
        }
        let results: Vec<_> = ty.results().collect();
        let function = Func::new(&mut *store, ty, move |mut caller, params, output| {
            let ctx_raw = caller
                .data()
                .as_ref()
                .ok_or_else(|| wasmtime::Error::msg("Missing active Wasm host context"))?
                .ctx_raw;
            let ctx = unsafe { Ctx::from_raw(ctx_raw) };

            let mem_handle = caller
                .data()
                .as_ref()
                .and_then(|host| host.memory.as_ref().map(|(m, p)| (*m, p.clone())));

            if let Some((memory, buf_p)) = &mem_handle {
                let bytes = memory.data(&caller);
                let ab = buf_p
                    .clone()
                    .restore(&ctx)
                    .map_err(|_| wasmtime::Error::msg("Wasm memory buffer restore failed"))?;
                let dest = ab_slice_mut(&ab)
                    .ok_or_else(|| wasmtime::Error::msg("Wasm memory buffer was detached"))?;
                if dest.len() != bytes.len() {
                    return Err(wasmtime::Error::msg(
                        "Wasm memory grew before entering a JavaScript import",
                    ));
                }
                dest.copy_from_slice(bytes);
            }

            let host = caller
                .data_mut()
                .as_mut()
                .ok_or_else(|| wasmtime::Error::msg("Missing active Wasm host context"))?;
            let callbacks_arr = host
                .callbacks
                .clone()
                .restore(&ctx)
                .map_err(|_| wasmtime::Error::msg("Missing JS import array"))?;

            let invocation: QjsResult<()> = (|| {
                let callback: Function = callbacks_arr
                    .get(index)
                    .map_err(|_| throw_err(&ctx, "Missing JS import"))?;
                let mut js_params = Vec::with_capacity(params.len());
                for p in params {
                    js_params.push(result(&ctx, p.clone())?);
                }
                let mut call_args = rquickjs::function::Args::new(ctx.clone(), js_params.len());
                call_args.push_args(js_params)?;
                let value: Value = callback.call_arg(call_args)?;
                match output {
                    [] => {}
                    [slot] => *slot = argument(&ctx, results[0].clone(), &value)?,
                    slots => {
                        let values = value
                            .into_object()
                            .ok_or_else(|| throw_type(&ctx, "Expected array of return values"))?;
                        for (i, slot) in slots.iter_mut().enumerate() {
                            let v: Value = values.get(i as u32)?;
                            *slot = argument(&ctx, results[i].clone(), &v)?;
                        }
                    }
                }
                Ok(())
            })();

            let outcome = invocation.map_err(|err| {
                if matches!(err, QjsError::Exception) {
                    let exc = ctx.catch();
                    host.exception = Some(Persistent::save(&ctx, exc));
                } else {
                    host.error_msg = Some(err.to_string());
                }
                wasmtime::Error::msg("JavaScript import threw")
            });

            if let Some((memory, buf_p)) = mem_handle {
                let ab = buf_p
                    .restore(&ctx)
                    .map_err(|_| wasmtime::Error::msg("Wasm memory buffer restore failed"))?;
                let bytes = ab_slice(&ab)
                    .ok_or_else(|| wasmtime::Error::msg("Wasm memory buffer was detached"))?;
                memory.data_mut(&mut caller).copy_from_slice(bytes);
            }
            outcome
        });
        imports.push(function.into());
    }

    let exchange = if let Some(memory) = imported_memory {
        let ab = exchange_val
            .0
            .and_then(ArrayBuffer::from_value)
            .ok_or_else(|| throw_type(&ctx, "Expected ArrayBuffer"))?;
        flush_memory(&ctx, &mut store, memory, &ab)?;
        Some((memory, ab))
    } else {
        None
    };

    let instance = run_with_host(&mut store, &ctx, callbacks, exchange, true, |store| {
        Instance::new(store, &module, &imports)
    })?;
    if std::env::var_os("RACT_DEBUG").is_some() {
        eprintln!("[RACT_DEBUG][WASM_INSTANTIATED]");
    }
    let memory = imported_memory
        .or_else(|| memory_name.and_then(|name| instance.get_memory(&mut *store, &name)));
    drop(store);

    let inst_id = WASM.with(|w| {
        let mut reg = w.borrow_mut();
        let inst_id = reg.alloc_id();
        reg.instances.insert(
            inst_id,
            RunningInstance {
                id,
                store: shared_store,
                instance,
                memory,
            },
        );
        inst_id
    });
    make_handle(&ctx, inst_id)
}

fn flush_memory<'js>(
    ctx: &Ctx<'js>,
    store: &mut Store<Option<HostCall>>,
    memory: Memory,
    buffer: &ArrayBuffer<'js>,
) -> QjsResult<()> {
    let bytes = ab_slice(buffer).ok_or_else(|| throw_err(ctx, "Wasm memory buffer was detached"))?;
    let destination = memory.data_mut(store);
    if bytes.len() != destination.len() {
        return Err(throw_err(ctx, "Wasm memory buffer has an unexpected size"));
    }
    destination.copy_from_slice(bytes);
    Ok(())
}

fn memory_parts<'js>(
    ctx: &Ctx<'js>,
    handle_val: &Value<'js>,
) -> QjsResult<(Rc<RefCell<Store<Option<HostCall>>>>, Memory)> {
    let id = handle_id(ctx, handle_val, "Expected a WebAssembly memory handle")?;
    WASM.with(|w| {
        let reg = w.borrow();
        if let Some(r) = reg.memories.get(&id) {
            return Ok((r.realm.store.clone(), r.memory));
        }
        if let Some(inst) = reg.instances.get(&id) {
            let mem = inst
                .memory
                .ok_or_else(|| throw_err(ctx, "No Wasm memory"))?;
            return Ok((inst.store.clone(), mem));
        }
        Err(throw_err(ctx, "Expected a WebAssembly memory handle"))
    })
}

fn sync_memory<'js>(
    ctx: Ctx<'js>,
    handle_val: Value<'js>,
    prev_val: Opt<Value<'js>>,
    force_new: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let (store, memory) = memory_parts(&ctx, &handle_val)?;
    let store = store
        .try_borrow()
        .map_err(|_| throw_err(&ctx, "Wasm instance is running"))?;
    let bytes = memory.data(&*store);
    if let Some(prev_val) = prev_val.0 {
        if !prev_val.is_undefined() && !prev_val.is_null() {
            if let Some(ab) = ArrayBuffer::from_value(prev_val) {
                let force = force_new.0.as_ref().is_some_and(val_to_bool);
                if !force && ab.len() == bytes.len() {
                    if let Some(dest) = ab_slice_mut(&ab) {
                        dest.copy_from_slice(bytes);
                        return Ok(ab.into_value());
                    }
                    return Err(throw_err(&ctx, "Wasm memory buffer was detached"));
                }
                ab_detach(&ctx, &ab);
            }
        }
    }
    let ab = ArrayBuffer::new_copy(ctx.clone(), bytes)?;
    Ok(ab.into_value())
}

fn grow_memory<'js>(
    ctx: Ctx<'js>,
    handle_val: Value<'js>,
    buf_val: Value<'js>,
    count_val: Value<'js>,
) -> QjsResult<Value<'js>> {
    let (store, memory) = memory_parts(&ctx, &handle_val)?;
    let count = val_to_f64(&count_val).unwrap_or(f64::NAN).trunc();
    if !count.is_finite() || count < 0.0 || count > f64::from(u32::MAX) {
        return Err(throw_type(&ctx, "Invalid page count"));
    }
    let ab = ArrayBuffer::from_value(buf_val)
        .ok_or_else(|| throw_type(&ctx, "Expected ArrayBuffer"))?;
    let mut store = store
        .try_borrow_mut()
        .map_err(|_| throw_err(&ctx, "Wasm memory is in use"))?;
    flush_memory(&ctx, &mut store, memory, &ab)?;
    let previous = memory
        .grow(&mut *store, count as u64)
        .map_err(|err| throw_range(&ctx, err.to_string()))?;
    Ok(Value::new_float(ctx, previous as f64))
}

fn argument<'js>(ctx: &Ctx<'js>, ty: ValType, input: &Value<'js>) -> QjsResult<Val> {
    match ty {
        ValType::I32 => Ok(Val::I32(val_to_f64(input).unwrap_or(0.0) as i32)),
        ValType::I64 => {
            let bi = BigInt::from_value(input.clone())
                .map_err(|_| throw_type(ctx, "Expected a BigInt"))?;
            let n = bi.to_i64().unwrap_or_else(|_| {
                let s = val_to_str(input).unwrap_or_default();
                s.parse::<i128>().unwrap_or(0) as i64
            });
            Ok(Val::I64(n))
        }
        ValType::F32 => Ok(Val::F32((val_to_f64(input).unwrap_or(f64::NAN) as f32).to_bits())),
        ValType::F64 => Ok(Val::F64(val_to_f64(input).unwrap_or(f64::NAN).to_bits())),
        _ => Err(throw_err(ctx, "Unsupported Wasm parameter type")),
    }
}

fn result<'js>(ctx: &Ctx<'js>, value: Val) -> QjsResult<Value<'js>> {
    match value {
        Val::I32(n) => Ok(Value::new_int(ctx.clone(), n)),
        Val::I64(n) => Ok(BigInt::from_i64(ctx.clone(), n)?.into_value()),
        Val::F32(bits) => Ok(Value::new_float(ctx.clone(), f64::from(f32::from_bits(bits)))),
        Val::F64(bits) => Ok(Value::new_float(ctx.clone(), f64::from_bits(bits))),
        _ => Err(throw_err(ctx, "Unsupported Wasm result type")),
    }
}

fn function_reference<'js>(
    ctx: &Ctx<'js>,
    val: &Value<'js>,
    owner_id: usize,
) -> QjsResult<Func> {
    let fn_id = handle_id(ctx, val, "Expected a Wasm function reference")?;
    WASM.with(|w| {
        let reg = w.borrow();
        let r = reg
            .functions
            .get(&fn_id)
            .ok_or_else(|| throw_err(ctx, "Expected a Wasm function reference"))?;
        if r.owner != owner_id {
            return Err(throw_err(
                ctx,
                "The Wasm function belongs to another instance",
            ));
        }
        Ok(r.function)
    })
}

fn table<'js>(
    ctx: Ctx<'js>,
    owner_val: Value<'js>,
    name_val: Value<'js>,
    op_val: Value<'js>,
    index_val: Opt<Value<'js>>,
    value_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let inst_id = handle_id(&ctx, &owner_val, "Expected a Wasm instance")?;
    let name = val_to_str(&name_val).unwrap_or_default();
    let operation = val_to_str(&op_val).unwrap_or_default();
    let index = if matches!(operation.as_str(), "length" | "function") {
        0
    } else {
        let n = index_val
            .0
            .as_ref()
            .and_then(val_to_f64)
            .unwrap_or(f64::NAN)
            .trunc();
        if !n.is_finite() || n < 0.0 || n > f64::from(u32::MAX) {
            return Err(throw_type(&ctx, "Invalid table index or size"));
        }
        n as u64
    };

    let (owner_realm_id, shared_store, instance) = WASM
        .with(|w| {
            let reg = w.borrow();
            reg.instances
                .get(&inst_id)
                .map(|i| (i.id, i.store.clone(), i.instance))
        })
        .ok_or_else(|| throw_err(&ctx, "Expected a Wasm instance"))?;

    let mut store = shared_store
        .try_borrow_mut()
        .map_err(|_| throw_err(&ctx, "Wasm instance is running"))?;

    let wrap = |function: Func| -> QjsResult<Value<'js>> {
        let fn_id = WASM.with(|w| {
            let mut reg = w.borrow_mut();
            let id = reg.alloc_id();
            reg.functions.insert(
                id,
                FunctionReference {
                    function,
                    owner: owner_realm_id,
                },
            );
            id
        });
        make_handle(&ctx, fn_id)
    };

    if operation == "function" {
        return instance
            .get_func(&mut *store, &name)
            .map(wrap)
            .transpose()?
            .ok_or_else(|| throw_err(&ctx, "Unknown Wasm function"));
    }

    let table = instance
        .get_table(&mut *store, &name)
        .ok_or_else(|| throw_err(&ctx, "Unknown Wasm table"))?;

    match operation.as_str() {
        "length" => Ok(Value::new_float(ctx, table.size(&*store) as f64)),
        "get" => match table.get(&mut *store, index) {
            Some(Ref::Func(Some(function))) => wrap(function),
            Some(Ref::Func(None)) => Ok(Value::new_null(ctx)),
            _ => Err(throw_range(&ctx, "Table index out of bounds")),
        },
        "set" | "grow" => {
            let value = match value_val.0 {
                Some(ref v) if v.is_object() => Some(function_reference(&ctx, v, owner_realm_id)?),
                _ => None,
            };
            if operation == "set" {
                table
                    .set(&mut *store, index, Ref::Func(value))
                    .map_err(|err| throw_range(&ctx, err.to_string()))?;
                Ok(Value::new_undefined(ctx))
            } else {
                let previous = table
                    .grow(&mut *store, index, Ref::Func(value))
                    .map_err(|err| throw_range(&ctx, err.to_string()))?;
                Ok(Value::new_float(ctx, previous as f64))
            }
        }
        _ => Err(throw_err(&ctx, "Unknown Wasm table operation")),
    }
}

fn call<'js>(
    ctx: Ctx<'js>,
    args: rquickjs::function::Rest<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let get_arg = |i: usize| args.0.get(i).cloned().unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let inst_id = handle_id(&ctx, &get_arg(0), "Expected a WebAssembly.Instance")?;
    let reference = get_arg(1);

    let (owner_realm_id, shared_store, instance, inst_memory) = WASM
        .with(|w| {
            let reg = w.borrow();
            reg.instances
                .get(&inst_id)
                .map(|i| (i.id, i.store.clone(), i.instance, i.memory))
        })
        .ok_or_else(|| throw_err(&ctx, "Expected a WebAssembly.Instance"))?;

    let (function, ty) = {
        let mut store = shared_store
            .try_borrow_mut()
            .map_err(|_| throw_err(&ctx, "Cannot re-enter this Wasm instance from its import"))?;
        let function = if reference.is_object() {
            function_reference(&ctx, &reference, owner_realm_id)?
        } else {
            let name = val_to_str(&reference).unwrap_or_default();
            instance
                .get_func(&mut *store, &name)
                .ok_or_else(|| throw_err(&ctx, "Unknown Wasm function"))?
        };
        (function, function.ty(&*store))
    };

    let parameters = ty
        .params()
        .enumerate()
        .map(|(index, ty)| argument(&ctx, ty, &get_arg(index + 4)))
        .collect::<QjsResult<Vec<_>>>()?;

    let mut results = vec![Val::I32(0); ty.results().len()];
    let memory = if let Some(wasm_memory) = inst_memory {
        let exchange_val = get_arg(2);
        let exchange = exchange_val
            .into_object()
            .ok_or_else(|| throw_type(&ctx, "Expected exchange object"))?;
        let mem_obj: Object = exchange.get("memory")?;
        let buf_val: Value = mem_obj.get("buffer")?;
        let ab = ArrayBuffer::from_value(buf_val)
            .ok_or_else(|| throw_type(&ctx, "Expected ArrayBuffer"))?;
        let mut store = shared_store
            .try_borrow_mut()
            .map_err(|_| throw_err(&ctx, "Wasm instance is running"))?;
        flush_memory(&ctx, &mut store, wasm_memory, &ab)?;
        exchange.set("called", true)?;
        Some((wasm_memory, ab))
    } else {
        None
    };

    let callbacks = get_arg(3)
        .into_array()
        .ok_or_else(|| throw_type(&ctx, "Expected callbacks array"))?;

    run_with_host(
        &mut shared_store.borrow_mut(),
        &ctx,
        callbacks,
        memory,
        false,
        |store| function.call(store, &parameters, &mut results),
    )?;

    let mut js_results = results
        .into_iter()
        .map(|v| result(&ctx, v))
        .collect::<QjsResult<Vec<_>>>()?;
    match js_results.len() {
        0 => Ok(Value::new_undefined(ctx)),
        1 => Ok(js_results.pop().unwrap()),
        _ => {
            let arr = Array::new(ctx)?;
            for (i, v) in js_results.into_iter().enumerate() {
                arr.set(i, v)?;
            }
            Ok(arr.into_value())
        }
    }
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let g = ctx.globals();
    g.set("__ract_wasm_validate", QjsFunc::from(validate))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_compile", QjsFunc::from(compile))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_describe", QjsFunc::from(describe))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_instantiate", QjsFunc::from(instantiate))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_new_memory", QjsFunc::from(new_memory))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_call", QjsFunc::from(call))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_sync_memory", QjsFunc::from(sync_memory))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_grow_memory", QjsFunc::from(grow_memory))
        .map_err(|e| e.to_string())?;
    g.set("__ract_wasm_table", QjsFunc::from(table))
        .map_err(|e| e.to_string())?;
    ctx.eval::<(), _>(include_str!("wasm.js"))
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::JsEngine;

    #[test]
    fn wasm_imports_see_memory_and_preserve_js_exceptions() {
        let mut js = JsEngine::new("").unwrap();
        js.eval_script(
            r#"
            const wasm = new Uint8Array([
                0,97,115,109,1,0,0,0,1,8,2,96,0,0,96,0,1,127,
                2,13,1,3,101,110,118,5,99,104,101,99,107,0,0,
                3,2,1,1,5,3,1,0,1,7,16,2,6,109,101,109,111,114,121,2,0,3,114,117,110,0,1,
                10,18,1,16,0,65,0,65,7,58,0,0,16,0,65,0,45,0,0,11
            ]);
            const marker = new Error("import failed");
            let fail = true;
            const instance = new WebAssembly.Instance(new WebAssembly.Module(wasm), {env: {
                check() {
                    const bytes = new Uint8Array(instance.exports.memory.buffer);
                    if (bytes[0] !== 7) throw Error("Import saw stale memory");
                    bytes[0] = 42;
                    if (fail) throw marker;
                }
            }});
            try {
                instance.exports.run();
                throw Error("Missing exception");
            } catch (error) {
                if (error !== marker) throw error;
            }
            fail = false;
            if (instance.exports.run() !== 42) throw Error("Wasm saw stale memory after import");
        "#,
        )
        .unwrap();
    }

    #[test]
    fn wasm_instances_use_javascript_created_memory() {
        let mut js = JsEngine::new("").unwrap();
        js.eval_script(r#"
            // (module (import "env" "memory" (memory 1))
            //   (func (export "read") (param i32) (result i32) local.get 0 i32.load8_u))
            const wasm = new Uint8Array([
                0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,
                2,15,1,3,101,110,118,6,109,101,109,111,114,121,2,0,1,
                3,2,1,0,7,8,1,4,114,101,97,100,0,0,
                10,9,1,7,0,32,0,45,0,0,11
            ]);
            const memory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
            const bytes = new Uint8Array(memory.buffer);
            bytes[0] = 17;
            const module = new WebAssembly.Module(wasm);
            const imports = { env: { memory } };
            const first = new WebAssembly.Instance(module, imports);
            if (first.exports.read.length !== 1) {
                throw Error("Unexpected exported function metadata");
            }
            if (first.exports.read(0) !== 17) throw Error("Import lost initial data");
            if (memory.grow(1) !== 1 || bytes.byteLength !== 0) throw Error("Growth did not detach buffer");
            new Uint8Array(memory.buffer)[65536] = 42;
            const second = new WebAssembly.Instance(module, imports);
            if (first.exports.read(65536) !== 42 || second.exports.read(65536) !== 42) {
                throw Error("Instances did not share the imported memory");
            }
        "#).unwrap();
    }

    #[test]
    fn wasm_tables_round_trip_function_references() {
        let mut js = JsEngine::new("").unwrap();
        js.eval_script(r#"
            const wasm = new Uint8Array([
                0,97,115,109,1,0,0,0,1,5,1,96,0,1,127,3,2,1,0,4,5,1,112,1,1,3,
                7,17,2,5,116,97,98,108,101,1,0,5,118,97,108,117,101,0,0,
                10,6,1,4,0,65,42,11
            ]);
            const { table, value } = new WebAssembly.Instance(new WebAssembly.Module(wasm)).exports;
            if (table.length !== 1 || table.get(0) !== null) throw Error("Unexpected initial table");
            table.set(0, value);
            if (table.get(0)() !== 42) throw Error("Table function was not callable");
            table.set(0, null);
            if (table.get(0) !== null) throw Error("Clearing table slot failed");
            if (table.grow(1, value) !== 1 || table.length !== 2 || table.get(1)() !== 42) {
                throw Error("Table grow failed");
            }
            try {
                table.get(2);
                throw Error("Out of bounds table access succeeded");
            } catch (error) {
                if (!(error instanceof RangeError)) throw error;
            }
        "#).unwrap();
    }

    #[test]
    fn wasm_rejects_oversized_memory_limits_and_multi_memory() {
        let mut js = JsEngine::new("").unwrap();
        js.eval_script(r#"
            try {
                new WebAssembly.Memory({ initial: 65537 });
                throw Error("Accepted oversized memory");
            } catch (error) {
                if (!(error instanceof RangeError)) throw error;
            }
            try {
                new WebAssembly.Memory({ initial: 2, maximum: 1 });
                throw Error("Accepted inverted memory bounds");
            } catch (error) {
                if (!(error instanceof RangeError)) throw error;
            }
        "#).unwrap();
    }
}
