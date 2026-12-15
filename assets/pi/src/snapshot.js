import { spawnSync } from "node:child_process";
import {
  closeSync, constants, fstatSync, lstatSync, openSync, readSync, readlinkSync, statfsSync,
} from "node:fs";
import { posix } from "node:path";

const FD_ROOT = "/proc/self/fd";
const O_PATH = 0o10000000;
const MAX_FILE = 32 * 1024;
const MAX_TOTAL = 96 * 1024;
const TEXT = /\.(?:c|cc|cpp|css|go|h|hpp|html|java|js|jsx|mjs|md|py|rb|rs|ts|tsx|txt)$/i;
const SENSITIVE = /credential|secret|password|passwd|token|private[-_.]?key|api[-_.]?key|id[-_.]?(?:rsa|dsa|ecdsa|ed25519)|keyring|keystore|auth[-_.]?key/i;

function requireSafe(condition) {
  if (!condition) throw new Error("Snapshot unavailable");
}

function checked(signal, operation) {
  try {
    requireSafe(!signal?.aborted);
    const result = operation();
    requireSafe(!signal?.aborted);
    return result;
  } catch {
    throw new Error(signal?.aborted ? "Phasegent snapshot cancelled" : "Phasegent snapshot unavailable");
  }
}

export function validate(files) {
  requireSafe(Array.isArray(files) && files.length >= 1 && files.length <= 8);
  const paths = [...files];
  requireSafe(new Set(paths).size === paths.length);
  for (const path of paths) {
    requireSafe(typeof path === "string" && path.length <= 240 && TEXT.test(path) && !SENSITIVE.test(path));
    for (const part of path.split("/")) {
      requireSafe(/^[a-z0-9_][a-z0-9_.-]*$/i.test(part) && !part.endsWith("."));
    }
  }
  return Object.freeze(paths);
}

function descriptor(fd) {
  return `${FD_ROOT}/${fd}`;
}

export function checkMetadata(cli, fd, expected) {
  const reader = openSync(descriptor(fd), constants.O_RDONLY | constants.O_NONBLOCK);
  function verify() {
    const stat = fstatSync(reader, { bigint: true });
    requireSafe(stat.isFile() && stat.nlink === 1n && stat.dev === expected.dev && stat.ino === expected.ino &&
      stat.ctimeNs === expected.ctimeNs && stat.mode === expected.mode && stat.size === expected.size);
  }
  try {
    verify();
    const result = spawnSync(cli, ["__pi_check_metadata_v1"], {
      cwd: "/", stdio: [reader, "pipe", "pipe"], shell: false, timeout: 2000, killSignal: "SIGKILL", maxBuffer: 128,
    });
    requireSafe(!result.error && result.status === 0 && !result.signal && result.stderr.length === 0 &&
      result.stdout.equals(Buffer.from("phasegent:pi:metadata:v1:empty\n")));
    verify();
  } finally {
    closeSync(reader);
  }
}

function inspect(cwd, path, operation, edit) {
  const opened = [];
  function pin(name, directory) {
    const fd = openSync(name, O_PATH | constants.O_NOFOLLOW | (directory ? constants.O_DIRECTORY : 0));
    opened.push(fd);
    return fd;
  }
  try {
    let fd = pin("/", true);
    for (const part of cwd.split("/").slice(1)) {
      fd = pin(`${descriptor(fd)}/${part}`, true);
    }
    requireSafe(readlinkSync(descriptor(fd)) === cwd);
    const root = fstatSync(fd, { bigint: true });
    const parts = path.split("/");
    const directories = [];
    for (const [index, part] of parts.entries()) {
      const directory = fstatSync(fd, { bigint: true });
      directories.push(directory.ino);
      if (edit) {
        requireSafe(directory.uid === BigInt(process.getuid()) && !(directory.mode & 0o7002n) &&
          (!(directory.mode & 0o020n) || directory.gid === BigInt(process.getgid())));
      }
      fd = pin(`${descriptor(fd)}/${part}`, index < parts.length - 1);
      requireSafe(fstatSync(fd, { bigint: true }).dev === root.dev);
    }
    const expected = `${cwd}/${path}`;
    function identity(handle, stat = fstatSync(handle, { bigint: true })) {
      requireSafe(stat.isFile() && stat.nlink === 1n && stat.size <= BigInt(MAX_FILE));
      requireSafe(readlinkSync(descriptor(handle)) === expected);
      return [root.dev, ...directories, stat.ino, stat.size, stat.ctimeNs, stat.mtimeNs].join(":");
    }
    const stat = fstatSync(fd, { bigint: true });
    const id = identity(fd, stat);
    if (edit) {
      const parent = descriptor(opened.at(-2));
      const mode = Number(stat.mode);
      requireSafe(id === edit.id && stat.uid === BigInt(process.getuid()) && stat.gid === BigInt(process.getgid()) &&
        (mode & 0o7202) === 0o200 && (fstatSync(opened.at(-2)).mode & 0o300) === 0o300);
      const target = `${parent}/${parts.at(-1)}`;
      checkMetadata(edit.cli, fd, stat);
      const current = lstatSync(target, { bigint: true });
      requireSafe(current.dev === stat.dev && identity(fd, current) === id);
      return edit.visit?.({ parent, target, mode: mode & 0o777 });
    }
    if (!operation) return { id, size: Number(stat.size) };
    const result = operation(fd, id, identity);
    requireSafe(identity(fd) === id);
    return result;
  } finally {
    let closed = true;
    for (const fd of opened.reverse()) {
      try {
        closeSync(fd);
      } catch {
        closed = false;
      }
    }
    requireSafe(closed);
  }
}

function checkText(text) {
  requireSafe(!/[\x00-\x08\x0b\x0e-\x1f\x7f]/.test(text) && !/-----BEGIN [^-]*PRIVATE KEY-----/.test(text));
}

export function checkOutputs(texts) {
  let total = 0;
  for (const text of texts) {
    checkText(text);
    const size = Buffer.byteLength(text);
    total += size;
    requireSafe(size <= MAX_FILE && total <= MAX_TOTAL && Buffer.from(text).toString() === text);
  }
}

function capture(cwd, paths, metadata, signal) {
  const snapshot = paths.map((path, index) => inspect(cwd, path, (fd, id, identity) => {
    const expected = metadata[index];
    requireSafe(!signal?.aborted && id === expected.id);
    const reader = openSync(descriptor(fd), constants.O_RDONLY | constants.O_NONBLOCK);
    try {
      requireSafe(identity(reader) === id);
      const size = expected.size;
      const bytes = Buffer.alloc(size);
      let count = 0;
      while (count < bytes.length) {
        requireSafe(!signal?.aborted);
        const n = readSync(reader, bytes, count, bytes.length - count, null);
        if (!n) break;
        count += n;
      }
      requireSafe(count === size);
      const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
      checkText(text);
      return Object.freeze({ path, text });
    } finally {
      closeSync(reader);
    }
  }));
  for (const [index, path] of paths.entries()) requireSafe(inspect(cwd, path).id === metadata[index].id);
  return Object.freeze(snapshot);
}

export function prepareSnapshot(cwd, files, signal) {
  return checked(signal, () => {
    requireSafe(process.platform === "linux" && ["x64", "arm64"].includes(process.arch));
    requireSafe(constants.O_NOFOLLOW && constants.O_DIRECTORY && statfsSync(FD_ROOT).type === 0x9fa0);
    requireSafe(posix.isAbsolute(cwd) && cwd !== "/" && posix.normalize(cwd) === cwd && !cwd.endsWith("/"));
    const paths = validate(files);
    const metadata = paths.map((path) => inspect(cwd, path));
    requireSafe(new Set(metadata.map((file) => file.id)).size === paths.length);
    requireSafe(metadata.reduce((total, file) => total + file.size, 0) <= MAX_TOTAL);
    return Object.freeze({
      cwd,
      files: paths,
      captureAt(index) {
        return checked(signal, () => capture(cwd, [paths[index]], [metadata[index]], signal)[0]);
      },
      withTarget(cli, visit, index) {
        if (index === undefined) {
          requireSafe(paths.length === 1);
          index = 0;
        }
        return inspect(cwd, paths[index], undefined, { id: metadata[index].id, cli, visit });
      },
      capture: () => checked(signal, () => capture(cwd, paths, metadata, signal)),
    });
  });
}
