#!/usr/bin/env bun
import { createHash } from "node:crypto";
import {
  chmodSync,
  closeSync,
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readSync,
  readdirSync,
  renameSync,
  rmSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import {
  BUNDLE_ID,
  BINARY,
  CHANNELS,
  PACK_AUTHORS,
  PACK_ID,
  PACK_TITLE,
  cliName,
  errorMessage,
  expectedPackageName,
  isChannel,
  mainExeName,
  nativeAssetName,
  packOutputDir,
  releaseVersion,
  resolvedSdkVersion,
  stageDir,
  updatesArchiveName,
  verifyVpk,
  vpkSourceAssetName,
  type Channel,
} from "./velopack-version.ts";

const ARTIFACT_LIMIT = 512 * 1024 * 1024;

function check(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

function requiredEnv(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is required`);
  return value;
}

function selectedChannel(): Channel {
  const value = requiredEnv("VELOPACK_CHANNEL");
  if (!isChannel(value)) throw new Error(`Invalid VELOPACK_CHANNEL '${value}'`);
  return value;
}

function run(command: string[], capture = false, envOverrides?: Record<string, string>): string {
  const result = Bun.spawnSync(command, {
    stdout: capture ? "pipe" : "inherit",
    stderr: capture ? "pipe" : "inherit",
    stdin: "inherit",
    env: { ...process.env, ...(envOverrides ?? {}) },
  });
  if (result.exitCode !== 0) throw new Error(`${basename(command[0] ?? "command")} failed with exit code ${result.exitCode}`);
  return `${result.stdout?.toString() ?? ""}${result.stderr?.toString() ?? ""}`;
}

function requiredFile(path: string, label: string): number {
  let info: ReturnType<typeof lstatSync>;
  try {
    info = lstatSync(path);
  } catch {
    throw new Error(`Missing ${label}: ${path}`);
  }
  check(info.isFile(), `Invalid ${label}: ${path}`);
  check(info.size > 0 && info.size <= ARTIFACT_LIMIT, `Invalid ${label} size: ${path}`);
  return info.size;
}

function readMagic(path: string, length: number): Buffer {
  const fd = openSync(path, "r");
  try {
    const buffer = Buffer.alloc(length);
    const read = readSync(fd, buffer, 0, length, 0);
    return buffer.subarray(0, read);
  } finally {
    closeSync(fd);
  }
}

function verifyCliVersion(cliPath: string, version: string): void {
  const output = run([cliPath, "--version"], true).trim();
  if (output !== `phasegent ${version}`) {
    throw new Error(`CLI version mismatch: expected 'phasegent ${version}', got '${output}'`);
  }
}

function resolveCliSource(root: string, channel: Channel, version: string): string {
  const cliBuild = process.env.VELOPACK_CLI_BUILD === "1";
  const cliDir = process.env.VELOPACK_CLI_DIR;
  if (cliBuild && cliDir) throw new Error("VELOPACK_CLI_BUILD and VELOPACK_CLI_DIR are mutually exclusive");
  if (cliBuild) {
    run([
      "cargo",
      "build",
      "--locked",
      "--release",
      "--bin",
      "phasegent",
      "--features",
      "postgres,notify-dingtalk,notify-email",
    ]);
    const built = join(root, "target", "release", cliName(channel));
    requiredFile(built, "built CLI");
    return built;
  }
  if (!cliDir) throw new Error("VELOPACK_CLI_DIR is required unless VELOPACK_CLI_BUILD=1");
  const directory = resolve(root, cliDir);
  let info: ReturnType<typeof lstatSync>;
  try {
    info = lstatSync(directory);
  } catch {
    throw new Error(`Missing CLI artifact directory: ${directory}`);
  }
  check(info.isDirectory(), `Invalid CLI artifact directory: ${directory}`);
  const entries = readdirSync(directory);
  if (entries.length !== 1) throw new Error("CLI artifact directory must contain exactly one file");
  const name = entries[0] as string;
  const source = join(directory, name);
  requiredFile(source, "CLI artifact");
  const artifact = process.env.VELOPACK_CLI_ARTIFACT;
  if (artifact) {
    const expected = `phasegent-v${version}-${artifact}`;
    if (name !== expected) throw new Error(`CLI artifact name mismatch: expected '${expected}', got '${name}'`);
  } else if (!name.startsWith("phasegent-")) {
    throw new Error(`Unexpected CLI artifact name '${name}'`);
  }
  return source;
}

export function build(root: string): void {
  const channel = selectedChannel();
  const version = releaseVersion(root);
  const configured = CHANNELS[channel];
  const target = process.env.VELOPACK_TARGET || configured.target;
  if (target !== configured.target) throw new Error(`Target '${target}' does not match channel ${channel}`);
  const rustc = run(["rustc", "-vV"], true);
  const host = /^host: (\S+)$/m.exec(rustc)?.[1];
  if (host !== target) throw new Error(`rustc host ${host ?? "unknown"} does not match ${target}`);
  run([
    "cargo",
    "build",
    "--manifest-path",
    join(root, "desktop", "Cargo.toml"),
    "--release",
    "--target",
    target,
  ]);
  resolvedSdkVersion(root);
  const desktopBinary = join(root, "desktop", "target", target, "release", mainExeName(channel));
  requiredFile(desktopBinary, "desktop binary");
  const cliSource = resolveCliSource(root, channel, version);
  const stage = stageDir(root, channel);
  rmSync(stage, { recursive: true, force: true });
  mkdirSync(stage, { recursive: true });
  const stagedDesktop = join(stage, mainExeName(channel));
  const stagedCli = join(stage, cliName(channel));
  copyFileSync(desktopBinary, stagedDesktop);
  copyFileSync(cliSource, stagedCli);
  if (channel !== "win") {
    chmodSync(stagedDesktop, 0o755);
    chmodSync(stagedCli, 0o755);
  }
  verifyCliVersion(stagedCli, version);
  console.log(`Staged Phasegent Desktop ${version} for ${channel}`);
}

export function pack(root: string): void {
  const channel = selectedChannel();
  const version = releaseVersion(root);
  const resolved = resolvedSdkVersion(root);
  const vpk = verifyVpk(resolved);
  const stage = stageDir(root, channel);
  let stageInfo: ReturnType<typeof lstatSync>;
  try {
    stageInfo = lstatSync(stage);
  } catch {
    throw new Error(`Missing desktop stage directory: ${stage}`);
  }
  check(stageInfo.isDirectory(), `Invalid desktop stage directory: ${stage}`);
  const expectedFiles = [mainExeName(channel), cliName(channel)].sort();
  const actualFiles = readdirSync(stage).sort();
  if (JSON.stringify(actualFiles) !== JSON.stringify(expectedFiles)) {
    throw new Error(`Unexpected desktop stage contents: ${actualFiles.join(", ") || "empty"}`);
  }
  for (const name of expectedFiles) requiredFile(join(stage, name), `staged file ${name}`);
  const output = packOutputDir(root, channel);
  rmSync(output, { recursive: true, force: true });
  mkdirSync(output, { recursive: true });
  const args = [
    vpk.path,
    "pack",
    "--packId",
    PACK_ID,
    "--packVersion",
    version,
    "--packDir",
    stage,
    "--mainExe",
    mainExeName(channel),
    "--packTitle",
    PACK_TITLE,
    "--packAuthors",
    PACK_AUTHORS,
    "--channel",
    channel,
    "--runtime",
    CHANNELS[channel].runtime,
    "--outputDir",
    output,
  ];
  if (channel !== "osx") args.push("--delta", "None");
  if (channel === "win") args.push("--noPortable");
  if (channel === "osx") args.push("--bundleId", BUNDLE_ID);
  let temporary: string | undefined;
  try {
    let envOverrides: Record<string, string> | undefined;
    if (channel === "linux") {
      const temporaryParent = resolve(root, "desktop", "target", "velopack");
      mkdirSync(temporaryParent, { recursive: true });
      temporary = mkdtempSync(join(temporaryParent, "tmp-"));
      chmodSync(temporary, 0o700);
      envOverrides = { TMPDIR: temporary, TMP: temporary, TEMP: temporary };
    }
    run(args, false, envOverrides);
  } finally {
    if (temporary) rmSync(temporary, { recursive: true, force: true });
  }
  requiredFile(join(output, vpkSourceAssetName(channel)), "Velopack desktop artifact");
  requiredFile(join(output, `releases.${channel}.json`), "Velopack release feed");
  requiredFile(join(output, expectedPackageName(channel, version)), "Velopack full package");
  console.log(`Packed Phasegent Desktop ${version} for ${channel} with vpk ${vpk.version}`);
}

function getCaseInsensitive(value: unknown, name: string): unknown {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const lower = name.toLowerCase();
  for (const [key, item] of Object.entries(value)) {
    if (key.toLowerCase() === lower) return item;
  }
  return undefined;
}

function normalizeFeed(
  rawFeed: unknown,
  channel: Channel,
  version: string,
  outputDir: string,
  feedName: string,
): { asset: Record<string, unknown>; packageBytes: Buffer } {
  const assets = getCaseInsensitive(rawFeed, "Assets");
  if (!Array.isArray(assets) || assets.length !== 1) {
    throw new Error(`${feedName} must contain exactly one asset`);
  }
  const rawAsset: unknown = assets[0];
  if (!rawAsset || typeof rawAsset !== "object" || Array.isArray(rawAsset)) {
    throw new Error(`${feedName} contains an invalid asset`);
  }
  if (String(getCaseInsensitive(rawAsset, "Type") ?? "").toLowerCase() !== "full") {
    throw new Error(`${feedName} must contain a full package asset`);
  }
  if (String(getCaseInsensitive(rawAsset, "PackageId") ?? "") !== PACK_ID) {
    throw new Error(`${feedName} package id mismatch`);
  }
  if (String(getCaseInsensitive(rawAsset, "Version") ?? "") !== version) {
    throw new Error(`${feedName} package version mismatch`);
  }
  const fileName = String(getCaseInsensitive(rawAsset, "FileName") ?? "");
  if (
    fileName !== expectedPackageName(channel, version) ||
    fileName.includes("/") ||
    fileName.includes("\\") ||
    fileName.includes("..")
  ) {
    throw new Error(`${feedName} package file name is unsafe or unexpected`);
  }
  const packagePath = join(outputDir, fileName);
  requiredFile(packagePath, `${channel} full package`);
  const packageBytes = readFileSync(packagePath);
  const size = packageBytes.length;
  const sha1 = createHash("sha1").update(packageBytes).digest("hex");
  const sha256 = createHash("sha256").update(packageBytes).digest("hex");
  const rawSize = getCaseInsensitive(rawAsset, "Size");
  if (rawSize !== undefined && rawSize !== null) {
    if (typeof rawSize !== "number" || !Number.isSafeInteger(rawSize) || rawSize !== size) {
      throw new Error(`${feedName} size does not match the package file`);
    }
  }
  const rawSha1 = getCaseInsensitive(rawAsset, "SHA1");
  if (rawSha1 !== undefined && rawSha1 !== null) {
    if (typeof rawSha1 !== "string" || (rawSha1 !== "" && rawSha1.toLowerCase() !== sha1)) {
      throw new Error(`${feedName} SHA1 does not match the package file`);
    }
  }
  const rawSha256 = getCaseInsensitive(rawAsset, "SHA256");
  if (rawSha256 !== undefined && rawSha256 !== null) {
    if (typeof rawSha256 !== "string" || (rawSha256 !== "" && rawSha256.toLowerCase() !== sha256)) {
      throw new Error(`${feedName} SHA256 does not match the package file`);
    }
  }
  const asset = {
    PackageId: PACK_ID,
    Version: version,
    Type: "Full",
    FileName: fileName,
    SHA1: sha1,
    SHA256: sha256,
    Size: size,
    NotesMarkdown: String(getCaseInsensitive(rawAsset, "NotesMarkdown") ?? ""),
    NotesHtml: String(
      getCaseInsensitive(rawAsset, "NotesHtml") ?? getCaseInsensitive(rawAsset, "NotesHTML") ?? "",
    ),
  };
  return { asset, packageBytes };
}

function boundedDiagnosticList(values: string[], limit = 5, width = 80): string {
  const shown = values.slice(0, limit).map((value) => {
    const clipped = value.length > width ? `${value.slice(0, width)}...` : value;
    return JSON.stringify(clipped);
  });
  const remaining = values.length - shown.length;
  return `${shown.join(", ")}${remaining > 0 ? `, +${remaining} more` : ""}`;
}

function macZipEntries(path: string): string[] {
  let result: ReturnType<typeof Bun.spawnSync>;
  try {
    result = Bun.spawnSync(["/usr/bin/unzip", "-Z1", path], {
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env },
    });
  } catch {
    throw new Error("Could not list macOS desktop ZIP");
  }
  if (result.exitCode !== 0) {
    const detail = `${result.stderr?.toString() ?? ""} ${result.stdout?.toString() ?? ""}`
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 200);
    throw new Error(`Could not list macOS desktop ZIP${detail ? `: ${detail}` : ""}`);
  }
  const listing = result.stdout?.toString("utf8") ?? "";
  check(listing.length <= 4 * 1024 * 1024, "macOS desktop ZIP listing is too large");
  const lines = listing.split(/\r?\n/);
  if (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
  if (lines.length === 0) throw new Error("macOS desktop bundle is empty");
  return lines;
}

function validateNativeArtifact(channel: Channel, path: string): void {
  requiredFile(path, "Velopack desktop artifact");
  if (channel === "win") {
    const magic = readMagic(path, 2);
    if (magic.length !== 2 || magic[0] !== 0x4d || magic[1] !== 0x5a) {
      throw new Error("Windows desktop installer is not a PE executable");
    }
    return;
  }
  if (channel === "linux") {
    const magic = readMagic(path, 4);
    if (magic.length !== 4 || magic[0] !== 0x7f || magic[1] !== 0x45 || magic[2] !== 0x4c || magic[3] !== 0x46) {
      throw new Error("Linux desktop bundle is not an ELF AppImage");
    }
    return;
  }
  const magic = readMagic(path, 4);
  if (magic.length !== 4 || magic[0] !== 0x50 || magic[1] !== 0x4b || magic[2] !== 0x03 || magic[3] !== 0x04) {
    throw new Error("macOS desktop bundle is not a ZIP archive");
  }
  const expectedApp = `${PACK_TITLE}.app`;
  const entries = macZipEntries(path);
  const roots = new Set<string>();
  const entrySet = new Set<string>();
  for (const entry of entries) {
    if (entry.length === 0 || /[\0-\x1f\x7f\\]/.test(entry) || entry.startsWith("/")) {
      throw new Error("macOS desktop bundle contains an unsafe path");
    }
    const normalized = entry.endsWith("/") ? entry.slice(0, -1) : entry;
    const segments = normalized.split("/");
    if (segments.some((segment) => segment === "" || segment === "." || segment === "..")) {
      throw new Error("macOS desktop bundle contains an unsafe path");
    }
    entrySet.add(normalized);
    roots.add(segments[0] ?? "");
  }
  const metadataRoot = "__MACOSX";
  const appRoots = [...roots].filter((root) => root !== metadataRoot).sort();
  const unexpected = appRoots.filter((root) => root !== expectedApp);
  if (unexpected.length > 0) {
    throw new Error(`macOS desktop bundle has unexpected roots: ${boundedDiagnosticList(unexpected)}`);
  }
  if (!appRoots.includes(expectedApp)) {
    throw new Error(`macOS desktop bundle is missing ${expectedApp} at its root`);
  }
  const expectedPaths = [
    `${expectedApp}/Contents/MacOS/${mainExeName("osx")}`,
    `${expectedApp}/Contents/MacOS/${cliName("osx")}`,
  ];
  for (const expectedPath of expectedPaths) {
    if (!entrySet.has(expectedPath)) {
      throw new Error(`macOS desktop bundle is missing ${expectedPath}`);
    }
  }
}

async function writeZip(path: string, files: Record<string, Uint8Array>): Promise<void> {
  const directory = dirname(path);
  mkdirSync(directory, { recursive: true });
  const temporary = mkdtempSync(join(directory, ".velopack-"));
  const archivePath = join(temporary, "archive.zip");
  try {
    await Bun.Archive.write(archivePath, files, { format: "zip", compress: "store" });
    const archive = new Bun.Archive(await Bun.file(archivePath).arrayBuffer());
    const entries = await archive.files();
    const expected = Object.keys(files).sort();
    const actual = [...entries.keys()].sort();
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
      throw new Error("Update archive entry names do not match");
    }
    for (const [name, contents] of Object.entries(files)) {
      const file = entries.get(name);
      if (!file) throw new Error(`Update archive entry missing: ${name}`);
      const archived = Buffer.from(await file.arrayBuffer());
      if (!archived.equals(Buffer.from(contents))) {
        throw new Error(`Update archive entry content mismatch: ${name}`);
      }
    }
    rmSync(path, { force: true });
    renameSync(archivePath, path);
  } finally {
    rmSync(temporary, { recursive: true, force: true });
  }
}

export async function stageRelease(root: string): Promise<void> {
  const channel = selectedChannel();
  const version = releaseVersion(root);
  const output = packOutputDir(root, channel);
  const sourceNative = join(output, vpkSourceAssetName(channel));
  validateNativeArtifact(channel, sourceNative);
  const feedName = `releases.${channel}.json`;
  const feedPath = join(output, feedName);
  requiredFile(feedPath, "Velopack release feed");
  let rawFeed: unknown;
  try {
    rawFeed = JSON.parse(readFileSync(feedPath, "utf8"));
  } catch {
    throw new Error(`Invalid ${feedName}`);
  }
  const { asset, packageBytes } = normalizeFeed(rawFeed, channel, version, output, feedName);
  const fileName = String(asset.FileName);
  const nativeName = nativeAssetName(channel, version);
  const updatesName = updatesArchiveName(channel, version);
  const nativeDir = join(root, "dist", "native");
  const updatesDir = join(root, "dist", "updates");
  rmSync(nativeDir, { recursive: true, force: true });
  rmSync(updatesDir, { recursive: true, force: true });
  mkdirSync(nativeDir, { recursive: true });
  mkdirSync(updatesDir, { recursive: true });
  const stagedNative = join(nativeDir, nativeName);
  copyFileSync(sourceNative, stagedNative);
  if (channel === "linux") chmodSync(stagedNative, 0o755);
  const canonicalFeed = Buffer.from(`${JSON.stringify({ Assets: [asset] })}\n`, "utf8");
  await writeZip(join(updatesDir, updatesName), {
    [feedName]: canonicalFeed,
    [fileName]: packageBytes,
  });
  console.log(`Staged ${nativeName} and ${updatesName}`);
}

async function main(): Promise<void> {
  const mode = process.argv[2] ?? "";
  const root = resolve(import.meta.dir, "..");
  if (mode === "build") {
    build(root);
  } else if (mode === "pack") {
    pack(root);
  } else if (mode === "stage") {
    await stageRelease(root);
  } else {
    throw new Error("usage: velopack-release.ts build|pack|stage");
  }
}

if (import.meta.main) {
  try {
    await main();
  } catch (error) {
    console.error(`velopack release failed: ${errorMessage(error)}`);
    process.exitCode = 1;
  }
}
