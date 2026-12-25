"""Build and validate the same native bundles locally and on GitHub Actions (Python 3.11+)."""
import argparse
import hashlib
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "release-assets"
MACOS_MIN_VERSION = "12.0"
LICENSES = [
    "LICENSE-MIT", "LICENSE-APACHE", "installer/format-notices.txt",
    "crates/mzip-ui/assets/icons/LICENSE-Lucide.txt",
]
TARGETS = {
    "windows-x64": ("x86_64-pc-windows-msvc", ("-setup.exe", "-portable.zip")),
    "linux-x64": ("x86_64-unknown-linux-gnu", (".deb", ".tar.gz")),
    "macos-arm64": ("aarch64-apple-darwin", (".dmg", ".app.zip")),
}


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def version():
    versions = {}
    for crate in ("cli", "ui", "explorer"):
        manifest = ROOT / f"crates/mzip-{crate}/Cargo.toml"
        versions[crate] = tomllib.loads(manifest.read_text("utf-8"))["package"]["version"]
    iss = (ROOT / "installer/mzip.iss").read_text("utf-8-sig")
    versions["Inno Setup"] = re.search(r'^#define AppVersion "(.+)"$', iss, re.M)[1]
    identity = ET.parse(ROOT / "installer/explorer/mzip.appxmanifest").find("{*}Identity")
    versions["Explorer MSIX"] = identity.attrib["Version"].rsplit(".", 1)[0]
    v = versions["ui"]
    if len(set(versions.values())) != 1 or not re.fullmatch(r"\d+\.\d+\.\d+", v):
        raise SystemExit(f"Expected matching X.Y.Z versions: {versions}")
    if os.getenv("GITHUB_REF_TYPE") == "tag" and os.getenv("GITHUB_REF_NAME") != f"v{v}":
        raise SystemExit(f"Expected tag v{v} for this source tree")
    print(f"mzip {v}", flush=True)
    return v


def copy_licenses(dest):
    dest.mkdir(parents=True, exist_ok=True)
    for name in LICENSES:
        shutil.copyfile(ROOT / name, dest / Path(name).name)


def smoke(cli, work, v):
    if subprocess.check_output([cli, "--version"]).strip() != f"mzip {v}".encode():
        raise SystemExit("Unexpected CLI version")
    sample = work / "sample.txt"
    sample.write_bytes(b"mzip release smoke test\n")
    for ext in ("zip", "zst", "lz4", "tar.zst", "tar.lz4"):
        archive = f"{sample.name}.{ext}"
        dest = f"unpacked-{ext}"
        run(cli, "compress", "-o", archive, sample.name, cwd=work)
        run(cli, "test", archive, cwd=work)
        run(cli, "extract", "-d", dest, archive, cwd=work)
        if (work / dest / sample.name).read_bytes() != sample.read_bytes():
            raise SystemExit(f"{ext} round-trip failed")


def inventory(root):
    """Compare unpacked payloads to the checked files, including embedded debug data."""
    files = {}
    for path in root.rglob("*"):
        if path.is_symlink():
            raise SystemExit("Unexpected link inside application payload")
        if path.is_file():
            with path.open("rb") as stream:
                files[path.relative_to(root).as_posix()] = hashlib.file_digest(stream, "sha256").digest()
    return files


def verify_payload(root, expected):
    if inventory(root) != expected:
        raise SystemExit("Unpacked application files differ from the checked release payload")


def windows(work, name, bins):
    # The public runner never installs a development certificate or ships an untrusted MSIX.
    compiler = shutil.which("ISCC.exe")
    for key in ("LOCALAPPDATA", "ProgramFiles(x86)", "ProgramFiles"):
        folder = Path(os.environ[key])
        if key == "LOCALAPPDATA":
            folder /= "Programs"
        candidate = folder / "Inno Setup 6/ISCC.exe"
        if candidate.is_file():
            compiler = str(candidate)
            break
    if not compiler:
        raise SystemExit("Inno Setup 6 not found")
    run(compiler, "/DMzipClassicOnly", f"/O{OUT}", f"/F{name}-setup", "installer/mzip.iss")
    portable = work / "mzip"
    copy_licenses(portable)
    for file in ("mzip.exe", "mzip-ui.exe"):
        shutil.copy2(bins / file, portable)
    with zipfile.ZipFile(OUT / f"{name}-portable.zip", "w", zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(portable.iterdir()):
            archive.write(path, f"mzip/{path.name}")
    expected = inventory(portable)
    with zipfile.ZipFile(OUT / f"{name}-portable.zip") as archive:
        archive.extractall(work / "portable")
    verify_payload(work / "portable/mzip", expected)
    # Only install on the disposable hosted runner, never on a developer desktop.
    if os.getenv("GITHUB_ACTIONS") == "true" and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted":
        installed = work / "installed"
        run(OUT / f"{name}-setup.exe", "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART",
            "/CURRENTUSER", "/TASKS=", f"/DIR={installed}")
        payload = inventory(installed)
        for generated in ("unins000.dat", "unins000.exe"):
            payload.pop(generated, None)
        expected["mzip.ico"] = hashlib.sha256((ROOT / "installer/mzip.ico").read_bytes()).digest()
        if payload != expected:
            raise SystemExit("Unexpected Windows installer payload")


def archive_types():
    source = ROOT / "crates/mzip-platform/src/unix/mime-types.txt"
    return {ext: types for ext, *types in map(str.split, source.read_text("utf8").splitlines())}


def document_types():
    return [
        {"CFBundleTypeName": f"{ext.upper()} archive", "CFBundleTypeRole": "Viewer",
         "LSHandlerRank": "Alternate", "CFBundleTypeExtensions": [ext],
         "CFBundleTypeMIMETypes": types}
        for ext, types in archive_types().items()
    ]


def macos(work, name, bins, v):
    volume = work / "volume"
    app = volume / "mzip.app"
    contents = app / "Contents"
    resources = contents / "Resources"
    copy_licenses(resources)
    mac = contents / "MacOS"
    mac.mkdir()
    for file in ("mzip", "mzip-ui"):
        shutil.copy2(bins / file, mac)
        run("lipo", mac / file, "-verify_arch", "arm64")
    icons = work / "mzip.iconset"
    icons.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale, suffix in ((1, ""), (2, "@2x")):
            px = str(size * scale)
            src = ROOT / f"installer/icons/m-{px}.png"
            if not src.exists():
                src = ROOT / "installer/icons/m-256.png"
            run("sips", "-z", px, px, src, "--out", icons / f"icon_{size}x{size}{suffix}.png")
    run("iconutil", "-c", "icns", icons, "-o", resources / "mzip.icns")
    (contents / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": "io.github.syscryer.mzip", "CFBundleName": "mzip",
        "CFBundleExecutable": "mzip-ui", "CFBundlePackageType": "APPL",
        "CFBundleDocumentTypes": document_types(),
        "CFBundleIconFile": "mzip.icns", "CFBundleVersion": v,
        "CFBundleShortVersionString": v, "NSHighResolutionCapable": True,
        "LSMinimumSystemVersion": MACOS_MIN_VERSION,
    }))
    run("plutil", "-lint", contents / "Info.plist")
    run("codesign", "--force", "--sign", "-", mac / "mzip")
    run("codesign", "--force", "--sign", "-", app)
    run("codesign", "--verify", "--deep", "--strict", app)
    run("ditto", "-c", "-k", "--norsrc", "--keepParent", app, OUT / f"{name}.app.zip")
    (volume / "Applications").symlink_to("/Applications")
    dmg = OUT / f"{name}.dmg"
    run("hdiutil", "create", "-volname", "mzip", "-srcfolder", volume, "-format", "UDZO", dmg)
    run("hdiutil", "verify", dmg)
    expected = inventory(app)
    run("ditto", "-x", "-k", OUT / f"{name}.app.zip", work / "unpacked")
    verify_payload(work / "unpacked/mzip.app", expected)
    mount = work / "mounted"
    mount.mkdir()
    run("hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, dmg)
    try:
        verify_payload(mount / "mzip.app", expected)
    finally:
        run("hdiutil", "detach", mount)


def public_member(member):
    # Strip the local builder's user and group from portable archives.
    member.uid = member.gid = 0
    member.uname = member.gname = "root"
    member.mtime = int(member.mtime)
    return member


def linux(work, name, bins, v):
    base = work / "package"
    usr = base / "usr"
    (usr / "bin").mkdir(parents=True)
    for file in ("mzip", "mzip-ui"):
        binary = usr / "bin" / file
        shutil.copy2(bins / file, binary)
        if b"not found" in subprocess.check_output(["ldd", binary], env={**os.environ, "LC_ALL": "C"}):
            raise SystemExit(f"Missing runtime library for {file}")
    copy_licenses(usr / "share/doc/mzip")
    icons = usr / "share/icons/hicolor/256x256/apps"
    icons.mkdir(parents=True)
    shutil.copyfile(ROOT / "installer/icons/m-256.png", icons / "mzip.png")
    apps = usr / "share/applications"
    apps.mkdir()
    mime = ";".join(m for types in archive_types().values() for m in types)
    (apps / "mzip.desktop").write_text(
        "[Desktop Entry]\nType=Application\nName=mzip\nExec=mzip-ui %f\nIcon=mzip\n"
        f"Terminal=false\nCategories=Utility;Archiving;\nMimeType={mime};\n", encoding="utf-8")
    if shutil.which("desktop-file-validate"):
        run("desktop-file-validate", apps / "mzip.desktop")
    with tarfile.open(OUT / f"{name}.tar.gz", "w:gz") as archive:
        archive.add(usr, arcname="mzip", filter=public_member)
    control = base / "DEBIAN"
    control.mkdir()
    (control / "control").write_text(
        f"Package: mzip\nVersion: {v}\nArchitecture: amd64\nSection: utils\nPriority: optional\n"
        "Maintainer: mzip contributors <syscryer@users.noreply.github.com>\n"
        "Depends: libc6 (>= 2.39), libgcc-s1, libstdc++6, libfontconfig1, libfreetype6, "
        "libxkbcommon-x11-0, libxcb1, libwayland-client0, libwayland-cursor0, "
        "libvulkan1, libssl3t64, desktop-file-utils, xdg-utils, xdg-desktop-portal\n"
        "Recommends: fonts-noto-cjk\nDescription: Desktop archive manager and CLI\n", encoding="utf-8")
    deb = OUT / f"{name}.deb"
    run("dpkg-deb", "--root-owner-group", "--build", base, deb)
    run("dpkg-deb", "--info", deb)
    expected = inventory(usr)
    run("dpkg-deb", "--extract", deb, work / "deb")
    verify_payload(work / "deb/usr", expected)
    with tarfile.open(OUT / f"{name}.tar.gz", "r:gz") as archive:
        archive.extractall(work / "portable", filter="data")
    verify_payload(work / "portable/mzip", expected)


def build(target, v):
    host, suffixes = TARGETS[target]
    if f"host: {host}" not in subprocess.check_output(["rustc", "-vV"], text=True).splitlines():
        raise SystemExit(f"Expected native {host} runner")
    name = f"mzip-{v}-{target}"
    OUT.mkdir(exist_ok=True)
    for suffix in suffixes:
        (OUT / (name + suffix)).unlink(missing_ok=True)
    if target == "windows-x64":
        run("powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
            "-File", "installer/build-release.ps1")
        bins = ROOT / "target/release"
    else:
        paths = {"user": Path.home(), "cargo": Path(os.getenv("CARGO_HOME", Path.home() / ".cargo")),
                 "rustup": Path(os.getenv("RUSTUP_HOME", Path.home() / ".rustup")), "workspace": ROOT}
        flags = "\x1f".join(f"--remap-path-prefix={path}={key}" for key, path in paths.items())
        env = {**os.environ, "CARGO_ENCODED_RUSTFLAGS": flags}
        if target == "macos-arm64":
            env["MACOSX_DEPLOYMENT_TARGET"] = MACOS_MIN_VERSION
        run("cargo", "build", "--release", "--locked", "-p", "mzip-ui", "-p", "mzip-cli",
            env=env)
        bins = Path(os.getenv("CARGO_TARGET_DIR", "target")).resolve() / "release"
        for file in ("mzip", "mzip-ui"):
            data = (bins / file).read_bytes()
            if any(os.fsencode(path) + b"/" in data for path in paths.values()):
                raise SystemExit(f"Found a build path in {file}")
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        smoke(bins / ("mzip.exe" if target == "windows-x64" else "mzip"), work, v)
        if target == "windows-x64":
            windows(work, name, bins)
        elif target == "macos-arm64":
            macos(work, name, bins, v)
        else:
            linux(work, name, bins, v)
    for suffix in suffixes:
        if not (OUT / (name + suffix)).stat().st_size:
            raise SystemExit(f"Empty package: {suffix}")


def collect(v):
    expected = {f"mzip-{v}-{target}{suffix}" for target, (_, suffixes) in TARGETS.items()
                for suffix in suffixes}
    actual = {p.name for p in OUT.iterdir()}
    if actual != expected:
        raise SystemExit(f"Missing: {sorted(expected - actual)}, unexpected: {sorted(actual - expected)}")
    for path in OUT.iterdir():
        if path.is_symlink() or not path.is_file() or not path.stat().st_size:
            raise SystemExit(f"Invalid or empty package: {path.name}")
    for ext in ("zip", "tar.gz"):
        path = OUT / f"mzip-{v}-source.{ext}"
        run("git", "archive", f"--format={ext}", f"--prefix=mzip-{v}/", "-o", path, "HEAD")
    sums = []
    for file in sorted(OUT.iterdir()):
        with file.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        sums.append(f"{digest}  {file.name}\n")
    (OUT / "SHA256SUMS.txt").write_text("".join(sums), encoding="ascii", newline="\n")


if __name__ == "__main__":
    os.chdir(ROOT)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["check", "build", "collect"])
    parser.add_argument("target", nargs="?", choices=TARGETS)
    args = parser.parse_args()
    if (args.command == "build") != bool(args.target):
        parser.error("Only build requires a target")
    current = version()
    if args.command == "build":
        build(args.target, current)
    elif args.command == "collect":
        collect(current)
