//! The scene protocol: one [`SceneDiff`] per logic tick, describing edits to
//! the retained tree the render thread owns.

use std::sync::Arc;
use std::time::Duration;

use crate::canvas::DrawOp;
use crate::color::Color;
use crate::id::NodeId;
use crate::shader::ShaderCode;
use crate::tokens::{TokenExpr, TokenTable};

macro_rules! named_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident { $( $(#[$vmeta:meta])* $variant:ident = $text:literal $(: $class:ident)? ),* $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name { $( $(#[$vmeta])* $variant ),* }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),*];

            /// The snake_case name used in `.strand` source.
            pub const fn name(self) -> &'static str {
                match self { $($name::$variant => $text),* }
            }

            /// Looks a variant up by its source name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($text => Some($name::$variant),)* _ => None }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.name())
            }
        }
    };
}

pub(crate) use named_enum;

named_enum! {
    /// What a scene node is. Components are expanded by the logic thread, so
    /// only built-in kinds reach the render thread.
    pub enum NodeKind {
        // Surfaces (roots).
        Bar = "bar",
        Panel = "panel",
        Osd = "osd",
        Popup = "popup",
        Lock = "lock",
        /// (window) A window the compositor manages: an `xdg_toplevel`
        /// that tiles, floats, moves and shows in task bars as an app's
        /// window does.
        Window = "window",
        // Containers.
        Row = "row",
        Col = "col",
        Stack = "stack",
        Grid = "grid",
        Scroll = "scroll",
        List = "list",
        Split = "split",
        /// `start { }` region of a `split`.
        Start = "start",
        /// `center { }` region of a `split`.
        Center = "center",
        /// `end { }` region of a `split`.
        End = "end",
        Spacer = "spacer",
        Box = "box",
        // Widgets.
        Text = "text",
        Icon = "icon",
        Image = "image",
        Button = "button",
        Slider = "slider",
        Input = "input",
        Meter = "meter",
        Segmented = "segmented",
        Tooltip = "tooltip",
        Canvas = "canvas",
        // Structure.
        /// `pages current: page { page wifi {…} }`.
        Pages = "pages",
        Page = "page",
        // Effects, data and media.
        Arc = "arc",
        Graph = "graph",
        Spectrum = "spectrum",
        Particles = "particles",
        /// `effect lightning | sparks | shimmer | ripple | aurora { … }`.
        Effect = "effect",
        Shader = "shader",
        Svg = "svg",
        Lottie = "lottie",
        Thumbnail = "thumbnail",
        /// Per-letter animation: `letters { y: 2 * wave(1s, phase: index * 0.1) }`.
        Letters = "letters",
        /// Goo merge around siblings: `merge 10 { … }`.
        Merge = "merge",
        /// (M4) An `svg "icon.svg" { #needle { rotate: … } }` selector
        /// block: a child of the `svg` carrying the id it selects as
        /// [`Prop::Name`] (`Text`, without the `#`) and ordinary props,
        /// which render applies to that layer. Made by the compiler, never
        /// written as an element, so it has no schema element.
        SvgPart = "svg_part",
    }
}

impl NodeKind {
    /// Surface kinds are the roots of the tree; each maps to one or more
    /// Wayland surfaces.
    pub const fn is_surface(self) -> bool {
        matches!(
            self,
            NodeKind::Bar
                | NodeKind::Panel
                | NodeKind::Osd
                | NodeKind::Popup
                | NodeKind::Lock
                | NodeKind::Window
        )
    }
}

/// Which token spring `Transition::Default` resolves to for a prop.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PropClass {
    /// Movement and size: `$motion.spatial`.
    Spatial,
    /// Colour, opacity and other effects: `$motion.effects`.
    Effects,
    /// Cannot interpolate (fonts, text, keywords, booleans): snaps.
    Snap,
}

macro_rules! props {
    ($( $(#[$vmeta:meta])* $variant:ident = $text:literal : $class:ident ),* $(,)?) => {
        named_enum! {
            /// A node property. Names match the language's prop names.
            pub enum Prop { $( $(#[$vmeta])* $variant = $text ),* }
        }

        impl Prop {
            /// The default spring family for this prop.
            pub const fn class(self) -> PropClass {
                match self { $(Prop::$variant => PropClass::$class),* }
            }
        }
    };
}

props! {
    // Geometry and layout. Lengths are logical pixels.
    X = "x": Spatial,
    Y = "y": Spatial,
    Width = "width": Spatial,
    Height = "height": Spatial,
    Size = "size": Spatial,
    MinWidth = "min_width": Spatial,
    MaxWidth = "max_width": Spatial,
    MinHeight = "min_height": Spatial,
    MaxHeight = "max_height": Spatial,
    Pad = "pad": Spatial,
    Margin = "margin": Spatial,
    Gap = "gap": Spatial,
    Grow = "grow": Spatial,
    /// How much it gives up when its row or column is too small:
    /// `shrink: 0` keeps its size (default 1, as CSS).
    Shrink = "shrink": Spatial,
    /// Main-axis distribution of a container's children: `start`,
    /// `center`, `end`, `space_between`, `space_around`, `space_evenly`.
    Justify = "justify": Snap,
    Align = "align": Snap,
    Place = "place": Snap,
    Columns = "columns": Snap,
    Scale = "scale": Spatial,
    Rotate = "rotate": Spatial,
    // Surfaces.
    Edge = "edge": Snap,
    Anchor = "anchor": Snap,
    Layer = "layer": Snap,
    Keyboard = "keyboard": Snap,
    Screens = "screens": Snap,
    Open = "open": Snap,
    Attach = "attach": Snap,
    /// (services-round) `inhibit_idle: true` on a surface: the compositor
    /// does not go idle while it is shown (`zwp_idle_inhibitor_v1`).
    InhibitIdle = "inhibit_idle": Snap,
    /// (window) A `window`'s title, as the compositor shows it in its
    /// title bar and task lists (`Text`; the window's name while unset).
    Title = "title": Snap,
    /// (window) A `window`'s app id, which compositor rules match
    /// (`Text`; `strand-<Name>` while unset, as a layer surface's
    /// namespace).
    AppId = "app_id": Snap,
    /// (window) Who draws a `window`'s title bar and borders: `server`
    /// (unset: the compositor, where it offers to) or `none` (the
    /// config), as a `Keyword`.
    Decorations = "decorations": Snap,
    /// The declared name of a surface (`bar Top` → `"Top"`), as
    /// `PropValue::Text`. Set by the compiler, not written as a prop in
    /// source; the surface's layer-shell namespace is `strand-<name>`
    /// (see [`crate::SurfaceSpec`]).
    Name = "name": Snap,
    /// Which of the node's laid-out sizes logic reads, as
    /// `PropValue::Keyword`: `size` (`self.width` read by a binding) or
    /// `query` (read by a container query's `when`). Set by the
    /// compiler, never written in source; render reports a node's size
    /// (`ToLogic::Layout`) only when it carries this, and holds a frame
    /// for logic's answer when a `query` node's size changes.
    Watch = "watch": Snap,
    /// The props bound two-way on this node (`open: <-> launcher_open`,
    /// `text: <-> query`), as a `PropValue::List` of `Keyword` prop
    /// names. Set by the compiler, never written in source: input writes
    /// such a prop (Escape, click-away and focus loss write `open:
    /// false`), and a surface whose `open` is two-way gets a click-away
    /// catcher (see [`crate::SurfaceSpec::open_two_way`],
    /// [`crate::is_two_way`]).
    TwoWay = "two_way": Snap,
    /// (shadow-buffer) What a node's shadows may become, for the room a
    /// panel's or OSD's buffer reserves: a `PropValue::List` of a `List`
    /// of every `shadow:` value it has (its base one and each `when`'s,
    /// whichever holds now), a `List` of every `glow:` value likewise,
    /// and a `Bool`, true when its `width`, `height` or `size` may change
    /// (bound or set in a `when`), so its box may spring whatever its
    /// size; then, on a panel or OSD whose `x` or `y` may change, a `List`
    /// of every `x` value and one of every `y` value (empty otherwise),
    /// for the room its painted moves take. Set by the compiler on a node
    /// with a shadow or a glow, or such a panel or OSD, never written in
    /// source.
    ShadowRoom = "shadow_room": Snap,
    // Paint.
    Bg = "bg": Effects,
    Color = "color": Effects,
    Opacity = "opacity": Effects,
    Radius = "radius": Spatial,
    Corners = "corners": Snap,
    Border = "border": Effects,
    Shadow = "shadow": Effects,
    Blur = "blur": Effects,
    Clip = "clip": Snap,
    Glow = "glow": Effects,
    InnerShadow = "inner_shadow": Effects,
    Rim = "rim": Effects,
    Grain = "grain": Effects,
    Filter = "filter": Effects,
    Blend = "blend": Snap,
    Mask = "mask": Effects,
    Backdrop = "backdrop": Effects,
    Scrim = "scrim": Effects,
    Shape = "shape": Spatial,
    Stroke = "stroke": Effects,
    Track = "track": Effects,
    /// Fill of text glyphs or a graph: `fill: linear(…)`.
    Fill = "fill": Effects,
    BlurFallback = "blur_fallback": Snap,
    /// Stroke trim range: `trim: 0, progress`.
    Trim = "trim": Effects,
    /// Stroke dash pattern, a sub-prop of `stroke`:
    /// `stroke: 3, $accent { dash: 6, 4 }` (dash length, gap length).
    Dash = "dash": Effects,
    Cap = "cap": Snap,
    // Text.
    Text = "text": Snap,
    Font = "font": Snap,
    Weight = "weight": Snap,
    Ellipsis = "ellipsis": Snap,
    MaxLines = "max_lines": Snap,
    Markup = "markup": Snap,
    Marks = "marks": Snap,
    MarkColor = "mark_color": Effects,
    Roll = "roll": Snap,
    TextStroke = "text_stroke": Effects,
    // Widgets and input.
    Value = "value": Spatial,
    Placeholder = "placeholder": Snap,
    /// What an `input` holds: `type: password` masks it.
    InputType = "type": Snap,
    Options = "options": Snap,
    Source = "source": Snap,
    Fit = "fit": Snap,
    Focus = "focus": Snap,
    /// (keyboard) `arrows: focus` on a container: arrow keys inside it move
    /// focus by the laid-out boxes (`focus_wrap`: and round at the ends).
    Arrows = "arrows": Snap,
    Nav = "nav": Snap,
    Hit = "hit": Snap,
    Tooltip = "tooltip": Snap,
    /// (flex) The pointer's shape over it: a [`crate::CursorShape`]'s
    /// name as a `Keyword` (`cursor: grab`).
    Cursor = "cursor": Snap,
    /// (flex) `exclusive:` on a bar or panel: `Bool`, or a `Number` /
    /// px `Length` it reserves (see [`crate::Exclusive`]).
    Exclusive = "exclusive": Snap,
    Drag = "drag": Snap,
    Morph = "morph": Snap,
    Stagger = "stagger": Snap,
    Wave = "wave": Spatial,
    Jelly = "jelly": Effects,
    Parallax = "parallax": Spatial,
    Tilt = "tilt": Spatial,
    // Poses, structure and motion. `enter`/`exit` hold a
    // [`PropValue::Pose`] (or a preset keyword such as `popin`); render
    // stores them now and plays them in M2.
    Enter = "enter": Snap,
    Exit = "exit": Snap,
    /// `transition: wipe(left) | disc | dissolve | pixelate`.
    Transition = "transition": Snap,
    /// `pages current: page`.
    Current = "current": Snap,
    /// `play shake` (keyframes).
    Play = "play": Snap,
    // Data, effects and media nodes.
    /// `arc { sweep: 270deg }`.
    Sweep = "sweep": Spatial,
    Bars = "bars": Snap,
    Smooth = "smooth": Snap,
    Style = "style": Snap,
    History = "history": Snap,
    /// (graph-follow) What a `slider`, `meter`, `arc` or `graph` reads
    /// its value against: `range: 0, 100` (a `List` of two `Number`s, or
    /// of a `Number` and `Keyword("auto")`), or `auto` (`Keyword`);
    /// unset, 0 to 1.
    Range = "range": Snap,
    /// (flex) A `slider`'s step, in its `range`'s units (`Number`): a
    /// drag snaps to whole steps from the range's low end.
    Step = "step": Snap,
    /// (slider-shape) A `slider`'s track thickness, logical pixels
    /// (`Number`); unset, 4.
    TrackWidth = "track_width": Snap,
    /// (slider-shape) A `slider`'s knob diameter, logical pixels
    /// (`Number`); unset, 14, and 0 draws none.
    Knob = "knob": Snap,
    /// (flex) `wrap: true` on a `row` or `col` (`Bool`): its children
    /// run on in another line when one is full.
    Wrap = "wrap": Snap,
    /// (flex) A `scroll`'s axis (`Keyword`): `vertical` (unset),
    /// `horizontal` or `both`.
    Axis = "axis": Snap,
    /// (flex) `snap: true` on a `scroll` or `list` (`Bool`): a wheel
    /// step and a touchpad's lift settle with a child's start at the
    /// view's start.
    Snap = "snap": Snap,
    /// (list-selection) `selected_index: n` on a `list` (`Number`; unset
    /// when null): the row its selection starts on, in place of its first,
    /// waited for while the list has fewer rows. The router selects it
    /// when the list starts its selection and when it changes, unless the
    /// user moved the selection since (spec.md 6.7).
    SelectedIndex = "selected_index": Snap,
    /// (graph-follow) A `graph`'s line width, or each bar's under
    /// `style: bars`.
    LineWidth = "line_width": Snap,
    Rate = "rate": Snap,
    Life = "life": Snap,
    Sprite = "sprite": Snap,
    Speed = "speed": Snap,
    /// `canvas { draw: (c) => … }`: what the VM recorded, as a
    /// [`PropValue::DrawList`] (M4).
    Draw = "draw": Snap,
    // M4, set by the compiler and never written in source.
    /// A `shader` node's `u_*` props, as one [`PropValue::Uniforms`]
    /// sorted by name. Each entry springs as a prop of its value's type
    /// would.
    Uniforms = "uniforms": Effects,
    /// A `shader` node's checked WGSL, as [`PropValue::Shader`].
    Shader = "shader": Snap,
    /// (history) A `graph`'s kept history of its value, as
    /// [`PropValue::Backlog`]: set when the value is one logic keeps
    /// (a service field or an expression over file-scope values), on
    /// mount and as the history grows.
    Backlog = "backlog": Snap,
    /// The type names a node's `on drop` takes, as a `List` of `Keyword`s
    /// (`Drop` for other programs' drops, `any` for everything).
    Accepts = "accepts": Snap,
    /// On a `list` whose direct child is a `for`: how many rows there
    /// are in all (`Number`).
    RowCount = "row_count": Snap,
    /// On a `list` whose direct child is a `for`: the global index of the
    /// first mounted row (`Number`).
    RowFirst = "row_first": Snap,
    /// (M4) On an element whose direct child is a `for` (M5: every
    /// such element, not only an `on drop` target): its children are
    /// rows, each with its index among them, whether or not they are
    /// `drag:` sources (`Bool`). A drag source in one of those rows is
    /// its item, not an item of a list further out (one in a
    /// [`Prop::NotRow`] child is not).
    DropRows = "drop_rows": Snap,
    /// (M5) On a child of a [`Prop::DropRows`] element that is not one
    /// of its `for`'s rows (a column's header beside its cards, a dock
    /// item's icon beside its `for` of window dots): the element's own
    /// content (`Bool`). A drag source in it is not that element's item,
    /// so the element is not a nested list for it.
    NotRow = "not_row": Snap,
    /// (keyboard) The active `on key "ctrl+n" { … }` claims of an element,
    /// in source order ([`PropValue::KeyClaims`]). Set by the compiler,
    /// never written in source, and again when a `when` around one flips:
    /// logic runs on another thread and cannot answer "handled" in time,
    /// so the router matches these from the focused node out, before any
    /// default (spec.md 6.7).
    KeyClaims = "key_claims": Snap,
    /// (lockmon) On an `input` of a lock's instance: a key (`Text`) it
    /// shares with the same input of the lock on every other monitor.
    /// Set by the compiler, never written in source: the input's twins
    /// hold one text (the lock's own state), and the router builds a key
    /// typed into one on the newest text any of them wrote, at the caret
    /// they share, so keys typed as focus moves to another monitor are
    /// never typed on a text logic has not answered yet (spec.md 5.1).
    Twin = "twin": Snap,
    // Tokens.
    /// Token overrides for this node and its subtree, as a
    /// [`PropValue::Tokens`] table: `set { $surface: $surface.alpha(0.5) }`
    /// and a component's `tokens { radius: $radius.lg }` (as
    /// `Toast.radius`) both lower to it. See [`crate::TokenScope`].
    Tokens = "tokens": Snap,
    /// (M6) On a `popup`: `trigger: hover` (`Keyword`): the router opens
    /// and closes it by the pointer (spec.md 6.3), writing its `open`;
    /// `open` (or none) leaves `open:` to the program.
    Trigger = "trigger": Snap,
    /// (M6) On a `trigger: hover` popup: how long the pointer rests on
    /// its anchor before it opens (`Duration`; none is at once).
    Delay = "delay": Snap,
    /// (M6) On a `trigger: hover` popup: how long it stays open after
    /// the pointer leaves it and its anchor (`Duration`; none is
    /// `strand_render::HOVER_GRACE`).
    Grace = "grace": Snap,
    /// (m6-owner-fixes) On a `trigger: hover` popup: its `open:`, as the
    /// program writes it (`Bool`). Set by the compiler from `open:` on
    /// such a popup, never written in source: the router opens the popup
    /// while it is true and keeps it open, and the pointer holds it as
    /// usual once it is false (spec.md 6.3).
    Hold = "hold": Snap,
}

impl Prop {
    /// True for props layout reads: a change to one moves or resizes
    /// laid-out boxes (render relayouts its surface); any other prop
    /// (colours, `x`/`y`, opacity, shadows) only repaints. (M6) The
    /// checker reads it too: what `id.box` may drive (spec.md 6.3).
    pub const fn affects_layout(self) -> bool {
        use Prop::*;
        matches!(
            self,
            Width
                | Height
                | Size
                | MinWidth
                | MaxWidth
                | MinHeight
                | MaxHeight
                | Pad
                | Margin
                | Gap
                | Grow
                | Shrink
                | Align
                | Justify
                | Place
                | Columns
                | Wrap
                | Axis
                | Edge
                | Text
                | Font
                | Weight
                | Ellipsis
                | MaxLines
                | Markup
                | Marks
                | Tokens
                | Options
                // (slider-shape) A slider that sets no size is as tall as
                // its knob or its track.
                | TrackWidth
                | Knob
        )
    }
}

/// A length in logical pixels or relative to a reference.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    /// Percent of the parent's corresponding dimension (`40%` is `40.0`).
    Percent(f32),
    /// Multiples of the width of `0` in the node's font (`4ch`).
    Ch(f32),
    Auto,
}

/// Four edge lengths in logical pixels, for `pad` and `margin`.
///
/// The comma shorthand (`margin: 8, 8, 0`, `pad: 0, $space.3`) arrives
/// as a `PropValue::List` of one to four numbers, expanded like CSS by
/// [`Insets::from_values`] / [`PropValue::insets`]; a list may hold token
/// references, which [`crate::TokenScope::resolve`] resolves in place.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Insets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Insets {
    pub const fn all(v: f32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// CSS expansion of one to four values: `a` is all sides, `a, b` is
    /// vertical then horizontal, `a, b, c` is top, horizontal, bottom, and
    /// four values run clockwise from the top.
    pub fn from_values(v: &[f32]) -> Option<Self> {
        let (top, right, bottom, left) = match *v {
            [a] => (a, a, a, a),
            [a, b] => (a, b, a, b),
            [a, b, c] => (a, b, c, b),
            [a, b, c, d] => (a, b, c, d),
            _ => return None,
        };
        Some(Self {
            top,
            right,
            bottom,
            left,
        })
    }
}

/// Per-corner radii in logical pixels, clockwise from top-left
/// (`radius: 14, 14, 0, 0`).
///
/// `radius: full` (a pill or circle) is [`Corners::FULL`]: an infinite
/// radius, which shrinks like CSS to half the shorter side. Render also
/// accepts `PropValue::Keyword("full")` for the `radius` prop, and a
/// `Length::Percent` radius is a percentage of the shorter side.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Corners {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl Corners {
    pub const fn all(r: f32) -> Self {
        Self {
            top_left: r,
            top_right: r,
            bottom_right: r,
            bottom_left: r,
        }
    }

    /// `radius: full`.
    pub const FULL: Corners = Corners::all(f32::INFINITY);

    /// CSS `border-radius` expansion of one to four values (`radius: 14,
    /// 14, 0, 0` runs clockwise from top-left; `a, b` is top-left and
    /// bottom-right, then the other two; `a, b, c` is top-left, the
    /// top-right/bottom-left pair, bottom-right).
    pub fn from_values(v: &[f32]) -> Option<Self> {
        let (top_left, top_right, bottom_right, bottom_left) = match *v {
            [a] => (a, a, a, a),
            [a, b] => (a, b, a, b),
            [a, b, c] => (a, b, c, b),
            [a, b, c, d] => (a, b, c, d),
            _ => return None,
        };
        Some(Self {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        })
    }

    pub fn is_zero(&self) -> bool {
        self.top_left <= 0.0
            && self.top_right <= 0.0
            && self.bottom_right <= 0.0
            && self.bottom_left <= 0.0
    }
}

/// A colour stop of a gradient; `offset` is in `0..=1`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct GradientStop {
    pub offset: f32,
    pub color: Color,
}

/// How an area is filled.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    Solid(Color),
    /// `linear(45deg, …)`; the angle follows CSS (0deg points up, clockwise).
    Linear {
        angle: f32,
        stops: Vec<GradientStop>,
    },
    /// `radial(…)` from the centre to the farthest corner.
    Radial {
        stops: Vec<GradientStop>,
    },
    /// `conic(from: 90deg, …)`.
    Conic {
        from: f32,
        stops: Vec<GradientStop>,
    },
}

impl From<Color> for Paint {
    fn from(c: Color) -> Self {
        Paint::Solid(c)
    }
}

/// `border: 1, $border`.
#[derive(Clone, Debug, PartialEq)]
pub struct Border {
    pub width: f32,
    pub paint: Paint,
}

/// One drop shadow: `0 2px 8px $shadow.alpha(0.25)` is `x: 0, y: 2, blur: 8`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Shadow {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

/// `font: "Inter" 13px 500`.
#[derive(Clone, Debug, PartialEq)]
pub struct Font {
    /// A family name or a CSS-style comma-separated list with generic
    /// fallbacks (`"Inter, sans-serif"`).
    pub family: String,
    /// Size in logical pixels.
    pub size: f32,
    /// CSS weight, 1–1000 (400 regular, 700 bold).
    pub weight: u16,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: "sans-serif".into(),
            size: 13.0,
            weight: 400,
        }
    }
}

/// A typed prop value. Values bound to tokens arrive as
/// [`PropValue::Token`] and are evaluated by the render thread against the
/// current [`TokenTable`] (see [`TokenTable::resolve`]).
#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    /// Reverts the prop to its default (a `when` stopped applying and no
    /// base value exists).
    Unset,
    Bool(bool),
    Number(f32),
    Length(Length),
    Insets(Insets),
    Corners(Corners),
    Color(Color),
    Paint(Paint),
    Border(Border),
    /// A shadow list; an empty list means no shadow.
    Shadow(Vec<Shadow>),
    Text(String),
    Font(Font),
    /// An enum value or keyword such as `center`, `end`, `squircle`.
    Keyword(String),
    /// Degrees.
    Angle(f32),
    Duration(Duration),
    List(Vec<PropValue>),
    /// A token reference or expression (`$accent`, `$fg.alpha(0.65)`,
    /// `border: 1, $border`), evaluated by render every frame.
    Token(TokenExpr),
    /// A spring or timed curve as a value (`$motion.spatial:
    /// spring(3000, 0.75)`); `Transition::Default` resolves through these.
    Transition(Transition),
    /// An `enter { … }` / `exit { … }` pose: the props a node animates in
    /// from or out to.
    Pose(Vec<(Prop, PropValue)>),
    /// Token overrides for a subtree (the value of [`Prop::Tokens`]).
    Tokens(Box<TokenTable>),
    /// A call-shaped value: `hit: grow(6)`, `backdrop: blur(16)`,
    /// `filter: grayscale(1)` (a chain of filters is a `List` of calls),
    /// `filter: tint($accent)`, `transition: wipe(left)`. `name` is the
    /// function as written; arguments are typed values and may hold
    /// tokens. Render ignores calls it does not implement yet. Named
    /// arguments (`conic(from: 90deg, …)`) are not calls: they lower to
    /// their typed value (`Paint::Conic`).
    Call {
        name: String,
        args: Vec<PropValue>,
    },
    /// Another scene node, named by its `id:` (`nav: results` routes arrow
    /// keys from an `input` to that `list`).
    Node(crate::id::NodeId),
    /// (M4) A `shader` node's `u_*` props (the value of
    /// [`Prop::Uniforms`]): name as written (`u_speed`) and value, sorted
    /// by name. Values may hold tokens and time leaves.
    Uniforms(Vec<(String, PropValue)>),
    /// (M4) What a `canvas`'s `draw: (c) => …` recorded (the value of
    /// [`Prop::Draw`]).
    DrawList(Arc<[DrawOp]>),
    /// (M4) A `shader` node's checked WGSL (the value of
    /// [`Prop::Shader`]).
    Shader(Arc<ShaderCode>),
    /// (M4) The compiled `keyframes` block `play` names (the value of
    /// [`Prop::Play`]).
    Keyframes(Arc<Keyframes>),
    /// (history) A `graph`'s kept history (the value of
    /// [`Prop::Backlog`]).
    Backlog(Arc<crate::backlog::Backlog>),
    /// (keyboard) A node's active key claims (the value of
    /// [`Prop::KeyClaims`]).
    KeyClaims(Arc<[crate::keys::KeyClaim]>),
}

/// (M4) A compiled `keyframes` block, sent inline with `play` so render
/// keeps no keyframe table: `keyframes shake { 0% { x: 0 } 50% { x: 6 }
/// … }` + `play shake`. Keyframes are offsets composed with the node's
/// springs; a new `seq` restarts them.
#[derive(Clone, Debug, PartialEq)]
pub struct Keyframes {
    /// The block's name, for diagnostics and the inspector.
    pub name: String,
    /// Bumped by logic each time `play` should start again.
    pub seq: u32,
    /// Stops as fractions in `0..=1`, in order, each with the props it
    /// sets.
    pub stops: Vec<(f32, Vec<(Prop, PropValue)>)>,
    pub duration: Duration,
    pub delay: Duration,
    /// How many times it plays; `None` repeats forever.
    pub repeat: Option<u32>,
    /// Every other repeat runs backwards.
    pub alternate: bool,
    pub easing: Easing,
}

impl Keyframes {
    /// A block with no stops that plays once over `duration`, linearly.
    pub fn new(name: impl Into<String>, seq: u32, duration: Duration) -> Self {
        Self {
            name: name.into(),
            seq,
            stops: Vec::new(),
            duration,
            delay: Duration::ZERO,
            repeat: Some(1),
            alternate: false,
            easing: Easing::Linear,
        }
    }

    /// Every value its stops set, in order.
    pub fn stop_values(&self) -> impl Iterator<Item = &PropValue> {
        self.stops
            .iter()
            .flat_map(|(_, props)| props.iter().map(|(_, v)| v))
    }
}

impl PropValue {
    /// True if a token reference sits anywhere inside the value.
    pub fn has_tokens(&self) -> bool {
        match self {
            PropValue::Token(_) => true,
            PropValue::List(items) | PropValue::Call { args: items, .. } => {
                items.iter().any(PropValue::has_tokens)
            }
            PropValue::Pose(props) => props.iter().any(|(_, v)| v.has_tokens()),
            PropValue::Uniforms(entries) => entries.iter().any(|(_, v)| v.has_tokens()),
            PropValue::Keyframes(k) => k.stop_values().any(PropValue::has_tokens),
            _ => false,
        }
    }

    /// (M4) True if a time leaf (`t`, `wave(…)`, `noise(…)` of `t`) sits
    /// anywhere inside the value: the node reading it is frame-driven
    /// while visible. See [`TokenExpr::reads_time`].
    pub fn reads_time(&self) -> bool {
        self.reads_time_with(&|_| false)
    }

    /// (M4) [`PropValue::reads_time`], counting a token reference as
    /// reading time when `timed` says its path does
    /// ([`crate::TokenExpr::reads_time_with`]).
    pub fn reads_time_with(&self, timed: &dyn Fn(&str) -> bool) -> bool {
        let any = |v: &PropValue| v.reads_time_with(timed);
        match self {
            PropValue::Token(e) => e.reads_time_with(timed),
            PropValue::List(items) | PropValue::Call { args: items, .. } => items.iter().any(any),
            PropValue::Pose(props) => props.iter().any(|(_, v)| any(v)),
            PropValue::Uniforms(entries) => entries.iter().any(|(_, v)| any(v)),
            PropValue::Keyframes(k) => k.stop_values().any(any),
            // Plain values; a `tokens` override is asked through
            // `TokenTable::reads_time_with`.
            _ => false,
        }
    }

    /// A plain number: `Number` or `Length::Px`.
    pub fn as_number(&self) -> Option<f32> {
        match self {
            PropValue::Number(n) | PropValue::Length(Length::Px(n)) => Some(*n),
            _ => None,
        }
    }

    /// Insets from `Insets`, one number, or a `List` of one to four numbers
    /// (the comma shorthand, expanded like CSS). Resolve tokens first.
    pub fn insets(&self) -> Option<Insets> {
        match self {
            PropValue::Insets(i) => Some(*i),
            PropValue::List(items) => {
                let v: Option<Vec<f32>> = items.iter().map(PropValue::as_number).collect();
                Insets::from_values(&v?)
            }
            v => v.as_number().map(Insets::all),
        }
    }

    /// Every colour inside the value, depth first in field order. This is
    /// the order [`TokenExpr::Template`] fills colours in.
    pub fn colors_mut(&mut self) -> Vec<&mut Color> {
        let mut out = Vec::new();
        self.collect_colors(&mut out);
        out
    }

    /// (M4) Every number inside the value, depth first in field order:
    /// what [`TokenExpr::Template`] fills its numeric slots in. A
    /// `Number`, an `Angle`, a `Length` other than `Auto`, the fields of
    /// `Insets` (top, right, bottom, left) and `Corners` (clockwise from
    /// top-left), a `Border`'s width then its paint, a gradient's angle
    /// (`Linear`) or start (`Conic`) then its stops' offsets, a shadow's
    /// `x`, `y`, `blur` and `spread`; `List` and `Call` items in order.
    /// `glow: 10 * wave(2s), $accent.alpha(0.4)` fills slot 0, the
    /// radius; `conic(from: t * 40deg, …)` fills slot 0, `from`.
    pub fn numbers_mut(&mut self) -> Vec<&mut f32> {
        let mut out = Vec::new();
        self.collect_numbers(&mut out);
        out.into_iter().map(|(n, _)| n).collect()
    }

    /// [`PropValue::numbers_mut`], each number with whether it is an
    /// angle in degrees (an `Angle`, a `Linear` gradient's angle, a
    /// `Conic` one's start): a time-bound angle is reduced to a turn
    /// before it is narrowed (decisions.md, audit-time-precision).
    pub fn numbers_and_angles_mut(&mut self) -> Vec<(&mut f32, bool)> {
        let mut out = Vec::new();
        self.collect_numbers(&mut out);
        out
    }

    fn collect_numbers<'a>(&'a mut self, out: &mut Vec<(&'a mut f32, bool)>) {
        fn paint<'a>(p: &'a mut Paint, out: &mut Vec<(&'a mut f32, bool)>) {
            let stops = match p {
                Paint::Solid(_) => return,
                Paint::Linear { angle, stops } => {
                    out.push((angle, true));
                    stops
                }
                Paint::Radial { stops } => stops,
                Paint::Conic { from, stops } => {
                    out.push((from, true));
                    stops
                }
            };
            out.extend(stops.iter_mut().map(|s| (&mut s.offset, false)));
        }
        match self {
            PropValue::Angle(n) => out.push((n, true)),
            PropValue::Number(n) => out.push((n, false)),
            PropValue::Length(Length::Px(n) | Length::Percent(n) | Length::Ch(n)) => {
                out.push((n, false))
            }
            PropValue::Insets(i) => out
                .extend([&mut i.top, &mut i.right, &mut i.bottom, &mut i.left].map(|n| (n, false))),
            PropValue::Corners(c) => out.extend(
                [
                    &mut c.top_left,
                    &mut c.top_right,
                    &mut c.bottom_right,
                    &mut c.bottom_left,
                ]
                .map(|n| (n, false)),
            ),
            PropValue::Paint(p) => paint(p, out),
            PropValue::Border(b) => {
                out.push((&mut b.width, false));
                paint(&mut b.paint, out);
            }
            PropValue::Shadow(list) => {
                for s in list {
                    out.extend(
                        [&mut s.x, &mut s.y, &mut s.blur, &mut s.spread].map(|n| (n, false)),
                    );
                }
            }
            PropValue::List(items) | PropValue::Call { args: items, .. } => {
                for v in items {
                    v.collect_numbers(out);
                }
            }
            _ => {}
        }
    }

    fn collect_colors<'a>(&'a mut self, out: &mut Vec<&'a mut Color>) {
        fn paint<'a>(p: &'a mut Paint, out: &mut Vec<&'a mut Color>) {
            match p {
                Paint::Solid(c) => out.push(c),
                Paint::Linear { stops, .. }
                | Paint::Radial { stops }
                | Paint::Conic { stops, .. } => out.extend(stops.iter_mut().map(|s| &mut s.color)),
            }
        }
        match self {
            PropValue::Color(c) => out.push(c),
            PropValue::Paint(p) => paint(p, out),
            PropValue::Border(b) => paint(&mut b.paint, out),
            PropValue::Shadow(list) => out.extend(list.iter_mut().map(|s| &mut s.color)),
            PropValue::List(items) | PropValue::Call { args: items, .. } => {
                for v in items {
                    v.collect_colors(out);
                }
            }
            PropValue::Pose(props) => {
                for (_, v) in props {
                    v.collect_colors(out);
                }
            }
            _ => {}
        }
    }
}

/// A timed curve's easing. Named curves are cubic béziers, except the
/// two a bézier cannot draw (`out_elastic`, `out_bounce`), which are
/// closed forms; see [`Easing::named`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Easing {
    Linear,
    /// `out_elastic`: overshoots and rings down
    /// (`2^(-10p)·sin((10p − 0.75)·2π/3) + 1`).
    OutElastic,
    /// `out_bounce`: falls to 1 and bounces off it three times.
    OutBounce,
    /// CSS `cubic-bezier(x1, y1, x2, y2)`.
    Bezier {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
}

impl Easing {
    /// The curve `~ 200ms` uses when no curve is named.
    pub const STANDARD: Easing = Easing::Bezier {
        x1: 0.2,
        y1: 0.0,
        x2: 0.0,
        y2: 1.0,
    };

    /// Every name [`Easing::named`] knows. The checker's `enum Curve`
    /// (`strand-compiler`'s `builtin.schema`) must not accept a name
    /// outside this list.
    pub const NAMES: &'static [&'static str] = &[
        "linear",
        "standard",
        "ease",
        "ease_in",
        "in",
        "ease_out",
        "out",
        "ease_in_out",
        "in_out",
        "in_back",
        "out_back",
        "in_out_back",
        "out_elastic",
        "out_bounce",
        "emphasized",
        "emphasized_decelerate",
        "emphasized_accelerate",
    ];

    /// Looks up a named curve for `~ ease(name, T)`.
    pub fn named(name: &str) -> Option<Easing> {
        let b = |x1, y1, x2, y2| Some(Easing::Bezier { x1, y1, x2, y2 });
        match name {
            "linear" => Some(Easing::Linear),
            "standard" => Some(Self::STANDARD),
            "ease" => b(0.25, 0.1, 0.25, 1.0),
            "ease_in" | "in" => b(0.42, 0.0, 1.0, 1.0),
            "ease_out" | "out" => b(0.0, 0.0, 0.58, 1.0),
            "ease_in_out" | "in_out" => b(0.42, 0.0, 0.58, 1.0),
            "in_back" => b(0.36, 0.0, 0.66, -0.56),
            "out_back" => b(0.34, 1.56, 0.64, 1.0),
            "in_out_back" => b(0.68, -0.6, 0.32, 1.6),
            "out_elastic" => Some(Easing::OutElastic),
            "out_bounce" => Some(Easing::OutBounce),
            "emphasized" => b(0.2, 0.0, 0.0, 1.0),
            "emphasized_decelerate" => b(0.05, 0.7, 0.1, 1.0),
            "emphasized_accelerate" => b(0.3, 0.0, 0.8, 0.15),
            _ => None,
        }
    }
}

/// How a prop moves to its new value, matching `~` in the language.
/// [`crate::TokenScope::transition`] turns `Default` and `Token` into a
/// concrete curve.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Transition {
    /// The token spring for the prop's class (see [`Prop::class`]).
    #[default]
    Default,
    /// `~ $motion.bouncy`: a token path (without the `$`) holding a
    /// [`PropValue::Transition`], resolved like `Default` so a theme swap
    /// reaches props that named it.
    Token(String),
    /// `~ spring(3000, 0.75)`: stiffness and damping ratio.
    Spring { stiffness: f32, damping: f32 },
    /// `~ 200ms` or `~ ease(out_back, 300ms)` or `~ bezier(…)`.
    Duration { duration: Duration, easing: Easing },
    /// `~ instant`.
    Instant,
    /// (uniform-moves) Of a [`Prop::Uniforms`]: each uniform with a `~` by
    /// name, moving along its own; any other moves as `Default`.
    Uniforms(Vec<(String, Transition)>),
}

/// One edit to the retained tree.
#[derive(Clone, Debug, PartialEq)]
pub enum SceneOp {
    /// Creates a node as child `index` of `parent` (`None` for a surface
    /// root); indices past the end append. A surface-kind node created
    /// under a parent (a `popup` inside a `bar`) is its own surface root:
    /// it does not paint into its parent's surface.
    Create {
        id: NodeId,
        kind: NodeKind,
        parent: Option<NodeId>,
        index: u32,
        /// (M4) A row a virtualised `list`'s window mounts (see
        /// [`Prop::RowFirst`]): render plays no `enter` or FLIP for it.
        window: bool,
    },
    /// Removes a node and its subtree; render plays `exit` before unmounting.
    /// The id is dead as soon as the op applies: logic may reuse its slot
    /// with a new generation in the same diff. (From M2 an exiting subtree
    /// lives on as a render-side ghost outside the id-indexed slots, so
    /// slot reuse never waits for an exit animation.)
    Remove {
        id: NodeId,
        /// (M4) A row a virtualised `list`'s window unmounts: render
        /// plays no `exit` or FLIP for it.
        window: bool,
    },
    /// Re-parents or reorders a node. `index` is the position among the
    /// new parent's children *after* the node has been detached from its
    /// old place (so moving the first of three children to the end is
    /// index 2); indices past the end append.
    Move {
        id: NodeId,
        parent: Option<NodeId>,
        index: u32,
    },
    SetProp {
        id: NodeId,
        prop: Prop,
        value: PropValue,
        transition: Transition,
    },
    /// Replaces the global token table. Palette roots move to their new
    /// values with `transition` (from M2; `Default` is `$motion.effects`
    /// of the new table); logic sends `Instant` for the table it boots
    /// with, so the first frame never shows default colours. Derived
    /// tokens are re-evaluated from the roots every frame either way.
    SetTokens {
        table: TokenTable,
        transition: Transition,
    },
}

/// (keyboard) What a config asks of a `list`'s selection from a handler
/// (`results.next()`): what the keys do, moved by the router, which holds
/// the selection.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ListAsk {
    /// `results.next()`: one on, as Down does on a vertical list.
    Next,
    /// `results.prev()`: one back.
    Prev,
    /// `results.first()`.
    First,
    /// `results.last()`.
    Last,
    /// `results.select(i)`: the row at global index `i`, kept within the
    /// rows.
    Select(i64),
    /// `results.activate()`: what Return does on the list.
    Activate,
}

impl ListAsk {
    /// The ask a `Node` action names; `index` is `select`'s argument.
    pub fn from_action(name: &str, index: Option<i64>) -> Option<Self> {
        Some(match name {
            "next" => Self::Next,
            "prev" => Self::Prev,
            "first" => Self::First,
            "last" => Self::Last,
            "select" => Self::Select(index?),
            "activate" => Self::Activate,
            _ => return None,
        })
    }
}

/// (keyboard) What a handler asks of the node it names, applied in order
/// once the diff is ([`SceneDiff::asks`]): a `list`'s selection, focus, and
/// a `scroll`'s or `list`'s position.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum NodeAsk {
    /// `results.next()` and the rest.
    List(ListAsk),
    /// `node.focus()`: the keyboard focus of its surface moves there.
    Focus,
    /// `node.reveal()`: every `scroll` and `list` around it moves as little
    /// as it takes to show it.
    Reveal,
    /// `s.scroll_to(y, x)`: the offsets given spring there. `y` alone, on a
    /// scroll that runs only along x, is along x, as a wheel is.
    ScrollTo { y: Option<f32>, x: Option<f32> },
    /// `s.scroll_by(dy, dx)`: from where it is heading, springing as a wheel
    /// step does, with the same reading of `dy` alone.
    ScrollBy { dy: Option<f32>, dx: Option<f32> },
}

impl NodeAsk {
    /// The ask a `Node` action names. `a` and `b` are its numbers: `select`'s
    /// index, or the two offsets of the scroll actions.
    pub fn from_action(name: &str, a: Option<f64>, b: Option<f64>) -> Option<Self> {
        let px = |v: Option<f64>| v.map(|v| v as f32).filter(|v| v.is_finite());
        Some(match name {
            "focus" => Self::Focus,
            "reveal" => Self::Reveal,
            "scroll_to" => Self::ScrollTo { y: px(a), x: px(b) },
            "scroll_by" => Self::ScrollBy {
                dy: px(a),
                dx: px(b),
            },
            _ => return Some(Self::List(ListAsk::from_action(name, a.map(|i| i as i64))?)),
        })
    }

    /// Whether it moves a `scroll` or `list`, and means nothing on another
    /// element.
    pub fn scrolls(self) -> bool {
        matches!(self, Self::ScrollTo { .. } | Self::ScrollBy { .. })
    }
}

/// One logic tick's worth of ordered ops.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneDiff {
    pub ops: Vec<SceneOp>,
    /// The last batch of layout facts (by sequence number) logic had
    /// taken in when it produced this diff: render releases a frame it
    /// held for a container query's answer once this reaches the batch.
    pub layout_seen: Option<u64>,
    /// The desktop's reduced-motion preference changed (the portal's
    /// `reduced-motion`, as `system.reduced_motion`): render snaps
    /// every spring while it is on (`Renderer::set_reduced_motion`).
    pub reduced_motion: Option<bool>,
    /// (M6) The compositor serial of the button or key press whose
    /// handlers (or two-way write) produced this diff, if any: a popup
    /// this diff creates or opens was opened by that press, and grabs
    /// with its serial; one a diff without it opens (a hover, a timer)
    /// never grabs (decisions.md m6-w2-surface).
    pub press: Option<u32>,
    /// (window) What handlers asked of the `window`s they name, in the
    /// order they asked (`w.maximize()`, `w.move()`): the host hands
    /// each to the surface manager once the diff's surface changes are
    /// in, so a window this diff opens is there to ask. A move or a
    /// resize goes with the press that is still held (`press`, else the
    /// seat's last).
    pub window_asks: Vec<(NodeId, crate::surface::WindowAsk)>,
    /// (keyboard) What handlers asked of the nodes they name, in the order
    /// they asked (`results.next()`, `node.focus()`, `s.scroll_to(y)`): the
    /// router applies each once the diff is applied, against the selection
    /// and focus it holds, so asks from keys queued while logic was busy all
    /// count (`Router::observe`).
    pub asks: Vec<(NodeId, NodeAsk)>,
    /// (kept-size) A reload committed in this diff: the hash of the config
    /// it came from. In the diff, not beside it, so the host forgets the
    /// sizes the old config measured in the same breath as it applies the
    /// new one, and no pass between them measures the old content again.
    pub config: Option<u64>,
}

impl SceneDiff {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, op: SceneOp) -> &mut Self {
        self.ops.push(op);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
            && self.layout_seen.is_none()
            && self.reduced_motion.is_none()
            && self.window_asks.is_empty()
            && self.asks.is_empty()
            && self.config.is_none()
    }

    /// Convenience for [`SceneOp::Create`].
    pub fn create(
        &mut self,
        id: NodeId,
        kind: NodeKind,
        parent: Option<NodeId>,
        index: u32,
    ) -> &mut Self {
        self.push(SceneOp::Create {
            id,
            kind,
            parent,
            index,
            window: false,
        })
    }

    /// Convenience for [`SceneOp::Remove`] of a node that is not a list
    /// window's row.
    pub fn remove(&mut self, id: NodeId) -> &mut Self {
        self.push(SceneOp::Remove { id, window: false })
    }

    /// Convenience for [`SceneOp::SetTokens`].
    pub fn set_tokens(&mut self, table: TokenTable, transition: Transition) -> &mut Self {
        self.push(SceneOp::SetTokens { table, transition })
    }

    /// Convenience for [`SceneOp::SetProp`] with [`Transition::Default`].
    pub fn set(&mut self, id: NodeId, prop: Prop, value: PropValue) -> &mut Self {
        self.push(SceneOp::SetProp {
            id,
            prop,
            value,
            transition: Transition::Default,
        })
    }
}

/// Whether an `image` node's [`Prop::Source`] names a file rather than an
/// icon of the icon theme: it starts with `/`, `~/`, `./` or `file://`,
/// or ends in an image extension (`png`, `jpg`, `jpeg`, `svg`, `gif`,
/// `webp`, `apng`). Anything else (`firefox`, `audio-volume-high`) is an
/// icon name. An `svg`'s and a `lottie`'s source is always a file and an
/// `icon`'s never. The one rule the renderer draws by and the compiler
/// resolves relative paths and checks literal files by (spec.md 6.1).
pub fn source_is_file(source: &str) -> bool {
    let src = source.trim();
    src.starts_with('/')
        || src.starts_with("~/")
        || src.starts_with("file://")
        || src.starts_with("./")
        || std::path::Path::new(src).extension().is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().to_str(),
                Some("png" | "jpg" | "jpeg" | "svg" | "gif" | "webp" | "apng")
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for p in Prop::ALL {
            assert_eq!(Prop::from_name(p.name()), Some(*p));
        }
        for k in NodeKind::ALL {
            assert_eq!(NodeKind::from_name(k.name()), Some(*k));
        }
        assert_eq!(Prop::from_name("bg"), Some(Prop::Bg));
        assert_eq!(Prop::from_name("background"), None);
        assert!(NodeKind::Bar.is_surface());
        assert!(!NodeKind::Row.is_surface());
        // The design catalogue's props and kinds are all known.
        for p in [
            "fill",
            "text_stroke",
            "blur_fallback",
            "enter",
            "exit",
            "sweep",
            "transition",
            "tilt",
        ] {
            assert!(Prop::from_name(p).is_some(), "{p}");
        }
        for k in [
            "arc",
            "graph",
            "spectrum",
            "particles",
            "svg",
            "lottie",
            "thumbnail",
            "pages",
            "page",
            "letters",
            "merge",
            "effect",
            "shader",
        ] {
            assert!(NodeKind::from_name(k).is_some(), "{k}");
        }
        let mut names: Vec<_> = Prop::ALL.iter().map(|p| p.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Prop::ALL.len(), "prop names are unique");
    }

    #[test]
    fn colors_are_visited_in_field_order() {
        let mut v = PropValue::List(vec![
            PropValue::Border(Border {
                width: 1.0,
                paint: Paint::Solid(Color::BLACK),
            }),
            PropValue::Paint(Paint::Linear {
                angle: 0.0,
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: Color::WHITE,
                    },
                    GradientStop {
                        offset: 1.0,
                        color: Color::TRANSPARENT,
                    },
                ],
            }),
        ]);
        let got: Vec<Color> = v.colors_mut().into_iter().map(|c| *c).collect();
        assert_eq!(got, [Color::BLACK, Color::WHITE, Color::TRANSPARENT]);
    }

    #[test]
    fn numbers_are_visited_in_field_order() {
        let mut v = PropValue::List(vec![
            PropValue::Number(1.0),
            PropValue::Length(Length::Auto),
            PropValue::Border(Border {
                width: 2.0,
                paint: Paint::Conic {
                    from: 3.0,
                    stops: vec![GradientStop {
                        offset: 4.0,
                        color: Color::BLACK,
                    }],
                },
            }),
            PropValue::Shadow(vec![Shadow {
                x: 5.0,
                y: 6.0,
                blur: 7.0,
                spread: 8.0,
                color: Color::BLACK,
            }]),
            PropValue::Insets(Insets {
                top: 9.0,
                right: 10.0,
                bottom: 11.0,
                left: 12.0,
            }),
            PropValue::Angle(13.0),
            PropValue::Color(Color::WHITE),
            PropValue::Call {
                name: "bloom".into(),
                args: vec![PropValue::Length(Length::Percent(14.0))],
            },
        ]);
        let got: Vec<f32> = v.numbers_mut().into_iter().map(|n| *n).collect();
        let want: Vec<f32> = (1..=14).map(|n| n as f32).collect();
        assert_eq!(got, want);
        for n in v.numbers_mut() {
            *n = -*n;
        }
        assert_eq!(*v.numbers_mut()[13], -14.0);
    }

    #[test]
    fn m4_values_and_ops() {
        // Window rows mount and unmount with the flag; the builders send
        // ordinary ops.
        let id = NodeId::new(4, 0);
        let mut d = SceneDiff::new();
        d.create(id, NodeKind::Row, None, 0).remove(id);
        assert_eq!(
            d.ops,
            [
                SceneOp::Create {
                    id,
                    kind: NodeKind::Row,
                    parent: None,
                    index: 0,
                    window: false
                },
                SceneOp::Remove { id, window: false }
            ]
        );
        let row = SceneOp::Create {
            id,
            kind: NodeKind::Row,
            parent: None,
            index: 0,
            window: true,
        };
        assert_ne!(d.ops[0], row);

        // An SVG part is a node kind with no schema element, not a surface.
        assert_eq!(NodeKind::from_name("svg_part"), Some(NodeKind::SvgPart));
        assert!(!NodeKind::SvgPart.is_surface());

        // Props the compiler sets.
        for (p, name) in [
            (Prop::Uniforms, "uniforms"),
            (Prop::Shader, "shader"),
            (Prop::Accepts, "accepts"),
            (Prop::RowCount, "row_count"),
            (Prop::RowFirst, "row_first"),
            (Prop::DropRows, "drop_rows"),
            (Prop::NotRow, "not_row"),
            (Prop::KeyClaims, "key_claims"),
            (Prop::Backlog, "backlog"),
        ] {
            assert_eq!(p.name(), name);
        }
        // (graph-follow) Written in source, and snapping.
        assert_eq!(Prop::from_name("range"), Some(Prop::Range));
        assert_eq!(Prop::from_name("line_width"), Some(Prop::LineWidth));
        assert_eq!(Prop::Range.class(), PropClass::Snap);
        assert_eq!(Prop::Uniforms.class(), PropClass::Effects);
        assert_eq!(Prop::RowFirst.class(), PropClass::Snap);

        // Keyframes travel inline and shared.
        let mut k = Keyframes::new("shake", 2, Duration::from_millis(300));
        assert_eq!(
            (k.repeat, k.alternate, k.easing),
            (Some(1), false, Easing::Linear)
        );
        k.stops = vec![
            (0.0, vec![(Prop::X, PropValue::Number(0.0))]),
            (0.5, vec![(Prop::X, PropValue::Number(6.0))]),
            (1.0, vec![(Prop::X, PropValue::Number(0.0))]),
        ];
        let v = PropValue::Keyframes(Arc::new(k.clone()));
        assert_eq!(v.clone(), v);
        let mut later = k.clone();
        later.seq = 3;
        assert_ne!(v, PropValue::Keyframes(Arc::new(later)));
        assert!(!v.has_tokens() && !v.reads_time());

        // Uniforms carry their tokens.
        let u = PropValue::Uniforms(vec![(
            "u_tint".into(),
            PropValue::Token(TokenExpr::path("accent")),
        )]);
        assert!(u.has_tokens());
    }

    #[test]
    fn prop_classes_follow_design() {
        // $motion.spatial for movement and size, $motion.effects for colour
        // and opacity; fonts snap.
        assert_eq!(Prop::Width.class(), PropClass::Spatial);
        assert_eq!(Prop::X.class(), PropClass::Spatial);
        assert_eq!(Prop::Bg.class(), PropClass::Effects);
        assert_eq!(Prop::Opacity.class(), PropClass::Effects);
        assert_eq!(Prop::Font.class(), PropClass::Snap);
    }

    #[test]
    fn easing_names() {
        assert!(matches!(
            Easing::named("out_back"),
            Some(Easing::Bezier { y1, .. }) if y1 > 1.0
        ));
        assert_eq!(Easing::named("nope"), None);
        for name in Easing::NAMES {
            assert!(Easing::named(name).is_some(), "{name}");
        }
    }

    #[test]
    fn diff_builder() {
        let id = NodeId::new(0, 0);
        let mut d = SceneDiff::new();
        d.create(id, NodeKind::Bar, None, 0)
            .set(id, Prop::Bg, PropValue::Color(Color::BLACK));
        assert_eq!(d.ops.len(), 2);
        assert!(matches!(
            d.ops[1],
            SceneOp::SetProp {
                transition: Transition::Default,
                ..
            }
        ));
    }
}
