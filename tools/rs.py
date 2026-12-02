#!/usr/bin/env python
"""把本地源码同步到服务器并执行命令。

用法：
  python tools/rs.py sync              # 增量上传（跳过 target/ .git/）
  python tools/rs.py sh "cargo build"  # 前台执行并输出
  python tools/rs.py bg "cargo build --release"   # 后台跑，日志写 /tmp/job.log
  python tools/rs.py tail              # 查看后台任务日志与退出码
"""
import json
import os
import stat
import sys
import time
from pathlib import Path

import paramiko

HOST = os.environ.get("BLOG_HOST", "")
USER = os.environ.get("BLOG_USER", "root")
PASS = os.environ.get("BLOG_PASS", "")
REMOTE = os.environ.get("BLOG_DIR", "/root/onpaper")

if not HOST or not PASS:
    sys.exit(
        "缺少远程凭据：请先设置环境变量\n"
        "  export BLOG_HOST=你的服务器IP\n"
        "  export BLOG_PASS=你的SSH密码\n"
        "可选：BLOG_USER（默认 root）、BLOG_DIR（默认 /root/onpaper）"
    )
LOCAL = Path(__file__).resolve().parent.parent

SKIP_DIRS = {"target", ".git", "data", "node_modules", ".sync", "__pycache__"}
STATE = LOCAL / ".sync-state.json"


def connect():
    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(
        HOST, 22, USER, PASS, timeout=30, banner_timeout=30, auth_timeout=30,
        look_for_keys=False, allow_agent=False,
    )
    return client


def ensure_remote_dir(sftp, path):
    parts = path.strip("/").split("/")
    cur = ""
    for part in parts:
        cur += "/" + part
        try:
            sftp.stat(cur)
        except IOError:
            sftp.mkdir(cur)


def iter_files(root: Path):
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for name in filenames:
            p = Path(dirpath) / name
            rel = p.relative_to(root).as_posix()
            if rel.startswith(".sync-state"):
                continue
            yield p, rel


def sh(client, command, quiet=False):
    stdin, stdout, stderr = client.exec_command(command, timeout=3600)
    stdin.close()
    out = stdout.read().decode("utf-8", "replace")
    err = stderr.read().decode("utf-8", "replace")
    code = stdout.channel.recv_exit_status()
    if not quiet:
        if out:
            sys.stdout.write(out)
        if err:
            sys.stderr.write(err)
    return code


def do_sync(client):
    sftp = client.open_sftp()
    state = {}
    if STATE.exists():
        try:
            state = json.loads(STATE.read_text("utf-8"))
        except Exception:
            state = {}

    ensure_remote_dir(sftp, REMOTE)
    changed = 0
    total = 0
    for local_path, rel in iter_files(LOCAL):
        total += 1
        st = local_path.stat()
        sig = [int(st.st_size), int(st.st_mtime)]
        if state.get(rel) == sig:
            continue
        remote_path = f"{REMOTE}/{rel}"
        ensure_remote_dir(sftp, os.path.dirname(remote_path))
        sftp.put(str(local_path), remote_path)
        state[rel] = sig
        changed += 1

    sftp.close()
    STATE.write_text(json.dumps(state), "utf-8")
    print(f"同步完成：{changed} 个文件有更新 / 共 {total} 个")


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 1
    cmd = sys.argv[1]
    client = connect()
    try:
        if cmd == "sync":
            do_sync(client)
            return 0
        if cmd == "sh":
            return sh(client, sys.argv[2])
        if cmd == "bg":
            job = sys.argv[2]
            remote = (
                f"cd {REMOTE} && rm -f /tmp/job.log /tmp/job.exit && "
                f"nohup bash -c '{job} > /tmp/job.log 2>&1; echo $? > /tmp/job.exit' "
                f">/dev/null 2>&1 & echo started"
            )
            return sh(client, remote)
        if cmd == "tail":
            sh(client, "tail -n 80 /tmp/job.log 2>/dev/null; echo '--- exit ---'; cat /tmp/job.exit 2>/dev/null || echo running")
            return 0
        print("unknown command")
        return 1
    finally:
        client.close()


if __name__ == "__main__":
    sys.exit(main())
