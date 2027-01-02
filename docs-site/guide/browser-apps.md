# Start Kandelo In Your Browser App

::: warning API stability
The package is not on npm yet, and its API may still change. [What the host package gives](https://github.com/Automattic/kandelo/blob/main/docs/porting-guide.md#what-the-host-package-gives) lists all that an app can use. Kandelo's own UI also uses internal parts of the source tree.
:::

Kandelo browser apps have four moving pieces:

1. a browser page for UI;
2. a dedicated kernel worker that owns `kernel.wasm`;
3. process workers for guest programs;
4. a VFS image that contains the filesystem and boot program.

Boot a computer from an image:

```ts
const kernel = new BrowserComputer();
await kernel.start({ from: image });
const { pid, exit } = await kernel.spawn("/bin/bash", ["bash", "-l", "-i"], {
  cwd: "/home/maker",
  uid: 1000,
  gid: 1000,
  pty: true,
});
```

The kernel always owns the filesystem, and the main thread never does. `start` passes the image to the kernel worker, and resolves when programs can run. `spawn` resolves when its program has started: with its process ID, and with a promise of its exit status.

## Get The Package

Pin a Kandelo commit, build the package from it, and install the file that `npm pack` makes:

```sh
./run.sh build host kernel rootfs
cd host && npm pack
```

```ts
import { BrowserComputer } from "@kandelo/host/browser";
```

The package brings the kernel, an image and the code of its Workers, and finds them by addresses relative to itself. A page can load `dist/browser.js` without a bundler if the server gives the whole package.

Pages inside this repository import the source through the Vite alias `@host/browser-kernel-host`.

## Minimal Boot Shape

The following is the shape of a simple app that boots a VFS image with a PTY.

```ts
import { BrowserComputer } from "@kandelo/host/browser";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

const log = document.querySelector("#log")!;
const input = document.querySelector("input") as HTMLInputElement;

const image = new Uint8Array(
  await fetch("/images/shell.kandelo-disk").then((r) => r.arrayBuffer()),
);

const kernel = new BrowserComputer({
  onStdout: (_pid, data) => {
    log.textContent += decoder.decode(data);
  },
  onStderr: (_pid, data) => {
    log.textContent += decoder.decode(data);
  },
});

await kernel.start({ from: image });
const { pid, exit } = await kernel.spawn("/bin/bash", ["bash", "-l", "-i"], {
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

// Also gives what the program wrote before this call.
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

An app cannot show graphics yet; one small display interface is to come.

## Hosting Requirements

Your app needs the same browser isolation that the Kandelo UI needs:

```text
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
```

When hosting on a platform that cannot set custom headers, use a service worker strategy like the Kandelo UI does. The worker also needs to serve or rewrite cross-origin assets so they are compatible with cross-origin isolation.

## Assets

A browser app normally needs:

- `kernel.wasm`, which the package brings
- a `.kandelo-disk` image; `from: "default"` takes the one of the package
- any lazy file or lazy archive assets referenced by that image
- the Workers' scripts, which the package brings
- optional UI libraries such as xterm.js for terminals

If the VFS image contains lazy files or lazy archives with relative URLs, say where they are:

```ts
await kernel.start({
  from: image,
  lazyFiles: { urlBase: new URL("/assets/", location.href).href },
});
```

## Saved Computers

A computer starts anew each time, unless it has a disk of its own:

```ts
await kernel.start({ from: image, savedComputer: { name: "my-computer" } });
```

The first start makes the disk from the image, in the browser's storage. Later starts go on where the computer stopped. Only one page can use it at a time.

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

Every computer boots from a VFS image that the kernel owns; there is no
main-thread filesystem. Labs that load arbitrary binaries at runtime (test
runners, REPLs) start from an image and then call `kernel.spawn(programBytes, argv)`
for each program, or write files between spawns with `writeFileToVfs()`.
