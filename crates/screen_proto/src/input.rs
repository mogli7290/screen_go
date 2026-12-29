//! Compact cursor and touch/stylus wire messages plus smoothing helpers.
//!
//! All coordinates are normalized `u16` (`0..=65535`) — sub-pixel precision
//! with zero floating-point math on the wire.

use crate::ProtoError;

/// Separate hardware cursor movement packet (8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorMove {
    pub x: u16,
    pub y: u16,
    pub flags: u16, // bit 0: visible, bit 1: shape changed hint
    pub shape_id: u16,
}

impl CursorMove {
    pub const LEN: usize = 8;
    pub const FLAG_VISIBLE: u16 = 1 << 0;

    #[inline]
    pub fn encode(&self, out: &mut [u8; Self::LEN]) {
        out[0..2].copy_from_slice(&self.x.to_le_bytes());
        out[2..4].copy_from_slice(&self.y.to_le_bytes());
        out[4..6].copy_from_slice(&self.flags.to_le_bytes());
        out[6..8].copy_from_slice(&self.shape_id.to_le_bytes());
    }

    #[inline]
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::LEN {
            return Err(ProtoError::BufferTooShort);
        }
        Ok(Self {
            x: u16::from_le_bytes([buf[0], buf[1]]),
            y: u16::from_le_bytes([buf[2], buf[3]]),
            flags: u16::from_le_bytes([buf[4], buf[5]]),
            shape_id: u16::from_le_bytes([buf[6], buf[7]]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TouchAction {
    Down = 0,
    Move = 1,
    Up = 2,
    Cancel = 3,
    HoverMove = 4,
}

impl TouchAction {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Down),
            1 => Ok(Self::Move),
            2 => Ok(Self::Up),
            3 => Ok(Self::Cancel),
            4 => Ok(Self::HoverMove),
            _ => Err(ProtoError::InvalidPayload("unknown touch action")),
        }
    }
}

/// Touch / passive-stylus event packet (12 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    pub pointer_id: u8,
    pub action: TouchAction,
    pub tool: u8,   // 0 = finger, 1 = stylus, 2 = eraser
    pub flags: u8,  // bit 0: simulated pressure
    pub x: u16,     // normalized 0..=65535
    pub y: u16,     // normalized 0..=65535
    pub pressure: u16, // normalized 0..=65535
    pub dt_us: u16, // delta since previous event (saturates at 65535 us)
}

impl InputEvent {
    pub const LEN: usize = 12;
    pub const TOOL_FINGER: u8 = 0;
    pub const TOOL_STYLUS: u8 = 1;
    pub const TOOL_ERASER: u8 = 2;
    pub const FLAG_SIMULATED_PRESSURE: u8 = 1 << 0;

    #[inline]
    pub fn encode(&self, out: &mut [u8; Self::LEN]) {
        out[0] = self.pointer_id;
        out[1] = self.action as u8;
        out[2] = self.tool;
        out[3] = self.flags;
        out[4..6].copy_from_slice(&self.x.to_le_bytes());
        out[6..8].copy_from_slice(&self.y.to_le_bytes());
        out[8..10].copy_from_slice(&self.pressure.to_le_bytes());
        out[10..12].copy_from_slice(&self.dt_us.to_le_bytes());
    }

    #[inline]
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::LEN {
            return Err(ProtoError::BufferTooShort);
        }
        Ok(Self {
            pointer_id: buf[0],
            action: TouchAction::from_u8(buf[1])?,
            tool: buf[2],
            flags: buf[3],
            x: u16::from_le_bytes([buf[4], buf[5]]),
            y: u16::from_le_bytes([buf[6], buf[7]]),
            pressure: u16::from_le_bytes([buf[8], buf[9]]),
            dt_us: u16::from_le_bytes([buf[10], buf[11]]),
        })
    }
}

/// Zero-allocation 1D One-Euro Filter for smoothing passive capacitive stylus jitter
/// while keeping fast strokes snappy.
#[derive(Debug, Clone, Copy)]
pub struct OneEuroFilter {
    min_cutoff: f32,
    beta: f32,
    d_cutoff: f32,
    x_prev: Option<f32>,
    dx_prev: f32,
}

impl OneEuroFilter {
    pub const fn new(min_cutoff: f32, beta: f32, d_cutoff: f32) -> Self {
        Self {
            min_cutoff,
            beta,
            d_cutoff,
            x_prev: None,
            dx_prev: 0.0,
        }
    }

    /// Good default tuned for passive capacitive stylus drawing.
    pub const fn stylus_default() -> Self {
        Self::new(1.5, 0.04, 1.0)
    }

    #[inline]
    pub fn reset(&mut self) {
        self.x_prev = None;
        self.dx_prev = 0.0;
    }

    #[inline]
    fn alpha(cutoff: f32, dt_s: f32) -> f32 {
        let tau = 1.0 / (2.0 * core::f32::consts::PI * cutoff);
        1.0 / (1.0 + tau / dt_s)
    }

    pub fn filter(&mut self, x: f32, dt_s: f32) -> f32 {
        let dt = dt_s.max(1.0 / 1000.0);
        let Some(x_prev) = self.x_prev else {
            self.x_prev = Some(x);
            self.dx_prev = 0.0;
            return x;
        };

        let dx = (x - x_prev) / dt;
        let a_d = Self::alpha(self.d_cutoff, dt);
        let dx_hat = a_d * dx + (1.0 - a_d) * self.dx_prev;
        let cutoff = self.min_cutoff + self.beta * dx_hat.abs();
        let a = Self::alpha(cutoff, dt);
        let x_hat = a * x + (1.0 - a) * x_prev;

        self.x_prev = Some(x_hat);
        self.dx_prev = dx_hat;
        x_hat
    }
}

/// Estimates drawing pressure from stroke velocity for passive styluses
/// (slower strokes = heavier pressure, faster flicks = lighter pressure).
#[derive(Debug, Clone, Copy)]
pub struct VelocityPressure {
    last_x: Option<f32>,
    last_y: Option<f32>,
    last_p: f32,
    max_speed_norm: f32,
}

impl VelocityPressure {
    pub const fn new(max_speed_norm: f32) -> Self {
        Self {
            last_x: None,
            last_y: None,
            last_p: 0.6,
            max_speed_norm,
        }
    }

    pub fn reset(&mut self) {
        self.last_x = None;
        self.last_y = None;
        self.last_p = 0.6;
    }

    /// Returns normalized pressure in `0..=65535`.
    pub fn update(&mut self, x_u16: u16, y_u16: u16, dt_us: u16) -> u16 {
        let x = x_u16 as f32 / 65535.0;
        let y = y_u16 as f32 / 65535.0;
        let target = match (self.last_x, self.last_y) {
            (Some(lx), Some(ly)) if dt_us > 0 => {
                let dt_s = (dt_us as f32) * 1e-6;
                let dist = ((x - lx) * (x - lx) + (y - ly) * (y - ly)).sqrt();
                let speed = dist / dt_s;
                let t = (speed / self.max_speed_norm).clamp(0.0, 1.0);
                // Smooth taper from 0.95 (slow) down to 0.15 (fast flick).
                0.95 - 0.80 * t
            }
            _ => 0.6,
        };
        self.last_x = Some(x);
        self.last_y = Some(y);
        // Light exponential smoothing prevents brush blobbing.
        self.last_p = self.last_p * 0.65 + target * 0.35;
        (self.last_p.clamp(0.0, 1.0) * 65535.0) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_move_round_trip() {
        let c = CursorMove {
            x: 32768,
            y: 12000,
            flags: CursorMove::FLAG_VISIBLE,
            shape_id: 7,
        };
        let mut buf = [0u8; CursorMove::LEN];
        c.encode(&mut buf);
        assert_eq!(CursorMove::decode(&buf).unwrap(), c);
    }

    #[test]
    fn input_event_round_trip() {
        let e = InputEvent {
            pointer_id: 0,
            action: TouchAction::Move,
            tool: InputEvent::TOOL_STYLUS,
            flags: InputEvent::FLAG_SIMULATED_PRESSURE,
            x: 10000,
            y: 50000,
            pressure: 42000,
            dt_us: 4166,
        };
        let mut buf = [0u8; InputEvent::LEN];
        e.encode(&mut buf);
        assert_eq!(InputEvent::decode(&buf).unwrap(), e);
    }

    #[test]
    fn one_euro_filter_smooths_jitter() {
        let mut f = OneEuroFilter::stylus_default();
        let noisy = [100.0, 104.0, 96.0, 103.0, 97.0, 102.0];
        let mut max_dev = 0.0f32;
        for (i, &s) in noisy.iter().enumerate() {
            let out = f.filter(s, 0.016);
            if i > 0 {
                max_dev = max_dev.max((out - 100.0).abs());
            }
        }
        assert!(max_dev < 3.0, "expected jitter damped, got max_dev={max_dev}");
    }

    #[test]
    fn velocity_pressure_slower_is_heavier() {
        let mut slow = VelocityPressure::new(2.0);
        let p_slow = {
            slow.update(1000, 1000, 16_000);
            slow.update(1100, 1000, 16_000)
        };
        let mut fast = VelocityPressure::new(2.0);
        let p_fast = {
            fast.update(1000, 1000, 16_000);
            fast.update(20000, 1000, 16_000)
        };
        assert!(p_slow > p_fast, "slow={p_slow} should exceed fast={p_fast}");
    }
}
