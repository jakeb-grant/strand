# Rail's film: niri's strip of windows with the rail's map following it, the
# drawer opening under the pointer, the rail as a scale, other workspaces, the
# palette, a message, then daylight and another accent, and back.
from film import Film, action, clock, note

GAP, TOP, TALL = 16, 24, 762
LEFT = 64 + GAP  # where the rail ends, on the left


def film():
    f = Film("rail", services={"system.dark": True, "wm.name": "niri", "battery.on_battery": True}, slide="y", look="graphite")
    f.placed, f.inside = False, (LEFT, 1440 - 8 - GAP)
    f.edits["rail.strand"] = [("look: Look = auto", "look: Look = dark")]
    f.step('set bluetooth.devices [{"address": "1", "name": "Studio Buds", "icon": "audio-headphones", "paired": true, "connected": true, "battery": 0.8}]')
    f.step('set audio.streams [{"id": 1, "app": "Music", "icon": "app-music", "direction": "output", "volume": 0.8, "muted": false}, {"id": 2, "app": "Browser", "icon": "app-web", "direction": "output", "volume": 0.45, "muted": false}]')
    sink = lambda id, name, on: {"id": id, "name": f"out{id}", "description": name, "volume": 0.55, "muted": False, "icon": "", "default": on, "profiles": [], "ports": []}
    f.set("audio.sinks", [sink(1, "Desk speakers", True), sink(2, "Studio Buds", False)])
    for k, v in dict(player='"Music"', title='"Night Freight"', artist='"Mara Vell"', album='"Signal Hill"', art='"art/cover-3.jpg"', playing="true", can_next="true", can_previous="true", can_seek="true", length="214000", elapsed="81000", position="0.38").items():
        f.step(f"set media.{k} {v}")

    at = [LEFT]

    def tile(id, app, title, ws, w, art=None):
        r = f.win(id, app, title, ws, (at[0], TOP, w, TALL), art)
        at[0] += w + GAP
        return r

    edit = tile(11, "edit", "line.strand", 1, 740, "edit:graphite:name=rail&file=line.strand&from=30&cur=44")
    tile(12, "term", "~/shell", 1, 580)
    web = tile(13, "web", "Eleven days in the sand sea", 1, 860)
    photos = tile(14, "photos", "Desert, spring", 1, 900)
    at[0] = LEFT
    tile(21, "mail", "Inbox", 2, 1010)
    tile(22, "calendar", "This week", 2, 900)
    at[0] = LEFT
    tile(31, "music", "Library", 3, 980)

    f.focus(edit, quiet=True)
    old = [note(1, "mail", "Field Notes", "Eleven days in the sand sea", time=clock(8, 30)), note(2, "calendar", "Studio, with Tomas", "In one hour", time=clock(10, 15))]
    f.set("notifications.all", old)
    f.begin()
    f.shot("open")
    f.mark("poster")
    f.wait(800)

    # along the strip
    f.strip(web, 620)
    f.shot("web")
    f.strip(photos, 800)
    f.shot("photos")

    # down the symbols, and the drawer turns its pages with the pointer
    f.look(0, 0, 1.2, 1100)
    f.go(32, 500, 620)
    f.wait(950)
    f.shot("media")
    f.go(32, 543, 200)
    f.wait(560)
    f.shot("notes")
    f.go(32, 587, 200)
    f.wait(620)
    f.shot("networks")
    f.go(32, 631, 200)
    f.wait(650)
    f.shot("sound")
    f.look(0, 0, 1.5, 900)
    f.go(276, 196, 560)
    f.drag(364, 196, 640)
    f.wait(260)
    f.shot("louder")
    f.back(1000)
    f.go(760, 420, 620)
    f.wait(500)

    # a key, and the rail is a scale
    f.look(300, 300, 1.42, 700)
    for v in (0.74, 0.68, 0.62, 0.56, 0.5, 0.44, 0.38):
        f.set("audio.sink.volume", v)
        f.wait(66)
    f.wait(480)
    f.shot("gauge")
    f.set("audio.sink.volume", 0.55)
    f.wait(700)
    f.back(900)
    f.wait(300)

    # other workspaces, and back by name
    f.workspace(2)
    f.wait(800)
    f.shot("mail")
    f.workspace(3)
    f.wait(900)
    f.shot("music")
    f.toggle("rail.palette")
    f.hide_pointer()
    f.look(400, 330, 1.3, 800)
    f.wait(650)
    f.shot("palette")
    for q in ("d", "de", "des"):
        f.text("finder.query", q)
        f.wait(130)
    f.wait(600)
    f.shot("found")
    f.wait(100)
    f.toggle("rail.palette")
    f.back(900)
    f.strip(photos, 900)

    # a message, out of the corner
    n = note(3, "chat", "Oren Katz", "I found the photo from last year. It is the same ridge!", actions=[action("r", 3, "Reply"), action("l", 3, "Later")])
    f.look(380, 600, 1.42, 900)
    f.set("notifications.all", old + [n])
    f.set("notifications.popups", [n])
    f.wait(1500)
    f.shot("card")
    f.set("notifications.popups", [])
    f.wait(350)

    # daylight and another accent, and back
    f.bring_pointer()
    f.back(900)
    f.set("notifications.all", old)
    f.click(32, 675, 500, after=650)
    f.shot("system")
    f.click(340, 379, 460, after=0)
    f.turn("light")
    f.wait(900)
    f.shot("light")
    f.click(380, 486, 420, after=1100)
    f.shot("blue")
    f.click(396, 379, 420, after=0)
    f.turn("graphite")
    f.wait(700)
    f.click(268, 486, 440, after=500)
    f.key("Escape", 250)
    f.go(720, 486, 620)
    f.strip(edit, 1100)
    f.end()

    # for a still: the rail on the right
    f.click(32, 675, 500, after=650)
    f.click(340, 379, 460, after=0)
    f.turn("light")
    f.click(380, 486, 420, after=700)
    f.click(394, 432, 380, after=0)
    for w in f.windows:
        f.move(w, (w.x.at(f.k) - 56, TOP, w.w.at(f.k), TALL))
    f.wait(1200)
    f.shot("right")
    return f
