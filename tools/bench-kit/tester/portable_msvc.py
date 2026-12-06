"""Microsoft's C++ compiler (MSVC) and the Windows SDK in a plain folder, for the one-click tester's pull-request mode.

Rust needs them to build Darner on Windows. Instead of the Visual Studio installer (which installs into Windows), this
reads Microsoft's own Visual Studio package list and downloads only the packages a 64-bit build needs: the compiler and
linker, the C runtime, and the Windows SDK's headers and libraries. Every file is checked against the SHA-256 that
Microsoft's list gives. Nothing is registered or installed: deleting the folder removes it all.

Usage:  python portable_msvc.py <folder> --license      print the licence link and exit
        python portable_msvc.py <folder> --accept       download into <folder> (the user agreed to the licence)
Prints "MSVC_ENV <json>" at the end: the folders the tester puts in PATH, INCLUDE and LIB.
"""
import hashlib
import json
import shutil
import subprocess
import sys
import urllib.request
import zipfile
from pathlib import Path

CHANNEL = "https://aka.ms/vs/17/release/channel"
HOST, TARGET = "x64", "x64"


def fetch(url):
    req = urllib.request.Request(url, headers={"User-Agent": "darner-tester"})
    with urllib.request.urlopen(req, timeout=300) as r:
        return r.read()


def download(payload, dest: Path):
    """Downloads one payload to dest (skipped when already there with the right hash)."""
    want = (payload.get("sha256") or "").lower()
    if dest.exists() and want and hashlib.sha256(dest.read_bytes()).hexdigest() == want:
        return dest.read_bytes()
    data = fetch(payload["url"])
    if want and hashlib.sha256(data).hexdigest() != want:
        sys.exit(f"STOP: {payload.get('fileName')} did not match Microsoft's checksum; nothing was installed")
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_bytes(data)
    return data


def manifests():
    channel = json.loads(fetch(CHANNEL))
    items = channel["channelItems"]
    vs = next(x for x in items if x["id"] == "Microsoft.VisualStudio.Manifests.VisualStudio")
    manifest = json.loads(fetch(vs["payloads"][0]["url"]))
    tools = next((x for x in items if x["id"] == "Microsoft.VisualStudio.Product.BuildTools"), {})
    lic = (tools.get("localizedResources") or [{}])
    lic = next((r.get("license") for r in lic if r.get("language", "").lower() == "en-us"), None) or lic[0].get("license")
    return manifest, lic


def first(packages, pid):
    """The package with this id (lower case), preferring the language-neutral or English one."""
    found = packages.get(pid.lower()) or []
    for p in found:
        if p.get("language") in (None, "neutral", "en-US"):
            return p
    return found[0] if found else None


def main():
    if len(sys.argv) < 3 or sys.argv[2] not in ("--license", "--accept"):
        sys.exit(__doc__)
    out = Path(sys.argv[1]).resolve()
    manifest, lic = manifests()
    if sys.argv[2] == "--license":
        print(lic or "https://visualstudio.microsoft.com/license-terms/")
        return
    packages = {}
    for p in manifest["packages"]:
        packages.setdefault(p["id"].lower(), []).append(p)

    # The newest MSVC: ids like microsoft.vc.14.44.17.14.tools.hostx64.targetx64.base -> 14.44.17.14
    tail = f".tools.host{HOST}.target{TARGET}.base"
    versions = {i[len("microsoft.vc."):-len(tail)] for i in packages if i.startswith("microsoft.vc.") and i.endswith(tail)}
    versions = [v for v in versions if all(x.isdigit() for x in v.split("."))]
    msvc = max(versions, key=lambda v: tuple(int(x) for x in v.split(".")))
    # The newest Windows SDK package (Win11SDK_10.0.26100 and so on).
    sdks = [i for i in packages if i.startswith(("win11sdk_10.0.", "win10sdk_10.0.")) and i.rsplit(".", 1)[-1].isdigit()]
    sdk = max(sdks, key=lambda s: int(s.rsplit(".", 1)[-1]))
    print(f"MSVC {msvc}, {packages[sdk][0]['id']}", flush=True)

    dl = out / "_downloads"
    # 1. MSVC: .vsix packages (zip files); their Contents\ go into the folder.
    names = ["crt.headers.base", f"crt.{TARGET}.desktop.base", f"crt.{TARGET}.store.base", "crt.source.base",
             f"tools.host{HOST}.target{TARGET}.base", f"tools.host{HOST}.target{TARGET}.res.base",
             f"premium.tools.host{HOST}.target{TARGET}.base"]
    for n in names:
        pkg = first(packages, f"microsoft.vc.{msvc}.{n}")
        if not pkg:
            if n.startswith("premium"):
                continue
            sys.exit(f"STOP: Microsoft's list has no microsoft.vc.{msvc}.{n}")
        for pay in pkg.get("payloads", []):
            name = pay["fileName"].replace("\\", "/").split("/")[-1]
            print(f"  MSVC {n}: {name} ({pay.get('size', 0) // 1048576} MB)", flush=True)
            f = dl / "msvc" / f"{n}-{name}"
            download(pay, f)
            with zipfile.ZipFile(f) as z:
                for e in z.infolist():
                    if e.filename.startswith("Contents/") and not e.is_dir():
                        target = out / e.filename[len("Contents/"):]
                        target.parent.mkdir(parents=True, exist_ok=True)
                        with z.open(e) as src, open(target, "wb") as dst:
                            shutil.copyfileobj(src, dst)

    # 2. Windows SDK: .msi files plus the .cab files they name, unpacked with msiexec's administrative extract
    #    (/a: copies the files out, installs nothing).
    want = ["Windows SDK for Windows Store Apps Tools-x86_en-us.msi",
            "Windows SDK for Windows Store Apps Headers-x86_en-us.msi",
            "Windows SDK for Windows Store Apps Headers OnecoreUap-x86_en-us.msi",
            "Windows SDK for Windows Store Apps Libs-x86_en-us.msi",
            "Universal CRT Headers Libraries and Sources-x86_en-us.msi",
            f"Windows SDK Desktop Headers {TARGET}-x86_en-us.msi",
            "Windows SDK Desktop Headers x86-x86_en-us.msi",
            f"Windows SDK Desktop Libs {TARGET}-x86_en-us.msi",
            f"Windows SDK Desktop Tools {TARGET}-x86_en-us.msi"]
    payloads = {p["fileName"].replace("\\", "/").split("/")[-1].lower(): p for p in first(packages, sdk)["payloads"]}
    sdkdl = dl / "sdk"
    msis, cabs = [], set()
    for m in want:
        pay = payloads.get(m.lower())
        if not pay:
            continue
        print(f"  SDK: {m} ({pay.get('size', 0) // 1048576} MB)", flush=True)
        data = download(pay, sdkdl / m)
        msis.append(sdkdl / m)
        i = 0
        while (i := data.find(b".cab", i + 4)) >= 0:
            name = data[i - 32:i + 4]
            if all(48 <= c <= 57 or 97 <= c <= 102 for c in name[:32]):
                cabs.add(name.decode("ascii"))
    for c in sorted(cabs):
        pay = payloads.get(c.lower())
        if pay:
            download(pay, sdkdl / c)
    tmp = out / "_sdk"
    for m in msis:
        r = subprocess.run(["msiexec.exe", "/a", str(m), "/quiet", "/qn", f"TARGETDIR={tmp}"])
        if r.returncode != 0:
            sys.exit(f"STOP: unpacking {m.name} failed (msiexec {r.returncode})")
    kits = out / "Windows Kits"
    if kits.exists():
        shutil.rmtree(kits)
    shutil.move(str(tmp / "Windows Kits"), str(kits))
    shutil.rmtree(tmp, ignore_errors=True)
    shutil.rmtree(dl, ignore_errors=True)

    # 3. The folders a build needs.
    vc = max((out / "VC" / "Tools" / "MSVC").iterdir(), key=lambda p: p.name)
    sdkroot = kits / "10"
    sdkver = max((p.name for p in (sdkroot / "Include").iterdir() if p.name.startswith("10.")), key=lambda v: tuple(int(x) for x in v.split(".")))
    if not (vc / "lib" / TARGET / "delayimp.lib").exists():
        sys.exit("STOP: delayimp.lib is missing from the MSVC download (Darner's build needs it)")
    env = {
        "VCINSTALLDIR": str(out / "VC") + "\\",
        "VCToolsInstallDir": str(vc) + "\\",
        "WindowsSdkDir": str(sdkroot) + "\\",
        "WindowsSDKVersion": sdkver + "\\",
        "PATH": [str(vc / "bin" / f"Host{HOST}" / TARGET), str(sdkroot / "bin" / sdkver / TARGET)],
        "INCLUDE": [str(vc / "include")] + [str(sdkroot / "Include" / sdkver / d) for d in ("ucrt", "shared", "um", "winrt", "cppwinrt")],
        "LIB": [str(vc / "lib" / TARGET), str(sdkroot / "Lib" / sdkver / "ucrt" / TARGET), str(sdkroot / "Lib" / sdkver / "um" / TARGET)],
    }
    (out / "msvc-env.json").write_text(json.dumps(env, indent=1))
    print("MSVC_ENV " + json.dumps(env), flush=True)


if __name__ == "__main__":
    main()
