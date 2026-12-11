// Thin wrapper around the Burrow WebAssembly module. Works in browsers and Node.
export async function loadBurrow(source) {
  const { instance } = await WebAssembly.instantiate(source, {});
  const ex = instance.exports;
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  const pass = (s) => {
    const bytes = enc.encode(s);
    const ptr = ex.alloc(bytes.length);
    new Uint8Array(ex.memory.buffer, ptr, bytes.length).set(bytes);
    return [ptr, bytes.length];
  };
  const read = (ptr) => JSON.parse(dec.decode(new Uint8Array(ex.memory.buffer, ptr, ex.out_len())));
  return {
    exec: (sql) => read(ex.exec(...pass(sql))),
    schema: () => read(ex.schema()),
    reset: () => ex.reset(),
    plug: (sql, phase, seed) => read(ex.plug(...pass(sql), phase, seed >>> 0)),
    // Page guards: stop queries past rowBudget rows examined, send at most maxRows rows. 0 = off.
    setLimits: (rowBudget, maxRows) => ex.set_limits(rowBudget >>> 0, maxRows >>> 0),
  };
}
