//! Shared vocabulary between the logic side and the pixel side: ids,
//! geometry, colour, damage, the scene protocol and the `Painter` contract.
//!
//! See `docs/architecture.md`, "Contracts".

pub mod backend;
pub mod backlog;
pub mod canvas;
pub mod color;
pub mod damage;
pub mod effect;
pub mod geometry;
pub mod id;
pub mod input;
pub mod jpeg;
pub mod keys;
pub mod markup;
pub mod motion;
pub mod paint;
pub mod placement;
pub mod protocol;
pub mod provenance;
pub mod shader;
pub mod surface;
pub mod time;
pub mod tokens;
pub mod webp;

pub use backend::{AdapterInfo, Backend, BackendChange, GpuStatus};
pub use backlog::{Backlog, BacklogPoint};
pub use canvas::DrawOp;

pub use color::{Color, LinearRgb, MIN_CONTRAST, Oklab, Oklch, REACH_MAX, luminance_reachable};
pub use damage::{Damage, MAX_RECTS};
pub use effect::{BlendMode, Bundled, Effect, Mask, ShaderInput, ShaderPass, ShaderRef};
pub use geometry::{LogicalPoint, LogicalRect, LogicalSize, Point, Rect, Scale, Size};
pub use id::{NodeId, NodeIdAllocator, SurfaceId};
pub use input::{
    AxisDelta, AxisSource, ButtonState, ClipboardAsk, DropKind, DropPayload, InputEvent, KeyInput,
    Modifiers, drag_export, drag_identity, drag_type,
};
pub use keys::{KEY_MODIFIERS, KeyClaim, KeyPattern, KeyPatternError, claiming, key_names};
pub use motion::{Curve, Motion, MotionView, Spring};
pub use paint::{
    BYTES_PER_PIXEL, BlurRegion, DragImage, FramePixels, PaintTarget, Painter, SurfacePose,
    TargetError,
};
pub use protocol::{
    Border, Corners, Easing, Font, GradientStop, Insets, Keyframes, Length, ListAsk, NodeAsk,
    NodeKind, Paint, Prop, PropClass, PropValue, SceneDiff, SceneOp, Shadow, Transition,
    source_is_file,
};
pub use provenance::{ProvenanceStep, StepKind};
pub use shader::{PRELUDE, ShaderCode, UniformSlot, UniformType};
pub use surface::{
    Anchor, CompositorCaps, CursorShape, Decorations, Edge, Exclusive, FOLLOW_FOCUS, Keyboard,
    Layer, Screens, SurfaceChange, SurfaceSpec, WindowAsk, is_two_way,
};
pub use tokens::{
    BinOp, Channel, HUE_ROOTS, MAX_TOKEN_STEPS, MathFn, PALETTE_SEGMENT, TimeContext, TokenExpr,
    TokenMethod, TokenScope, TokenTable,
};
