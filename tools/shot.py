#!/usr/bin/env python
"""用本机 Edge 截图做视觉验收。

python tools/shot.py <url> <out.png> [--admin] [--full] [--mobile] [--dark]
"""
import os
import sys

from playwright.sync_api import sync_playwright

BASE = os.environ.get("SITE", "http://127.0.0.1:8080")
PASSWORD = os.environ.get("ADMIN_PASS", "")


def main():
    args = sys.argv[1:]
    url, out = args[0], args[1]
    admin = "--admin" in args
    full = "--full" in args
    mobile = "--mobile" in args
    dark = "--dark" in args

    viewport = {"width": 390, "height": 844} if mobile else {"width": 1280, "height": 900}

    with sync_playwright() as p:
        browser = p.chromium.launch(channel="msedge", headless=True)
        page = browser.new_page(viewport=viewport, device_scale_factor=2 if mobile else 1)
        if dark:
            page.add_init_script("localStorage.setItem('op-theme','dark')")
        if admin:
            page.goto(f"{BASE}/admin/login")
            page.fill('input[name="username"]', "admin")
            page.fill('input[name="password"]', PASSWORD)
            page.click('button[type="submit"]')
            page.wait_for_load_state("networkidle")
        page.goto(url if url.startswith("http") else BASE + url)
        page.wait_for_load_state("networkidle")
        if dark:
            page.evaluate("document.documentElement.setAttribute('data-theme','dark')")
        page.wait_for_timeout(450)
        page.screenshot(path=out, full_page=full)
        print("saved", out)
        browser.close()


if __name__ == "__main__":
    main()
