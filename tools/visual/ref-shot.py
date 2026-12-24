"""Screenshots a web build in Edge at the Ract window's geometry: 1280x800 CSS px at --scale (default 1.0, so
1280x800 device px on a 100% display; --scale 1.25 gives 1600x1000 for a display at 125%).

usage: python ref-shot.py <url> <out.png> [settle_ms] [text to click first] [--fail <url glob>]... [--scale <factor>]

--fail makes requests matching the glob fail at the network, for a page whose state depends on a server Ract does
not have (Actual's needs-bootstrap: Ract has no HTTP origin, so the request fails rather than answering 404).
--scale is the device scale factor the Ract window is drawn at (the display's scaling).
"""
import sys
from playwright.sync_api import sync_playwright

args, fail, scale = [], [], 1.0
it = iter(sys.argv[1:])
for a in it:
    if a == "--fail":
        fail.append(next(it))
    elif a == "--scale":
        scale = float(next(it))
    else:
        args.append(a)
url, out = args[0], args[1]
settle = int(args[2]) if len(args) > 2 else 6000
with sync_playwright() as p:
    browser = p.chromium.launch(channel="msedge", headless=True, ignore_default_args=["--hide-scrollbars"])
    page = browser.new_page(viewport={"width": 1280, "height": 800}, device_scale_factor=scale, locale="en-US")
    for glob in fail:
        page.route(glob, lambda route: route.abort())
    page.on("console", lambda m: m.type == "error" and print("console:", m.text[:160]))
    page.goto(url)
    page.wait_for_timeout(settle)
    if len(args) > 3:
        page.get_by_text(args[3], exact=True).first.click()
        page.wait_for_timeout(2500)
    page.screenshot(path=out)
    browser.close()
print("saved", out)
