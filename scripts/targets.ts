// The prebuilt binaries: Rust target → npm platform package. Linux builds are static (musl), so they
// run on any distro.
export const TARGETS = [
  { rust: "aarch64-apple-darwin", os: "darwin", cpu: "arm64", runner: "macos-latest" },
  { rust: "x86_64-apple-darwin", os: "darwin", cpu: "x64", runner: "macos-latest" },
  { rust: "aarch64-unknown-linux-musl", os: "linux", cpu: "arm64", runner: "ubuntu-24.04-arm" },
  { rust: "x86_64-unknown-linux-musl", os: "linux", cpu: "x64", runner: "ubuntu-latest" },
  { rust: "x86_64-pc-windows-msvc", os: "win32", cpu: "x64", runner: "windows-latest" },
] as const;
export const pkgName = (t: { os: string; cpu: string }) => `ghwh-${t.os}-${t.cpu}`;
