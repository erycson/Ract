// Echoes messages back. The commands below drive the SharedArrayBuffer and sloppy-mode tests.
const sloppy = (function () { return this; })() === globalThis;
self.addEventListener("message", (event) => {
  const data = event.data;
  if (data.op === "store") {
    const cells = new Int32Array(data.sab);
    Atomics.store(cells, 0, 42);
    Atomics.notify(cells, 0);
    postMessage({ op: "stored" });
  } else if (data.op === "wait") {
    const cells = new Int32Array(data.sab);
    postMessage({ op: "waiting" });
    postMessage({ op: "woke", result: Atomics.wait(cells, 1, 0) });
  } else if (data.op === "bounce") {
    // Transfers the buffer it received, so the detach hits a buffer created from received bytes.
    postMessage({ op: "bounced", buf: data.buf }, { transfer: [data.buf] });
    postMessage({ op: "after", len: data.buf.byteLength });
  } else if (data.op === "sloppy") {
    postMessage({ op: "sloppy", value: sloppy });
  } else {
    postMessage(data);
  }
});
