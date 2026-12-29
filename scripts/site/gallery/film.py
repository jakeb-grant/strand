# film.py: films a shell of examples/ on an invented desktop, in one take.
#
# A scene (desktop.py, island.py, …) drives a Film: it moves the pointer,
# presses keys, sets what the services say, opens windows, switches
# workspaces and moves the camera. That gives two things:
#
#   - a scenario for eval (docs/eval.md), which runs the shell itself on a
#     virtual clock and keeps every surface's picture on every tick, with
#     the regions it asks the compositor to blur;
#   - the parts a shell does not draw: the wallpaper (where the shell draws
#     none), the apps' windows, the pointer and the camera, by tick.
#
# `compose` then does what a compositor does with them: windows between the
# shell's `bottom` and `top` layers, what lies behind a `blur` region
# blurred, and the shell's surfaces over it. Nothing of the shell is drawn
# here. gallery.sh runs it all.
import json, math, os, subprocess, sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
OUT = os.path.join(ROOT, "target/gallery")
TICK = 16666666  # ns, eval's period at 60 Hz


def ticks(ms):
    return max(1, -(-int(ms * 1_000_000) // TICK))


def js(v):
    return json.dumps(v, ensure_ascii=False)


# --- easing ---------------------------------------------------------------------


def smooth(u):
    return u * u * u * (u * (6 * u - 15) + 10)


def out(u):
    return 1 - (1 - u) ** 4


def spring(u, zeta=0.86, turns=7.5):
    """A spring let go at 0 that is at rest at u = 1."""
    w = turns * math.sqrt(1 - zeta * zeta)
    left = lambda u: math.exp(-zeta * turns * u) * (math.cos(w * u) + zeta * turns / w * math.sin(w * u))
    # What it still has to go at 1, 0.3%, is several pixels of a workspace's slide: eased in, not jumped.
    return 1 - left(u) + left(1) * smooth(u)


class Track:
    """A value over time: moves to `v` from wherever it is, each its own ease."""

    def __init__(self, v):
        self.first, self.moves = v, []

    def to(self, k, v, n, ease=smooth):
        self.moves.append((k, v, max(1, n), ease, self.at(k)))
        return self

    def at(self, k):
        v = self.first
        for k0, target, n, ease, start in self.moves:
            if k < k0:
                break
            v = start + (target - start) * ease(min(1.0, (k - k0) / n))
        return v


# --- the invented desktop ---------------------------------------------------------

APPS = {
    a[0]: dict(id=a[0], name=a[1], icon="app-" + a[0], comment=a[2], categories=[a[3]], actions=[])
    for a in [
        ("web", "Browser", "Browse the web", "Network"),
        ("term", "Terminal", "A command line", "System"),
        ("edit", "Editor", "Write and read code", "Development"),
        ("files", "Files", "Browse your files", "System"),
        ("mail", "Mail", "Read and write mail", "Network"),
        ("music", "Music", "Play your library", "Audio"),
        ("photos", "Photos", "Look through your pictures", "Graphics"),
        ("calendar", "Calendar", "Plan your days", "Office"),
        ("notes", "Notes", "Write things down", "Office"),
        ("maps", "Maps", "Find a place, and the way there", "Utility"),
        ("chat", "Chat", "Talk to people", "Network"),
        ("weather", "Weather", "The next hours and days", "Utility"),
        ("calc", "Calculator", "Do sums", "Utility"),
        ("draw", "Sketch", "Draw and paint", "Graphics"),
        ("video", "Videos", "Watch films", "Video"),
        ("books", "Books", "Read", "Office"),
        ("settings", "Settings", "Change how things work", "Settings"),
        ("pass", "Passwords", "Keep them safe", "Utility"),
    ]
}


def networks(on="Meadow", known=("Meadow",)):
    l = [("Meadow", 0.92, True), ("Corner Cafe", 0.71, False), ("Lantern House", 0.55, True), ("Print Room", 0.34, True)]
    return [dict(ssid=s, strength=q, secure=k, active=s == on, known=s in known) for s, q, k in l]


def clock(hour, minute):
    """That time on the day of the films, a Thursday."""
    return dict(year=2026, month=5, day=14, hour=hour, minute=minute, weekday=4)


def note(id, app, summary, body, **more):
    a = APPS[app]
    return dict(id=id, app=dict(name=a["name"], icon=a["icon"]), summary=summary, body=body, urgency="normal", actions=[], time=clock(10, 23)) | more


def action(id, note_id, label):
    return dict(id=id, label=label, notification=note_id)


class Win:
    """An app's window: its place in logical px, and its picture in windows/."""

    def __init__(self, id, app, title, ws, rect, art):
        self.id, self.app, self.title, self.ws, self.art = id, app, title, ws, art
        self.x, self.y, self.w, self.h = (Track(float(v)) for v in rect)
        self.alpha, self.scale = Track(1.0), Track(1.0)
        self.on = Track(1.0)  # 1 while it has the focus
        self.swaps = []  # (tick, art): another picture from then on
        self.since, self.till = 0, 10**9

    def record(self, focused, k):
        a = APPS[self.app]
        r = dict(x=round(self.x.at(k + 999)), y=round(self.y.at(k + 999)), width=round(self.w.at(k + 999)), height=round(self.h.at(k + 999)))
        return dict(id=str(self.id), title=self.title, app_id=a["id"], icon=a["icon"], workspace=self.ws, focused=focused, minimized=False,
                    maximized=False, fullscreen=False, urgent=False, app={**a}, rect=r)


def picture(art):
    return "".join(c if c.isalnum() else "-" for c in art)


# --- the film --------------------------------------------------------------------------


class Film:
    def __init__(self, name, services=None, header=None, size=(1440, 810), scale=3.0, spaces=5, slide="x", look="light"):
        self.name, self.size, self.scale, self.slide, self.style = name, size, scale, slide, look
        self.spaces_n = spaces
        self.k = 0
        self.ends = None  # the film's last tick, when stills are taken after it
        self.steps, self.windows, self.focused, self.ws = [], [], None, 1
        self.pointer = [(0, (size[0] * 0.5, size[1] * 0.6))]  # (tick, place) knots, a line between
        self.press = []  # ticks a button went down
        self.show_pointer = Track(1.0)
        self.view = Track(1.0)  # the workspace in view, 1-based, a fraction while it slides
        self.cam = (Track(size[0] / 2), Track(size[1] / 2), Track(1.0))
        self.wall, self.walls = None, []
        self.marks, self.shots = {}, []
        self.edits = {}  # changes to files of the shell's copy ({file: [(old, new)]}): eval reads a state's defaults, not its file
        self.pans = {}  # niri's strips: how far each workspace's has scrolled
        self.inside = (16, size[0] - 16)  # the strip's two ends on the screen
        self.placed = True  # the compositor says where each window is (niri does not)
        self.corner, self.cursor = 12, 1.0  # the windows' corners, and how large the pointer is
        self.header = {"warmup": 3000, "wall": "2026-05-14T10:24:00+02:00", **(header or {})}
        self.services = {
            "battery.present": True, "battery.percent": 0.82, "battery.time_left": 19800000,
            "network.available": True, "network.connected": True, "network.wifi": True, "network.wifi_present": True,
            "network.ssid": "Meadow", "network.strength": 0.92, "network.kind": "wifi",
            "audio.sink.volume": 0.55, "audio.sink.description": "Desk speakers", "audio.source.volume": 0.7,
            "bluetooth.available": True, "bluetooth.powered": True, "brightness.available": True, "brightness.level": 0.7,
            "session.can_suspend": True, "session.can_reboot": True, "session.can_power_off": True,
            "power.available": True, "power.profile": "balanced", "system.dark": False, "system.hostname": "meadow", "wm.name": "Hyprland",
            **(services or {}),
        }

    # what the services say before the film starts
    def begin(self):
        self.set("power.profiles", ["power_saver", "balanced", "performance"])
        self.set("apps.all", [APPS[a] for a in sorted(APPS, key=lambda a: APPS[a]["name"])])
        self.set("network.access_points", networks())
        self.sync()
        # eval's `warmup` counts from the first step, so it is waited out here
        self.wait(self.header["warmup"] + 100)
        self.start = self.k
        for w in self.windows:
            w.on = Track(1.0 if w is self.focused else 0.0)

    def step(self, *lines):
        self.steps += lines

    def set(self, path, v):
        self.step(f"set {path} {v if isinstance(v, str) and v[:1] in '{[' else js(v) if not isinstance(v, str) else v}")

    def text(self, path, v):
        self.step(f"set {path} {js(v)}")

    def wait(self, ms):
        self.step(f"wait {round(ms)}")
        self.k += ticks(round(ms))

    def mark(self, name):
        self.marks[name] = self.k

    def end(self):
        """The film ends here, as it started; what follows is only for stills."""
        self.ends = self.k

    def shot(self, name):
        """A picture of this moment, for the page or for looking at."""
        self.shots.append((name, self.k))

    # --- windows and workspaces ---

    def win(self, id, app, title, ws, rect, art=None):
        w = Win(id, app, title, ws, rect, art or f"{app}:{self.style}")
        self.windows.append(w)
        return w

    def turn(self, look):
        """The apps take up another look (`light`, `dark`, …), as they do when the system changes."""
        self.style = look
        for w in self.windows:
            a = (w.swaps[-1][1] if w.swaps else w.art).split(":")
            w.swaps.append((self.k, ":".join([a[0], look] + a[2:])))

    def pages(self):
        """What page.py has to draw: (query, width, height, picture)."""
        out = {}
        for w in self.windows:
            for art in [w.art] + [a for _, a in w.swaps]:
                app, look, *more = art.split(":")
                q = f"app={app}&look={look}" + (f"&{more[0]}" if more else "")
                out[picture(art)] = (q, round(w.w.first), round(w.h.first))
        return out

    def sync(self):
        """Tells the shell of the windows and workspaces as they now are."""
        live = [w for w in self.windows if w.since <= self.k < w.till]
        rec = [w.record(w is self.focused, self.k) | ({} if self.placed else {"rect": None}) for w in live]
        self.set("windows.all", rec)
        spaces = []
        for n in range(1, self.spaces_n + 1):
            on = [r for r in rec if r["workspace"] == n]
            spaces.append(dict(id=n, name=str(n), focused=n == self.ws, active=n == self.ws, occupied=bool(on), urgent=False, screen="DP-1", windows=on))
        self.set("workspaces.all", spaces)
        self.set("workspaces.focused", spaces[self.ws - 1])
        self.set("windows.focused", next((r for r in rec if r["focused"]), None))

    def focus(self, w, quiet=False):
        for o in self.windows:
            if o is w or o is self.focused:
                o.on.to(self.k, 1.0 if o is w else 0.0, 12)
        self.focused = w
        if w is not None and w.ws != self.ws:
            self.view.to(self.k, float(w.ws), 34, spring)
            self.ws = w.ws
        if not quiet:
            self.sync()

    def workspace(self, n):
        here = [w for w in self.windows if w.ws == n and w.since <= self.k < w.till]
        self.view.to(self.k, float(n), 34, spring)
        self.ws = n
        self.focus(here[0] if here else None)

    def strip(self, w, after=0, n=34):
        """Focuses `w` on niri's scrolling strip, which moves as little as shows the whole of it."""
        pan = self.pans.setdefault(w.ws, Track(0.0))
        now, x, wide = pan.at(10**9), w.x.at(self.k), w.w.at(self.k)
        lo, hi = self.inside
        to = x - lo if x - now < lo else x + wide - hi if x + wide - now > hi else now
        pan.to(self.k, to, n, spring)
        self.focus(w)
        self.wait(after)

    def open(self, w):
        w.since = self.k
        w.alpha = Track(0.0).to(self.k, 1.0, 13, out)
        w.scale = Track(0.9).to(self.k, 1.0, 26, spring)
        w.on = Track(1.0)  # in front from its first frame
        if w not in self.windows:
            self.windows.append(w)
        self.focus(w)

    def close(self, w):
        w.alpha.to(self.k, 0.0, 10, out)
        w.scale.to(self.k, 0.93, 12, out)
        w.till = self.k + 14
        self.focused = None
        self.sync()

    def move(self, w, rect, n=30, ease=spring):
        for t, v in zip((w.x, w.y, w.w, w.h), rect):
            t.to(self.k, float(v), n, ease)

    # --- the pointer ---

    def at(self):
        return self.pointer[-1][1]

    def go(self, x, y, ms=420, bend=0.06):
        """Glides there, slow at both ends and on a slight curve, as a hand does."""
        (x0, y0), n = self.at(), ticks(ms)
        dx, dy = x - x0, y - y0
        pts, k0 = [], self.k
        every = 3
        for i in range(0, n + 1):
            u = smooth(i / n)
            b = bend * math.sin(math.pi * u)
            pts.append((round(x0 + dx * u - dy * b, 2), round(y0 + dy * u + dx * b, 2)))
            self.pointer.append((k0 + i, pts[-1]))
        i = 0
        while i < n:
            j = min(n, i + every)
            a, c = pts[i], pts[j]
            self.step(f"glide {a[0]},{a[1]} -> {c[0]},{c[1]} over {(j - i) * 16} on screen")
            self.k += ticks((j - i) * 16)
            i = j
        assert self.k == k0 + n, (self.k, k0, n)

    def click(self, x=None, y=None, ms=420, after=120, button=""):
        if x is not None:
            self.go(x, y, ms)
            self.wait(50)
        px, py = self.at()
        self.press.append(self.k)
        self.step(f"click {px},{py} {button} on screen".replace("  ", " "))
        self.wait(after)

    def drag(self, x, y, ms=500):
        x0, y0 = self.at()
        n = ticks(ms)
        self.press.append(self.k)
        self.step(f"pointer {x0},{y0} on screen", "press")
        for i in range(n):
            u0, u1 = smooth(i / n), smooth((i + 1) / n)
            p = (round(x0 + (x - x0) * u1, 2), round(y0 + (y - y0) * u1, 2))
            self.step(f"pointer {p[0]},{p[1]} on screen", "frames 1")
            self.k += 1
            self.pointer.append((self.k, p))
        self.step("release")

    def hide_pointer(self, n=12):
        self.show_pointer.to(self.k, 0.0, n)

    def bring_pointer(self, n=8):
        self.show_pointer.to(self.k, 1.0, n)

    def key(self, name, after=90):
        self.step(f"key {name}")
        self.wait(after)

    def toggle(self, path):
        self.step(f"toggle {path}")

    def search(self, query_path, words, found, gap=85):
        """Types `words` into the search at `query_path`, a letter at a time; `found` maps
        what is typed so far to the apps that answer it, the last one named holding on."""
        last = []
        for i in range(1, len(words) + 1):
            q = words[:i]
            last = found.get(q, last)
            ans = [dict(app=APPS[a], score=1, ranges=[dict(start=0, end=i)] if APPS[a]["name"].lower().startswith(q.lower()) else []) for a in last]
            self.step("answer apps.search " + js(ans))
            self.text(query_path, q)
            self.wait(gap + (i * 37) % 45)

    # --- the camera ---

    def look(self, x, y, zoom, ms=900, ease=smooth):
        """Turns to (x, y) at `zoom`, 1 the whole screen, while the film goes on."""
        w, h = self.size
        hw, hh = w / zoom / 2, h / zoom / 2
        x, y = min(max(x, hw), w - hw), min(max(y, hh), h - hh)
        for t, v in zip(self.cam, (x, y, zoom)):
            t.to(self.k, v, ticks(ms), ease)

    def back(self, ms=900):
        self.look(self.size[0] / 2, self.size[1] / 2, 1.0, ms)

    # --- out ---

    def scenario(self):
        w, h = self.size
        l = [f"id = {js('gallery-' + self.name)}", f"about = {js('examples/' + self.name)}", f"config_dir = {js(os.path.join(OUT, 'shells', self.name))}",
             f"screen = {{ width = {w}, height = {h}, scale = {float(self.scale)} }}", f"icons = {js(OUT + '/icons')}", 'fonts = "local"']
        l += [f"{k} = {js(v)}" for k, v in sorted(self.header.items())]
        l += ["", "[services]"] + [f"{js(k)} = {js(v)}" for k, v in sorted(self.services.items())]
        return "\n".join(l + ["", "=== steps"] + self.steps) + "\n"

    def pointer_at(self, k):
        ps = self.pointer
        lo, hi = 0, len(ps) - 1
        if k >= ps[-1][0]:
            return ps[-1][1]
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if ps[mid][0] <= k:
                lo = mid
            else:
                hi = mid - 1
        if lo + 1 >= len(ps):
            return ps[lo][1]
        (k0, a), (k1, b) = ps[lo], ps[lo + 1]
        u = (k - k0) / max(1, k1 - k0)
        return (a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u)


def main():
    """film.py SCENE: writes its scenario and the list of windows to draw."""
    import importlib

    name = sys.argv[1]
    f = importlib.import_module(name).film()
    out = os.path.join(OUT, name)
    with open(os.path.join(ROOT, f"eval/scenarios/local/gallery-{name}.scn"), "w") as h:
        h.write(f.scenario())
    for n, changes in f.edits.items():
        path = os.path.join(OUT, "shells", name, n)
        text = open(path).read()
        for old, new in changes:
            assert text.count(old) == 1, (n, old)
            text = text.replace(old, new)
        with open(path, "w") as h:
            h.write(text)
    shell = os.path.join(ROOT, "examples", name)
    files = {n: open(os.path.join(shell, n)).read() for n in sorted(os.listdir(shell)) if n.endswith((".strand", ".toml"))}
    want = {n: p for n, p in f.pages().items()}
    job = dict(scale=f.scale, out="out/windows", files=files, pages=want)
    path = os.path.join(out, "pages.json")
    page = os.path.join(os.path.dirname(__file__), "windows.html")
    # only what has changed is drawn again
    art = os.path.join(os.path.dirname(__file__), "art")
    newest = max(os.path.getmtime(p) for p in [page] + [os.path.join(art, a) for a in os.listdir(art)])
    fresh = os.path.exists(path + ".was") and os.path.getmtime(path + ".was") > newest and files == json.load(open(path + ".was"))["files"]
    had = json.load(open(path + ".was"))["pages"] if fresh else {}
    job["pages"] = {n: p for n, p in want.items() if list(p) != had.get(n) or not os.path.exists(os.path.join(out, "windows", n + ".png"))}
    with open(path + ".was", "w") as h:
        json.dump(dict(files=files, pages=want), h)
    with open(path, "w") as h:
        h.write(json.dumps(job) if job["pages"] else "")
    with open(os.path.join(out, "poster"), "w") as h:
        h.write(str(round((f.marks.get("poster", f.start) - f.start) / 60, 3)))
    print(f"{name}: {(f.k - f.start) / 60:.1f} s of film, {len(job['pages'])} windows to draw")


if __name__ == "__main__":
    sys.modules["film"] = sys.modules["__main__"]
    main()
