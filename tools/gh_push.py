#!/usr/bin/env python3
"""通过 GitHub Git Data API 推送源码并打 tag。

github.com:443 的 git 协议在部分网络里会被重置，但 api.github.com 可达。
这里不依赖 git transport：直接把变更文件做成 blobs → tree → commit → PATCH ref。

用法：
  python tools/gh_push.py "提交说明" [--tag v0.4.0] [--release]

凭据从 `git credential fill` 读（Windows 凭据管理器 / macOS keychain 均可），
不在脚本里硬编码任何 token。
"""
import base64
import json
import os
import subprocess
import sys
import urllib.error
import urllib.request

OWNER = "q815881722"
REPO = "onpaper"
BRANCH = "main"
API = "https://api.github.com"


def token():
    p = subprocess.run(
        ["git", "credential", "fill"],
        input="protocol=https\nhost=github.com\n\n",
        text=True, capture_output=True, check=True,
    )
    fields = dict(line.split("=", 1) for line in p.stdout.strip().splitlines() if "=" in line)
    if "password" not in fields:
        sys.exit("凭据管理器里没有 github.com 的密码/token")
    return fields["password"]


TOKEN = token()


def api(method, path, body=None):
    url = path if path.startswith("http") else API + path
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {
        "Authorization": "Bearer " + TOKEN,
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": "onpaper-push",
    }
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=90) as resp:
            raw = resp.read().decode("utf-8")
            return json.loads(raw) if raw.strip() else {}
    except urllib.error.HTTPError as e:
        sys.exit(f"API {method} {path} 失败: {e.code} {e.read().decode()[:400]}")


def git(*args, check=True):
    return subprocess.run(["git", *args], text=True, capture_output=True, check=check)


def main():
    if len(sys.argv) < 2:
        sys.exit("用法: python tools/gh_push.py '提交说明' [--tag v0.4.0] [--release]")
    message = sys.argv[1]
    tag = None
    want_release = False
    args = sys.argv[2:]
    for i, a in enumerate(args):
        if a == "--tag" and i + 1 < len(args):
            tag = args[i + 1]
        if a == "--release":
            want_release = True

    # 1. 本地先落一个提交，顺便得到干净的变更清单
    git("add", "-A")
    status = git("status", "--porcelain").stdout.strip()
    if status:
        git("commit", "-m", message)
    else:
        print("工作区无改动，仍按远端 parent 创建一个空提交的 tree（仅打 tag 时用）")

    # 2. 远端当前状态
    parent = api("GET", f"/repos/{OWNER}/{REPO}/git/ref/heads/{BRANCH}")["object"]["sha"]
    parent_info = api("GET", f"/repos/{OWNER}/{REPO}/git/commits/{parent}")
    parent_tree = parent_info["tree"]["sha"]
    print(f"parent      = {parent}")
    print(f"parent tree = {parent_tree}")

    # 3. 变更文件 → blobs
    diff = git("diff", "--name-status", "HEAD^", "HEAD").stdout.strip().splitlines()
    entries = []
    for line in diff:
        parts = line.split("\t")
        status_code, paths = parts[0], parts[1:]
        if status_code.startswith(("R", "C")):
            entries.append({"path": paths[0], "sha": None})
            path = paths[1]
        else:
            path = paths[-1]
        if status_code.startswith("D"):
            entries.append({"path": path, "sha": None})
            continue
        mode = git("ls-tree", "HEAD", "--", path).stdout.split()[0]
        with open(path, "rb") as f:
            content = base64.b64encode(f.read()).decode("ascii")
        blob = api("POST", f"/repos/{OWNER}/{REPO}/git/blobs",
                   {"content": content, "encoding": "base64"})
        entries.append({"path": path, "mode": mode, "type": "blob", "sha": blob["sha"]})
        print(f"  {status_code} {mode} {path}")

    # 4. tree → commit → ref
    tree = api("POST", f"/repos/{OWNER}/{REPO}/git/trees",
               {"base_tree": parent_tree, "tree": entries})["sha"]
    commit = api("POST", f"/repos/{OWNER}/{REPO}/git/commits",
                 {"message": message, "tree": tree, "parents": [parent]})["sha"]
    api("PATCH", f"/repos/{OWNER}/{REPO}/git/refs/heads/{BRANCH}", {"sha": commit})
    print(f"new commit  = {commit}")
    print(f"files       = {len(entries)}")

    # 5. tag + release：GitHub 会为每个 tag 自动生成 Source code (zip / tar.gz)
    if tag:
        ref_path = f"/repos/{OWNER}/{REPO}/git/refs/tags/{tag}"
        try:
            api("GET", ref_path)
            api("PATCH", ref_path, {"sha": commit, "force": True})
            print(f"tag updated = {tag}")
        except SystemExit:
            api("POST", f"/repos/{OWNER}/{REPO}/git/refs",
                {"ref": f"refs/tags/{tag}", "sha": commit})
            print(f"tag created = {tag}")
        if want_release:
            rel = api("POST", f"/repos/{OWNER}/{REPO}/releases", {
                "tag_name": tag,
                "name": f"OnPaper {tag}",
                "body": "完整源码见本页自动生成的 Source code (zip / tar.gz)。\n\n"
                        "本轮：八种语言、缓存分片与 singleflight、解析层 CPU DoS 修复、"
                        "PDF/CSRF/XFF 安全加固，性能与内存对比见 README。",
                "draft": False,
                "prerelease": False,
            })
            print(f"release     = {rel.get('html_url')}")
            print(f"tar.gz      = {rel.get('tarball_url')}")
            print(f"zip         = {rel.get('zipball_url')}")

    # 6. 核对远端树与本地树
    remote = api("GET", f"/repos/{OWNER}/{REPO}/git/trees/{commit}?recursive=1")
    remote_files = {x["path"]: (x["mode"], x["sha"])
                    for x in remote["tree"] if x["type"] == "blob"}
    local_files = {}
    out = git("ls-files", "-s").stdout.strip().splitlines()
    for line in out:
        meta, path = line.split("\t", 1)
        mode, sha, _ = meta.split()
        local_files[path] = (mode, sha)
    diff_files = [p for p in set(remote_files) | set(local_files)
                  if remote_files.get(p) != local_files.get(p)]
    print(f"remote blobs= {len(remote_files)}  local blobs= {len(local_files)}  diff= {len(diff_files)}")
    for p in sorted(diff_files)[:10]:
        print("  ", p, remote_files.get(p), local_files.get(p))


if __name__ == "__main__":
    main()
