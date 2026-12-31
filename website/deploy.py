"""Publish the documentation site to the gh-pages branch, which GitHub Pages serves.

  python website/deploy.py           # build with every check, make the commit, say what changed
  python website/deploy.py --push    # the same, then push it

The commit is made next to the working tree: your branch, index and files stay as they are.
"""
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT = os.path.join(HERE, "out")
BRANCH = "gh-pages"


def git(*args, env=None, check=True):
    r = subprocess.run(["git", "-c", "core.autocrlf=false", "-c", "core.safecrlf=false", *args], cwd=ROOT,
                       env={**os.environ, **(env or {})}, capture_output=True, text=True, encoding="utf-8")
    if check and r.returncode:
        sys.exit(f"git {args[0]} failed: {r.stderr.strip()}")
    return r.stdout.strip() if r.returncode == 0 else ""


def main():
    if subprocess.run([sys.executable, os.path.join(HERE, "build.py")]).returncode:
        sys.exit("not published: the build has problems")

    # what's online now is the parent, so that history is kept and the push is never forced
    live = git("ls-remote", "origin", f"refs/heads/{BRANCH}").split("\t")[0]
    if live:
        git("fetch", "--quiet", "origin", live)

    with tempfile.TemporaryDirectory() as tmp:
        env = {"GIT_INDEX_FILE": os.path.join(tmp, "index")}
        git("--work-tree", OUT, "add", "--all", "--force", OUT, env=env)
        tree = git("write-tree", env=env)

    if live and git("rev-parse", f"{live}^{{tree}}") == tree:
        print("nothing changed: the site is up to date")
        return
    source = git("rev-parse", "--short", "HEAD") + (" with uncommitted changes" if git("status", "--porcelain", "-uno") else "")
    commit = git("commit-tree", tree, *(["-p", live] if live else []), "-m", f"Documentation from {source}")
    print(git("diff", "--stat", live, commit) if live else f"first version: {len(git('ls-tree', '-r', '--name-only', commit).splitlines())} files")
    print(f"made from {source}")
    if "--push" in sys.argv[1:]:
        git("push", "origin", f"{commit}:refs/heads/{BRANCH}")
        print(f"pushed to {BRANCH}")
    else:
        print("not pushed: add --push to publish")


if __name__ == "__main__":
    main()
