// The update check and `gh-live upgrade` in the JavaScript entry, npm/gh-live/bin/gh-live.mjs (README "Updates"):
// what the launcher runs itself, `setup` and `upgrade`, with bun and, where it is on PATH, node. Each test has an npm
// registry of its own on 127.0.0.1 (its `latest` is 9.9.9, every other version is itself), and a home and a cache of
// its own. Nothing that turns updates off is passed on: CI, GITHUB_ACTIONS, NODE_ENV and the like are taken out.
// cli/tests/updates.rs does the same for the binary.
import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const PACKAGE = join(import.meta.dir, "..", "npm", "gh-live");
const VERSION: string = JSON.parse(readFileSync(join(PACKAGE, "package.json"), "utf8")).version;
const USAGE = `usage: gh-live upgrade [--check] [--to <version or dist-tag>]
  Installs the latest gh-live (or --to that one) with the package manager that installed this copy.
  --check only says whether there is a newer version.
`;

/** bun, and node where it is on PATH and is node (on some machines `node` is bun). */
const runtimes: [string, string][] = [["bun", process.execPath]];
const node = Bun.which("node");
if (node && spawnSync(node, ["-p", "process.versions.bun ? '' : process.versions.node"], { encoding: "utf8" }).stdout.trim()) {
  runtimes.push(["node", node]);
}

let dir: string;
let asked: string[];
let registry: ReturnType<typeof Bun.serve>;

beforeEach(() => {
  dir = realpathSync(mkdtempSync(join(tmpdir(), "gh-live-updates-")));
  mkdirSync(join(dir, "home"));
  asked = [];
  registry = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(req) {
      const path = new URL(req.url).pathname;
      asked.push(path);
      const v = /^\/gh-live\/([^/]+)$/.exec(path)?.[1];
      if (!v) return Response.json({}, { status: 404 });
      return Response.json({ name: "gh-live", version: v === "latest" ? "9.9.9" : decodeURIComponent(v) });
    },
  });
});

afterEach(() => {
  registry.stop(true);
  rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
});

/** What turns updates off, or points the package elsewhere, in the shell running the tests. */
const STEERS = /^(CI|CONTINUOUS_INTEGRATION|GITHUB_ACTIONS|GITLAB_CI|BUILDKITE|TF_BUILD|JENKINS_URL|NODE_ENV|NO_UPDATE_NOTIFIER|SUDO_USER|NPM_CONFIG_REGISTRY|RUSTIFY_HANDBACK_TRACE|GH_LIVE_.+|GHWH_.+)$/i;

/** A user's shell with nothing that turns updates off, and the test's home, cache and registry. */
function shell(extra: Record<string, string> = {}): Record<string, string> {
  const own: Record<string, string> = {
    HOME: join(dir, "home"),
    USERPROFILE: join(dir, "home"),
    XDG_CACHE_HOME: join(dir, "cache"),
    LOCALAPPDATA: join(dir, "cache"),
    XDG_CONFIG_HOME: join(dir, "config"),
    npm_config_registry: `${registry.url.origin}/`,
    ...extra,
  };
  const kept = Object.entries(process.env).filter(([k, v]) => v !== undefined && !STEERS.test(k) && !(k.toUpperCase() in upper(own)));
  return { ...(Object.fromEntries(kept) as Record<string, string>), ...own };
}
const upper = (o: Record<string, string>) => Object.fromEntries(Object.keys(o).map(k => [k.toUpperCase(), true]));

/** Runs the launcher at `entry` with `runtime`: its exit code and what it printed. */
async function run(runtime: string, entry: string, args: string[], env = shell()) {
  const child = Bun.spawn([runtime, entry, ...args], { cwd: join(dir, "home"), env, stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  return { code, stdout, stderr };
}

/**
 * The package as `npm install -g` lays it out: <prefix>/lib/node_modules/gh-live, its commands in <prefix>/bin.
 * dist/setup.mjs is a stand-in for the wizard, which `bun run build` makes.
 */
function npmGlobal(): { root: string; bin: string } {
  const prefix = join(dir, "npm");
  const root = join(prefix, "lib", "node_modules", "gh-live");
  mkdirSync(join(root, "dist"), { recursive: true });
  for (const f of ["package.json", "updates.mjs", "bin"]) cpSync(join(PACKAGE, f), join(root, f), { recursive: true });
  writeFileSync(join(root, "dist", "setup.mjs"), `export async function main(args) { console.log("setup " + args.join(" ")); return 0; }\n`);
  mkdirSync(join(prefix, "bin"));
  for (const command of ["gh-live", "ghwh"]) symlinkSync("../lib/node_modules/gh-live/bin/gh-live.mjs", join(prefix, "bin", command));
  return { root, bin: join(prefix, "bin") };
}

/** The update check's files: each copy's state (update-check-<id>.txt) and its install lock. */
function stateFiles(): string[] {
  const cache = join(dir, "cache", "gh-live");
  return existsSync(cache) ? readdirSync(cache).filter(n => n.startsWith("update-check")) : [];
}

function state(): Record<string, string> {
  const file = stateFiles().find(n => n.endsWith(".txt"));
  if (!file) return {};
  return Object.fromEntries(readFileSync(join(dir, "cache", "gh-live", file), "utf8").split("\n").filter(l => l.includes("=")).map(l => [l.slice(0, l.indexOf("=")), l.slice(l.indexOf("=") + 1)]));
}

async function until(done: () => boolean, ms = 20_000) {
  for (const end = Date.now() + ms; Date.now() < end; await Bun.sleep(100)) if (done()) return true;
  return done();
}

// npm's global layout links the commands; Linux and macOS.
const unix = process.platform !== "win32";

for (const [name, runtime] of runtimes) {
  describe(`the JavaScript entry, with ${name}`, () => {
    test("upgrade --check says that 9.9.9 is available, for gh-live and for ghwh", async () => {
      if (unix) {
        const { bin } = npmGlobal();
        const says = `gh-live 9.9.9 is available (this is ${VERSION}).\nUpdate: npm install -g gh-live@latest\n`;
        expect(await run(runtime, join(bin, "gh-live"), ["upgrade", "--check"])).toEqual({ code: 0, stdout: says, stderr: "" });
        expect(await run(runtime, join(bin, "ghwh"), ["upgrade", "--check"])).toEqual({ code: 0, stdout: says, stderr: "" });
        expect(asked.splice(0)).toEqual(["/gh-live/latest", `/gh-live/${VERSION}`, "/gh-live/latest", `/gh-live/${VERSION}`]);
      }
      // The checkout's own copy is not a global install: it says so.
      expect(await run(runtime, join(PACKAGE, "bin", "gh-live.mjs"), ["upgrade", "--check"])).toEqual({
        code: 0,
        stdout: `gh-live 9.9.9 is available (this is ${VERSION}).\nUpdate it where it was installed (a checkout).\n`,
        stderr: "",
      });
    }, 30_000);

    test("upgrade --help prints its usage and starts no check", async () => {
      expect(await run(runtime, join(PACKAGE, "bin", "gh-live.mjs"), ["upgrade", "--help"])).toEqual({ code: 0, stdout: USAGE, stderr: "" });
      await Bun.sleep(300);
      expect(asked).toEqual([]);
      expect(stateFiles()).toEqual([]);
    });

    test.skipIf(!unix)("with CI set, setup prints only its own output and no check runs; without it, the day's check runs", async () => {
      const { bin } = npmGlobal();
      const ci = await run(runtime, join(bin, "gh-live"), ["setup", "--help"], shell({ CI: "true" }));
      expect(ci).toEqual({ code: 0, stdout: "setup --help\n", stderr: "" });
      await Bun.sleep(500);
      expect(stateFiles()).toEqual([]);
      expect(asked).toEqual([]);

      const outside = await run(runtime, join(bin, "ghwh"), ["setup", "--help"]);
      expect(outside).toEqual(ci); // and no notice: stderr isn't a terminal
      expect(await until(() => !!state().checked)).toBe(true);
      expect(state()).toMatchObject({ latest: "9.9.9", command: "npm install -g gh-live@latest" });
      await Bun.sleep(300);
      expect(asked).toEqual(["/gh-live/latest", `/gh-live/${VERSION}`]);
      expect(stateFiles()).toHaveLength(1);
    }, 30_000);
  });
}
