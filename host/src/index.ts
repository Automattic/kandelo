// What the package gives on Node.js. Each name is a promise to its users, and
// docs/porting-guide.md lists them; kernel-authority-boundary.test.ts fails if
// the two differ. Our own code imports the modules themselves.
export { NodeKernelHost } from "./node-kernel-host";
export type { NodeImageSource, NodeKernelHostOptions, NodeStartOptions, SpawnOptions } from "./node-kernel-host";
export type { HostDiagnostic } from "./host-diagnostic";
export type { GuestTcpConnection } from "./networking/host-tcp-service";
export type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
export type { SdkToolDecision, SdkToolDelegationOptions } from "./sdk-tool-delegation";
export type { ImageSource, LazyFiles, SavedComputer, StartOptions } from "./start-options";
export type { ImageIntegrity } from "./vfs/image-integrity";
export type { VfsDirEntrySnapshot } from "./vfs/vfs";
