// The prebuilt binaries. Linux builds are static (musl), so they run on any distro.
// On npm there is only the "gh-live" package: each binary is a prerelease version of it (gh-live@<version>-<os>-<cpu>,
// dist-tag <os>-<cpu>), and the main version pulls the right one in through an alias, installed as
// node_modules/gh-live-<os>-<cpu> (pkgName), which is where the launcher looks.
export const TARGETS = [
  { rust: "aarch64-apple-darwin", os: "darwin", cpu: "arm64", runner: "macos-latest" },
  { rust: "x86_64-apple-darwin", os: "darwin", cpu: "x64", runner: "macos-latest" },
  { rust: "aarch64-unknown-linux-musl", os: "linux", cpu: "arm64", runner: "ubuntu-24.04-arm" },
  { rust: "x86_64-unknown-linux-musl", os: "linux", cpu: "x64", runner: "ubuntu-latest" },
  { rust: "aarch64-pc-windows-msvc", os: "win32", cpu: "arm64", runner: "windows-11-arm" },
  { rust: "x86_64-pc-windows-msvc", os: "win32", cpu: "x64", runner: "windows-latest" },
] as const;
export const pkgName = (t: { os: string; cpu: string }) => `gh-live-${t.os}-${t.cpu}`;
export const platformTag = (t: { os: string; cpu: string }) => `${t.os}-${t.cpu}`;
export const platformVersion = (version: string, t: { os: string; cpu: string }) => `${version}-${platformTag(t)}`;
