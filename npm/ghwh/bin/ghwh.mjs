#!/usr/bin/env node
// ghwh launcher: `ghwh setup` runs the bundled wizard (JS); everything else runs the prebuilt Rust
// binary from the optional dependency for this platform: ghwh-<platform>-<arch>, an alias of ghwh@<version>-<platform>-<arch>.
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

const args = process.argv.slice(2);
if (args[0] === "setup") {
  const { main } = await import("../dist/setup.mjs");
  process.exit(await main(args.slice(1)));
}

const exe = process.platform === "win32" ? "ghwh.exe" : "ghwh";
function binary() {
  if (process.env.GHWH_BINARY) return process.env.GHWH_BINARY;
  const pkg = `ghwh-${process.platform}-${process.arch}`;
  try {
    return join(dirname(createRequire(import.meta.url).resolve(`${pkg}/package.json`)), exe);
  } catch {
    const cargo = join(homedir(), ".cargo", "bin", exe);
    if (existsSync(cargo)) return cargo;
    console.error(
      `ghwh: no prebuilt binary for ${process.platform}-${process.arch} (the optional package ${pkg} isn't installed).\n` +
      `Install it with Rust instead: cargo install ghwh   (or set GHWH_BINARY to a ghwh binary)`,
    );
    process.exit(1);
  }
}

const r = spawnSync(binary(), args, { stdio: "inherit" });
if (r.error) { console.error(`ghwh: ${r.error.message}`); process.exit(1); }
if (r.signal) process.kill(process.pid, r.signal);
process.exit(r.status ?? 1);
