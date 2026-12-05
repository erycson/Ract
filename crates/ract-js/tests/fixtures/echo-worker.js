self.addEventListener("message", (event) => {
  postMessage({
    value: event.data.value,
    fromWindow: typeof window !== "undefined",
    script: location.pathname,
  });
});
