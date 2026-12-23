#!/usr/bin/env python3
"""Builds dist/Amber-android.apk, for phones and tablets and for the x86
computers that run Android apps.

    packaging/android/make-apk.py [--no-build]

Needs the Android SDK (build-tools and a platform) in ANDROID_HOME, the NDK
in ANDROID_NDK_HOME, Java, and the two Rust targets:

    rustup target add aarch64-linux-android x86_64-linux-android

AMBER_KEYSTORE and AMBER_KEYSTORE_PASSWORD name the key to sign with. An
update installs over Amber only when signed with the same key, so releases
always use Amber's own. Without them a throwaway key is made, which is
enough to try a build out.
"""

import os
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
# The same as minSdkVersion in AndroidManifest.xml.
API = 30
ABIS = {"arm64-v8a": "aarch64-linux-android", "x86_64": "x86_64-linux-android"}
WINDOWS = os.name == "nt"


def run(*args, **kwargs):
    subprocess.run([str(a) for a in args], check=True, **kwargs)


def folder(*names):
    for name in names:
        if os.environ.get(name):
            return Path(os.environ[name])
    sys.exit(f"Set {names[0]}")


def newest(parent):
    def numbers(path):
        return [int(n) for n in re.findall(r"\d+", path.name)]

    found = [p for p in parent.iterdir() if p.is_dir() and re.search(r"\d", p.name)]
    # Leaves out previews such as 37.0.0-rc1.
    found = [p for p in found if "rc" not in p.name] or found
    return max(found, key=numbers)


def java(name):
    home = os.environ.get("JAVA_HOME")
    return Path(home) / "bin" / name if home else name


def build(target_dir):
    ndk = folder("ANDROID_NDK_HOME", "ANDROID_NDK_LATEST_HOME", "ANDROID_NDK_ROOT")
    tools = next((ndk / "toolchains/llvm/prebuilt").iterdir()) / "bin"
    env = dict(os.environ)
    # Leaves the names of functions out: they only make the download larger.
    env["CARGO_PROFILE_RELEASE_STRIP"] = "symbols"
    env["CARGO_TARGET_DIR"] = str(target_dir)
    for target in ABIS.values():
        clang = tools / f"{target}{API}-clang{'.cmd' if WINDOWS else ''}"
        name = target.replace("-", "_")
        env[f"CARGO_TARGET_{name.upper()}_LINKER"] = str(clang)
        env[f"CC_{name}"] = str(clang)
        env[f"AR_{name}"] = str(tools / f"llvm-ar{'.exe' if WINDOWS else ''}")
        run(
            *("cargo", "rustc", "--release", "--locked", "--lib"),
            *("--crate-type", "cdylib", "--target", target),
            cwd=ROOT,
            env=env,
        )


def main():
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    if "--no-build" not in sys.argv:
        build(target_dir)

    sdk = folder("ANDROID_HOME", "ANDROID_SDK_ROOT")
    tools = newest(sdk / "build-tools")
    platform = newest(sdk / "platforms") / "android.jar"
    exe = ".exe" if WINDOWS else ""

    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    version = re.search(r'^version = "(\d+)\.(\d+)\.(\d+)', cargo, re.M).groups()
    major, minor, patch = map(int, version)
    # Android installs an update only when this number is higher.
    code = major * 1_000_000 + minor * 1_000 + patch

    work = target_dir / "apk"
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True)
    run(tools / f"aapt2{exe}", "compile", "--dir", HERE / "res", "-o", work / "res.zip")
    run(
        *(tools / f"aapt2{exe}", "link", "-o", work / "base.apk", "-I", platform),
        *("--manifest", HERE / "AndroidManifest.xml", work / "res.zip"),
        *("--version-code", code, "--version-name", ".".join(version)),
    )
    with zipfile.ZipFile(work / "base.apk", "a", zipfile.ZIP_DEFLATED, compresslevel=9) as apk:
        for abi, target in ABIS.items():
            lib = target_dir / target / "release" / "libamber.so"
            apk.write(lib, f"lib/{abi}/libamber.so")
    run(tools / f"zipalign{exe}", "-f", "4", work / "base.apk", work / "aligned.apk")

    env = dict(os.environ)
    keystore = env.get("AMBER_KEYSTORE")
    if not keystore:
        print("No AMBER_KEYSTORE: signing with a throwaway key", file=sys.stderr)
        keystore = work / "throwaway.p12"
        env["AMBER_KEYSTORE_PASSWORD"] = "throwaway"
        run(
            *(java("keytool"), "-genkeypair", "-keystore", keystore),
            *("-storetype", "PKCS12", "-alias", "amber", "-keyalg", "RSA"),
            *("-keysize", "2048", "-validity", "30", "-dname", "CN=Amber test"),
            *("-storepass:env", "AMBER_KEYSTORE_PASSWORD"),
            env=env,
        )
    out = ROOT / "dist" / "Amber-android.apk"
    out.parent.mkdir(exist_ok=True)
    signer = [java("java"), "-jar", tools / "lib" / "apksigner.jar"]
    run(
        *(*signer, "sign", "--ks", keystore, "--ks-key-alias", "amber"),
        *("--ks-pass", "env:AMBER_KEYSTORE_PASSWORD", "--v4-signing-enabled", "false"),
        *("--out", out, work / "aligned.apk"),
        env=env,
    )
    run(*signer, "verify", "--print-certs", out)
    print(f"{out}: {out.stat().st_size / 1e6:.1f} MB")


main()
