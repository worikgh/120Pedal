//! Peak / VU meter fed by the mixer (`qzn3t_mixer_8_1_internal.pd`).
//!
//! The mixer taps its summed signal (pre-master, after the channel make-up
//! gains) and its final output (after the master gain) with `env~ 512`
//! (RMS in dB, 100 = full scale) sampled by `snapshot~` at 30 Hz and sent as
//! OSC `/meter <final_db> <signal_db>` (two floats) to UDP `127.0.0.1:5201`.
//!
//! A background thread listens on that port and keeps the latest linear RMS
//! levels (plus a decaying peak and a clip latch).  The `VuMeter` widget
//! draws them in the space just below the always-on-top RESTART button in
//! the top-right corner: a vertical bar whose colour follows the level
//! (green → yellow → orange → red), the **final** level as the fill with a
//! peak-hold marker, the **signal** (pre-master) as a thin reference line,
//! and the whole area flashing red while peaking (level at/over full scale).

use crate::rect::{Align, Canvas, RectF, VAlign};
use crate::theme::*;
use crate::widget::Widget;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// UDP port the mixer sends `/meter` packets to
pub const METER_PORT: u16 = 5201;

/// env~ reports RMS in dB with 1.0 (full scale) = 100 dB
pub const FULL_SCALE_DB: f32 = 100.0;

/// How long a peak/clip indication stays before fading
pub const CLIP_HOLD: Duration = Duration::from_millis(1500);
/// How fast the peak-hold marker falls, in dB per second
pub const PEAK_FALL_DB_PER_S: f32 = 18.0;
/// Level below which the bar is drawn empty
pub const FLOOR_DB: f32 = -60.0;

/// One meter update from the mixer (dB, env~ scale)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterSample {
    /// Final output level after the master gain (dB, 100 = full scale)
    pub final_db: f32,
    /// Signal level before the master gain (dB)
    pub signal_db: f32,
}

/// Linear RMS amplitude from an env~ dB value (1.0 = full scale RMS)
pub fn db_to_rms(db: f32) -> f32 {
    10f32.powf((db - FULL_SCALE_DB) / 20.0)
}

/// dBFS (0 dB = full-scale peak = full-scale sine RMS at ~-3.01 dBFS... we
/// treat full-scale RMS (100 dB) as 0 dBFS for a simple meter) from an env~
/// dB value, clamped to the display floor
pub fn to_dbfs(db: f32) -> f32 {
    (db - FULL_SCALE_DB).max(FLOOR_DB)
}

/// True when a level is at or over full scale (peaking / clipping)
pub fn is_peaking(db: f32) -> bool {
    db >= FULL_SCALE_DB
}

/// Parse an OSC `/meter <final> <signal>` packet (also accepts `/meter <x>`)
pub fn parse_meter_packet(packet: &[u8]) -> Option<MeterSample> {
    let (rest, pkt) = rosc::decoder::decode_udp(packet).ok()?;
    let _ = rest;
    let rosc::OscPacket::Message(m) = pkt else {
        return None;
    };
    if m.addr != "/meter" {
        return None;
    }
    let f = |a: Option<&rosc::OscType>| match a {
        Some(rosc::OscType::Float(v)) => Some(*v),
        Some(rosc::OscType::Double(v)) => Some(*v as f32),
        Some(rosc::OscType::Int(v)) => Some(*v as f32),
        _ => None,
    };
    let a = f(m.args.first());
    let b = f(m.args.get(1));
    match (a, b) {
        (Some(final_db), Some(signal_db)) => Some(MeterSample {
            final_db,
            signal_db,
        }),
        // Tolerate the older one-value form: final only
        (Some(final_db), None) => Some(MeterSample {
            final_db,
            signal_db: final_db,
        }),
        _ => None,
    }
}

/// Encode a `/meter` packet (tests / screenshot simulation)
pub fn encode_meter_packet(final_db: f32, signal_db: f32) -> Vec<u8> {
    use rosc::{OscMessage, OscPacket, OscType, encoder};
    encoder::encode(&OscPacket::Message(OscMessage {
        addr: "/meter".to_string(),
        args: vec![OscType::Float(final_db), OscType::Float(signal_db)],
    }))
    .unwrap_or_default()
}

/// Shared meter state written by the listener thread and read by the widget
#[derive(Debug)]
pub struct MeterState {
    /// Last sample from the mixer (None until the first packet arrives)
    pub last: Option<MeterSample>,
    /// Last packet time
    pub last_at: Option<Instant>,
    /// Decaying peak-hold (env~ dB) for the final level
    pub peak_db: f32,
    /// When the last peak (>= full scale) was seen on either tap
    pub peak_at: Option<Instant>,
    /// Set when a packet arrived since the widget last painted (repaint hint)
    dirty: bool,
}

impl Default for MeterState {
    fn default() -> Self {
        Self::new()
    }
}

impl MeterState {
    pub fn new() -> Self {
        Self {
            last: None,
            last_at: None,
            peak_db: FLOOR_DB + FULL_SCALE_DB,
            peak_at: None,
            dirty: false,
        }
    }

    /// Apply a new sample (call from the listener or in tests)
    pub fn push(&mut self, sample: MeterSample) {
        let now = Instant::now();
        if let Some(prev) = self.last_at {
            let dt = now.duration_since(prev).as_secs_f32();
            self.peak_db = (self.peak_db - PEAK_FALL_DB_PER_S * dt).max(FLOOR_DB + FULL_SCALE_DB);
        }
        let level = sample.final_db.max(sample.signal_db);
        if level >= self.peak_db {
            self.peak_db = level;
        }
        if is_peaking(sample.final_db) || is_peaking(sample.signal_db) {
            self.peak_at = Some(now);
        }
        self.last = Some(sample);
        self.last_at = Some(now);
        self.dirty = true;
    }

    /// True while a peak is being held (for the red flash)
    pub fn is_peaking(&self, now: Instant) -> bool {
        self.peak_at
            .is_some_and(|t| now.duration_since(t) < CLIP_HOLD)
    }

    /// True if the data is still fresh (the mixer stopped → fade to zero)
    pub fn is_stale(&self, now: Instant) -> bool {
        self.last_at
            .map(|t| now.duration_since(t) > Duration::from_millis(500))
            .unwrap_or(true)
    }

    /// Decaying peak in dBFS for display (FLOOR_DB when empty)
    pub fn peak_dbfs(&self, now: Instant) -> f32 {
        if self.is_stale(now) {
            return FLOOR_DB;
        }
        to_dbfs(self.peak_db)
    }

    /// Final level in dBFS for display (FLOOR_DB when empty)
    pub fn final_dbfs(&self, now: Instant) -> f32 {
        if self.is_stale(now) {
            return FLOOR_DB;
        }
        to_dbfs(self.last.map(|s| s.final_db).unwrap_or(f32::MIN))
    }

    /// Signal (pre-master) level in dBFS for display
    pub fn signal_dbfs(&self, now: Instant) -> f32 {
        if self.is_stale(now) {
            return FLOOR_DB;
        }
        to_dbfs(self.last.map(|s| s.signal_db).unwrap_or(f32::MIN))
    }

    /// Consume the "new data" flag
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

/// Background listener: bind UDP `port` (or ephemeral when 0) and feed the
/// shared state.  Returns the handle and the bound port (None if binding
/// failed, e.g. another instance owns the port).
pub fn spawn_listener(
    state: Arc<Mutex<MeterState>>,
    port: u16,
) -> (Option<std::thread::JoinHandle<()>>, Option<u16>) {
    let sock = match UdpSocket::bind(("127.0.0.1", port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error qzn3t_gui: meter listener cannot bind UDP 127.0.0.1:{port}: {e}");
            return (None, None);
        }
    };
    let bound = sock.local_addr().ok().map(|a| a.port());
    if let Err(e) = sock.set_nonblocking(true) {
        eprintln!("Error qzn3t_gui: meter listener set_nonblocking: {e}");
    }
    let handle = std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        loop {
            match sock.recv_from(&mut buf) {
                Ok((n, _)) => {
                    if let Some(sample) = parse_meter_packet(&buf[..n])
                        && let Ok(mut st) = state.lock()
                    {
                        st.push(sample);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(8));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    });
    (Some(handle), bound)
}

/// Where the VU meter sits: directly below the RESTART button in the top
/// right corner, filling the rest of the top-bar column.
pub fn meter_bounds(theme: &Theme) -> RectF {
    let r = crate::restart::restart_bounds(theme);
    let gap = theme.gap();
    let bar_h = (crate::BAR_FRACTION * theme.height as f32).round();
    let top = r.bottom() + theme.px(2.0);
    let bottom = bar_h - gap;
    RectF::new(r.x, top, r.w, (bottom - top).max(0.0))
}

/// Bar colour for a level in dBFS (FLOOR_DB..=0): green under -18, yellow
/// to -9, orange to -3, red above
pub fn level_colour(dbfs: f32) -> Colour {
    if dbfs >= -3.0 {
        WARN
    } else if dbfs >= -9.0 {
        [0xf0, 0x8a, 0x2c, 0xff]
    } else if dbfs >= -18.0 {
        [0xe8, 0xc4, 0x4a, 0xff]
    } else if dbfs > FLOOR_DB {
        GOOD
    } else {
        RECESSED
    }
}

/// The VU meter widget: always drawn in the pass-through layer above the
/// overlays (like the RESTART button), so it stays visible on every screen.
pub struct VuMeter {
    bounds: RectF,
    pub state: Arc<Mutex<MeterState>>,
    /// Set when the widget is peaking so the main loop knows to repaint
    painted_peak: bool,
}

impl VuMeter {
    pub fn new(bounds: RectF, state: Arc<Mutex<MeterState>>) -> Self {
        Self {
            bounds,
            state,
            painted_peak: false,
        }
    }

    /// True while the widget is in its red "peaking" state (tests/diagnostics)
    pub fn peaking(&self) -> bool {
        self.painted_peak
    }

    /// Height fraction (0..1) for a dBFS value on the display scale
    fn frac(dbfs: f32) -> f32 {
        ((dbfs - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
    }
}

impl Widget for VuMeter {
    fn bounds(&self) -> RectF {
        self.bounds
    }
    fn is_visible(&self) -> bool {
        true
    }
    fn update(&mut self, _canvas: &mut Canvas) -> bool {
        let now = Instant::now();
        let Ok(mut st) = self.state.lock() else {
            return false;
        };
        let dirty = st.take_dirty();
        let peaking = st.is_peaking(now);
        let changed = peaking != self.painted_peak;
        self.painted_peak = peaking;
        // While there is data (or a peak hold) keep repainting so the bar
        // tracks the signal; idle otherwise
        let active = !st.is_stale(now) || st.peak_at.is_some_and(|t| now.duration_since(t) < CLIP_HOLD);
        dirty || changed || active
    }
    fn on_pointer(&mut self, _event: crate::input::PointerEvent) {}
    fn paint(&mut self, canvas: &mut Canvas) {
        let theme = canvas.theme();
        let b = self.bounds;
        if b.h < theme.px(8.0) {
            return;
        }
        let now = Instant::now();
        let Ok(st) = self.state.lock() else { return };
        let peaking = st.is_peaking(now);
        let final_dbfs = st.final_dbfs(now);
        let signal_dbfs = st.signal_dbfs(now);
        let peak_dbfs = st.peak_dbfs(now);
        drop(st);

        let radius = theme.radius() * 0.8;
        // Peaking: the whole meter goes red (flashing pulses with time)
        if peaking {
            let pulse = ((now.elapsed().as_millis() / 90) % 2) == 0;
            let bg = if pulse { WARN } else { [0xff, 0x9a, 0x9a, 0xff] };
            canvas.fill_rounded(b, radius, bg);
            let fg = if pulse { TEXT_ON_ACCENT } else { WARN };
            canvas.text(
                "PEAK",
                b,
                FONT_SANS_BOLD,
                theme.font_small(),
                fg,
                Align::Center,
                VAlign::Middle,
            );
            return;
        }
        canvas.fill_rounded(b, radius, RECESSED);
        canvas.stroke_rounded(b, radius, BORDER);
        // Vertical bar: fill from the bottom up to the (final) level; a
        // thin line shows the pre-master signal level, a bright cap the
        // decaying peak
        let pad = theme.px(5.0);
        let track = b.inset_xy(pad, pad);
        if track.h <= 0.0 || track.w <= 0.0 {
            return;
        }
        let f = Self::frac(final_dbfs);
        if f > 0.0 {
            let fill_h = track.h * f;
            let fill = RectF::new(track.x, track.bottom() - fill_h, track.w, fill_h);
            canvas.fill_rounded(fill, theme.px(2.0), level_colour(final_dbfs));
        }
        // Peak-hold cap (if above the fill)
        let pf = Self::frac(peak_dbfs);
        if pf > 0.0 {
            let y = track.bottom() - track.h * pf;
            canvas.fill(
                RectF::new(track.x, (y - theme.px(1.0)).max(track.y), track.w, theme.px(2.0)),
                if peak_dbfs >= -3.0 { WARN } else { WHITE },
            );
        }
        // Signal (pre-master) reference: a small marker on the right edge
        let sf = Self::frac(signal_dbfs);
        if sf > 0.0 {
            let y = track.bottom() - track.h * sf;
            canvas.fill(
                RectF::new(track.right() - theme.px(4.0), (y - theme.px(1.0)).max(track.y), theme.px(4.0), theme.px(2.0)),
                ACCENT,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_conversions() {
        assert!((db_to_rms(100.0) - 1.0).abs() < 1e-4);
        assert!((db_to_rms(0.0) - 1e-5).abs() < 1e-6);
        assert_eq!(to_dbfs(100.0), 0.0);
        assert!(to_dbfs(80.0) < -19.9 && to_dbfs(80.0) > -20.1);
        assert_eq!(to_dbfs(10.0), FLOOR_DB);
        assert!(is_peaking(100.0));
        assert!(is_peaking(101.5));
        assert!(!is_peaking(99.0));
    }

    #[test]
    fn packet_round_trip_and_foreign_packets_ignored() {
        let pkt = encode_meter_packet(91.0, 103.5);
        let s = parse_meter_packet(&pkt).unwrap();
        assert!((s.final_db - 91.0).abs() < 1e-3);
        assert!((s.signal_db - 103.5).abs() < 1e-3);
        // Other OSC addresses and garbage are ignored
        let mut other = pkt.clone();
        other[1] = b'x';
        assert!(parse_meter_packet(&other).is_none());
        assert!(parse_meter_packet(&[0u8; 3]).is_none());
    }

    #[test]
    fn state_tracks_level_peak_hold_and_clip() {
        let mut st = MeterState::new();
        let now = Instant::now();
        assert!(st.is_stale(now));
        assert_eq!(st.final_dbfs(now), FLOOR_DB);
        // Quiet signal: -20 dBFS final, -14 signal
        st.push(MeterSample { final_db: 80.0, signal_db: 86.0 });
        let now = Instant::now();
        assert!(!st.is_stale(now));
        assert!((st.final_dbfs(now) + 20.0).abs() < 0.1);
        assert!((st.signal_dbfs(now) + 14.0).abs() < 0.1);
        assert!(!st.is_peaking(now));
        // Loud (peaking) sample sets the peak latch
        st.push(MeterSample { final_db: 102.0, signal_db: 101.0 });
        let now = Instant::now();
        assert!(st.is_peaking(now));
        assert!(st.peak_dbfs(now) >= 0.0);
        // After CLIP_HOLD the peak state is gone
        st.peak_at = Some(now - CLIP_HOLD - Duration::from_millis(1));
        assert!(!st.is_peaking(now));
        // Peaks decay over time
        let mut st2 = MeterState::new();
        st2.push(MeterSample { final_db: 95.0, signal_db: 95.0 });
        let p0 = st2.peak_db;
        st2.last_at = Some(Instant::now() - Duration::from_secs(1));
        st2.push(MeterSample { final_db: 70.0, signal_db: 70.0 });
        assert!(st2.peak_db < p0 - 10.0, "{} -> {}", p0, st2.peak_db);
    }

    #[test]
    fn listener_receives_packets_on_an_ephemeral_port() {
        let state = Arc::new(Mutex::new(MeterState::new()));
        let (_h, port) = spawn_listener(state.clone(), 0);
        let port = port.expect("listener bound");
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.send_to(&encode_meter_packet(88.0, 92.0), ("127.0.0.1", port)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if state.lock().unwrap().last.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = state.lock().unwrap();
        let last = st.last.expect("sample received");
        assert!((last.final_db - 88.0).abs() < 1e-3);
        assert!((last.signal_db - 92.0).abs() < 1e-3);
    }

    #[test]
    fn colour_follows_level() {
        assert_eq!(level_colour(-40.0), GOOD);
        assert_eq!(level_colour(-12.0), [0xe8, 0xc4, 0x4a, 0xff]);
        assert_eq!(level_colour(-5.0), [0xf0, 0x8a, 0x2c, 0xff]);
        assert_eq!(level_colour(-1.0), WARN);
        assert_eq!(level_colour(FLOOR_DB), RECESSED);
    }

    #[test]
    fn meter_sits_below_the_restart_button() {
        for (w, h) in [(1280u16, 640u16), (800, 480), (1920, 1080)] {
            let t = Theme::new(w, h);
            let r = crate::restart::restart_bounds(&t);
            let m = meter_bounds(&t);
            assert!(m.y >= r.bottom(), "{w}x{h}: {m:?} overlaps {r:?}");
            assert!(m.x >= 0.0 && m.right() <= w as f32);
            assert!(m.bottom() <= (crate::BAR_FRACTION * h as f32) + 1.0);
            assert!(m.h > t.min_touch() * 0.5, "{w}x{h}: meter too short: {m:?}");
        }
    }
}
