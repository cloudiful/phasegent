import argparse
import json
import os
import re
import stat
import sys
from pathlib import Path

TAG_PATTERN = re.compile(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)")
DIGEST_PATTERN = re.compile(r"sha256:[a-f0-9]{64}")
HEX_PATTERN = re.compile(r"[a-f0-9]{64}")
FORMULA_PATTERN = re.compile(
    r'^([ \t]*)url "https://github\.com/cloudiful/phasegent/releases/download/'
    r'(v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*))/'
    r'phasegent-\2-(aarch64-apple-darwin|x86_64-unknown-linux-musl)(\.tar\.zst)?"'
    r'(\r?\n)([ \t]*)sha256 "([a-f0-9]{64})"(\r?)$',
    re.MULTILINE,
)
INSTALL_PATTERN = re.compile(
    r'^([ \t]*)bin\.install '
    r'(?:Dir\["phasegent-\*"\]\.first => "phasegent"|"phasegent")([ \t]*\r?)$',
    re.MULTILINE,
)
INSTALL_RAW = 'bin.install Dir["phasegent-*"].first => "phasegent"'
INSTALL_ARCHIVE = 'bin.install "phasegent"'
ASSET_SUFFIXES = (
    "x86_64-unknown-linux-musl",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc.exe",
    "x86_64-pc-windows-msvc.msi",
)
ARCHIVE_ASSET_SUFFIXES = (
    "x86_64-unknown-linux-musl.tar.zst",
    "aarch64-apple-darwin.tar.zst",
    "x86_64-pc-windows-msvc.tar.zst",
    "x86_64-pc-windows-msvc.msi",
)
ARCHIVE_SUFFIX = ".tar.zst"
DESKTOP_ASSET_SUFFIXES = (
    "windows-x64-setup.exe",
    "macos-arm64.zip",
    "linux-x64.AppImage",
    "windows-x64-updates.zip",
    "macos-arm64-updates.zip",
    "linux-x64-updates.zip",
)
FORMULA_SUFFIXES = ("aarch64-apple-darwin", "x86_64-unknown-linux-musl")
VELOPACK_CHANNELS = ("win", "osx", "linux")
ARTIFACT_BYTES = 512 * 1024 * 1024
CHECKSUM_BYTES = 1024 * 1024
SOURCE_BYTES = 4 * 1024 * 1024
VELOPACK_JSON_BYTES = 4 * 1024 * 1024
FORMULA_BYTES = 100000


def fail(message):
    raise SystemExit(message)


def reject_constant(value):
    raise ValueError(value)


def is_integer(value):
    return isinstance(value, int) and not isinstance(value, bool)


def parse_args():
    parser = argparse.ArgumentParser()
    parser.add_argument("--tag", required=True)
    parser.add_argument("--release-json", required=True)
    parser.add_argument("--tap", required=True)
    return parser.parse_args()


def version_parts(tag):
    match = TAG_PATTERN.fullmatch(tag)
    if not match:
        fail("Invalid release tag")
    return tuple(int(match.group(index)) for index in (1, 2, 3))


def read_text(path, maximum, label):
    try:
        info = os.lstat(path)
        if not stat.S_ISREG(info.st_mode) or info.st_size <= 0 or info.st_size > maximum:
            fail(f"Invalid {label}")
        data = Path(path).read_bytes()
    except OSError:
        fail(f"Unable to read {label}")
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        fail(f"Invalid {label}")


def read_release(path):
    text = read_text(path, 4 * 1024 * 1024, "release.json")
    try:
        return json.loads(text, parse_constant=reject_constant)
    except (ValueError, TypeError):
        fail("Invalid release.json")


def velopack_asset_names(version):
    names = {}
    for channel in VELOPACK_CHANNELS:
        names[f"releases.{channel}.json"] = VELOPACK_JSON_BYTES
        names[f"update.{channel}.json"] = VELOPACK_JSON_BYTES
        package = (
            f"PhasegentDesktop-{version}-full.nupkg"
            if channel == "win"
            else f"PhasegentDesktop-{version}-{channel}-full.nupkg"
        )
        names[package] = ARTIFACT_BYTES
    return names


def validate_release(release, tag):
    if not isinstance(release, dict):
        fail("Invalid release")
    release_id = release.get("id")
    if not is_integer(release_id) or release_id <= 0:
        fail("Expected published GitHub release")
    if release.get("tag_name") != tag or release.get("draft") is not False or \
            release.get("prerelease") is not False or release.get("immutable"):
        fail("Expected published GitHub release")
    author = release.get("author")
    if not isinstance(author, dict) or author.get("login") != "cloudiful-release[bot]":
        fail("Expected published GitHub release")
    assets = release.get("assets")
    velopack_names = velopack_asset_names(tag[1:])
    allowed_counts = (
        len(ASSET_SUFFIXES) + 1,
        len(ASSET_SUFFIXES) + len(DESKTOP_ASSET_SUFFIXES) + 1,
        len(ASSET_SUFFIXES) + len(DESKTOP_ASSET_SUFFIXES) + len(velopack_names) + 1,
    )
    if not isinstance(assets, list) or len(assets) not in allowed_counts:
        fail("Unexpected GitHub release assets")
    names = []
    for asset in assets:
        if not isinstance(asset, dict) or not isinstance(asset.get("name"), str):
            fail("Invalid release asset")
        names.append(asset["name"])
    formula_names = {
        f"phasegent-{tag}-{suffix}" for suffix in FORMULA_SUFFIXES
    }
    archive_formula_names = {
        f"phasegent-{tag}-{suffix}{ARCHIVE_SUFFIX}" for suffix in FORMULA_SUFFIXES
    }
    present = set(names)
    if present & formula_names and present & archive_formula_names:
        fail("Unexpected GitHub release assets")
    archive = bool(present & archive_formula_names)
    suffixes = ARCHIVE_ASSET_SUFFIXES if archive else ASSET_SUFFIXES
    expected = {}
    for suffix in suffixes:
        expected[f"phasegent-{tag}-{suffix}"] = ARTIFACT_BYTES
    desktop_names = {
        f"phasegent-desktop-{tag[1:]}-{suffix}" for suffix in DESKTOP_ASSET_SUFFIXES
    }
    present_desktop = present & desktop_names
    if present_desktop and present_desktop != desktop_names:
        fail("Unexpected GitHub release assets")
    if present_desktop:
        for name in desktop_names:
            expected[name] = ARTIFACT_BYTES
    present_velopack = present & set(velopack_names)
    if present_velopack and present_velopack != set(velopack_names):
        fail("Unexpected GitHub release assets")
    if present_velopack and not present_desktop:
        fail("Unexpected GitHub release assets")
    if present_velopack:
        for name, maximum in velopack_names.items():
            expected[name] = maximum
    expected["SHA256SUMS"] = CHECKSUM_BYTES
    found = {}
    for asset in assets:
        if not isinstance(asset, dict):
            fail("Invalid release asset")
        name = asset.get("name")
        if not isinstance(name, str) or name not in expected or name in found:
            fail("Invalid release asset")
        if asset.get("state") != "uploaded":
            fail("Invalid release asset")
        size = asset.get("size")
        if not is_integer(size) or size <= 0 or size > expected[name]:
            fail("Invalid release asset")
        digest = asset.get("digest")
        if not isinstance(digest, str) or not DIGEST_PATTERN.fullmatch(digest):
            fail("Invalid release asset")
        url = f"https://github.com/cloudiful/phasegent/releases/download/{tag}/{name}"
        if asset.get("browser_download_url") != url:
            fail("Invalid release asset")
        found[name] = asset
    if set(found) != set(expected):
        fail("Missing release asset")
    return found, archive


def validate_cargo(cargo, version):
    section = ""
    versions = []
    for line in re.split(r"\r?\n", cargo):
        header = re.match(r"^\s*\[([^\]]+)\]\s*(?:#.*)?$", line)
        if header:
            section = header.group(1).strip()
            continue
        if section != "package":
            continue
        match = re.match(r"""^\s*version\s*=\s*(?:"([^"]*)"|'([^']*)')\s*(?:#.*)?$""", line)
        if match:
            versions.append(match.group(1) if match.group(1) is not None else match.group(2))
    if len(versions) != 1 or versions[0] != version:
        fail("Tagged Cargo.toml version mismatch")


def validate_package_json(package_json, version):
    try:
        parsed = json.loads(package_json, parse_constant=reject_constant)
    except (ValueError, TypeError):
        fail("Invalid package.json")
    if not isinstance(parsed, dict) or not isinstance(parsed.get("version"), str) or \
            parsed.get("version") != version:
        fail("Tagged package.json version mismatch")


def validate_sources(release, tag):
    source_versions = release.get("source_versions")
    if not isinstance(source_versions, dict) or \
            set(source_versions) != {"Cargo.toml", "package.json"}:
        fail("Invalid source versions")
    for name in ("Cargo.toml", "package.json"):
        value = source_versions[name]
        if not isinstance(value, str) or not value or len(value) > SOURCE_BYTES:
            fail("Invalid source versions")
    version = tag[1:]
    validate_cargo(source_versions["Cargo.toml"], version)
    validate_package_json(source_versions["package.json"], version)


def validate_tap(tap):
    tap_path = Path(tap)
    try:
        if not stat.S_ISDIR(os.lstat(tap_path).st_mode):
            fail("Invalid tap directory")
        formula_dir = tap_path / "Formula"
        if not stat.S_ISDIR(os.lstat(formula_dir).st_mode):
            fail("Invalid tap directory")
        formula_path = formula_dir / "phasegent.rb"
        info = os.lstat(formula_path)
    except OSError:
        fail("Invalid tap directory")
    if not stat.S_ISREG(info.st_mode) or info.st_size <= 0 or info.st_size > FORMULA_BYTES or \
            info.st_nlink != 1:
        fail("Invalid phasegent formula")
    return formula_path


def update_formula(text, tag, hashes, overwrite, archive=False):
    matches = list(FORMULA_PATTERN.finditer(text))
    counts = {suffix: 0 for suffix in FORMULA_SUFFIXES}
    kinds = set()
    for match in matches:
        suffix = match.group(3)
        kinds.add(match.group(4) is not None)
        if suffix in counts:
            counts[suffix] += 1
    if any(counts[suffix] != 1 for suffix in FORMULA_SUFFIXES) or len(kinds) != 1:
        fail("Invalid phasegent formula")
    previous = matches[0].group(2)
    if any(match.group(2) != previous for match in matches):
        fail("Incoherent phasegent formula version")
    for suffix in FORMULA_SUFFIXES:
        if not isinstance(hashes.get(suffix), str) or not HEX_PATTERN.fullmatch(hashes[suffix]):
            fail("Invalid release checksum")
    if version_parts(tag) < version_parts(previous):
        fail("Refusing to downgrade Homebrew formula")
    same_version = version_parts(tag) == version_parts(previous)
    existing_archive = kinds.pop()
    install_matches = list(INSTALL_PATTERN.finditer(text))
    if len(install_matches) != 1:
        fail("Invalid phasegent formula")
    install_match = install_matches[0]
    install_is_archive = text[install_match.start():install_match.end()].strip() == INSTALL_ARCHIVE
    if install_is_archive != existing_archive:
        fail("Invalid phasegent formula")
    migrate_install = install_is_archive != archive
    result = text
    if migrate_install:
        new_install = INSTALL_ARCHIVE if archive else INSTALL_RAW
        replacement = f"{install_match.group(1)}{new_install}{install_match.group(2)}"
        result = (
            result[:install_match.start()] + replacement + result[install_match.end():]
        )
        matches = list(FORMULA_PATTERN.finditer(result))
    for match in sorted(matches, key=lambda item: item.start(), reverse=True):
        suffix = match.group(3)
        new_hash = hashes[suffix]
        if same_version and not overwrite and (
            match.group(7) != new_hash or migrate_install
        ):
            fail("Conflicting phasegent formula checksum; overwrite_release disabled")
        suffix = suffix + ARCHIVE_SUFFIX if archive else suffix
        url = f"https://github.com/cloudiful/phasegent/releases/download/{tag}/phasegent-{tag}-{suffix}"
        replacement = (
            f'{match.group(1)}url "{url}"{match.group(5)}'
            f'{match.group(6)}sha256 "{new_hash}"{match.group(8)}'
        )
        result = result[:match.start()] + replacement + result[match.end():]
    return result


def main():
    args = parse_args()
    tag = args.tag
    version_parts(tag)
    overwrite_value = os.environ.get("OVERWRITE_RELEASE")
    if overwrite_value not in ("true", "false"):
        fail("Invalid overwrite_release")
    overwrite = overwrite_value == "true"
    release = read_release(args.release_json)
    assets, archive = validate_release(release, tag)
    validate_sources(release, tag)
    hashes = {
        suffix: assets[
            f"phasegent-{tag}-{suffix}{ARCHIVE_SUFFIX if archive else ''}"
        ]["digest"][7:]
        for suffix in FORMULA_SUFFIXES
    }
    formula_path = validate_tap(args.tap)
    text = read_text(formula_path, FORMULA_BYTES, "phasegent formula")
    updated = update_formula(text, tag, hashes, overwrite, archive)
    Path(formula_path).write_bytes(updated.encode("utf-8"))


if __name__ == "__main__":
    main()
