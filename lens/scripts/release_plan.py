# SPDX-License-Identifier: Apache-2.0
"""Validate the dispatched source and required checks before a Lens release."""
import json
import os
import re
import subprocess
import sys
import tomllib
import urllib.error
import urllib.request

REQUIRED = {"signed-off", "private material, licences and notices", "lens-cpu"}
VERSION = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\Z")
SHA = re.compile(r"[0-9a-f]{40}\Z")


def validate(version, publish, ref, sha, checked_version, tag_type, tag_commit, ancestor, pages):
    if not VERSION.fullmatch(version) or version != checked_version:
        raise ValueError("version must be a canonical checked-in version")
    if publish not in ("true", "false") or (publish == "true" and version == "0.0.0"):
        raise ValueError("publishing requires a nonzero version")
    if ref != "refs/heads/main" or not SHA.fullmatch(sha):
        raise ValueError("dispatch must use main")
    if not ancestor:
        raise ValueError("dispatched commit must be on main")
    if publish == "true" and (tag_type != "tag" or tag_commit != sha):
        raise ValueError("annotated version tag must identify the dispatched main commit")
    latest = {}
    for page in pages:
        for check in page.get("check_runs", []):
            name = check.get("name")
            if name in REQUIRED and check.get("app", {}).get("id") == 15368:
                if name not in latest or check["id"] > latest[name]["id"]:
                    latest[name] = check
    if any(name not in latest or latest[name].get("status") != "completed"
           or latest[name].get("conclusion") != "success" for name in REQUIRED):
        raise ValueError("required Actions checks have not all succeeded on this commit")


def command(*args):
    return subprocess.check_output(args, text=True).strip()


def fetch_checks(url, token):
    headers = {"Accept": "application/vnd.github+json", "User-Agent": "lens-release-plan"}
    if token:
        headers["Authorization"] = "Bearer " + token
    request = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        authenticated = "yes" if token else "no"
        raise ValueError(f"GitHub check-runs HTTP {error.code} (authenticated: {authenticated})") from None


def main():
    version, publish = os.environ["VERSION"], os.environ["PUBLISH"]
    ref, sha = os.environ["GITHUB_REF"], os.environ["GITHUB_SHA"]
    if ref != "refs/heads/main":
        raise ValueError("dispatch must use main")
    # Validate before interpolating the version into a Git reference or API path.
    if not VERSION.fullmatch(version) or not SHA.fullmatch(sha):
        raise ValueError("invalid version or commit")
    with open("Cargo.toml", "rb") as source:
        checked = tomllib.load(source)["package"]["version"]
    tag_type = tag_commit = None
    if publish == "true":
        tag = "refs/tags/v" + version
        tag_type = command("git", "cat-file", "-t", tag)
        tag_commit = command("git", "rev-parse", tag + "^{commit}")
    ancestor = subprocess.run(["git", "merge-base", "--is-ancestor", sha, "origin/main"], check=False).returncode == 0
    pages = []
    page = 1
    while True:
        url = (f"https://api.github.com/repos/iokaio/munarium-lens/commits/{sha}/"
               f"check-runs?per_page=100&page={page}")
        data = fetch_checks(url, os.environ.get("GITHUB_TOKEN"))
        pages.append(data)
        if len(data["check_runs"]) < 100:
            break
        page += 1
        if page > 100:
            raise ValueError("too many check runs")
    validate(version, publish, ref, sha, checked, tag_type, tag_commit, ancestor, pages)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        output.write(f"version={version}\nsha={sha}\n")
    print(f"Release source validated: {version} at {sha}")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as error:
        print(f"Release plan refused: {error}", file=sys.stderr)
        sys.exit(1)
