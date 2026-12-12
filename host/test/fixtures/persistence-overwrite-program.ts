import { fileURLToPath } from "node:url";

// scripts/build-programs.sh prepares test fixtures outside the package projection.
export const persistenceOverwriteProgramPath = fileURLToPath(new URL(
  "../../../local-binaries/test-fixtures/wasm32/persistence-overwrite.wasm", import.meta.url,
));
