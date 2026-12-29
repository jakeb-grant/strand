# compose.py SCENE [--stills [NAME…]] [--draft]: lays the frames eval kept of a
# scene (film.py) with its wallpaper, windows, pointer and camera, as a
# compositor does, and writes target/gallery/SCENE.mp4 (or, with --stills, the
# moments the scene marked with `shot`, as target/gallery/SCENE/NAME.png).
import importlib, json, math, os, subprocess, sys
from collections import OrderedDict
from concurrent.futures import ProcessPoolExecutor

import cv2
import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import film as F

cv2.setNumThreads(1)
FPS = 60
LAYERS = {"background": 0, "bottom": 1, "top": 3, "overlay": 4}


class Cache(OrderedDict):
    """Pictures kept up to `mb` megabytes: a whole screen is 126 MB, so a count says nothing."""

    def __init__(self, mb):
        super().__init__()
        self.room, self.used = mb * 1e6, 0

    @staticmethod
    def size(v):
        return sum(getattr(q, "nbytes", 0) for q in (v if isinstance(v, tuple) else (v,)))

    def get_or(self, key, make):
        if key in self:
            self.move_to_end(key)
            return self[key]
        v = self[key] = make()
        self.used += self.size(v)
        while self.used > self.room and len(self) > 1:
            self.used -= self.size(self.popitem(last=False)[1])
        return v


def load(path):
    """A picture as premultiplied BGRA floats, 0 to 1."""
    im = cv2.imread(path, cv2.IMREAD_UNCHANGED)
    if im is None:
        raise SystemExit(f"compose: no picture {path}")
    im = im.astype(np.float32) / (65535 if im.dtype == np.uint16 else 255)
    if im.shape[2] == 3:
        im = np.dstack([im, np.ones(im.shape[:2], np.float32)])
    im[..., :3] *= im[..., 3:]
    return im


def cover(im, w, h):
    s = max(w / im.shape[1], h / im.shape[0])
    im = cv2.resize(im, (math.ceil(im.shape[1] * s), math.ceil(im.shape[0] * s)), interpolation=cv2.INTER_AREA if s < 1 else cv2.INTER_CUBIC)
    y, x = (im.shape[0] - h) // 2, (im.shape[1] - w) // 2
    return im[y : y + h, x : x + w]


def over(dst, src, x, y, alpha=1.0):
    """`src`, premultiplied, over `dst` at whole pixels."""
    h, w = src.shape[:2]
    x0, y0, x1, y1 = max(0, x), max(0, y), min(dst.shape[1], x + w), min(dst.shape[0], y + h)
    if x0 >= x1 or y0 >= y1 or alpha <= 0.002:
        return
    s = src[y0 - y : y1 - y, x0 - x : x1 - x]
    d = dst[y0:y1, x0:x1]
    a = s[..., 3:]
    if alpha < 0.998:
        d *= 1 - a * alpha
        d += s[..., :3] * alpha
    else:
        d *= 1 - a
        d += s[..., :3]


def rounded(w, h, r):
    """A rounded box's coverage, `r` a radius for each corner (from the top left, clockwise)."""
    x, y = np.arange(w, dtype=np.float32) + 0.5, np.arange(h, dtype=np.float32)[:, None] + 0.5
    m = np.ones((h, w), np.float32)
    for i, (cx, cy) in enumerate([(0, 0), (1, 0), (1, 1), (0, 1)]):
        q = min(r[i], w / 2, h / 2)
        if q <= 0:
            continue
        n = math.ceil(q)
        sx, sy = slice(w - n, w) if cx else slice(0, n), slice(h - n, h) if cy else slice(0, n)
        dx = (x[sx] - (w - q)) if cx else (q - x[sx])
        dy = (y[sy] - (h - q)) if cy else (q - y[sy])
        m[sy, sx] = np.clip(q - np.hypot(np.maximum(dx, 0), np.maximum(dy, 0)) + 0.5, 0, 1)
    return m


def blurred(im, sigma):
    """A wide Gaussian, taken at a quarter of the size, its edges held."""
    k = 4 if sigma > 10 else 2
    small = cv2.resize(im, (max(1, im.shape[1] // k), max(1, im.shape[0] // k)), interpolation=cv2.INTER_AREA)
    small = cv2.GaussianBlur(small, (0, 0), sigma / k, borderType=cv2.BORDER_REPLICATE)
    return cv2.resize(small, (im.shape[1], im.shape[0]), interpolation=cv2.INTER_CUBIC)


def vivid(im, s=1.35):
    """A compositor's blur brings the colour out a little (Hyprland's `vibrancy`)."""
    l = im @ np.array([0.0722, 0.7152, 0.2126], np.float32)
    return np.clip(l[..., None] + (im - l[..., None]) * s, 0, 1)


class Compose:
    def __init__(self, name):
        self.film = f = importlib.import_module(name).film()
        self.dir = os.path.join(F.OUT, name, "run", "gallery-" + name)
        t = json.load(open(os.path.join(self.dir, "trace.json")))
        self.s = f.scale
        self.W, self.H = round(f.size[0] * f.scale), round(f.size[1] * f.scale)
        self.layer = {}
        kind = {s["id"]: s for s in t["surfaces"]}
        for i, s in kind.items():
            l = s["places"][0].get("layer") if s.get("places") else None
            self.layer[i] = LAYERS.get(l, 4 if s["kind"] in ("osd", "popup") else 3)
        # what is shown from each painted tick on
        self.when, self.what, latest = [], [], {}
        for fr in t["frames"]:
            for sid, p in (fr.get("png") or {}).items():
                latest[sid] = p
            regions = fr.get("regions") or {}
            for sid, r in regions.items():
                latest["r" + sid] = r.get("blur") or []
            shown = []
            for sid in fr["sizes"]:
                if sid not in latest:
                    continue
                o = fr["origins"].get(sid, [0, 0])
                blur = tuple((tuple(b["rect"]), tuple(b["radii"]), b["radius"]) for b in latest.get("r" + sid, []))
                i = int(sid)
                shown.append((self.layer.get(i, 3), i, latest[sid], round(o[0] * f.scale), round(o[1] * f.scale), blur))
            self.when.append(fr["k"])
            self.what.append(tuple(sorted(shown)))
        self.first, self.last = f.start, f.ends or f.k
        self.pics, self.stages, self.masks = Cache(700), Cache(700), Cache(200)
        self.cursor = load(os.path.join(F.OUT, "pointer.png"))

    def shown(self, k):
        lo, hi = 0, len(self.when)
        while lo < hi:
            mid = (lo + hi) // 2
            if self.when[mid] <= k:
                lo = mid + 1
            else:
                hi = mid
        return self.what[max(0, lo - 1)]

    def art(self, name):
        return self.pics.get_or(("art", name), lambda: load(os.path.join(F.OUT, self.film.name, "windows", F.picture(name) + ".png")))

    def windows(self, k):
        """The apps' windows at tick k: (art, x, y, w, h, alpha, focus), back to front, in px."""
        f, s, out = self.film, self.s, []
        view = f.view.at(k)
        for w in f.windows:
            if not w.since <= k < w.till:
                continue
            off = w.ws - view
            if abs(off) >= 1.02:
                continue
            x, y, ww, hh = (t.at(k) for t in (w.x, w.y, w.w, w.h))
            x -= f.pans[w.ws].at(k) if w.ws in f.pans else 0
            gap = 1.04
            if f.slide == "x":
                x += off * f.size[0] * gap
            else:
                y += off * f.size[1] * gap
            z = w.scale.at(k)
            x, y, ww, hh = x + ww * (1 - z) / 2, y + hh * (1 - z) / 2, ww * z, hh * z
            if x > f.size[0] + 40 or x + ww < -40:
                continue
            art = (w.art, w.art, 1.0)
            for k0, a in w.swaps:
                if k >= k0:
                    art = (art[1], a, round(min(1, (k - k0) / 16), 3))
            out.append((art, round(x * s), round(y * s), round(ww * s), round(hh * s), round(w.alpha.at(k), 3), round(w.on.at(k), 3)))
        # the one in use in front
        return tuple(sorted(out, key=lambda o: o[6]))

    def shadow(self, w, h, r, sigma):
        def make():
            m = int(sigma * 3)
            a = np.zeros((h + 2 * m, w + 2 * m), np.float32)
            a[m : m + h, m : m + w] = rounded(w, h, [r] * 4)
            a = blurred(a[..., None], sigma)
            return a if a.ndim == 3 else a[..., None], m

        return self.masks.get_or(("sh", w, h, r, round(sigma, 1)), make)

    def draw_window(self, im, o):
        art, x, y, w, h, alpha, on = o
        s, r = self.s, round(self.film.corner * self.s)
        for sig, dy, op in ((26, 16, 0.34 + 0.14 * on), (5, 2, 0.20)):
            sh, m = self.shadow(w, h, r, sig * s)
            sx, sy = x - m, y - m + round(dy * s)
            x0, y0, x1, y1 = max(0, sx), max(0, sy), min(im.shape[1], sx + sh.shape[1]), min(im.shape[0], sy + sh.shape[0])
            if x0 < x1 and y0 < y1:
                im[y0:y1, x0:x1] *= 1 - sh[y0 - sy : y1 - sy, x0 - sx : x1 - sx] * op * alpha

        def body():
            was, now, u = art
            a = self.art(now)
            if u < 1:
                a = self.art(was) * (1 - u) + a * u
            if a.shape[1] != w or a.shape[0] != h:
                a = cv2.resize(a, (w, h), interpolation=cv2.INTER_AREA if a.shape[1] > w else cv2.INTER_LINEAR)
            return a * rounded(w, h, [r] * 4)[..., None]

        over(im, self.pics.get_or(("win", art, w, h), body), x, y, alpha)

    def screen(self, k):
        """The whole screen at tick k, without the pointer."""
        f, shown, wins = self.film, self.shown(k), self.windows(k)
        # stages: each made from the one before, kept by what is in it
        todo = [("wall", f.wall)] + [("s", x) for x in shown if x[0] < 2] + [("w", w) for w in wins] + [("s", x) for x in shown if x[0] > 2]
        n = len(todo)
        while n > 0 and tuple(todo[:n]) not in self.stages:
            n -= 1
        im = self.stages[tuple(todo[:n])] if n else np.zeros((self.H, self.W, 3), np.float32)
        for i in range(n, len(todo)):
            kind, v = todo[i]
            im = im.copy()
            if kind == "wall":
                if v:
                    im = cover(load(os.path.join(F.ROOT, v)), self.W, self.H)[..., :3].copy()
            elif kind == "w":
                self.draw_window(im, v)
            else:
                _, sid, png, x, y, blur = v
                pic = self.pics.get_or(png, lambda: load(os.path.join(self.dir, png)))
                for (bx, by, bw, bh), radii, radius in blur:
                    self.behind(im, x + bx, y + by, bw, bh, radii, radius, pic, x, y)
                over(im, pic, x, y)
            self.stages.get_or(tuple(todo[: i + 1]), lambda: im)
        return im

    def behind(self, im, x, y, w, h, radii, radius, pic, px, py):
        """Blurs what is behind a surface in one of its `blur` regions, as far as the surface shows there."""
        sigma = radius * self.s * 0.75
        m = int(sigma * 2.5)
        x0, y0, x1, y1 = max(0, x), max(0, y), min(self.W, x + w), min(self.H, y + h)
        if x0 >= x1 or y0 >= y1:
            return
        X0, Y0, X1, Y1 = max(0, x0 - m), max(0, y0 - m), min(self.W, x1 + m), min(self.H, y1 + m)
        b = vivid(blurred(im[Y0:Y1, X0:X1], sigma))[y0 - Y0 : y1 - Y0, x0 - X0 : x1 - X0]
        mask = self.masks.get_or(("r", w, h, radii), lambda: rounded(w, h, radii))[y0 - y : y1 - y, x0 - x : x1 - x, None]
        # a surface fading in fades its blur with it: by its own alpha over what it covers at rest
        a = pic[max(0, y0 - py) : y1 - py, max(0, x0 - px) : x1 - px, 3:]
        if a.shape[:2] == mask.shape[:2]:
            mask = mask * np.clip(a / 0.35, 0, 1)
        d = im[y0:y1, x0:x1]
        d += (b - d) * mask

    def frame(self, k, size):
        im = self.screen(k)
        f, s = self.film, self.s
        cx, cy, z = (t.at(k) for t in f.cam)
        a = f.show_pointer.at(k)
        if a > 0.01:
            im = im.copy()
            px, py = f.pointer_at(k)
            down = max((1 - abs(k - p - 3) / 7 for p in f.press if abs(k - p - 3) < 7), default=0)
            c = self.cursor
            q = s / 4 * (1 - 0.14 * down) * f.cursor
            M = np.float32([[q, 0, px * s % 1 + 2 - 12 * q], [0, q, py * s % 1 + 2 - 8 * q]])
            n = math.ceil(c.shape[0] * q) + 6
            pre = cv2.warpAffine(cv2.GaussianBlur(c, (0, 0), max(0.1, 0.42 / q)), M, (n, n), flags=cv2.INTER_LINEAR)
            over(im, pre, int(px * s) - 2, int(py * s) - 2, a)
        w, h = size
        cw, ch = self.W / z, self.H / z
        x0, y0 = cx * s - cw / 2, cy * s - ch / 2
        if abs(z - 1) < 1e-4:
            return cv2.resize(im, size, interpolation=cv2.INTER_AREA)
        # twice the size, then halved: no shimmer on small text as the camera moves
        q = 2 * w / cw
        big = cv2.warpAffine(im, np.float32([[q, 0, -x0 * q + (q - 1) / 2], [0, q, -y0 * q + (q - 1) / 2]]), (2 * w, 2 * h), flags=cv2.INTER_CUBIC, borderMode=cv2.BORDER_REPLICATE)
        return cv2.resize(big, size, interpolation=cv2.INTER_AREA)


def eight(im, k):
    """To 8 bits, dithered, so a wide gradient shows no bands."""
    rng = np.random.default_rng(k)
    n = rng.random((im.shape[0] // 1, im.shape[1], 1), np.float32) - 0.5
    return np.clip(im * 255 + n * 0.9 + 0.5, 0, 255).astype(np.uint8)


C = None


def init(name):
    global C
    C = Compose(name)


def chunk(a):
    ks, size, path = a
    enc = subprocess.Popen(["ffmpeg", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "bgr24", "-s", f"{size[0]}x{size[1]}", "-r", str(FPS), "-i", "-",
                            "-c:v", "libx264", "-preset", "ultrafast", "-qp", "8", "-pix_fmt", "yuv444p", path], stdin=subprocess.PIPE)
    for k in ks:
        enc.stdin.write(eight(C.frame(k, size), 1).tobytes())
    enc.stdin.close()
    return enc.wait()


def main():
    args = sys.argv[1:]
    name = args.pop(0)
    draft = "--draft" in args
    args = [a for a in args if a != "--draft"]
    out = os.path.join(F.OUT, name)
    if args and args[0] == "--stills":
        init(name)
        want = args[1:]
        for n, k in C.film.shots:
            if not want or n in want:
                cv2.imwrite(os.path.join(out, n + ".png"), eight(C.frame(k, (C.W, C.H) if not draft else (1440, 810)), 1))
                print(os.path.join(out, n + ".png"))
        return
    size = (960, 540) if draft else (1920, 1080)
    init(name)
    ks = list(range(C.first, C.last))
    jobs = int(os.environ.get("JOBS", 4))  # up to 3 GB each
    n = math.ceil(len(ks) / (jobs * 2))
    parts = [(ks[i : i + n], size, os.path.join(out, f"part-{i:05}.mkv")) for i in range(0, len(ks), n)]
    # An executor and not a Pool: when the memory cap kills a worker it says so, where a Pool waits for ever.
    with ProcessPoolExecutor(jobs, initializer=init, initargs=(name,)) as pool:
        assert not any(pool.map(chunk, parts))
    with open(os.path.join(out, "parts.txt"), "w") as h:
        h.writelines(f"file '{p[2]}'\n" for p in parts)
    subprocess.check_call(["ffmpeg", "-v", "error", "-y", "-f", "concat", "-safe", "0", "-i", os.path.join(out, "parts.txt"), "-c", "copy", os.path.join(out, "whole.mkv")])
    for p in parts:
        os.remove(p[2])
    # The page plays it round and round, so it ends as it starts.
    off = np.abs(C.frame(C.first, size) - C.frame(C.last - 1, size)).max(axis=2) > 0.04
    print(f"{name}: {len(ks) / FPS:.1f} s, {off.mean():.1%} of the last frame differs from the first")


if __name__ == "__main__":
    main()
