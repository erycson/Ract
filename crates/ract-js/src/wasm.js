(function (global) {
  const compile = global.__ract_wasm_compile;
  const validate = global.__ract_wasm_validate;
  const describe = global.__ract_wasm_describe;
  const instantiate = global.__ract_wasm_instantiate;
  const call = global.__ract_wasm_call;
  const newMemory = global.__ract_wasm_new_memory;
  const syncMemory = global.__ract_wasm_sync_memory;
  const growMemory = global.__ract_wasm_grow_memory;
  const table = global.__ract_wasm_table;
  const modules = new WeakMap();
  const memoryStates = new WeakMap();
  const tableStates = new WeakMap();
  const functionStates = new WeakMap();
  const callbacks = [];

  class CompileError extends Error {}
  class LinkError extends Error {}
  class RuntimeError extends Error {}
  for (const error of [CompileError, LinkError, RuntimeError]) {
    Object.defineProperty(error.prototype, "name", { value: error.name, configurable: true });
  }

  function bytes(source) {
    if (source instanceof ArrayBuffer) return new Uint8Array(source);
    if (ArrayBuffer.isView(source)) {
      return new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
    }
    throw new TypeError("Expected an ArrayBuffer or an ArrayBuffer view");
  }

  function compiled(module) {
    const handle = modules.get(module);
    if (!handle) throw new TypeError("Expected a WebAssembly.Module");
    return handle;
  }

  class Module {
    constructor(source) {
      const input = bytes(source);
      try {
        modules.set(this, compile(input));
      } catch (error) {
        throw new CompileError(error.message);
      }
    }

    static imports(module) { return describe(compiled(module), true); }
    static exports(module) { return describe(compiled(module), false); }
  }

  class Memory {
    constructor(descriptor) {
      if (descriptor === null || !["object", "function"].includes(typeof descriptor)) {
        throw new TypeError("Expected a WebAssembly memory descriptor");
      }
      if (descriptor.shared) throw new TypeError("Shared WebAssembly memory is unsupported");
      const native = newMemory(descriptor.initial, descriptor.maximum);
      memoryStates.set(this, { native, buffer: syncMemory(native) });
    }

    get buffer() {
      const state = memoryStates.get(this);
      if (!state) throw new TypeError("Expected a WebAssembly.Memory");
      return state.buffer;
    }

    grow(count) {
      const state = memoryStates.get(this);
      if (!state) throw new TypeError("Expected a WebAssembly.Memory");
      const pages = growMemory(state.native, state.buffer, +count);
      state.buffer = syncMemory(state.native, state.buffer, true);
      return pages;
    }
  }

  function tableState(value) {
    const state = tableStates.get(value);
    if (!state) throw new TypeError("Expected a WebAssembly.Table");
    return state;
  }

  class Table {
    constructor() { throw new TypeError("Creating independent WebAssembly.Table is unsupported"); }
    get length() {
      const { native, name } = tableState(this);
      return table(native, name, "length");
    }
    get(index) {
      const { native, name, wrap } = tableState(this);
      const reference = table(native, name, "get", index);
      return reference === null ? null : wrap(reference);
    }
    set(index, value = null) {
      return updateTable(this, "set", index, value);
    }
    grow(count, value = null) {
      return updateTable(this, "grow", count, value);
    }
  }

  function updateTable(owner, operation, index, value) {
      const { native, name } = tableState(owner);
      const state = functionStates.get(value);
      if (value !== null && !state) {
        throw new TypeError("Expected an exported Wasm function");
      }
      const reference = state?.reference ?? (state && table(state.native, state.name, "function"));
      return table(native, name, operation, index, reference ?? null);
  }

  class Instance {
    #exports;

    constructor(module, imports) {
      const handle = compiled(module);
      if (imports != null && typeof imports !== "object" && typeof imports !== "function") {
        throw new TypeError("Expected a WebAssembly import object");
      }
      let native;
      let memory;
      const values = describe(handle, true).map(({module, name, kind}) => {
        const value = imports?.[module]?.[name];
        if (kind !== "memory") return value;
        memory = memoryStates.get(value);
        if (!memory) throw new LinkError("Expected a WebAssembly.Memory import");
        return memory.native;
      });
      const offset = callbacks.length;
      for (const callback of values) callbacks.push(callback);
      try {
        native = instantiate(handle, callbacks, offset, memory?.buffer);
      } catch (error) {
        throw new LinkError(error.message);
      }
      const exports = Object.create(null);
      if (memory) memory.buffer = syncMemory(memory.native, memory.buffer);
      const wrap = (reference, name) => {
        const fn = (...args) => {
          const exchange = memory && { memory, called: false };
          try {
            return call(native, reference ?? name, exchange, callbacks, ...args);
          } finally {
            if (exchange?.called) memory.buffer = syncMemory(native, memory.buffer);
          }
        };
        functionStates.set(fn, { native, reference, name });
        return fn;
      };
      for (const { name, kind, arity } of describe(handle, false, true)) {
        if (kind === "memory") {
          const value = Object.create(Memory.prototype);
          memory = { native, buffer: syncMemory(native) };
          memoryStates.set(value, memory);
          exports[name] = value;
        } else if (kind === "table") {
          const value = Object.create(Table.prototype);
          tableStates.set(value, { native, name, wrap });
          exports[name] = value;
        } else {
          const fn = wrap(null, name);
          Object.defineProperty(fn, "length", { value: arity, configurable: true });
          exports[name] = fn;
        }
      }
      this.#exports = Object.freeze(exports);
    }

    get exports() { return this.#exports; }
  }

  async function compileStreaming(response) {
    const resource = await response;
    if (!resource?.ok || resource.headers.get("content-type")?.toLowerCase() !== "application/wasm") {
      throw new TypeError("Expected a successful application/wasm response");
    }
    return new Module(await resource.arrayBuffer());
  }

  global.WebAssembly = {
    CompileError, LinkError, RuntimeError, Module, Instance, Memory, Table,
    validate(source) { return validate(bytes(source)); },
    async compile(source) { return new Module(source); },
    async instantiate(source, imports) {
      if (modules.has(source)) return new Instance(source, imports);
      const module = new Module(source);
      return { module, instance: new Instance(module, imports) };
    },
    compileStreaming,
    async instantiateStreaming(response, imports) {
      const module = await compileStreaming(response);
      return { module, instance: new Instance(module, imports) };
    },
  };
})(globalThis);
