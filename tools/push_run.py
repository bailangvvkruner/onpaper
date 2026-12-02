#!/usr/bin/env python
"""把一个本地 shell 脚本传到服务器并执行，回显输出。

用法：
  export BLOG_HOST=... BLOG_PASS=...
  python tools/push_run.py tools/warm_bench.sh [args...]
"""
import os
import sys
from pathlib import Path

import paramiko

HOST = os.environ.get("BLOG_HOST", "")
USER = os.environ.get("BLOG_USER", "root")
PASS = os.environ.get("BLOG_PASS", "")


def main():
    if len(sys.argv) < 2:
        sys.exit("用法：push_run.py <本地脚本> [参数...]")
    if not HOST or not PASS:
        sys.exit("缺少 BLOG_HOST / BLOG_PASS")

    local = Path(sys.argv[1])
    remote = f"/tmp/{local.name}"
    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(HOST, 22, USER, PASS, timeout=30,
                   look_for_keys=False, allow_agent=False)
    sftp = client.open_sftp()
    sftp.put(str(local), remote)
    sftp.chmod(remote, 0o755)
    sftp.close()

    cmd = " ".join(["bash", remote] + [f"'{a}'" for a in sys.argv[2:]])
    _stdin, stdout, stderr = client.exec_command(cmd, timeout=3600)
    for line in stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
    err = stderr.read().decode(errors="replace")
    code = stdout.channel.recv_exit_status()
    if err.strip():
        sys.stderr.write(err)
    client.close()
    sys.exit(code)


if __name__ == "__main__":
    main()
