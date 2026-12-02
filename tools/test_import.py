#!/usr/bin/env python
"""智能识别与多平台迁移的端到端测试。

用法：
  IMPORT_HOST=127.0.0.1 IMPORT_PORT=18081 IMPORT_PASS=testpass123 python tools/test_import.py

会对目标实例执行：
  - Hugo（TOML frontmatter + static 图片）ZIP 导入
  - Halo JSON（含草稿）导入
  - WordPress WXR（CDATA + script 载荷）导入
  - Ghost JSON 导入
  - Hexo ZIP（YAML frontmatter + <!-- more -->）导入
  - Kite 项目备份 ZIP（kite.yaml + content/，含凭据与私钥跳过）
  - ZIP 目录穿越（../../evil.png）
  - 智能粘贴：富文本 / 内联 base64 图片 / 纯文本
  - 导入后的页面、媒体、草稿可见性
"""
import base64
import http.client
import io
import json
import os
import re
import sys
import urllib.parse
import uuid
import zipfile

HOST = os.environ.get("IMPORT_HOST", "127.0.0.1")
PORT = int(os.environ.get("IMPORT_PORT", "18081"))
USER = os.environ.get("IMPORT_USER", "admin")
PASS = os.environ.get("IMPORT_PASS", "testpass123")

PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
)

passed = 0
failed = []


def check(name, ok, detail=""):
    global passed
    if ok:
        passed += 1
        print(f"  \033[32mPASS\033[0m {name}")
    else:
        failed.append(name)
        print(f"  \033[31mFAIL\033[0m {name}  {detail}")


def call(method, path, body=None, headers=None, timeout=180):
    conn = http.client.HTTPConnection(HOST, PORT, timeout=timeout)
    h = {"User-Agent": "onpaper-import-test", "Connection": "close"}
    if headers:
        h.update(headers)
    conn.request(method, path, body=body, headers=h)
    res = conn.getresponse()
    data = res.read()
    hs = {}
    cookies = []
    for k, v in res.getheaders():
        kl = k.lower()
        if kl == "set-cookie":
            cookies.append(v)
            if "=" in v:
                hs.setdefault("set-cookie", []).append(v)
        else:
            hs[kl] = v
    conn.close()
    return res.status, hs, data, cookies


def multipart(fields, files):
    boundary = "----onpaper" + uuid.uuid4().hex
    out = io.BytesIO()
    for key, value in fields.items():
        out.write(f"--{boundary}\r\n".encode())
        out.write(f'Content-Disposition: form-data; name="{key}"\r\n\r\n'.encode())
        out.write(str(value).encode() + b"\r\n")
    for key, filename, data, ctype in files:
        out.write(f"--{boundary}\r\n".encode())
        out.write(
            f'Content-Disposition: form-data; name="{key}"; filename="{filename}"\r\n'.encode()
        )
        out.write(f"Content-Type: {ctype}\r\n\r\n".encode())
        out.write(data + b"\r\n")
    out.write(f"--{boundary}--\r\n".encode())
    return out.getvalue(), {"Content-Type": f"multipart/form-data; boundary={boundary}"}


def cookie_header(jar):
    return "; ".join(f"{k}={v}" for k, v in jar.items())


def make_zip(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in files.items():
            z.writestr(name, data)
    return buf.getvalue()


def login():
    body = urllib.parse.urlencode({"username": USER, "password": PASS}).encode()
    st, hs, data, cookies = call(
        "POST",
        "/admin/login",
        body,
        {"Content-Type": "application/x-www-form-urlencoded"},
    )
    jar = {}
    for c in cookies:
        k, v = c.split(";", 1)[0].split("=", 1)
        jar[k] = v
    assert st in (302, 303), f"登录失败：{st}"
    assert "op_session" in jar, "没有拿到会话 Cookie"
    return jar


def upload(jar, filename, data, mode="merge"):
    body, mh = multipart({"_csrf": jar.get("op_csrf", ""), "mode": mode}, [
        ("file", filename, data, "application/octet-stream")
    ])
    mh["Cookie"] = cookie_header(jar)
    st, hs, text, _ = call("POST", "/admin/backup/import", body, mh)
    loc = hs.get("location", "")
    return st, loc, text


def load_page(path, jar=None):
    h = {"Cookie": cookie_header(jar)} if jar else {}
    return call("GET", path, headers=h)


def main():
    print(f"== 目标 {HOST}:{PORT} ==")
    jar = login()
    print("  登录成功")

    # ---------- A. Hugo ----------
    print("== A. Hugo ZIP（TOML + static 图片） ==")
    hugo_md = """+++
title = "Hugo 迁移测试"
date = 2024-03-04T05:06:07+08:00
draft = false
tags = ["Hugo", "迁移"]
+++

第一段正文，带 **加粗**。

![一张图](../../static/images/photo.png)

## 小节

- 列表一
- 列表二
"""
    hugo_zip = make_zip({
        "config.toml": b'baseURL = "https://example.com/"\n',
        "content/posts/hello-world.md": hugo_md.encode(),
        "static/images/photo.png": PNG,
    })
    st, loc, _ = upload(jar, "hugo.zip", hugo_zip)
    check("Hugo 导入返回重定向", st in (302, 303), st)
    check("Hugo 报告新增 1 篇", "added=1" in loc, loc)
    st, _, page, _ = load_page("/post/hello-world")
    check("Hugo 文章可访问", st == 200, st)
    check("Hugo 标题正确", "Hugo 迁移测试" in page.decode("utf-8", "replace"))
    body = page.decode("utf-8", "replace")
    m = re.search(r'/uploads/import-\d+/photo-[0-9a-f]+\.png', body)
    check("Hugo 图片链接已重写", bool(m), body[:300])
    if m:
        st2, hs2, img, _ = load_page(m.group(0))
        check("Hugo 图片可访问且是 PNG", st2 == 200 and img.startswith(b"\x89PNG"), st2)
        check("Hugo 图片带尺寸", "width=" in body and "height=" in body)
    check("Hugo 代码块/列表保留", "<li>" in body and "列表一" in body)

    # ---------- B. Halo ----------
    print("== B. Halo JSON（含草稿） ==")
    halo = {
        "posts": [
            {
                "title": "Halo 迁移测试",
                "originalContent": "## 你好\n\n正文 **加粗**\n\n- 甲\n- 乙",
                "slug": "halo-test",
                "createTime": "2024-01-02T03:04:05Z",
                "status": "PUBLISHED",
                "tags": [{"name": "随笔"}, {"name": "Halo"}],
            },
            {
                "title": "Halo 草稿",
                "originalContent": "这是一篇草稿。",
                "slug": "halo-draft",
                "status": "DRAFT",
            },
        ]
    }
    st, loc, _ = upload(jar, "halo.json", json.dumps(halo, ensure_ascii=False).encode())
    check("Halo 导入报告新增 2 篇", st in (302, 303) and "added=2" in loc, loc)
    st, _, page, _ = load_page("/post/halo-test")
    check("Halo 文章可访问", st == 200, st)
    body = page.decode("utf-8", "replace")
    check("Halo Markdown 已渲染", "<h2" in body and "<strong>" in body)
    st, _, _, _ = load_page("/post/halo-draft")
    check("Halo 草稿不公开", st == 404, st)
    st, _, listing, _ = load_page("/admin/posts?status=draft", jar)
    check("Halo 草稿进后台草稿箱", "Halo 草稿" in listing.decode("utf-8", "replace"))

    # ---------- C. WordPress WXR ----------
    print("== C. WordPress WXR（CDATA + 脚本载荷） ==")
    wxr = """<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/"
     xmlns:wp="http://wordpress.org/export/1.2/" xmlns:excerpt="http://wordpress.org/export/1.2/excerpt/">
<channel>
<item>
  <title><![CDATA[WordPress 迁移测试]]></title>
  <link>https://old.example.com/2023/02/old-post/</link>
  <wp:post_name>old-post</wp:post_name>
  <wp:post_date>2023-02-03 04:05:06</wp:post_date>
  <wp:status>publish</wp:status>
  <wp:post_type>post</wp:post_type>
  <content:encoded><![CDATA[<p>正文<strong>加粗</strong></p><script>alert('wxr')</script><p onclick="evil()">第二段</p>]]></content:encoded>
  <excerpt:encoded><![CDATA[这是一段摘要]]></excerpt:encoded>
  <category domain="post_tag" nicename="tag-a"><![CDATA[标签甲]]></category>
  <category domain="category" nicename="cat-a"><![CDATA[分类乙]]></category>
</item>
<item>
  <title>附件图片</title>
  <wp:post_type>attachment</wp:post_type>
</item>
</channel>
</rss>"""
    st, loc, _ = upload(jar, "wordpress.xml", wxr.encode())
    check("WXR 只导入正文文章", st in (302, 303) and "added=1" in loc, loc)
    st, _, page, _ = load_page("/post/old-post")
    body = page.decode("utf-8", "replace")
    check("WXR 文章可访问", st == 200, st)
    check("WXR 标题与标签", "WordPress 迁移测试" in body and "标签甲" in body, body[:200])
    check("WXR 脚本被清除", "alert('wxr')" not in body and "onclick" not in body)
    check("WXR 加粗转换", "<strong>加粗</strong>" in body)

    # ---------- D. Ghost ----------
    print("== D. Ghost JSON ==")
    ghost = {
        "db": [{
            "data": {
                "posts": [{
                    "title": "Ghost 迁移测试",
                    "html": "<p>Ghost 正文</p><h2>小节</h2>",
                    "slug": "ghost-post",
                    "status": "published",
                    "published_at": "2024-05-06T07:08:09.000Z",
                }]
            }
        }]
    }
    st, loc, _ = upload(jar, "ghost.json", json.dumps(ghost, ensure_ascii=False).encode())
    check("Ghost 导入成功", st in (302, 303) and "added=1" in loc, loc)
    st, _, page, _ = load_page("/post/ghost-post")
    check("Ghost 文章可访问", st == 200 and "Ghost 正文" in page.decode("utf-8", "replace"), st)

    # ---------- E. Hexo ----------
    print("== E. Hexo ZIP（YAML + more） ==")
    hexo_md = """---
title: Hexo 迁移测试
date: 2024-05-06 07:08:09
tags:
  - Hexo
  - 迁移
---

这是摘要之前的内容。

<!-- more -->

这是正文之后的内容。
"""
    hexo_zip = make_zip({
        "source/_posts/2024-05-06-hexo-post.md": hexo_md.encode(),
    })
    st, loc, _ = upload(jar, "hexo.zip", hexo_zip)
    check("Hexo 导入成功", st in (302, 303) and "added=1" in loc, loc)
    st, _, page, _ = load_page("/post/hexo-post")
    body = page.decode("utf-8", "replace")
    check("Hexo 由文件名生成 slug", st == 200, st)
    check("Hexo more 之后正文保留", "这是正文之后的内容" in body)
    check("Hexo 标签识别", "Hexo" in body and "迁移" in body)

    # ---------- E2. Kite 项目备份 ----------
    print("== E2. Kite 项目备份 ==")
    kite_yaml = """site:
  title: Kite 测试站
  description: 从 Kite 搬来的站点
  baseURL: https://example.com/
  language: zh-CN
build:
  pageSize: 5
"""
    kite_post = """---
id: 01J8KQ2P3R4S5T6V7W8X9YZ101
title: Kite 文章
slug: kite-hello
status: published
published_at: 2026-05-12T09:00:00Z
tags: [Kite]
categories: [迁移]
description: 从 Kite 搬来的一篇
---

正文。

![图](pic.png)
"""
    kite_page = """---
title: Kite 关于
slug: kite-about
status: published
---

这是一个独立页面。
"""
    kite_draft = """---
title: Kite 草稿
slug: kite-secret-draft
status: draft
---

还没写完。
"""
    kite_zip = make_zip({
        "blog/kite.yaml": kite_yaml.encode(),
        "blog/content/posts/kite-hello/index.md": kite_post.encode(),
        "blog/content/posts/kite-hello/pic.png": PNG,
        "blog/content/pages/kite-about.md": kite_page.encode(),
        "blog/content/posts/kite-secret-draft.md": kite_draft.encode(),
        "blog/.kite/secrets/account.json": b'{"username":"admin","password_hash":"$argon2id$KITEMARKER"}',
        "blog/.git/config": b'[remote "origin"]\n\turl = https://ghp_KITETOKEN@github.com/a/b\n',
        "blog/id_rsa": b"-----BEGIN OPENSSH PRIVATE KEY-----\nKITEKEY\n-----\n",
    })
    st, loc, _ = upload(jar, "kite.zip", kite_zip)
    detail = urllib.parse.unquote(loc)
    check("Kite 备份导入成功", st in (302, 303) and "source=Kite" in detail, detail)
    check("Kite 凭据被跳过", "凭据" in detail and "跳过" in detail, detail)
    st, _, body, _ = load_page("/post/kite-hello")
    page = body.decode("utf-8", "replace")
    check("Kite 文章可访问", st == 200, st)
    check("Kite 标签与分类合并", "Kite" in page and "迁移" in page)
    check("Kite 同目录图片已重写", "/uploads/import-" in page)
    st, _, _, _ = load_page("/p/kite-about")
    check("Kite 独立页面进 pages", st == 200, st)
    st, _, _, _ = load_page("/post/kite-secret-draft")
    check("Kite 草稿不对外", st == 404, st)
    st, _, body, _ = load_page("/")
    check("Kite 站点标题已带过来", "Kite 测试站" in body.decode("utf-8", "replace"))

    # ---------- F. ZIP 目录穿越 ----------
    print("== F. ZIP 目录穿越 ==")
    slip_md = "---\ntitle: ZIP 穿越测试\n---\n\n![x](../../evil.png)\n"
    slip_zip = make_zip({
        "../../evil.png": PNG,
        "content/posts/slip.md": slip_md.encode(),
    })
    st, loc, _ = upload(jar, "slip.zip", slip_zip)
    check("穿越包仍能正常导入", st in (302, 303) and "added=1" in loc, loc)
    st, _, page, _ = load_page("/post/slip")
    body = page.decode("utf-8", "replace")
    m = re.search(r'/uploads/import-\d+/[A-Za-z0-9._-]+\.png', body)
    check("穿越图片被改名收进 uploads", bool(m), body[:200])
    st_evil, _, _, _ = load_page("/evil.png")
    check("站点根目录没有 evil.png", st_evil == 404, st_evil)

    # ---------- G. 智能粘贴 ----------
    print("== G. 智能粘贴 ==")
    png_b64 = base64.b64encode(PNG).decode()
    html = (
        "<html><head><title>网页标题</title><meta name='description' content='网页摘要'>"
        "<meta name='keywords' content='网页, 迁移'></head><body>"
        "<h1>智能识别测试</h1><p>第一段，包含 <strong>加粗</strong> 与 <a href='/x'>链接</a>。</p>"
        "<p>第二段。</p><script>alert('smart')</script>"
        f"<img src='data:image/png;base64,{png_b64}'>"
        "<ul><li>列表甲</li><li>列表乙</li></ul></body></html>"
    )
    body = urllib.parse.urlencode({"_csrf": jar.get("op_csrf", ""), "text": html}).encode()
    st, _, page, _ = call(
        "POST", "/admin/import/smart", body,
        {"Content-Type": "application/x-www-form-urlencoded", "Cookie": cookie_header(jar)},
    )
    text = page.decode("utf-8", "replace")
    check("智能粘贴返回预览", st == 200 and "识别结果" in text, st)
    check("智能识别标题", "智能识别测试" in text)
    check("智能识别摘要/标签", "网页摘要" in text and "网页, 迁移" in text)
    check("智能粘贴脚本被清除", "alert('smart')" not in text)
    check("内联图片已入库", "/uploads/import-" in text)
    check("内联图片不留占位符", "__OP_IMG_" not in text)
    check("识别结果可保存", 'name="content"' in text and "存为草稿" in text)

    # JSON 接口
    fmt_body = urllib.parse.urlencode({
        "_csrf": jar.get("op_csrf", ""),
        "text": "<h1>JSON 标题</h1><p>JSON 正文</p><script>alert(1)</script>",
    }).encode()
    st, _, raw, _ = call(
        "POST", "/admin/import/format", fmt_body,
        {"Content-Type": "application/x-www-form-urlencoded", "Cookie": cookie_header(jar)},
    )
    ok_json = False
    try:
        payload = json.loads(raw)
        ok_json = ("JSON 标题" == payload.get("title") and "JSON 正文" in payload.get("markdown", "")
                   and "alert(1)" not in payload.get("markdown", ""))
    except Exception:
        payload = {}
    check("格式化接口返回干净 JSON", st == 200 and ok_json, raw[:200])

    # 纯文本
    plain = "纯文本标题\n\n第一段内容。\n第二段内容。\n\n- 列表项"
    fmt_body = urllib.parse.urlencode({"_csrf": jar.get("op_csrf", ""), "text": plain}).encode()
    st, _, raw, _ = call(
        "POST", "/admin/import/format", fmt_body,
        {"Content-Type": "application/x-www-form-urlencoded", "Cookie": cookie_header(jar)},
    )
    payload = json.loads(raw) if raw.startswith(b"{") else {}
    check("纯文本识别标题与格式", payload.get("title") == "纯文本标题" and payload.get("format") == "纯文本", raw[:120])
    check("纯文本转成段落", "第一段内容。" in payload.get("markdown", ""))

    # ---------- H. 恶意与边界 ----------
    print("== H. 边界与恶意输入 ==")
    st, loc, _ = upload(jar, "unknown.bin", b"\x00\x01\x02NOT A BACKUP")
    check("无法识别格式不 500", st in (302, 303) and "error=" in loc, f"{st} {loc[:120]}")

    # 空 JSON / 深嵌套
    st, loc, _ = upload(jar, "empty.json", b'{"posts":[]}')
    check("空 JSON 被温和拒绝", st in (302, 303) and "error=" in loc, loc[:120])
    deep = b'{"a":' * 120 + b"1" + b"}" * 120
    st, _, _ = upload(jar, "deep.json", deep)
    check("深层 JSON 不崩溃", st in (302, 303, 400, 413), st)

    print()
    if failed:
        print(f"\033[31m{failed.__len__()} 项失败：{', '.join(failed)}\033[0m")
        return 1
    print(f"\033[32m全部 {passed} 项通过\033[0m")
    return 0


if __name__ == "__main__":
    sys.exit(main())
