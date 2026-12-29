# Desktop's film: the dock opens an app, the control centre goes dark, a
# wallpaper recolours everything, a message arrives, the app grid finds an
# app, another workspace slides in, and it is day again.
from film import APPS, Film, action, networks, note

KEPT = ["files", "web", "mail", "calendar", "photos", "music", "notes", "chat", "term", "edit"]
CELL = 58  # an icon's room in the dock, whose first is the app grid's


def film():
    f = Film("desktop", services={"system.dark": False}, look="light")
    f.edits["dock.strand"] = [('["firefox", "org.gnome.Nautilus", "org.gnome.Console"]', str(KEPT).replace("'", '"'))]
    f.edits["settings.strand"] = [("look: Look = auto", "look: Look = light")]
    f.step('set bluetooth.devices [{"address": "1", "name": "Studio Buds", "icon": "audio-headphones", "paired": true, "connected": true, "battery": 0.8}]')
    for k, v in dict(player='"Music"', title='"Slow Water"', artist='"The Lanterns"', art='"art/cover-1.jpg"', playing="true", can_next="true", can_previous="true", length="214000", elapsed="81000", position="0.38").items():
        f.step(f"set media.{k} {v}")
    web = f.win(11, "web", "Eleven days in the sand sea", 1, (150, 78, 860, 610))
    chat = f.win(12, "chat", "Oren Katz", 1, (800, 214, 520, 474))
    edit = f.win(13, "edit", "dock.strand", 2, (110, 70, 760, 640), "edit:dark:name=desktop&file=dock.strand&from=22&cur=33")
    term = f.win(14, "term", "~/shell", 2, (730, 200, 600, 470), "term:dark")
    photos = f.win(15, "photos", "Desert, spring", 1, (250, 92, 940, 600))
    photos.since = 10**9
    f.focus(chat, quiet=True)
    old = [note(1, "mail", "Field Notes", "Eleven days in the sand sea"), note(2, "calendar", "Studio, with Tomas", "In one hour")]
    f.set("notifications.all", old)
    f.begin()

    dock = lambda i: 720 - CELL * 11 / 2 + CELL * (i + 0.5)
    f.shot("open")
    f.mark("poster")
    f.wait(700)

    # along the dock, and an app opens
    f.look(720, 640, 1.35, 1100)
    f.go(dock(1), 772, 620)
    f.go(dock(9), 768, 900, bend=0)
    f.shot("dock")
    f.go(dock(5), 768, 460, bend=0)
    f.wait(120)
    f.click(after=60)
    f.open(photos)
    f.back(1000)
    f.wait(900)
    f.shot("photos")

    # the control centre, and dark
    f.go(1372, 16, 700)
    f.click(after=250)
    f.look(1230, 260, 1.55, 1000)
    f.wait(900)
    f.shot("control")
    f.go(1238, 369, 420)
    f.drag(1322, 369, 620)
    f.wait(200)
    f.go(1286, 76, 480)
    f.wait(80)
    f.click(after=0)
    f.turn("dark")
    f.wait(1000)
    f.shot("dark")

    # its Style page: a wallpaper, and the colours with it
    f.click(1200, 460, after=600)
    f.shot("style")
    f.look(720, 405, 1.0, 1100)
    f.click(1335, 265, after=1300)
    f.shot("lagoon")
    f.click(1153, 375, ms=460, after=1200)
    f.shot("iris")
    f.click(1335, 375, ms=420, after=1200)
    f.shot("ember")
    f.toggle("control.open")
    f.wait(500)

    # a message comes
    n = note(3, "chat", "Oren Katz", "I found the photo from last year. It is the same ridge!", image=None, actions=[action("r", 3, "Reply"), action("l", 3, "Later")])
    f.look(1160, 210, 1.35, 900)
    f.set("notifications.all", old + [n])
    f.set("notifications.popups", [n])
    f.wait(1500)
    f.shot("toast")
    f.set("notifications.popups", [])
    f.back(900)
    f.wait(700)

    # the app grid
    f.toggle("launcher.open")
    f.hide_pointer()
    f.wait(1300)
    f.shot("launcher")
    f.search("launcher.query", "ma", {"m": ["mail", "maps", "music", "calendar"], "ma": ["mail", "maps"]}, gap=170)
    f.wait(800)
    f.shot("search")
    f.toggle("launcher.open")
    f.wait(450)

    # another workspace
    f.workspace(2)
    f.wait(1500)
    f.shot("code")

    # daylight again, and back to the first
    f.bring_pointer()
    f.click(1372, 16, 520, after=350)
    f.click(1200, 460, after=450)
    f.click(1153, 265, ms=460, after=800)
    f.click(1246, 133, ms=380, after=0)
    f.turn("light")
    f.wait(900)
    f.shot("dawn")
    f.toggle("control.open")
    f.set("notifications.all", old)
    photos.till = f.k
    f.go(720, 486, 700)
    f.workspace(1)
    f.focus(chat)
    f.wait(1300)
    return f
