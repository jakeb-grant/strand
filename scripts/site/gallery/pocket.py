# Pocket's film: the minute turns on the poster, each workspace rearranges it,
# the volume key raises a block, the menu finds an app, messages stack up, the
# ground turns to ink, one line of the file changes the colour of it all, and it is
# paper again.
from film import Film, action, note

FILE = "edit:ink:name=strand&file=shell.strand&from=12&cur=16&accent="
DISC = (1060, 392, 2.0)


def film():
    f = Film("pocket", look="paper", header={"wall": "2026-05-14T10:23:55.250+02:00"})
    f.corner = 0
    f.set("audio.sink.volume", 0.45)
    web = f.win(11, "web", "Eleven days in the sand sea", 2, (560, 96, 820, 600))
    mail = f.win(12, "mail", "Dinner on Thursday?", 3, (60, 96, 900, 560))
    music = f.win(13, "music", "Albums", 3, (420, 130, 900, 560))
    music.since = 10**9
    edit = f.win(14, "edit", "shell.strand", 4, (600, 150, 790, 520), FILE + "ea3a1e")
    f.focus(None, quiet=True)
    f.hide_pointer(1)
    # close on the disc, where the film also ends: the time, which has gone on by then, is out of sight
    f.look(*DISC, 1)
    f.begin()
    shot = lambda name: f.shots.append((name, f.k - 2))

    f.wait(440)
    f.shot("open")
    f.back(1150)
    f.wait(2050)
    f.mark("poster")
    shot("turned")

    # the poster moves with the workspace
    f.workspace(2)
    f.wait(1000)
    shot("two")

    # the volume key, and the block it raises is gone by the time the next one has settled
    for v in (0.5, 0.55, 0.6, 0.65, 0.7, 0.75, 0.8):
        f.set("audio.sink.volume", v)
        f.wait(90)
    f.wait(600)
    shot("volume")
    f.workspace(3)
    f.wait(1050)
    shot("three")

    # the menu finds an app
    f.toggle("shell.menu")
    f.look(330, 300, 1.4, 700)
    f.wait(850)
    shot("menu")
    f.search("shell.query", "mu", {"m": ["mail", "maps", "music", "calendar"], "mu": ["music"]}, gap=190)
    f.wait(350)
    shot("search")
    f.key("Return", 0)
    f.open(music)
    f.back(700)
    f.wait(800)
    shot("music")

    # two messages
    a = note(1, "chat", "Oren Katz", "I found the photo from last year. It is the same ridge!", actions=[action("r", 1, "Reply"), action("l", 1, "Later")])
    b = note(2, "calendar", "Studio, with Tomas", "At 11:30, for an hour and a half")
    f.look(1100, 560, 1.4, 700)
    f.set("notifications.popups", [a])
    f.wait(650)
    f.set("notifications.popups", [a, b])
    f.wait(1150)
    shot("toasts")
    f.set("notifications.popups", [])

    # from paper to ink
    f.pointer[-1] = (f.pointer[-1][0], (300, 560))
    f.bring_pointer()
    f.look(330, 560, 1.4, 700)
    f.go(22, 788, 560)
    f.click(after=380)
    f.go(183, 610, 420)
    f.drag(103, 610, 520)
    f.go(384, 694, 420)
    f.wait(60)
    shot("cell")
    f.click(after=0)
    f.turn("ink")
    f.wait(450)
    shot("ink")
    f.hide_pointer()
    f.key("Escape", 0)
    f.back(700)
    f.wait(350)

    # one line of the file
    f.workspace(4)
    f.look(864, 330, 1.4, 900)
    f.wait(1000)
    shot("four")
    for hot in ("3d6bff", "ffc21a", "12a66a", "ea3a1e"):
        edit.swaps.append((f.k, FILE + hot))
        f.text("shell.prefs.accent", "#" + hot)
        f.wait(560)
        shot(hot)

    # and the poster in ink, down to its disc again
    for w in (web, mail, music):
        w.alpha.to(f.k, 0.0, 1)
    f.back(700)
    f.workspace(1)
    f.wait(1250)
    shot("night")

    # to paper again, and down to the disc
    f.set("shell.prefs.dark", False)
    f.turn("paper")
    f.wait(700)
    f.look(*DISC, 950)
    f.wait(1100)
    return f
