#!/usr/bin/env python
"""把 kite 站点的内容导入 onpaper 压测实例，保证两边同源同量。

用法：
  export BLOG_HOST=... BLOG_PASS=...
  python tools/prep_bench.py --port 18092 --user admin --password xxx

做三件事：
  1. 通过 SSH 读 /root/kite-site/content 下的 markdown
  2. 打成 Hugo 结构的 zip（content/posts/*/index.md）
  3. 登录 onpaper 后台，POST /admin/backup/import（mode=replace）
"""
import argparse
import io
import os
import re
import sys
import zipfile

import paramiko
import requests

HOST = os.environ.get("BLOG_HOST", "")
SSH_USER = os.environ.get("BLOG_USER", "root")
SSH_PASS = os.environ.get("BLOG_PASS", "")
REMOTE_SITE = "/root/kite-site"


def remote_files(subdir):
    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(
        HOST, 22, SSH_USER, SSH_PASS, timeout=30,
        look_for_keys=False, allow_agent=False,
    )
    sftp = client.open_sftp()
    out = []

    def walk(path):
        for attr in sftp.listdir_attr(path):
            full = f"{path}/{attr.filename}"
            if attr.st_mode and (attr.st_mode & 0o170000) == 0o040000:
                walk(full)
            else:
                with sftp.open(full, "rb") as fh:
                    out.append((full[len(REMOTE_SITE) + 1:], fh.read()))

    walk(f"{REMOTE_SITE}/{subdir}")
    sftp.close()
    client.close()
    return out


def build_zip(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
        for path, data in files:
            zf.writestr(path, data)
    return buf.getvalue()


def csrf_of(html):
    m = re.search(r'name="_csrf"\s+value="([^"]+)"', html)
    return m.group(1) if m else ""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", default="18092")
    ap.add_argument("--user", default="admin")
    ap.add_argument("--password", required=True)
    ap.add_argument("--mode", default="replace", choices=["replace", "merge"])
    args = ap.parse_args()

    base = f"http://{HOST}:{args.port}"
    files = remote_files("content")
    md = [p for p, _ in files if p.endswith(".md")]
    print(f"远端内容 {len(files)} 个文件，其中 markdown {len(md)} 篇")
    blob = build_zip(files)
    print(f"zip {len(blob) / 1024:.1f} KB")

    s = requests.Session()
    r = s.get(f"{base}/admin/login", timeout=20)
    token = csrf_of(r.text)
    r = s.post(
        f"{base}/admin/login",
        data={"username": args.user, "password": args.password, "_csrf": token},
        allow_redirects=True,
        timeout=20,
    )
    if "/admin/login" in r.url:
        sys.exit(f"登录失败：{r.status_code} {r.url}")

    r = s.get(f"{base}/admin/import", timeout=20)
    token = csrf_of(r.text)
    if not token:
        sys.exit("拿不到导入页 CSRF")

    r = s.post(
        f"{base}/admin/backup/import",
        data={"_csrf": token, "mode": args.mode},
        files={"file": ("kite-content.zip", blob, "application/zip")},
        allow_redirects=True,
        timeout=120,
    )
    print(f"导入响应 {r.status_code} {r.url}")
    body = re.sub(r"<[^>]+>", " ", r.text)
    body = re.sub(r"\s+", " ", body)
    m = re.search(r"(导入[^。]{0,120})", body)
    print("页面提示：", m.group(1) if m else body[:200])

    r = s.get(f"{base}/sitemap.xml", timeout=20)
    locs = re.findall(r"<loc>([^<]+)</loc>", r.text)
    print(f"导入后 sitemap {len(locs)} 条：")
    for u in locs:
        print("  ", u)


if __name__ == "__main__":
    main()
