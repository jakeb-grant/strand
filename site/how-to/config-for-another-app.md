# Another app's config file

Keep a file that another program reads in step with your shell: a
terminal's font size from a setting you change in the bar, a status
file with the track that is playing, a compositor's monitor lines from
the monitors connected. The `file` element writes it, and writes it
again whenever what it reads changes.

## The files

```strand file=shell.strand
// shell.strand: the font size lives in prefs.toml; kitty and a status
// line read the files below
permit exec "pkill"
state prefs from "prefs.toml" { font: int = 11 }

file "~/.config/kitty/strand.conf" {
  text: "font_size " + num(prefs.font) + "\n"
  run: ["pkill", "-USR1", "kitty"]
}
file "~/.cache/strand/now-playing.txt" {
  text: join(" - ", media.artist, media.title)
}

bar Top {
  edge: top; height: 32
  bg: $surface; font: $font.ui; color: $fg
  split { pad: 0, $space.3
    center { text media.title ?? "" }
    end {
      row { gap: $space.2
        button "A-" { on click { prefs.font = prefs.font - 1 } }
        text num(prefs.font)
        button "A+" { on click { prefs.font = prefs.font + 1 } }
      }
    }
  }
}
```

kitty reads the first file with `include strand.conf` in its
`kitty.conf`, and reloads its config on the signal `run:` sends. A
status line, a prompt or an OBS text source reads the second.

## How it works

- **`text:` is an expression like any other.** It reads settings,
  `state`s, `let`s, `fn`s and services, and the file follows them. A
  number, a bool or a colour is written as text for you (a colour as
  `#rrggbb`); a list is an error, so join it yourself.
- **It waits for the services it reads.** Until `media` has answered,
  its fields are defaults, so the file is not written at all, even
  with a `??` fallback, and a good file from the last session is never
  replaced by an empty one. If a service it reads has stopped, or
  gives no answer within 10 s, Strand shows a notice naming it.
- **It writes only what changed**, atomically, at most twice a second:
  a track change writes once, and the last value always lands.
- **`run:`** runs 200 ms after a write, and needs `permit exec` for its
  program. A `run:` whose program changes what the file is made from
  would loop; Strand holds it after three rounds and says so.
- **Strand never overwrites a file it did not write.** If one is
  already there the first time, a notice on screen offers `[replace]`:
  click it to let Strand write over that file.

## Variations

- **Leave the file alone.** `text: null` writes nothing, so a
  condition can say when the file is not Strand's to write:
  `text: wm.name == "sway" ? swaycfg() : null`.
- **Theme colours and live values.** A `text:` that reads only the
  theme can use `$surface.light()`, the colour that token has in light
  mode, and a colour's channels. One that also reads a setting cannot.
  When you need both, write two files: a `text:` one for the setting,
  and one for the theme. That one can use a `template:`, a file of text
  with holes for the colours (the guide's
  [level 5](../../docs/guide/level-5.md#2-your-colours-for-other-programs)
  makes one).
- **A longer pause.** To write a file only once a value has settled,
  copy it into a `state` after a delay and write that:
  `on change prefs.font after 2s { font = prefs.font }`.
- **A file another program runs as code.** A compositor runs what you
  write into its config at its next reload, and `permit exec` does not
  check it. Take care with text that comes from elsewhere (a monitor's
  model, a window's title): put it only where the format expects a name,
  and escape it with a `fn` anywhere else.
  [Monitor profiles](monitor-profiles.md) writes Hyprland's monitor
  lines from `outputs.all` this way.
- **Colours in a setting.** `hex(c)` and `argb(c)` format any colour,
  in a `text:` or in a label: `hex(prefs.accent, hash: false)`.
