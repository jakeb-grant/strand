# page.py JOB.json: pictures of the apps' windows (windows.html), by the browser
# of scripts/eval/Dockerfile.viewer. gallery.sh runs it there, with no network.
import json, os, sys
from playwright.sync_api import sync_playwright

here = os.path.dirname(os.path.abspath(__file__))
job = json.load(open(sys.argv[1]))  # {scale, out, files, pages: {name: [query, width, height]}}
with sync_playwright() as p:
    b = p.chromium.launch()
    for name, (query, w, h) in job["pages"].items():
        c = b.new_context(viewport=dict(width=w, height=h), device_scale_factor=job["scale"])
        c.add_init_script("window.FILES = " + json.dumps(job["files"]))
        t = c.new_page()
        t.on("pageerror", lambda e: print(name, e, file=sys.stderr))
        t.goto(f"file://{here}/windows.html?{query}")
        t.evaluate("document.fonts.ready")
        t.wait_for_timeout(80)
        t.screenshot(path=os.path.join(here, job["out"], name + ".png"))
        c.close()
    b.close()
