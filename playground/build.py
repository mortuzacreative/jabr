"""Build the playground: the Jabr front end for wasm32, plus the shared JavaScript.

  python playground/build.py
  python -m http.server -d playground 8000     # then open http://localhost:8000

Needs the Rust target: rustup target add wasm32-unknown-unknown
"""
import os
import shutil
import subprocess

HERE = os.path.dirname(os.path.abspath(__file__))
JABRC = os.path.join(os.path.dirname(HERE), "jabrc")

subprocess.run(["cargo", "build", "-p", "jabr_web", "--release", "--target", "wasm32-unknown-unknown"], cwd=JABRC, check=True)
for src, name in [
    (os.path.join(JABRC, "target", "wasm32-unknown-unknown", "release", "jabr_web.wasm"), "jabr_web.wasm"),
    (os.path.join(JABRC, "web", "jabr.mjs"), "jabr.mjs"),
    (os.path.join(JABRC, "wasm", "host.mjs"), "host.mjs"),
]:
    shutil.copyfile(src, os.path.join(HERE, name))
    print("copied", name)
