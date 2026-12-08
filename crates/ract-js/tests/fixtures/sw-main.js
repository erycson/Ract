// Service worker fixture for the lib.rs tests. Each request path or message picks one behaviour.
self.addEventListener("install", () => {});
self.addEventListener("activate", () => {});

self.addEventListener("fetch", (event) => {
  const path = new URL(event.request.url).pathname;
  if (path === "/sw-hello") {
    event.respondWith(new Response("from-sw", { headers: { "x-sw": "1" } }));
  } else if (path === "/auth") {
    const headers = new Headers(event.request.headers);
    headers.set("Authorization", "Bearer t");
    event.respondWith(fetch(new Request(event.request, { headers })));
  } else if (path === "/reject") {
    event.respondWith(Promise.reject(new Error("refused")));
  } else if (path === "/throw") {
    throw new Error("listener failed");
  } else if (path === "/hang") {
    event.respondWith(new Promise(() => {}));
  }
  // Any other path gets no respondWith, so the page uses the network.
});

self.addEventListener("message", (event) => {
  const data = event.data;
  if (data.op === "ping") {
    event.source.postMessage({ op: "pong", value: data.value, bytes: data.bytes });
  } else if (data.op === "list") {
    self.clients.matchAll({ includeUncontrolled: true }).then((list) => {
      const first = list[0] || {};
      event.source.postMessage({ op: "listed", count: list.length, id: first.id, url: first.url, type: first.type });
    });
  } else if (data.op === "claim") {
    self.clients.claim().then(() => event.source.postMessage({ op: "claimed" }));
  } else if (data.op === "cache") {
    caches
      .open("lib-test-sw")
      .then((cache) => cache.put("http://localhost/shared", new Response("shared-body")))
      .then(() => event.source.postMessage({ op: "cached" }));
  }
});
