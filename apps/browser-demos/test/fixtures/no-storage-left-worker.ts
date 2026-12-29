import "../../../../host/web/src/browser-kernel-worker-entry";

// The kernel Worker, in a browser that says no storage is left. The page's
// test turns this off to see the notice go.
const estimate = StorageManager.prototype.estimate;
let none = true;
StorageManager.prototype.estimate = async function () {
  return none ? { quota: 1, usage: 1 } : await estimate.call(this);
};
new BroadcastChannel("kandelo-test-storage").onmessage = () => { none = false; };
