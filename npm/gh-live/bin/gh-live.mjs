#!/usr/bin/env bun
// gh-live launcher (also installed as `ghwh`, the old name): `gh-live setup` runs the bundled wizard (JS);
// everything else runs the prebuilt Rust binary from the optional dependency for this platform:
// gh-live-<platform>-<arch>, an alias of gh-live@<version>-<platform>-<arch>.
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

const exe = process.platform === "win32" ? "gh-live.exe" : "gh-live";
const override = process.env.GH_LIVE_BINARY || process.env.GHWH_BINARY;
function binary() {
  if (override) return override;
  const pkg = `gh-live-${process.platform}-${process.arch}`;
  try {
    const directory = dirname(createRequire(import.meta.url).resolve(`${pkg}/package.json`));
    const rustify = join(directory, "bin", exe);
    return existsSync(rustify) ? rustify : join(directory, exe);
  } catch {
    const cargo = join(homedir(), ".cargo", "bin", exe);
    if (existsSync(cargo)) return cargo;
    console.error(
      `gh-live: no prebuilt binary for ${process.platform}-${process.arch} (the optional package ${pkg} isn't installed).\n` +
      `Install it with Rust instead: cargo install gh-live   (or set GH_LIVE_BINARY to a gh-live binary)`,
    );
    process.exit(1);
  }
}

// An override may point at a second installed copy of gh-live. That binary
// must execute the command once, without routing the override back here.
const r = spawnSync(binary(), args, { stdio: "inherit", env: override ? { ...process.env, GH_LIVE_DISPATCHED_BINARY: "1" } : process.env });
if (r.error) { console.error(`gh-live: ${r.error.message}`); process.exit(1); }
if (r.signal) process.kill(process.pid, r.signal);
process.exit(r.status ?? 1);
