// Build the npm packages into npm/dist/:
//   gh-live/              the launcher, the bundled setup wizard, the Worker source, the update check (updates.mjs)
//   gh-live-<os>-<cpu>/   one per prebuilt binary found in --bins <dir> (<dir>/<rust-target>/gh-live[.exe]):
//                         package "gh-live", version <version>-<os>-<cpu> (see scripts/targets.ts)
// The version comes from cli/Cargo.toml. Usage: bun scripts/build-npm.ts [--bins artifacts]
import { chmodSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { pkgName, platformVersion, TARGETS } from "./targets.ts";

const root = join(import.meta.dir, "..");
const { values } = parseArgs({ args: Bun.argv.slice(2), options: { bins: { type: "string" } } });
const version = /^version = "([^"]+)"/m.exec(readFileSync(join(root, "cli/Cargo.toml"), "utf8"))![1];
const out = join(root, "npm/dist");
rmSync(out, { recursive: true, force: true });

// Main package.
const main = join(out, "gh-live");
mkdirSync(join(main, "worker/src"), { recursive: true });
cpSync(join(root, "npm/gh-live/bin"), join(main, "bin"), { recursive: true });
// The rustify updates template: the launcher imports it, and the binary runs it (`updates.mjs check`, `upgrade`).
cpSync(join(root, "npm/gh-live/updates.mjs"), join(main, "updates.mjs"));
for (const f of readdirSync(join(root, "worker/src"))) {
  if (f.endsWith(".ts") && !f.endsWith(".test.ts")) cpSync(join(root, "worker/src", f), join(main, "worker/src", f));
}
const common = join(main, "worker/src/common.ts");
writeFileSync(common, readFileSync(common, "utf8").replace(/export const VERSION = "[^"]*"/, `export const VERSION = "${version}"`));
for (const f of ["README.md", "LICENSE"]) cpSync(join(root, f), join(main, f));
const built = await Bun.build({ entrypoints: [join(root, "setup/setup.ts")], outdir: join(main, "dist"), naming: "setup.mjs", target: "node", format: "esm", minify: false });
if (!built.success) { console.error(built.logs); process.exit(1); }
// `gh-live/events`: the normalizer as a library (Node gets JS; TypeScript, bun and workerd get the source).
const lib = await Bun.build({ entrypoints: [join(root, "worker/src/events.ts")], outdir: join(main, "dist"), naming: "events.mjs", target: "node", format: "esm", minify: false });
if (!lib.success) { console.error(lib.logs); process.exit(1); }
const pkg = JSON.parse(readFileSync(join(root, "npm/gh-live/package.json"), "utf8"));
pkg.version = version;
pkg.optionalDependencies = Object.fromEntries(TARGETS.map(t => [pkgName(t), `npm:gh-live@${platformVersion(version, t)}`]));
writeFileSync(join(main, "package.json"), JSON.stringify(pkg, null, 2) + "\n");
chmodSync(join(main, "bin/gh-live.mjs"), 0o755);
console.log(`built ${pkg.name}@${version}`);

// Platform packages.
if (values.bins) {
  for (const t of TARGETS) {
    const exe = t.os === "win32" ? "gh-live.exe" : "gh-live";
    const bin = join(values.bins, t.rust, exe);
    if (!existsSync(bin)) { console.warn(`skip ${pkgName(t)}: no ${bin}`); continue; }
    const dir = join(out, pkgName(t));
    mkdirSync(dir, { recursive: true });
    cpSync(bin, join(dir, exe));
    chmodSync(join(dir, exe), 0o755);
    writeFileSync(join(dir, "package.json"), JSON.stringify({
      name: "gh-live", version: platformVersion(version, t), description: `The gh-live binary for ${t.os}-${t.cpu}. Install "gh-live@latest" instead.`,
      repository: pkg.repository, license: "MIT", os: [t.os], cpu: [t.cpu], files: [exe],
    }, null, 2) + "\n");
    console.log(`built gh-live@${platformVersion(version, t)} (${pkgName(t)}/)`);
  }
}
