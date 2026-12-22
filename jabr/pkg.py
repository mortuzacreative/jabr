"""Where `use` finds a dependency: the same rules as the native toolchain (jabrc/src/pkg.rs).

`use pkg` loads the package's lib.jabr and `use pkg.mod` its mod.jabr, when pkg is a dependency
in the nearest jabr.toml. A git or registry dependency lives in .jabr/deps/NAME next to that
jabr.toml (`jabr deps` puts it there); a path dependency is the folder it names.
"""

import os
import tomllib


def find_manifest(start):
    d = os.path.abspath(start)
    while True:
        f = os.path.join(d, "jabr.toml")
        if os.path.exists(f):
            with open(f, "rb") as fh:
                return d, tomllib.load(fh)
        parent = os.path.dirname(d)
        if parent == d:
            return None
        d = parent


def resolve(from_dir, parts):
    """(path, None) for a dependency's module, (None, message) for a problem, None otherwise."""
    try:
        found = find_manifest(from_dir)
    except tomllib.TOMLDecodeError as e:
        return None, f"jabr.toml: {e}"
    if found is None:
        return None
    d, manifest = found
    dep = manifest.get("dependencies", {}).get(parts[0])
    if isinstance(dep, str):
        dep = {"version": dep}  # `textkit = "^1.2"`: from the registry, installed like a git one
    if not isinstance(dep, dict):
        return None
    if "path" in dep:
        root = os.path.join(d, dep["path"])
        if not os.path.isdir(root):
            return None, (f"package '{parts[0]}' should be at {os.path.normpath(root)} (path = \"{dep['path']}\"), "
                          "but that folder doesn't exist")
    else:
        root = os.path.join(d, ".jabr", "deps", parts[0])
        if not os.path.isdir(root):
            return None, f"package '{parts[0]}' isn't installed yet: run `jabr deps` in {d}"
    rest = parts[1:] or ["lib"]
    return os.path.join(root, *rest) + ".jabr", None
