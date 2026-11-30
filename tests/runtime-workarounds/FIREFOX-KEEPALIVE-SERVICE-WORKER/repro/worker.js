self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", event => event.waitUntil(self.clients.claim()));
self.addEventListener("fetch", event => {
  if (new URL(event.request.url).pathname.endsWith("/preferences.txt")) {
    event.respondWith(event.request.text().then(body => new Response("worker:" + body)));
  }
});
