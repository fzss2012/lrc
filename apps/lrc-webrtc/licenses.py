"""Collect the notices for the Go code linked into the two release binaries.

Run in this directory after building both targets, with the same go on PATH.
python3 licenses.py > lrc-webrtc-LICENSES.txt
"""
from collections import defaultdict
import os
from pathlib import Path
import subprocess


def go(*args, **env):
    return subprocess.check_output(["go", *args], text=True, env={**os.environ, **env}).strip()


notices = defaultdict(set)
goroot = Path(go("env", "GOROOT"))
notices[(goroot / "LICENSE").read_text(encoding="utf8")].add("Go " + go("env", "GOVERSION"))
template = "{{with .Module}}{{if not .Main}}{{.Path}} {{.Version}} {{.Dir}}{{end}}{{end}}"
for target in ["linux", "windows"]:
    modules = go("list", "-deps", "-f", template, ".", GOOS=target, GOARCH="amd64", CGO_ENABLED="0")
    for line in set(modules.splitlines()):
        if not line:
            continue
        name, version, directory = line.split(" ", 2)
        for file in ["LICENSE", "NOTICE"]:
            path = Path(directory) / file
            if file == "LICENSE" or path.exists():
                notices[path.read_text(encoding="utf8")].add(name + " " + version)

for text, packages in sorted(notices.items(), key=lambda item: min(item[1])):
    print("\n".join(sorted(packages)))
    print("-" * 72)
    print(text.strip(), end="\n\n")
