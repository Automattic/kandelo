# skopeo

[skopeo](https://github.com/containers/skopeo) copies, inspects and
deletes container images and image repositories in registries and local
layouts. It runs without a container runtime or daemon. In Kandelo it
lets guest programs such as Homebrew's `brew pr-pull` publish bottles to
GitHub Packages (`skopeo copy` from an OCI layout) and read registry
manifests (`skopeo inspect`, `skopeo list-tags`).

## Build

skopeo is a Go program built with the Kandelo Go SDK
([docs/go.md](../../../docs/go.md)). The recipe uses
`scripts/kandelo-go-package.sh`:

1. It builds the patched Go toolchain from the `upstream_go` Git input.
2. It generates the SDK's `golang.org/x/sys` port (`sdk/go/x-sys`) from
   the `x_sys` Git input and substitutes it for the module skopeo
   vendors. `mkerrors.sh` runs its string-table program in a Kandelo
   kernel, so the package depends on `kernel`.
3. It applies the SDK's `golang.org/x/term` port (`sdk/go/x-term`).
4. It applies `patches/`, which let vendored modules that name operating
   systems explicitly build for Kandelo. Each patch's header gives its
   reason and exit condition.

The build tags are upstream's for a build without cgo:
`exclude_graphdriver_btrfs containers_image_openpgp`. Signatures use the
Go OpenPGP implementation rather than GPGME.

The package installs `skopeo` and upstream's default
`/etc/containers/policy.json` and `/etc/containers/registries.d/default.yaml`.

## Runtime requirements

- Registry access needs the computer's network and TLS roots. Go reads
  `/etc/ssl/certs/ca-certificates.crt` or `/etc/ssl/cert.pem`; install the
  `ca-certificates` package in the image.
- `containers-storage:` transports need a writable storage root
  (`/var/lib/containers/storage` by default) and run without overlay or
  btrfs graph drivers.

## Tests

`test/skopeo-image.ts` builds one image (skopeo, its policy files and an
OCI layout) and the checks both hosts share, so the hosts run the same
scenario: `--version`, `inspect` and a digest-preserving `copy` to a
`dir:` layout.

- `test/skopeo.test.ts` runs it on Node.js. When the host reaches
  `ghcr.io`, it also reads a Homebrew bottle index by digest over HTTPS.
- `test/skopeo-browser.spec.ts` runs it on Chromium, Firefox and WebKit,
  and pulls the image from an anonymous registry that the test's CORS
  proxy fixture serves, through the browser's DNS and TLS bridges.

Build the package, then from the repository root in the dev shell:

```sh
(cd host && npx vitest run ../packages/registry/skopeo/test)
(cd apps/browser-demos && npx playwright test \
    --config ../../packages/registry/skopeo/test/skopeo-browser.config.ts)
```

## Not supported

- `skopeo experimental-image-proxy` passes descriptors over a Unix socket.
  Go's `syscall.Sendmsg` and `Recvmsg` return `ENOSYS` on Kandelo.
- Public registries in a browser. A registry asks for a bearer token even
  for anonymous pulls, and the browser CORS proxy relays neither
  `Authorization` nor `WWW-Authenticate`, and only GET, HEAD and POST.
  The `oci:` and `dir:` transports work in the browser (see Tests).
- Manual pages: upstream generates them from `docs/*.md` with go-md2man,
  which is not yet available to recipes.
