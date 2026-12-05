const RD = globalThis.ReactDOM;
export default RD;
export const createRoot = RD.createRoot;
export const createPortal = function (children, container) {
  if (container && container._connected === false) return null;
  return children;
};
export const flushSync = function (fn) { return fn(); };
export const unstable_batchedUpdates = function (fn, a) { return fn(a); };
