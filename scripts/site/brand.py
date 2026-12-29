"""Draws the social picture and the touch icon from the mark (see brand.sh)."""
import re

from playwright.sync_api import sync_playwright

INK, FIELD, BACK = "#17130f", "#ec6f47", "#b0432a"
PATHS = dict(re.findall(r'<path class="(\w+)" d="([^"]+)"', open("/assets/mark.svg").read()))
FONT = "/assets/fonts/inter.woff2"


def mark(x, y, size):
    return (
        f'<svg viewBox="0 0 32 32" style="left:{x}px;top:{y}px;width:{size}px;height:{size}px">'
        f'<path fill="{BACK}" d="{PATHS["back"]}"/><path fill="{INK}" d="{PATHS["front"]}"/></svg>'
    )


def page(w, h, body):
    return f"""<!doctype html><meta charset="utf-8"><style>
@font-face {{ font-family: Inter; src: url(file://{FONT}); font-weight: 100 900 }}
body {{ margin: 0; width: {w}px; height: {h}px; overflow: hidden; background: {FIELD}; color: {INK}; font-family: Inter }}
svg, p {{ position: absolute; margin: 0; white-space: pre }}
</style>{body}"""


SOCIAL = page(
    1280,
    640,
    mark(500, -110, 860)
    + '<p style="left:68px;top:417px;font-size:150px;line-height:1.04;font-weight:760;letter-spacing:-.034em">Strand</p>'
    + '<p style="left:78px;top:572px;font-size:29px;line-height:1.04;font-weight:600;letter-spacing:-.02em">'
    "A toolkit for Wayland shells</p>",
)
# iOS rounds the corners itself, so the tile is a full square.
TOUCH = page(180, 180, mark(24, 24, 132))

with sync_playwright() as p:
    b = p.chromium.launch(args=["--force-color-profile=srgb", "--allow-file-access-from-files"])
    for name, size, html in (("social", (1280, 640), SOCIAL), ("touch-icon", (180, 180), TOUCH)):
        open("/tmp/page.html", "w").write(html)
        view = b.new_page(viewport={"width": size[0], "height": size[1]})
        view.goto("file:///tmp/page.html")
        loaded = view.evaluate("document.fonts.load('20px Inter').then(f => f.length)")
        assert loaded, "Inter did not load"
        view.screenshot(path=f"/out/{name}.png")
        view.close()
    b.close()
