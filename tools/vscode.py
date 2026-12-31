"""Makes the VS Code extension for Windows: dist/jabr-vscode-VERSION-win32-x64.vsix.

Run: python tools/vscode.py            make it (run tools/release.py first: it holds that jabr.exe)
     python tools/vscode.py --test     then install it in VS Code, in a temporary profile, and test it
     python tools/vscode.py --test jabrc/target/release/jabr.exe      the same, with this jabr

A .vsix is a zip with two extra files, so this needs nothing but Python.
"""

import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile
import zipfile
from xml.sax.saxutils import escape, quoteattr

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "editors", "vscode")
FILES = ["package.json", "extension.js", "language-configuration.json", "icon.png", "README.md", "LICENSE",
         "syntaxes/jabr.tmLanguage.json", "syntaxes/markdown.tmLanguage.json"]
TYPES = {"json": "application/json", "js": "application/javascript", "mjs": "application/javascript", "png": "image/png",
         "md": "text/markdown", "txt": "text/plain", "html": "text/html", "exe": "application/octet-stream",
         "a": "application/octet-stream", "vsixmanifest": "text/xml"}


def manifest(p):
    props = {
        "Microsoft.VisualStudio.Code.Engine": p["engines"]["vscode"],
        "Microsoft.VisualStudio.Code.ExtensionDependencies": "",
        "Microsoft.VisualStudio.Code.ExtensionPack": "",
        "Microsoft.VisualStudio.Code.ExtensionKind": "workspace",
        "Microsoft.VisualStudio.Services.Links.Source": p["repository"]["url"],
        "Microsoft.VisualStudio.Services.Links.GitHub": p["repository"]["url"],
        "Microsoft.VisualStudio.Services.Links.Support": p["bugs"]["url"],
        "Microsoft.VisualStudio.Services.Links.Learn": p["homepage"],
        "Microsoft.VisualStudio.Services.Branding.Color": p["galleryBanner"]["color"],
        "Microsoft.VisualStudio.Services.Branding.Theme": p["galleryBanner"]["theme"],
        "Microsoft.VisualStudio.Services.GitHubFlavoredMarkdown": "true",
    }
    props = "\n".join(f"      <Property Id={quoteattr(k)} Value={quoteattr(v)} />" for k, v in props.items())
    return f"""<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011">
  <Metadata>
    <Identity Language="en-US" Id={quoteattr(p["name"])} Version={quoteattr(p["version"])} Publisher={quoteattr(p["publisher"])} TargetPlatform="win32-x64" />
    <DisplayName>{escape(p["displayName"])}</DisplayName>
    <Description xml:space="preserve">{escape(p["description"])}</Description>
    <Tags>{escape(",".join(p["keywords"]))}</Tags>
    <Categories>{escape(",".join(p["categories"]))}</Categories>
    <GalleryFlags>Public</GalleryFlags>
    <Properties>
{props}
    </Properties>
    <License>extension/LICENSE</License>
    <Icon>extension/icon.png</Icon>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code" />
  </Installation>
  <Dependencies />
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/README.md" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.License" Path="extension/LICENSE" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Icons.Default" Path="extension/icon.png" Addressable="true" />
  </Assets>
</PackageManifest>
"""


def make():
    with open(os.path.join(SRC, "package.json"), encoding="utf-8") as f:
        p = json.load(f)
    found = glob.glob(os.path.join(ROOT, "dist", "jabr-*-windows-x64", "jabr.exe"))
    if len(found) != 1:
        sys.exit("run tools/release.py first (dist must hold one unpacked release)")
    release = os.path.dirname(found[0])
    server = ["jabr.exe", "libjabr_rt.a"]
    server += [os.path.relpath(f, release).replace("\\", "/") for d in ("wasm", "licenses") for f in sorted(glob.glob(os.path.join(release, d, "*")))]
    out = os.path.join(ROOT, "dist", f"jabr-vscode-{p['version']}-win32-x64.vsix")
    types = "".join(f'<Default Extension=".{e}" ContentType="{t}" />' for e, t in TYPES.items())
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        z.writestr("extension.vsixmanifest", manifest(p))
        z.writestr("[Content_Types].xml", '<?xml version="1.0" encoding="utf-8"?>\n<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
                   + types + '<Override PartName="/extension/LICENSE" ContentType="text/plain" /></Types>\n')
        for f in FILES:
            z.write(os.path.join(SRC, f), "extension/" + f)
        for f in server:
            z.write(os.path.join(release, f), "extension/server/" + f)
    print(f"{out}\n{os.path.getsize(out) / 1e6:.1f} MB")
    return out, p


def test(vsix, p, jabr=None):
    code = shutil.which("code")
    if not code:
        sys.exit("VS Code's `code` command isn't on the PATH")
    # Code.exe itself, so that the tests' output and exit code come back
    app = os.path.join(os.path.dirname(os.path.dirname(code)), "Code.exe")
    tmp = tempfile.mkdtemp(prefix="jabr vscode #")  # (a hard name on purpose)
    try:
        exts = os.path.join(tmp, "extensions")
        # no jabr on the PATH: the one in the extension has to work
        path = os.pathsep.join(d for d in os.environ["PATH"].split(os.pathsep) if d and not os.path.exists(os.path.join(d, "jabr.exe")))
        env = {k: v for k, v in os.environ.items() if not k.startswith(("VSCODE_", "ELECTRON_"))} | {"PATH": path}
        common = ["--user-data-dir", os.path.join(tmp, "user"), "--extensions-dir", exts]
        r = subprocess.run([code, "--install-extension", vsix, *common], env=env, capture_output=True, text=True, timeout=60)
        print(r.stdout.strip().splitlines()[-1] if r.stdout.strip() else r.stderr)
        project = os.path.join(tmp, "project")
        shutil.copytree(os.path.join(ROOT, "examples"), os.path.join(project, "examples"))
        log = os.path.join(tmp, "result.txt")
        settings = ({"telemetry.telemetryLevel": "off", "update.mode": "none", "extensions.autoUpdate": False, "extensions.autoCheckUpdates": False,
                       "workbench.enableExperiments": False, "workbench.startupEditor": "none", "chat.disableAIFeatures": True}
                    | ({"jabr.path": os.path.abspath(jabr)} if jabr else {}))
        tests = os.path.join(SRC, "test")
        failed = 0
        for user, folder in (("user", [project]), ("user2", [])):  # with the folder open, and without one
            os.makedirs(os.path.join(tmp, user, "User"), exist_ok=True)
            with open(os.path.join(tmp, user, "User", "settings.json"), "w") as f:
                json.dump(settings, f)
            if os.path.exists(log):
                os.remove(log)
            r = subprocess.run([app, *folder, "--user-data-dir", os.path.join(tmp, user), "--extensions-dir", exts,
                                f"--extensionDevelopmentPath={tests}", f"--extensionTestsPath={os.path.join(tests, 'suite.js')}",
                                "--disable-workspace-trust", "--skip-welcome", "--skip-release-notes", "--disable-gpu"],
                               env=env | {"JABR_TEST_LOG": log, "JABR_TEST_ID": f"{p['publisher']}.{p['name']}", "JABR_TEST_ROOT": project},
                               capture_output=True, text=True, timeout=150)
            if not os.path.exists(log):
                sys.exit(f"the tests didn't start ({user}, exit {r.returncode}):\n{r.stdout[-3000:]}\n{r.stderr[-3000:]}")
            with open(log, encoding="utf-8") as f:
                print(f.read(), end="")
            failed = failed or r.returncode
        return failed
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    made = make()
    if "--test" in sys.argv:
        sys.exit(test(*made, *sys.argv[sys.argv.index("--test") + 1:]))
