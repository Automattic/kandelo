# Start Kandelo In Your Browser App

::: warning API stability
The high-level browser host API is in flux. The `@kandelo/web` package exports `BrowserKernel`, but its export surface can still change and the package is not published to a registry. Treat the code below as a current integration pattern, not a stable SDK contract.
:::

Kandelo browser apps have four moving pieces:

1. a browser page for UI;
2. a dedicated kernel worker that owns `kernel.wasm`;
3. process workers for guest programs;
4. a VFS image that contains the filesystem and boot program.

Boot a machine from an image:

```ts
const kernel = new BrowserKernel();
const { pid, exit } = await kernel.boot({
  vfsImage,
  argv: ["bash", "-l", "-i"],
  cwd: "/home/maker",
  uid: 1000,
  gid: 1000,
  pty: true,
});
```

The kernel always owns the filesystem, and the main thread never does. It passes the VFS image bytes to the kernel worker, and the worker restores the filesystem internally before starting the first process.

## The `@kandelo/web` Package

An app outside this repository installs the browser host as the `@kandelo/web` npm package. The package is built from a checkout: `npm run pack:web` at the repository root writes `host/web/kandelo-web-<version>.tgz`, and the app installs that file.

```sh
npm install /path/to/kandelo-web-0.1.0.tgz
```

```ts
import { BrowserKernel } from "@kandelo/web";
```

The package holds:

- the browser host as ES modules, one file per source module;
- `kernel.wasm`, which `BrowserKernel` fetches when the app passes no `kernelWasm` bytes;
- the Worker entry scripts and the PCM AudioWorklet module.

The package holds no VFS image. The app supplies the image bytes as `vfsImage`; `vfsImage: "default"` fails in the package.

The modules name the Workers, the worklet and `kernel.wasm` with `new URL("./file", import.meta.url)`, so the app's bundler must follow that form. The package is tested with a Vite production build. The Kandelo Workers are module Workers, so a Vite app sets the Worker format:

```ts
export default {
  worker: { format: "es" },
};
```

The other export paths are `@kandelo/web/vfs`, `@kandelo/web/networking`, `@kandelo/web/framebuffer` and `@kandelo/web/kernel.wasm`.

Inside this repository, browser pages import the host sources directly, for example through the Vite alias configured by `apps/browser-demos`:

```ts
import { BrowserKernel } from "@host/browser-kernel-host";
```

## Minimal Boot Shape

The following is the shape of a simple app that boots a VFS image with a PTY.

```ts
import { BrowserKernel } from "@kandelo/web";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

const log = document.querySelector("#log")!;
const input = document.querySelector("input") as HTMLInputElement;

const vfsImage = new Uint8Array(
  await fetch("/images/shell.kandelo-disk").then((r) => r.arrayBuffer()),
);

const kernel = new BrowserKernel({
  onStdout: (data) => {
    log.textContent += decoder.decode(data);
  },
  onStderr: (data) => {
    log.textContent += decoder.decode(data);
  },
});

const { pid, exit } = await kernel.boot({
  vfsImage,
  argv: ["bash", "-l", "-i"],
  cwd: "/home/maker",
  env: [
    "HOME=/home/maker",
    "USER=maker",
    "LOGNAME=maker",
    "TERM=xterm-256color",
    "LANG=en_US.UTF-8",
  ],
  uid: 1000,
  gid: 1000,
  pty: true,
});

kernel.onPtyOutput(pid, (data) => {
  log.textContent += decoder.decode(data);
});

input.addEventListener("keydown", (event) => {
  if (event.key !== "Enter") return;
  kernel.ptyWrite(pid, encoder.encode(input.value + "\n"));
  input.value = "";
});

exit.then((code) => {
  log.textContent += `\nprocess exited with ${code}\n`;
});
```

## Hosting Requirements

Your app needs the same browser isolation that the Kandelo UI needs:

```text
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
```

When hosting on a platform that cannot set custom headers, use a service worker strategy like the Kandelo UI does. The worker also needs to serve or rewrite cross-origin assets so they are compatible with cross-origin isolation.

## Assets

A browser app normally needs:

- `kernel.wasm` (in the `@kandelo/web` package)
- a `.vfs` or `.kandelo-disk` image
- any lazy file or lazy archive assets referenced by that image
- worker entry scripts (in the `@kandelo/web` package)
- optional UI libraries such as xterm.js for terminals

If the VFS image contains lazy files or lazy archives with relative URLs, pass the correct `lazyUrlBase` when booting:

```ts
await kernel.boot({
  vfsImage,
  lazyUrlBase: new URL("/assets/", location.href).href,
  argv: ["bash", "-l", "-i"],
});
```

## Service Worker HTTP Bridge

For server demos such as nginx or WordPress, browser fetches cannot connect to a real local TCP port. The Kandelo UI uses a service worker to intercept requests under an app prefix and forwards the raw HTTP request to the kernel worker. The kernel injects that request into the guest TCP listener.

Use this pattern when your guest software is an HTTP server:

1. register a service worker;
2. boot the VFS image with the server process or dinit service tree;
3. wait for the guest to bind the expected TCP port;
4. connect the service worker MessagePort to the kernel;
5. point an iframe or fetch call at the service-worker app prefix.

The implementation to study is:

```text
apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts
apps/browser-demos/public/service-worker.js
```

## Transient Programs

Every machine boots from a VFS image that the kernel owns; there is no
main-thread filesystem. Labs that load arbitrary binaries at runtime (test
runners, REPLs) boot an image and then call `kernel.spawn(programBytes, argv)`
for each program, or write files between spawns with `writeFileToVfs()`.
