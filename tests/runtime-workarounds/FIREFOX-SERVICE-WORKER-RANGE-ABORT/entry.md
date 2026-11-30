# Firefox service-worker range abort

## Defect

After a page aborts a range request that has received part of its body,
Firefox can leave the underlying HTTP connection open when a service
worker answers with `fetch(event.request)`. Direct page fetch closes the
connection in the same browser and fixture.

## Kandelo impact

A proxied asset read can outlive its reader. The development relay cancels
its upstream request when the browser closes its own connection. A browser
that leaves the connection open prevents that cleanup.

## Workaround and cost

For proxied Firefox range reads, the service worker reads the network
response into a worker-owned stream and aborts the upstream fetch when
that stream is cancelled. It holds at most one extra queued chunk and
preserves the response status and headers. The workaround covers an
`AbortSignal` triggered after the first response bytes reach the page.
Calling the page reader's `cancel()` alone still left the connection open
in Firefox 155.0.

## Evidence

On macOS 27.2.1 arm64, the standalone loopback probe reproduced in both
attempts on Playwright Firefox 155.0 (build 1543). The direct-fetch control
closed its connection in both attempts. The complete probe passed both
controls in two attempts on Chromium 153.0.8010.12 (build 1243) and WebKit
26.6 (build 2359).

A second standalone probe used the worker-owned response stream. Aborting
the request after reading bytes closed the connection in Firefox. Using
only a separate abort controller and returning the fetch response directly
still left it open. The real development relay also closed its upstream
connection with the worker-owned response stream in place.

## Runtime boundary

The reproduction imports no Kandelo code. It uses a plain service worker,
native Fetch and a loopback server that observes the connection closing.

## Draft upstream report

**Aborting a partially read range response leaves the server connection
open with a pass-through service worker**

Run `node server.mjs` from `repro/` and open the printed loopback URL.
The page issues an open-ended range request, reads its first chunk and
calls `AbortController.abort()`. It repeats the same request under a
service worker whose response is `fetch(event.request)`. The page
reports whether each server connection closed.

Both requests should close their connections. On the affected Firefox
build, only the direct fetch closed its connection in the observation
window.

## Removal criteria

Run the standalone check on the minimum supported released Firefox.
Once its pass-through response closes in both attempts, remove the
Firefox path and rerun the real relay cancellation and range tests.
