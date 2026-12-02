import { lstatSync } from "node:fs";

export function verifiedDirectory(directory, inspect = lstatSync) {
  if (typeof directory !== "string" || directory.length === 0) return false;
  try {
    const metadata = inspect(directory);
    return metadata.isDirectory() && !metadata.isSymbolicLink();
  } catch (_) {
    return false;
  }
}
