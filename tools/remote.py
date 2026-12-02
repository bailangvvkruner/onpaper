#!/usr/bin/env python
"""极简远程执行工具：python tools/remote.py "<command>"
凭据可用环境变量覆盖：BLOG_HOST / BLOG_USER / BLOG_PASS
"""
import os
import sys

import paramiko

HOST = os.environ.get("BLOG_HOST", "")
USER = os.environ.get("BLOG_USER", "root")
PASS = os.environ.get("BLOG_PASS", "")

if not HOST or not PASS:
    sys.exit("缺少远程凭据：请设置 BLOG_HOST 与 BLOG_PASS 环境变量")


def connect() -> paramiko.SSHClient:
    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(
        HOST,
        port=22,
        username=USER,
        password=PASS,
        timeout=25,
        banner_timeout=25,
        auth_timeout=25,
        look_for_keys=False,
        allow_agent=False,
    )
    return client


def main() -> int:
    command = sys.argv[1] if len(sys.argv) > 1 else "echo hello"
    client = connect()
    try:
        stdin, stdout, stderr = client.exec_command(command, timeout=1800)
        stdin.close()
        out = stdout.read().decode("utf-8", "replace")
        err = stderr.read().decode("utf-8", "replace")
        code = stdout.channel.recv_exit_status()
        if out:
            sys.stdout.write(out)
        if err:
            sys.stderr.write(err)
        return code
    finally:
        client.close()


if __name__ == "__main__":
    sys.exit(main())
