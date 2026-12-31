// What the package gives in a browser. Each name is a promise to its users, and
// docs/porting-guide.md lists them; kernel-authority-boundary.test.ts fails if
// the two differ. Our own code imports the modules themselves.
export { BrowserKernel } from "./browser-kernel-host";
export type { BrowserImageSource, BrowserKernelOptions, BrowserStartOptions, SpawnOptions } from "./browser-kernel-host";
export type { HostDiagnostic } from "./host-diagnostic";
export type { GuestTcpConnection } from "./networking/host-tcp-service";
export type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
export type { BrowserCorsProxyConfig } from "./networking/web-gateway";
export type { ImageSource, LazyFiles, SavedComputer, StartOptions } from "./start-options";
export type { ImageIntegrity } from "./vfs/image-integrity";
export type { VfsDirEntrySnapshot } from "./vfs/vfs";
