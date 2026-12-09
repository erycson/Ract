"""Screenshots a web build in Edge at the Ract window's geometry (1280x800 CSS px at 125% = 1600x1000 device px).

usage: python ref-shot.py <url> <out.png> [settle_ms] [text to click first]
"""
import sys
from playwright.sync_api import sync_playwright

url, out = sys.argv[1], sys.argv[2]
settle = int(sys.argv[3]) if len(sys.argv) > 3 else 6000
with sync_playwright() as p:
    browser = p.chromium.launch(channel="msedge", headless=True, ignore_default_args=["--hide-scrollbars"])
    page = browser.new_page(viewport={"width": 1280, "height": 800}, device_scale_factor=1.25, locale="en-US")
    page.on("console", lambda m: m.type == "error" and print("console:", m.text[:160]))
    page.goto(url)
    page.wait_for_timeout(settle)
    if len(sys.argv) > 4:
        page.get_by_text(sys.argv[4], exact=True).first.click()
        page.wait_for_timeout(2500)
    page.screenshot(path=out)
    browser.close()
print("saved", out)

