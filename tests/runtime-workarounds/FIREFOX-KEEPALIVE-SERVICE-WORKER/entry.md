# Firefox keepalive fetches and service-worker routing

WordPress 7.0 saves site-editor preferences with a same-origin `POST` and
`keepalive: true`. Firefox 155.0 on macOS sent the write to the static
server, which returned HTTP 404. The page had an active service worker and
its ordinary fetch reached the guest server. Reissuing the preference write
with `keepalive: false` reached WordPress and returned HTTP 200.

The standalone fixture installs a worker that echoes the body of a local
preference write. It submits the same data with and without `keepalive` and
checks the worker's response. Firefox sent only the ordinary request to the
worker. Playwright Chromium and WebKit received the worker response for both.

The inline bridge helper keeps these fetches on the current computer's
service worker by clearing `keepalive` for the computer's own app URLs in
Firefox. The helper keeps the URL and body and uses the same inline-script
policy as the existing bridge script. Remove the bridge helper once a
supported Firefox release consistently routes both standalone requests
through the worker and the Kandelo WordPress editor passes on that release.
