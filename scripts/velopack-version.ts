#!/usr/bin/env bun
import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { delimiter, join, resolve } from "node:path";

export const VELOPACK_VERSION = "1.2.161";
export const PACK_ID = "PhasegentDesktop";
export const PACK_TITLE = "Phasegent Desktop";
export const PACK_AUTHORS = "Cloudiful";
export const BUNDLE_ID = "com.cloudiful.PhasegentDesktop";
export const BINARY = "phasegent-desktop";

export const CHANNELS = {
  win: { target: "x86_64-pc-windows-msvc", runtime: "win-x64", platform: "windows-x64" },
  osx: { target: "aarch64-apple-darwin", runtime: "osx-arm64", platform: "macos-arm64" },
  linux: { target: "x86_64-unknown-linux-gnu", runtime: "linux-x64", platform: "linux-x64" },
} as const;

export type Channel = keyof typeof CHANNELS;

const STABLE_VERSION = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function isChannel(value: string): value is Channel {
  return Object.prototype.hasOwnProperty.call(CHANNELS, value);
}

export function mainExeName(channel: Channel): string {
  return `${BINARY}${channel === "win" ? ".exe" : ""}`;
}

export function cliName(channel: Channel): string {
  return `phasegent${channel === "win" ? ".exe" : ""}`;
}

export function expectedPackageName(channel: Channel, version: string): string {
  return channel === "win"
    ? `${PACK_ID}-${version}-full.nupkg`
    : `${PACK_ID}-${version}-${channel}-full.nupkg`;
}

export function vpkSourceAssetName(channel: Channel): string {
  if (channel === "win") return `${PACK_ID}-win-Setup.exe`;
  if (channel === "osx") return `${PACK_ID}-osx-Portable.zip`;
  return `${PACK_ID}.AppImage`;
}

export function nativeAssetName(channel: Channel, version: string): string {
  const prefix = `${BINARY}-${version}-${CHANNELS[channel].platform}`;
  if (channel === "win") return `${prefix}-setup.exe`;
  if (channel === "osx") return `${prefix}.zip`;
  return `${prefix}.AppImage`;
}

export function updatesArchiveName(channel: Channel, version: string): string {
  return `${BINARY}-${version}-${CHANNELS[channel].platform}-updates.zip`;
}

export function stageDir(root: string, channel: Channel): string {
  return join(root, "desktop", "target", "velopack", "stage", channel);
}

export function packOutputDir(root: string, channel: Channel): string {
  return join(root, "desktop", "target", "velopack", "release", channel);
}

export function releaseVersion(root: string): string {
  const rootCargo = Bun.TOML.parse(readFileSync(join(root, "Cargo.toml"), "utf8")) as {
    package?: { version?: unknown };
  };
  const desktopCargo = Bun.TOML.parse(
    readFileSync(join(root, "desktop", "Cargo.toml"), "utf8"),
  ) as { package?: { version?: unknown } };
  const packageJson = JSON.parse(readFileSync(join(root, "package.json"), "utf8")) as {
    version?: unknown;
  };
  const versions = [rootCargo.package?.version, packageJson.version, desktopCargo.package?.version];
  if (!versions.every((value): value is string => typeof value === "string" && STABLE_VERSION.test(value))) {
    throw new Error("Release manifests must contain stable MAJOR.MINOR.PATCH versions");
  }
  if (new Set(versions).size !== 1) throw new Error("Release manifest versions disagree");
  const version = versions[0] as string;
  const ref = process.env.GITHUB_REF ?? "";
  if (ref.startsWith("refs/tags/") && ref !== `refs/tags/v${version}`) {
    throw new Error(`Release tag ${ref.slice("refs/tags/".length)} does not match manifest version ${version}`);
  }
  return version;
}

export function resolvedSdkVersion(root: string): string {
  const lockPath = join(root, "desktop", "Cargo.lock");
  let text: string;
  try {
    text = readFileSync(lockPath, "utf8");
  } catch {
    throw new Error("desktop/Cargo.lock is missing; build the desktop crate first");
  }
  const lines = text.split(/\r?\n/);
  let inPackage = false;
  let name = "";
  let version = "";
  let count = 0;
  let resolved = "";
  const flush = (): void => {
    if (inPackage && name === "velopack" && version !== "") {
      count += 1;
      resolved = version;
    }
    inPackage = false;
    name = "";
    version = "";
  };
  for (const line of lines) {
    if (line === "[[package]]") {
      flush();
      inPackage = true;
      continue;
    }
    if (line.startsWith("[")) {
      flush();
      continue;
    }
    if (!inPackage) continue;
    const nameMatch = /^name = "(.*)"$/.exec(line);
    if (nameMatch?.[1] !== undefined) {
      name = nameMatch[1];
      continue;
    }
    const versionMatch = /^version = "(.*)"$/.exec(line);
    if (versionMatch?.[1] !== undefined) version = versionMatch[1];
  }
  flush();
  if (count !== 1) throw new Error("desktop/Cargo.lock must contain exactly one resolved velopack package");
  if (resolved !== VELOPACK_VERSION) {
    throw new Error(`Resolved velopack version '${resolved}' does not match required ${VELOPACK_VERSION}`);
  }
  return resolved;
}

export function findExecutable(name: string, pathValue = process.env.PATH ?? ""): string | undefined {
  const extensions =
    process.platform === "win32"
      ? (process.env.PATHEXT ?? ".EXE;.CMD;.BAT;.COM").split(";").filter(Boolean)
      : [];
  const names = [name, ...extensions.map((extension) => `${name}${extension.toLowerCase()}`)];
  for (const directory of pathValue.split(delimiter)) {
    if (!directory) continue;
    for (const candidateName of names) {
      const candidate = join(directory, candidateName);
      if (existsSync(candidate)) return candidate;
    }
  }
  return undefined;
}

export function parseVpkVersion(banner: string): string {
  const normalized = banner.replace(/\r/g, "");
  const match = /Velopack CLI ([0-9]+\.[0-9]+\.[0-9]+)/.exec(normalized);
  if (match?.[1] === undefined) throw new Error("Could not determine vpk version from --help");
  return match[1];
}

export function installedVpkVersion(vpkPath: string): string {
  let result: ReturnType<typeof Bun.spawnSync>;
  try {
    result = Bun.spawnSync([vpkPath, "--help"], {
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env },
    });
  } catch (error) {
    throw new Error(`vpk --help failed for ${vpkPath}: ${errorMessage(error)}`);
  }
  if (result.exitCode !== 0) throw new Error(`vpk --help failed for ${vpkPath}`);
  const stdout = result.stdout === undefined ? "" : result.stdout.toString();
  const stderr = result.stderr === undefined ? "" : result.stderr.toString();
  return parseVpkVersion(`${stdout}\n${stderr}`);
}

export function verifyVpk(expectedVersion = VELOPACK_VERSION): { path: string; version: string } {
  const path = findExecutable("vpk");
  if (!path) throw new Error("vpk is not available on PATH");
  const version = installedVpkVersion(path);
  if (version !== expectedVersion) {
    throw new Error(`vpk version '${version}' does not match required ${expectedVersion}`);
  }
  return { path, version };
}

function runCli(): number {
  try {
    if (process.argv.length === 2) {
      console.log(VELOPACK_VERSION);
    } else if (process.argv.length === 4 && process.argv[2] === "--vpk" && process.argv[3] !== undefined) {
      console.log(installedVpkVersion(process.argv[3]));
    } else if (process.argv.length === 3 && process.argv[2] === "--release-version") {
      const output = process.env.GITHUB_OUTPUT;
      if (!output) throw new Error("GITHUB_OUTPUT is required");
      appendFileSync(output, `version=${releaseVersion(resolve(import.meta.dir, ".."))}\n`);
    } else if (process.argv.length === 3 && process.argv[2] === "--verify-update-public-key") {
      const value = process.env.PHASEGENT_UPDATE_PUBLIC_KEY ?? "";
      const bytes = Buffer.from(value, "base64");
      if (bytes.length !== 32 || bytes.toString("base64") !== value) {
        throw new Error("Invalid PHASEGENT_UPDATE_PUBLIC_KEY");
      }
    } else {
      throw new Error(
        `usage: ${process.argv[1] ?? "velopack-version.ts"} [--vpk PATH | --release-version | --verify-update-public-key]`,
      );
    }
    return 0;
  } catch (error) {
    console.error(errorMessage(error));
    return 1;
  }
}

if (import.meta.main) {
  process.exitCode = runCli();
}
