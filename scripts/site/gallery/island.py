# Island's film: one pill of dark glass at the top of a tiled desktop becomes,
# in turn, a track's card, a volume bar, a notification, a search, a map of
# the workspaces, a player and a page of themes, and is a pill again.
from film import APPS, OUT, Film, Track, action, note, picture

SONGS = [
    dict(title="Slow Water", artist="The Lanterns", album="Low Country", art="art/cover-1.jpg", length=214000, elapsed=81000, position=0.38),
    dict(title="Green Room", artist="Halftone", album="Rooms", art="art/cover-2.jpg", length=187000, elapsed=2000, position=0.02),
]
# eval has no sound, so a `spectrum` in it is flat: in the film its bars are boxes of the
# same size and place, given a new height by noise every 90 ms
def bars(n, tall, row, level):
    return f"""row {{ {row}; align: center
        for i in [{", ".join(map(str, range(n)))}] key i {{
          box {{ width: 3.6; margin: 0, 1.2; shrink: 0; radius: full; bg: $accent
            height: 3 + {tall - 3} * clamp({level}, 0, 1) ~ 110ms }}
        }}
      }}"""


class Zoom:
    """How close the camera is. It moves by the width it sees, so that the screen's top edge
    stays at the top of the picture all the way in."""

    def __init__(self):
        self.width = Track(1.0)

    def to(self, k, v, n, ease):
        self.width.to(k, 1 / v, n, ease)

    def at(self, k):
        return 1 / self.width.at(k)


def film():
    f = Film("island", services={"system.dark": True, "battery.percent": 0.82}, look="gruv")
    f.corner = 12
    f.cam = (*f.cam[:2], Zoom())
    f.edits["island.strand"] = [
        ("panel Island {", "state beat = 0\npanel Island {\n  every 90ms { beat += 1 }"),
        ("spectrum audio.sink { bars: max(8, (len - 31) / 6).round(); style: mirror; smooth: 0.7; grow: 1; height: 20; color: $accent }",
            bars(40, 20, "width: 0; grow: 1; height: 20; clip: true", "0.42 + 0.7 * noise(beat * 0.31 + i * 5.37) + 0.3 * noise(beat * 0.73 + i * 2.11)")),
        ("spectrum audio.sink { bars: 5; style: mirror; smooth: 0.6; width: 30; height: 26; shrink: 0; color: $accent }",
            bars(5, 26, "width: 30; height: 26; shrink: 0", "0.5 + 0.7 * noise(beat * 0.37 + i * 4.31) + 0.3 * noise(beat * 0.79 + i * 1.7)")),
    ]

    # the moment before what comes next, which starts on this tick
    f.shot = lambda name: f.shots.append((name, f.k - 1))

    def play(i):
        s = SONGS[i]
        for k, v in s.items():
            f.text(f"media.{k}", v) if isinstance(v, str) else f.set(f"media.{k}", v)
        music = APPS["music"]
        def player(name, app, **k):
            return dict(id=name.lower(), name=name, icon=app["icon"], app=app, can_next=True, can_previous=True, can_seek=True, can_seek_by=True,
                can_shuffle=True, can_loop=True, shuffle=False, loop="none", can_volume=False, volume=1.0, can_raise=True, **k)
        f.set("media.players", [
            player("Music", music, active=True, playing=True, **s),
            player("Browser", APPS["web"], active=False, playing=False, title="Walking the long ridge", artist="Field Notes", album="", art="art/cover-4.jpg",
                length=1260000, elapsed=402000, position=0.32)])

    for k in ("playing", "can_next", "can_previous", "can_seek", "can_shuffle", "can_loop"):
        f.set(f"media.{k}", True)
    f.text("media.player", "Music")
    play(0)

    x0, y0, wide, tall, gap = 14, 58, 1412, 738, 12
    half = (tall - gap) // 2
    term = f.win(11, "term", "~/shell", 1, (390, 236, 660, 372), "fetch:gruv")
    edit = f.win(21, "edit", "island.strand", 2, (x0, y0, 832, tall), "edit:gruv:name=island&file=island.strand&from=300&cur=318")
    f.win(22, "music", "Albums", 2, (x0 + 844, y0, wide - 844, half))
    f.win(23, "notes", "Packing list", 2, (x0 + 844, y0 + half + gap, wide - 844, half))
    f.win(31, "web", "Eleven days in the sand sea", 3, (x0, y0, 876, tall))
    f.win(32, "chat", "Oren Katz", 3, (x0 + 888, y0, wide - 888, tall))
    # what `thumbnail` shows of a window, which eval leaves empty: its picture
    pics = " : ".join(f'w.id == "{w.id}" ? "{picture(w.art)}"' for w in f.windows) + ' : ""'
    f.edits["launcher/spaces.strand"] = [("thumbnail w {", f'image "{OUT}/island/windows/" + ({pics}) + ".png" {{')]
    f.focus(term, quiet=True)
    f.hide_pointer(1)
    old = [note(1, "mail", "Field Notes", "Eleven days in the sand sea, and three prints from it.")]
    f.begin()

    f.shot("open")
    f.mark("poster")
    f.wait(1050)
    f.look(720, 0, 2.05, 1000)
    f.wait(640)
    f.shot("rest")

    # a track skipped to, and back
    f.toggle("island.next_key")
    play(1)
    f.wait(1250)
    f.shot("song")
    f.toggle("island.prev_key")
    play(0)
    f.wait(1150)
    f.shot("song2")

    # the volume
    for v in (0.6, 0.65, 0.7, 0.75, 0.8):
        f.set("audio.sink.volume", v)
        f.wait(90)
    f.wait(560)
    f.shot("volume")

    # a message
    n = note(3, "chat", "Oren Katz", "I found the photo from last year. It is the same ridge, and the same light!", image=None, actions=[action("r", 3, "Reply")])
    f.set("notifications.all", old + [n])
    f.set("notifications.popups", [n])
    f.wait(1600)
    f.shot("note")
    f.set("notifications.popups", [])
    f.wait(950)
    f.shot("again")

    # a search, which goes to the window it finds
    f.look(720, 235, 1.55, 900)
    f.toggle("launcher.open")
    f.wait(820)
    f.shot("home")
    f.search("launcher.query", "ed", {"e": ["edit", "calendar", "web", "video"], "ed": ["edit"]}, gap=150)
    f.wait(620)
    f.shot("search")
    f.look(720, 300, 1.25, 900)
    f.key("return +shift", 60)
    f.focus(edit)
    f.wait(900)
    f.shot("tiled")

    # the workspaces, small
    f.toggle("launcher.spaces_key")
    f.wait(800)
    f.key("Down", 480)
    f.shot("map")
    f.key("Down", 520)
    f.shot("map3")
    f.key("Down", 300)
    f.key("Return", 60)
    f.workspace(1)
    f.wait(840)
    f.shot("gone")

    # what plays
    f.toggle("launcher.media_key")
    f.wait(1700)
    f.shot("media")

    # and the themes, which colour everything as the selection moves
    f.key("t +alt", 640)
    f.shot("themes")
    f.key("Up", 600)
    f.shot("everforest")
    f.key("Up", 600)
    f.shot("mocha")
    f.key("Up", 640)
    f.shot("latte")
    for _ in range(4):
        f.key("Down", 120)
    f.wait(520)
    f.shot("nord")
    f.key("Up", 420)
    f.key("escape", 60)
    f.back(1000)
    f.key("escape", 1150)
    f.shot("end")
    return f
