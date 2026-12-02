#!/usr/bin/env python
"""用真实浏览器量 CLS / LCP / 交互延迟（Event Timing）。

python tools/perf.py / [--mobile] [--throttle] [--admin]
"""
import json
import os
import sys

from playwright.sync_api import sync_playwright

BASE = os.environ.get("SITE", "http://127.0.0.1:8080")
PASSWORD = os.environ.get("ADMIN_PASS", "")

INIT = """
window.__cls = 0;
window.__shifts = [];
window.__long = [];
window.__events = [];
window.__lcp = 0;
try {
  new PerformanceObserver(function (list) {
    for (const e of list.getEntries()) {
      if (e.hadRecentInput) continue;
      window.__cls += e.value;
      if (window.__shifts.length < 12) {
        window.__shifts.push({
          value: Math.round(e.value * 10000) / 10000,
          at: Math.round(e.startTime),
          sources: (e.sources || []).map(function (s) {
            return (s.node && s.node.nodeName) || "?";
          })
        });
      }
    }
  }).observe({ type: "layout-shift", buffered: true });
} catch (e) {}
try {
  new PerformanceObserver(function (list) {
    for (const e of list.getEntries()) window.__lcp = e.startTime;
  }).observe({ type: "largest-contentful-paint", buffered: true });
} catch (e) {}
try {
  new PerformanceObserver(function (list) {
    for (const e of list.getEntries()) window.__long.push(e.duration);
  }).observe({ type: "longtask", buffered: true });
} catch (e) {}
try {
  new PerformanceObserver(function (list) {
    for (const e of list.getEntries()) {
      window.__events.push({ name: e.name, duration: e.duration });
    }
  }).observe({ type: "event", buffered: true, durationThreshold: 16 });
} catch (e) {}
"""


def main():
    args = sys.argv[1:]
    path = "/"
    for a in args:
        if a.startswith("--path="):
            path = a.split("=", 1)[1]
    mobile = "--mobile" in args
    throttle = "--throttle" in args
    admin = "--admin" in args

    viewport = {"width": 390, "height": 844} if mobile else {"width": 1280, "height": 900}

    with sync_playwright() as p:
        browser = p.chromium.launch(channel="msedge", headless=True)
        context = browser.new_context(
            viewport=viewport,
            device_scale_factor=2 if mobile else 1,
            is_mobile=mobile,
            has_touch=mobile,
        )
        page = context.new_page()
        page.add_init_script(INIT)

        if throttle:
            cdp = context.new_cdp_session(page)
            cdp.send("Network.enable")
            cdp.send(
                "Network.emulateNetworkConditions",
                {
                    "offline": False,
                    "latency": 120,
                    "downloadThroughput": 1.6 * 1024 * 1024 / 8,
                    "uploadThroughput": 750 * 1024 / 8,
                },
            )
            cdp.send("Emulation.setCPUThrottlingRate", {"rate": 4})

        if admin:
            page.goto(f"{BASE}/admin/login")
            page.fill('input[name="username"]', "admin")
            page.fill('input[name="password"]', PASSWORD)
            page.click('button[type="submit"]')
            page.wait_for_load_state("networkidle")

        page.goto(BASE + path, wait_until="load")
        page.wait_for_timeout(1200)

        # 滚动一遍，触发首屏以下的延迟渲染
        page.evaluate(
            """async () => {
                const step = Math.round(window.innerHeight * 0.8);
                for (let y = 0; y < document.body.scrollHeight; y += step) {
                    window.scrollTo(0, y);
                    await new Promise(r => setTimeout(r, 90));
                }
                window.scrollTo(0, 0);
                await new Promise(r => setTimeout(r, 250));
            }"""
        )

        # 真实鼠标划过首张卡片，触发悬停预取，采集 Event Timing 的 hover 耗时
        card = page.query_selector(".post-card") or page.query_selector(".archive-year")
        if card:
            box = card.bounding_box()
            if box:
                page.mouse.move(box["x"] + 12, box["y"] + 12)
                page.mouse.move(box["x"] + 40, box["y"] + 30, steps=5)
                page.wait_for_timeout(220)

        # 交互延迟：点一次主题切换，在页面内量到下一次绘制（含处理 + 样式 + 布局 + 绘制）
        interact_ms = page.evaluate(
            """async () => {
                const btn = document.querySelector(".theme-toggle");
                if (!btn) return null;
                const frame = () => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                await frame();
                const t0 = performance.now();
                btn.click();
                await frame();
                const first = performance.now() - t0;
                btn.click();                       // 复原主题
                await frame();
                return Math.round(first * 10) / 10;
            }"""
        )

        data = page.evaluate(
            """() => {
                const nav = performance.getEntriesByType("navigation")[0] || {};
                const lcp = performance.getEntriesByType("largest-contentful-paint") || [];
                const paint = performance.getEntriesByType("paint") || [];
                return {
                    cls: Math.round(window.__cls * 10000) / 10000,
                    shifts: window.__shifts,
                    lcp: window.__lcp ? Math.round(window.__lcp) : null,
                    fcp: (paint.find(p => p.name === "first-contentful-paint") || {}).startTime || null,
                    dom: Math.round(nav.domContentLoadedEventEnd || 0),
                    load: Math.round(nav.loadEventEnd || 0),
                    transfer: nav.transferSize || 0,
                    decoded: nav.decodedBodySize || 0,
                    longTasks: window.__long.length,
                    longTotal: Math.round(window.__long.reduce((a, b) => a + b, 0)),
                    longMax: Math.round(Math.max(0, ...window.__long)),
                    events: window.__events,
                    eventMax: Math.round(Math.max(0, ...(window.__events || []).map(e => e.duration))),
                    nodes: document.querySelectorAll("*").length
                };
            }"""
        )
        data["interact_ms"] = interact_ms
        data["path"] = path
        data["mobile"] = mobile
        data["throttle"] = throttle
        print(json.dumps(data, ensure_ascii=False, indent=2))
        browser.close()


if __name__ == "__main__":
    main()
