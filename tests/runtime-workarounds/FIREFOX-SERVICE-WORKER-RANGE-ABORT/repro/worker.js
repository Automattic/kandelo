self.addEventListener("activate", event => event.waitUntil(self.clients.claim()));
self.addEventListener("fetch", event => {
  const path = new URL(event.request.url).pathname;
  if (path === "/stream") {
    event.respondWith(fetch(event.request));
  } else if (path === "/worker-ready") {
    event.respondWith(new Response("pass-through worker is active"));
  }
});
