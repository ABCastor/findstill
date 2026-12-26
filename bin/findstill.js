#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const bin = join(root, "native-bin", "findstill");
if (!existsSync(bin)) {
  console.error("findstill native binary is missing. On Apple Silicon macOS, reinstall `findstill` or build from source with `cargo build --release`.");
  process.exit(1);
}
const env = { ...process.env };
const helper = join(root, "native-bin", "findstill-apple");
if (existsSync(helper) && !env.FINDSTILL_APPLE_HELPER) {
  env.FINDSTILL_APPLE_HELPER = helper;
}
const res = spawnSync(bin, process.argv.slice(2), { stdio: "inherit", env });
if (res.error) {
  console.error(res.error.message);
  process.exit(1);
}
process.exit(res.status ?? 1);
