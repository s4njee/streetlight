//! Cursor pixels travel reliably; frequent positions use independent QUIC datagrams.
use serde::{Deserialize, Serialize};
use std::sync::Arc;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bitmap {
    pub epoch: u64,
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    /// Tightly packed premultiplied RGBA8, at most 256×256.
    pub rgba: Vec<u8>,
}
impl Bitmap {
    pub fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= 256
            && self.height <= 256
            && self.rgba.len() == self.width as usize * self.height as usize * 4
            && self.hotspot_x >= 0
            && self.hotspot_y >= 0
            && self.hotspot_x < self.width as i32
            && self.hotspot_y < self.height as i32
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Position {
    pub epoch: u64,
    pub serial: u32,
    pub shape_id: u32,
    pub x: i32,
    pub y: i32,
    pub source_width: u32,
    pub source_height: u32,
    /// The viewer draws the pointer. When false with a position inside the source, an app on the
    /// host hid the pointer over the stream, as games do when they take the mouse (GAME-7); when
    /// false at -1, -1, the pointer is elsewhere or the compositor hid it.
    pub visible: bool,
}

impl Position {
    /// An app on the host hid the pointer over the stream: the viewer should lock its own pointer
    /// and send relative motion.
    pub fn hidden_by_app(&self) -> bool {
        !self.visible && self.source_width > 0 && self.source_height > 0
            && (0..self.source_width as i64).contains(&i64::from(self.x))
            && (0..self.source_height as i64).contains(&i64::from(self.y))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Datagram {
    Cursor(Position),
    GamepadRumble(GamepadRumble),
    GamepadLight(GamepadLight),
}

/// The light bar and player lights a game set on a DualSense the host presents
/// (`control::PAD_DUALSENSE`). The host repeats it now and then, as it's a datagram.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GamepadLight {
    pub epoch: u64,
    pub serial: u32,
    pub id: u8,
    pub rgb: [u8; 3],
    /// The five player lights under the touchpad, lowest bit leftmost
    pub player: u8,
}

/// A session-scoped force feedback command for one controller's two motors.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GamepadRumble {
    pub epoch: u64,
    pub serial: u32,
    pub id: u8,
    pub low: u16,
    pub high: u16,
    pub duration_ms: u16,
}
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub position: Position,
    pub bitmap: Option<Arc<Bitmap>>,
    /// The host's own record that the pointer's current image is blank; not sent.
    pub blank: bool,
}
