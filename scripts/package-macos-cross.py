"""Build and verify a universal FileTools disk image from a Linux host."""

import filecmp
from hashlib import sha256
import json
import os
from pathlib import Path
import plistlib
import shutil
from struct import unpack_from
import subprocess
import sys
import tempfile
import tomllib


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def llvm_tool(name):
    tool = shutil.which(name) or shutil.which(f"{name}-18")
    if not tool:
        raise SystemExit(f"Missing LLVM tool {name}")
    return tool


def compile_binaries(target, minimum):
    sdk = Path(os.environ.get("MACOS_SDKROOT", "")).resolve()
    if not (sdk / "usr/lib/libSystem.tbd").is_file():
        raise SystemExit("Set MACOS_SDKROOT to the absolute path of a macOS SDK")
    rust_sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    linker = Path(rust_sysroot) / "lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld/ld64.lld"
    if not linker.is_file():
        linker = llvm_tool("ld64.lld")
    env = dict(os.environ, SDKROOT=str(sdk), MACOSX_DEPLOYMENT_TARGET=minimum, CARGO_TARGET_DIR=str(target))
    package = tomllib.loads(Path("src-tauri/Cargo.toml").read_text())["package"]["name"]
    command = ["cargo", "build", "--locked", "--release", "--bin", package]
    binaries = []
    for rust_arch, apple_arch in [("aarch64", "arm64"), ("x86_64", "x86_64")]:
        triple = f"{rust_arch}-apple-darwin"
        key = triple.replace("-", "_")
        clang_target = f"--target={apple_arch}-apple-macos{minimum}"
        env[f"CC_{key}"] = "clang"
        env[f"CXX_{key}"] = "clang++"
        env[f"AR_{key}"] = llvm_tool("llvm-ar")
        env[f"RANLIB_{key}"] = llvm_tool("llvm-ranlib")
        env[f"CFLAGS_{key}"] = env[f"CXXFLAGS_{key}"] = f"-isysroot {sdk} {clang_target}"
        env[f"CARGO_TARGET_{key.upper()}_LINKER"] = "clang"
        # Clang needs a modern linker version to emit LC_BUILD_VERSION for Darwin.
        env[f"CARGO_TARGET_{key.upper()}_RUSTFLAGS"] = (
            f"-C link-arg=-mlinker-version=711 -C link-arg={clang_target} "
            f"-C link-arg=-isysroot -C link-arg={sdk} -C link-arg=-fuse-ld={linker}"
        )
        command.extend(["--target", triple])
        binaries.append(target / triple / "release" / package)
    run(*command, env=env)
    return binaries


def verify_adhoc_signature(executable, identifier):
    # Ad-hoc signing has no CMS certificate. Check the signed pages and bundle seals.
    contents = executable.parent.parent
    info = (contents / "Info.plist").read_bytes()
    resources = (contents / "_CodeSignature/CodeResources").read_bytes()
    icon = (contents / "Resources/icon.icns").read_bytes()
    if plistlib.loads(resources)["files2"]["Resources/icon.icns"]["hash2"] != sha256(icon).digest():
        raise SystemExit("Invalid icon seal")
    run(llvm_tool("llvm-lipo"), executable, "-verify_arch", "arm64", "x86_64")
    binary = memoryview(executable.read_bytes())
    if unpack_from(">II", binary) != (0xCAFEBABE, 2):
        raise SystemExit("Expected two universal Mach-O slices")
    for index in range(2):
        # fat_arch.offset and fat_arch.size in a FAT_MAGIC universal binary.
        start, size = unpack_from(">II", binary, 8 + 20 * index + 8)
        code = binary[start:start + size]
        extract = ["rcodesign", "extract", "--universal-index", str(index)]
        directory = subprocess.check_output([*extract, "code-directory-raw", executable])
        requirements = subprocess.check_output([*extract, "requirements-raw", executable])
        flags, hashes, ident, special, pages, limit = unpack_from(">6I", directory, 12)
        hash_size, algorithm, _, exponent = unpack_from("4B", directory, 36)
        if not flags & 2 or (hash_size, algorithm) != (32, 2) or special != 3 or hashes < special * hash_size:
            raise SystemExit("Expected an ad-hoc SHA-256 code directory with three sealed slots")
        if directory[ident:].split(b"\0", 1)[0] != identifier.encode() or code[limit:limit + 4] != b"\xfa\xde\x0c\xc0":
            raise SystemExit("Invalid bundle identifier or code signature boundary")
        page_size = 1 << exponent
        if limit >= len(code) or pages != (limit + page_size - 1) // page_size or len(directory) != hashes + pages * hash_size:
            raise SystemExit("Incomplete code signature")
        seals = [sha256(data).digest() for data in (resources, requirements, info)]
        for offset in range(0, limit, page_size):
            seals.append(sha256(code[offset:min(offset + page_size, limit)]).digest())
        if directory[hashes - special * hash_size:] != b"".join(seals):
            raise SystemExit(f"Invalid ad-hoc signature in Mach-O slice {index}")


def build_app(work, config, minimum, binaries):
    name = config["productName"]
    app = work / "volume" / f"{name}.app"
    contents = app / "Contents"
    executable = contents / "MacOS" / config["mainBinaryName"]
    executable.parent.mkdir(parents=True)
    resources = contents / "Resources"
    resources.mkdir()
    run("pnpm", "exec", "tauri", "icon", "src-tauri/icons/icon.png", "--output", work / "icons")
    shutil.copyfile(work / "icons/icon.icns", resources / "icon.icns")
    info = {
        "CFBundleName": name,
        "CFBundleDisplayName": name,
        "CFBundleExecutable": executable.name,
        "CFBundleIdentifier": config["identifier"],
        "CFBundleShortVersionString": config["version"],
        "CFBundleVersion": config["version"],
        "CFBundlePackageType": "APPL",
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleIconFile": "icon.icns",
        "LSMinimumSystemVersion": minimum,
        "NSHighResolutionCapable": True,
        "NSHumanReadableCopyright": config["bundle"]["copyright"],
    }
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    run(llvm_tool("llvm-lipo"), "-create", *binaries, "-output", executable)
    executable.chmod(0o755)
    run("rcodesign", "sign", "--timestamp-url", "none", app)
    verify_adhoc_signature(executable, config["identifier"])
    return executable


def create_disk_image(work, executable, name, destination):
    volume = work / "volume"
    image = work / "filetools.hfs"
    with image.open("xb") as stream:
        stream.truncate((executable.stat().st_size // (1024 * 1024) + 33) * 1024 * 1024)
    run("mkfs.hfsplus", "-v", name, image)
    run("hfsplus", image, "addall", volume)
    run("hfsplus", image, "chmod", "0755", "/" + str(executable.relative_to(volume)))
    run("hfsplus", image, "symlink", "/Applications", "/Applications")
    run("fsck.hfsplus", "-fn", image)
    dmg = work / destination.name
    run("dmg", "build", image, dmg, stdout=subprocess.DEVNULL)
    run("7z", "t", dmg, stdout=subprocess.DEVNULL)
    extracted = work / "extracted.hfs"
    run("dmg", "extract", dmg, extracted, stdout=subprocess.DEVNULL)
    if not filecmp.cmp(image, extracted, shallow=False):
        raise SystemExit("DMG verification failed: HFS+ payload changed during compression")
    for original in volume.rglob("*"):
        if original.is_file():
            relative = original.relative_to(volume)
            copy = work / "check" / relative
            copy.parent.mkdir(parents=True, exist_ok=True)
            run("hfsplus", extracted, "extract", "/" + str(relative), copy)
            if not filecmp.cmp(original, copy, shallow=False):
                raise SystemExit(f"DMG verification failed for {relative}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    dmg.replace(destination)


def main():
    config = json.loads(Path("src-tauri/tauri.conf.json").read_text())
    macos = json.loads(Path("src-tauri/tauri.macos.conf.json").read_text())["bundle"]
    if macos.get("resources") or config["bundle"].get("resources") or config["bundle"].get("externalBin"):
        raise SystemExit("Review macOS bundle resources before cross-packaging")
    if macos["macOS"]["signingIdentity"] != "-":
        raise SystemExit("Use the native macOS build for Developer ID signing")
    target = Path(sys.argv[1]).resolve()
    minimum = macos["macOS"]["minimumSystemVersion"]
    binaries = compile_binaries(target, minimum)
    release = target / "universal-apple-darwin/release"
    release.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="macos-", dir=release))
    executable = build_app(work, config, minimum, binaries)
    filename = f"{config['productName']}_{config['version']}_universal.dmg"
    create_disk_image(work, executable, config["productName"], release / "bundle/dmg" / filename)


if __name__ == "__main__":
    main()
