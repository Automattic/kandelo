// What the package gives on Node.js. Each name is a promise to its users, and
// docs/porting-guide.md lists them; kernel-authority-boundary.test.ts fails if
// the two differ. Our own code imports the modules themselves.
export { NodeComputer } from "./owner/node/computer";
export { DEVICE_GROUPS } from "./owner/computer";
export type { NodeImageSource, NodeComputerOptions, NodeStartOptions, SpawnOptions } from "./owner/node/computer";
export type { HostDiagnostic } from "./shared/host-diagnostic";
export type { GuestTcpConnection } from "./networking/host-tcp-service";
export type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
export type { SdkToolDecision, SdkToolDelegationOptions } from "./owner/sdk-tool-delegation";
export type { ImageSource, LazyFiles, SavedComputer, StartOptions } from "./owner/start-options";
export type { ImageIntegrity } from "./vfs/image-integrity";
export type { VfsDirEntrySnapshot } from "./vfs/vfs";
