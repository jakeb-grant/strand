# icons.py DIR: draws the invented apps' icons as SVGs into DIR (they are kept
# in icons/; run this again after a change here). Every one is a rounded tile
# lit from above, with a subject that casts a little shadow on it.
import math, sys


def squircle(c, r, n=5.0, k=96):
    p = []
    for i in range(k):
        a = 2 * math.pi * i / k
        x, y = math.cos(a), math.sin(a)
        p.append((c + r * math.copysign(abs(x) ** (2 / n), x), c + r * math.copysign(abs(y) ** (2 / n), y)))
    return "M" + "L".join(f"{x:.2f} {y:.2f}" for x, y in p) + "Z"


TILE = squircle(64, 55)


def lin(id, a, b, x1=0, y1=0, x2=0, y2=1, mid=None):
    m = f'<stop offset=".5" stop-color="{mid}"/>' if mid else ""
    return f'<linearGradient id="{id}" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}"><stop stop-color="{a}"/>{m}<stop offset="1" stop-color="{b}"/></linearGradient>'


def rad(id, a, b, cx=0.5, cy=0.5, r=0.5):
    return f'<radialGradient id="{id}" cx="{cx}" cy="{cy}" r="{r}"><stop stop-color="{a}"/><stop offset="1" stop-color="{b}"/></radialGradient>'


def icon(top, low, body, defs="", glint=0.55, mid=None):
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 128 128">
<defs>{lin("t", top, low, mid=mid)}{lin("g", "#fff", "#fff", 0, 0, 0, 1)}
<linearGradient id="e" x1="0" y1="0" x2="0" y2="1"><stop stop-color="#fff" stop-opacity="{glint}"/><stop offset=".4" stop-color="#fff" stop-opacity=".06"/><stop offset="1" stop-color="#000" stop-opacity=".16"/></linearGradient>
<filter id="d" x="-20%" y="-20%" width="140%" height="150%"><feDropShadow dx="0" dy="3" stdDeviation="3.2" flood-color="#000" flood-opacity=".28"/></filter>
<filter id="s" x="-30%" y="-30%" width="160%" height="170%"><feDropShadow dx="0" dy="2.4" stdDeviation="2.6" flood-color="#000" flood-opacity=".3"/></filter>
<clipPath id="c"><path d="{TILE}"/></clipPath>{defs}</defs>
<g filter="url(#d)"><path d="{TILE}" fill="url(#t)"/></g>
<g clip-path="url(#c)">{body}</g>
<path d="{squircle(64, 54.4)}" fill="none" stroke="url(#e)" stroke-width="1.2"/>
</svg>
'''


def gear(c, r0, r1, teeth):
    p, n = [], teeth * 4
    for i in range(n):
        a = 2 * math.pi * (i + 0.5) / n
        r = r1 if i % 4 in (0, 1) else r0
        p.append(f"{c + r * math.cos(a):.2f} {c + r * math.sin(a):.2f}")
    return "M" + "L".join(p) + "Z"


ICONS = {
    "web": icon("#5ac8ff", "#1259e8", '''<g filter="url(#s)"><circle cx="64" cy="64" r="35" fill="url(#w)"/></g>
<g fill="none" stroke="#2f7ff0" stroke-width="3" opacity=".85"><circle cx="64" cy="64" r="33.5"/><ellipse cx="64" cy="64" rx="15" ry="33.5"/><path d="M31 64h66M36 47q28 9 56 0M36 81q28-9 56 0"/></g>''', lin("w", "#ffffff", "#d3e8ff")),
    "term": icon("#4a4f5a", "#16181d", '''<rect x="0" y="0" width="128" height="33" fill="#fff" opacity=".07"/><g filter="url(#s)" fill="none" stroke-linecap="round" stroke-linejoin="round"><path d="M33 52l17 15-17 15" stroke="#7ef0a8" stroke-width="8.5"/><path d="M60 84h32" stroke="#f3f5f7" stroke-width="8.5"/></g>'''),
    "edit": icon("#7a6bff", "#2e1f9e", '''<g filter="url(#s)" fill="none" stroke-linecap="round" stroke-linejoin="round" stroke-width="9"><path d="M46 42L26 64l20 22" stroke="#fff"/><path d="M82 42l20 22-20 22" stroke="#fff"/><path d="M72 34L56 94" stroke="#ffb65c"/></g>'''),
    "files": icon("#eef6ff", "#c6dcf5", '''<g filter="url(#s)"><path d="M24 42q0-7 7-7h20q4 0 7 3l5 5h34q7 0 7 7v36q0 7-7 7H31q-7 0-7-7z" fill="#2c86e8"/><rect x="31" y="47" width="66" height="30" rx="4" fill="#fff" opacity=".92"/><path d="M24 58q0-5 5-5h70q5 0 5 5v28q0 7-7 7H31q-7 0-7-7z" fill="url(#f)"/><path d="M24.6 57q.6-3.4 4.4-3.4h70q3.8 0 4.4 3.4" fill="none" stroke="#fff" stroke-opacity=".6" stroke-width="1.3"/></g>''', lin("f", "#74c3ff", "#2f8bf0")),
    "mail": icon("#6fd0ff", "#1a6cf0", '''<g filter="url(#s)"><rect x="25" y="39" width="78" height="52" rx="8" fill="url(#p)"/><path d="M27 88l28-25h18l28 25" fill="#c9dcf4"/><path d="M27.500 42.500L58 69q6 5 12 0l30.500-26.500Q98 39 95 39H33q-3.500 0-5.500 3.500z" fill="#fff"/><path d="M28 43l30 26q6 5 12 0l30-26" fill="none" stroke="#a9c4e6" stroke-width="1.6"/></g>''', lin("p", "#ffffff", "#e1ecfa")),
    "music": icon("#ff7d95", "#e01e5a", '''<g filter="url(#s)" fill="url(#p)"><path d="M50 40q0-4 4-5l32-7q5-1 5 4v46a13 11 0 1 1-8-10V49l-25 5.500V87a13 11 0 1 1-8-10z"/></g>''', lin("p", "#ffffff", "#ffdbe4")),
    "photos": icon("#ffd9a0", "#ff7f6b", '''<circle cx="82" cy="50" r="13" fill="#fff6dc" filter="url(#s)"/><path d="M0 92q26-34 44-34t38 34v40H0z" fill="url(#a)"/><path d="M36 104q24-30 42-30t50 32v30H20z" fill="url(#b)"/><path d="M0 110q34-14 66-3t62 0v30H0z" fill="#23306e"/>''', lin("a", "#b65aa8", "#6a3fa0") + lin("b", "#5b4fc4", "#33318c")),
    "calendar": icon("#ffffff", "#e9ebf0", '''<rect width="128" height="42" fill="url(#h)"/><g fill="#fff" opacity=".9"><circle cx="44" cy="27" r="3.600"/><circle cx="84" cy="27" r="3.600"/></g><path d="M46.500 97V63.500l-9 6.200v-9.200l11.800-8H57V97zM88 97v-9H66v-8.500L84.500 52.500H97v27h6V88h-6v9zm0-17.500V63L77 79.500z" fill="#2a2d35"/>''', lin("h", "#ff6a5e", "#ea3b3b")),
    "notes": icon("#fffdf4", "#f3ecd6", '''<rect width="128" height="40" fill="url(#h)"/><g stroke="#c9bf9f" stroke-width="3.200" stroke-linecap="round"><path d="M30 58h68M30 73h68M30 88h42"/></g><g filter="url(#s)"><path d="M84 96l3-13 23-23 10 10-23 23z" fill="#3a3d46"/><path d="M84 96l3-13 5 1.500 4.500 8.500z" fill="#f6cfa0"/></g>''', lin("h", "#ffd75e", "#f9b51f")),
    "maps": icon("#e6f3dc", "#bfe0b8", '''<path d="M-6 74q36-18 60 4t84-12v70H-6z" fill="#8fcdf7"/><path d="M-6 74q36-18 60 4t84-12" fill="none" stroke="#fff" stroke-width="2.500" opacity=".8"/><path d="M22-6l24 56 60 30 30 62M-6 34l58 14 86-34" fill="none" stroke="#fff" stroke-width="9"/><path d="M22-6l24 56 60 30 30 62" fill="none" stroke="#ffcf5a" stroke-width="5"/><g filter="url(#s)"><path d="M70 92C56 74 50 66 50 54a20 20 0 0 1 40 0c0 12-6 20-20 38z" fill="url(#p)"/><circle cx="70" cy="54" r="7.500" fill="#fff"/></g>''', lin("p", "#ff6b5e", "#dc2b3a")),
    "chat": icon("#8cf08a", "#1fb350", '''<g filter="url(#s)"><path d="M64 33c22 0 39 13.500 39 30S86 93 64 93q-6 0-11.500-1.300Q44 99 32 99q6-6 6.500-14.500C30 79 25 71.500 25 63c0-16.500 17-30 39-30z" fill="url(#p)"/></g><g fill="#2dbd5c"><circle cx="47" cy="63" r="5"/><circle cx="64" cy="63" r="5"/><circle cx="81" cy="63" r="5"/></g>''', lin("p", "#ffffff", "#dcf8e2")),
    "weather": icon("#5db8ff", "#2867dd", '''<circle cx="50" cy="51" r="19" fill="url(#o)" filter="url(#s)"/><g filter="url(#s)"><path d="M48 94a16 16 0 0 1 0-32 24 24 0 0 1 45-3 17.500 17.500 0 0 1 0 35z" fill="url(#p)"/></g>''', lin("p", "#ffffff", "#d5e6fb") + lin("o", "#ffe272", "#ffb224")),
    "calc": icon("#5a5e68", "#1f2126", "".join(f'<rect x="{26 + 20 * c}" y="{52 + 17.5 * r}" width="16" height="13.5" rx="5" fill="{"#ff9f2e" if c == 3 else "#e9ebef" if r else "#a4a8b2"}"/>' for r in range(3) for c in range(4)) + '<rect x="26" y="25" width="76" height="20" rx="6" fill="#101215"/><path d="M80 31h14M80 38h14" stroke="#9af0b4" stroke-width="3" stroke-linecap="round"/>'),
    "draw": icon("#ffffff", "#e8eaf2", '''<path d="M22 86c10-30 24 14 36-10s14-30 24-22" fill="none" stroke="url(#r)" stroke-width="12" stroke-linecap="round"/><g filter="url(#s)"><path d="M70 66l30-36q4-4 8 0t0 8L78 74z" fill="url(#p)"/><path d="M70 66l8 8q-4 10-18 9 6-4 5-10 1-5 5-7z" fill="#ff5d73"/></g>''', lin("r", "#38c6ff", "#ff5d73", 0, 0, 1, 0, "#9a5bff") + lin("p", "#54586a", "#23252e")),
    "video": icon("#3c4150", "#101218", '''<g fill="#fff" opacity=".22">''' + "".join(f'<rect x="{x}" y="{y}" width="9" height="11" rx="3"/>' for x in (17, 102) for y in (24, 45, 66, 87)) + '''</g><g filter="url(#s)"><path d="M50 42q0-6 5.500-3l32 21.500q5 3.500 0 7L55.500 89q-5.500 3-5.500-3z" fill="url(#p)"/></g>''', lin("p", "#ffd36a", "#ff7a3d")),
    "books": icon("#ffb45c", "#e8602c", '''<g filter="url(#s)"><path d="M64 44Q48 33 25 37v50q23-4 39 7z" fill="url(#p)"/><path d="M64 44q16-11 39-7v50q-23-4-39 7z" fill="url(#q)"/></g><g stroke="#e5b48e" stroke-width="2.600" stroke-linecap="round" fill="none"><path d="M33 50q12-1 23 4M33 61q12-1 23 4M33 72q12-1 23 4M95 50q-12-1-23 4M95 61q-12-1-23 4"/></g>''', lin("p", "#fffaf2", "#f6e3cf", 0, 0, 1, 0) + lin("q", "#f1dcc6", "#fffaf2", 0, 0, 1, 0)),
    "settings": icon("#d5d9e0", "#878d99", f'''<g filter="url(#s)"><path d="{gear(64, 30, 38, 12)}" fill="url(#p)" stroke="#5c626e" stroke-opacity=".3" stroke-linejoin="round" stroke-width="2"/></g><circle cx="64" cy="64" r="21" fill="#7d8390"/><circle cx="64" cy="64" r="21" fill="none" stroke="#5a606b" stroke-width="1.500"/><g filter="url(#s)"><circle cx="64" cy="64" r="11" fill="url(#p)"/></g>''', lin("p", "#ffffff", "#cdd2db")),
    "pass": icon("#4fe0c4", "#0c8f8c", '''<g filter="url(#s)"><path d="M50 40a24 24 0 1 0 21 35h7l6 6 7-7 7 7 9-10-9-9H73A24 24 0 0 0 50 40z" fill="url(#p)"/><circle cx="43" cy="64" r="7" fill="#12938e"/></g>''', lin("p", "#ffffff", "#d3f5ee")),
}

if __name__ == "__main__":
    for name, svg in ICONS.items():
        open(f"{sys.argv[1]}/app-{name}.svg", "w").write(svg)
