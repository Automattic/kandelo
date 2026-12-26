import { defineConfig } from "./playwright-test";
import base from "./playwright.grouped-sdk.config";

export default defineConfig({ ...base, testMatch: "grouped-vfs-launch.spec.ts" });
