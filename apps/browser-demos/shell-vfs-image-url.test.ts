import assert from "node:assert/strict";
import test from "node:test";

import {
  isShellVfsImageUrl,
  isVfsImageUrl,
} from "./lib/shell-vfs-image-url";

test("recognizes source and Vite-built shell VFS image URLs", () => {
  const accepted = [
    "/shell.kandelo-disk",
    "https://example.test/assets/shell-BrtFEJTw.kandelo-disk?download=1#fragment",
    "https://example.test/assets/shell.vfs-BrtFEJTw.zst",
    "https://example.test/assets/shell.vfs-BrtFEJTw.zst?download=1#fragment",
  ];

  for (const url of accepted) {
    assert.equal(isShellVfsImageUrl(url), true, url);
  }
});

test("rejects other artifacts and shell-like filename suffixes", () => {
  const rejected = [
    "/assets/node-vfs.kandelo-disk",
    "/assets/not-shell.vfs-BrtFEJTw.zst",
    "/assets/shell-debug.kandelo-disk",
    "/assets/shell-debug.vfs-BrtFEJTw.zst",
    "/assets/shell.kandelo-disk.backup",
    "/assets/shell.vfs-BrtFEJTw.zip",
    "/assets/shell.vfs-.zst",
    "https://[invalid",
  ];

  for (const url of rejected) {
    assert.equal(isShellVfsImageUrl(url), false, url);
  }
});

test("recognizes all source and Vite-built VFS asset shapes", () => {
  const accepted = [
    "/assets/node.vfs",
    "/assets/node.vfs-BrtFEJTw",
    "/assets/node.kandelo-disk",
    "/assets/node.vfs-BrtFEJTw.zst",
    "/assets/lamp-cjaijlcm.kandelo-disk?download=1",
    "/assets/lamp.vfs-cjaijlcm.zst.vfs.zst?download=1",
  ];

  for (const url of accepted) {
    assert.equal(isVfsImageUrl(url), true, url);
  }

  const rejected = [
    "/assets/node-vfs.wasm",
    "/assets/node.kandelo-disk.backup",
    "/assets/.kandelo-disk",
    "https://[invalid",
  ];

  for (const url of rejected) {
    assert.equal(isVfsImageUrl(url), false, url);
  }
});
