// The build reads the product manifest with the Rust image builder's parser
// (vite/mariadb-writable-layout.ts); the browser receives only the result.
import { directories } from "virtual:kandelo-mariadb-writable-layout";

const database = directories.find(entry => entry.path === "/var/lib/mysql");
if (!database) throw new Error("The MariaDB writable layout is missing /var/lib/mysql");

export const MARIADB_UID = database.uid;
export const MARIADB_GID = database.gid;
export const MARIADB_DATA_DIRS = directories
  .filter(entry => entry.uid === MARIADB_UID && entry.gid === MARIADB_GID)
  .map(entry => entry.path);
