#!/usr/bin/env python
"""智能导入预览页的视觉验收截图（桌面 + 手机）。

python tools/shot_import.py            # 写入 shots/v9-preview.png 与 -mobile.png

会在后台粘贴一段带内联图片、代码块、列表、引用的示例富文本，
提交到 /admin/import/smart 得到预览页后截图；只渲染不保存，线上执行无副作用。
"""
import base64
import os

from playwright.sync_api import sync_playwright

BASE = os.environ.get("SITE", "http://127.0.0.1:8080")
PASS = os.environ.get("ADMIN_PASS", "admin")

png = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAXklEQVR4nO3PQQ0AIBDAsAP/nuGNAvZo"
    "FSzZOjNnyNiQ2T5d4BcAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA4G8P8wABAV/0WgAAAABJRU5ErkJggg=="
)
img = "data:image/png;base64," + base64.b64encode(png).decode()

CSS = (
    ".card { background: rgba(255,255,255,.55); "
    "backdrop-filter: blur(14px) saturate(160%); "
    "border: 1px solid rgba(255,255,255,.6); }"
)

HTML = (
    "<title>玻璃拟态为什么好看：一次视觉重构的取舍</title>"
    '<meta name="description" content="从模糊半径、边缘高光到降级策略，拆解玻璃质感界面的实现细节。">'
    '<meta name="keywords" content="前端,设计,玻璃拟态">'
    "<h1>玻璃拟态为什么好看：一次视觉重构的取舍</h1>"
    '<p>玻璃质感并不只是<span style="font-weight:600">加一层模糊</span>。'
    "它要解决的是「层级」问题：让内容浮在背景之上，同时不切断背景的连续性。</p>"
    "<h2>三个必须同时成立的条件</h2>"
    "<ul><li>半透明底面 + 背景模糊</li><li>1px 边缘高光，模拟玻璃切边</li>"
    "<li>极轻的投影，给出离地高度</li></ul>"
    "<blockquote>任何一条缺失，玻璃就会退化成灰色塑料片。</blockquote>"
    "<h2>代码</h2><pre><code>" + CSS + "</code></pre>"
    "<p>下面是一张内联图片，粘贴时会自动落盘并改写链接：</p>"
    f'<p><img src="{img}" alt="示例"></p>'
    "<p>标签：前端 设计 性能</p>"
)


def login(page):
    page.goto(f"{BASE}/admin/login")
    page.fill('input[name="username"]', "admin")
    page.fill('input[name="password"]', PASS)
    page.click('button[type="submit"]')
    page.wait_for_load_state("networkidle")


with sync_playwright() as p:
    browser = p.chromium.launch(channel="msedge", headless=True)

    page = browser.new_context(viewport={"width": 1360, "height": 980}).new_page()
    login(page)
    page.goto(f"{BASE}/admin/import")
    page.wait_for_load_state("networkidle")
    page.fill(".import-textarea", HTML)
    page.click(".import-grid button.btn")
    page.wait_for_load_state("networkidle")
    page.wait_for_timeout(500)
    page.screenshot(path="shots/v9-preview.png", full_page=True)
    print("preview:", page.inner_text(".import-result-head").replace("\n", " | "))

    mp = browser.new_context(viewport={"width": 390, "height": 844}, device_scale_factor=2).new_page()
    login(mp)
    mp.goto(f"{BASE}/admin/import")
    mp.wait_for_load_state("networkidle")
    mp.fill(".import-textarea", HTML)
    mp.click(".import-grid button.btn")
    mp.wait_for_load_state("networkidle")
    mp.wait_for_timeout(500)
    mp.screenshot(path="shots/v9-preview-mobile.png", full_page=True)

    browser.close()
