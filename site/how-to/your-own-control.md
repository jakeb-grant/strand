# A slider's shape, and a control of your own

The built-in `slider` has a few props for its shape. Where they do not
reach the control you want, any element can be one: it reads where the
pointer is and sets a value from it. This page has both in one file: a
shaped slider, a bar made from a `meter`, and a dial made from an `arc`.

## The file

```strand file=controls.strand
// controls.strand: a slider shaped by its props, a bar of your own and a dial
state volume = 0.4
state level = 0.6
state turn = 0.25

// How far round a 100 px dial the point (x, y) is, from its bottom left.
fn dial(x: float, y: float) -> float {
  clamp(((atan2(y - 50, x - 50) - 135deg + 360deg) % 360deg) / 270deg, 0, 1)
}

panel Controls {
  anchor: center; keyboard: on_demand
  width: 240; bg: $surface; color: $fg; radius: $radius.lg
  col { pad: $space.4; gap: $space.4; align: center
    // The built-in slider: a thicker track, squarer ends, a larger knob.
    slider { value: <-> volume; width: 200; track_width: 8; radius: 2; knob: 20 }

    // A bar of your own: a meter that follows the pointer while it is held.
    meter { value: level ~ instant; width: 200; height: 12; radius: 3; focus: true
      on change self.pressed, self.pointer {
        if self.pressed { level = clamp((self.pointer?.x ?? 0) / self.width, 0, 1) }
      }
      on key "left" { level = clamp(level - 0.05, 0, 1) }
      on key "right" { level = clamp(level + 0.05, 0, 1) }
    }

    // A dial: the pointer's angle round its centre.
    arc { size: 100; value: turn ~ instant; sweep: 270deg; stroke: 10, $accent
      on change self.pressed, self.pointer {
        if self.pressed { turn = dial(self.pointer?.x ?? 50, self.pointer?.y ?? 0) }
      }
    }
  }
}
```

## Shaping the built-in slider

| Prop | Sets |
|---|---|
| `track_width: 8` | The track's thickness, and the filled part's. Unset, it is 4 px |
| `knob: 20` | The knob's size across. Unset, it is 14 px, and `knob: 0` draws no knob |
| `radius: 2` | The track's ends. Unset, they are a pill's |
| `color` | The filled part and the knob. Unset, it is `$accent` |
| `track` | The unfilled part |

`width` and `height` size the slider's box, which is what takes the
pointer, never the track. A slider that sets no height is as tall as
its knob and 2 px around it.

Shaped like this it is still a slider: it has its drag, its arrow, Page,
Home and End keys, its `range` and its `step`. Reach for these props
first.

## A bar of your own

Every element has a `pointer`: where the pointer is in its box, or null
while the pointer is not over it. While a press that went down on the
element is held, `pointer` keeps a value wherever the pointer goes, so a
drag that leaves the bar still moves it.

The `meter` in the file sets `level` from the pointer's `x` while
`self.pressed` is true. A meter's box is its shape: `height` is its
thickness and `radius` its ends, so it can be any bar you like.

There are no press, drag or release events. Use
`on change self.pressed, self.pointer` instead: it runs when the press
starts, as the pointer moves and when the press ends.

A meter's value springs when it changes, which would leave the bar
trailing the pointer. `~ instant` on the value keeps it under the
pointer.

## Give it keys

A control of your own has only the keys you give it. `focus: true`
makes the meter focusable, so Tab and a click reach it, and its two `on
key` handlers step it while it has focus.

## A dial

The `arc` reads the same two values. Its `dial` function turns the
pointer's angle round the centre into a value with `atan2`, so pressing
on the dial and moving round it turns it.
