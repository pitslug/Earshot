//! The live capture stamping rule and the live queue cap, shared by every capture adapter
//! (the WASAPI live emitter and raw replay, the Android source; T10.3).
//!
//! - [`PacketStamper`]: where a packet's frames go on one track's device timeline. Frame 0 is
//!   the session origin (frames stamped before it are trimmed, a later first packet is a legal
//!   gap); after a re-open the next packet is trimmed to the previous one's end; a packet with
//!   no usable timestamp (none, or one later than the horizon) goes to the previous packet's end;
//!   a packet starting at or before the previous one's start goes to the previous end
//!   ([`follow_previous`]); one starting inside the previous packet keeps its stamp and every
//!   frame, because within one stream that is timestamp jitter, never repeated audio.
//! - [`QueueCap`]: the drop rule of a bounded live queue: past the limit frames are dropped
//!   until the queue has drained to half, then the next kept frames follow a loss.

use super::DeviceTime;
use crate::audio::SampleRate;

/// The stamp of a packet that starts at `ts` after a packet that ran from `prev.0` to `prev.1`:
/// `ts` itself, unless it is at or before the previous packet's start, which makes it unusable
/// (stamped at the previous packet's end, so starts never go backwards). A start inside the
/// previous packet is jitter and is kept.
#[must_use]
pub fn follow_previous(ts: DeviceTime, prev: Option<(DeviceTime, DeviceTime)>) -> DeviceTime {
    match prev {
        Some((start, end)) if ts <= start => end,
        _ => ts,
    }
}

/// Where a placed packet goes ([`PacketStamper::place`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    /// Device time of the first kept frame.
    pub at: DeviceTime,
    /// Leading frames to drop (they predate the origin or overlap the previous stream).
    pub trim: u64,
    /// This is the first packet with kept frames since the origin or the last re-open.
    pub first_of_stream: bool,
}

/// One track's live stamping state (module docs).
#[derive(Debug, Clone)]
pub struct PacketStamper {
    rate: SampleRate,
    origin: DeviceTime,
    /// While set, leading frames stamped before it are trimmed: the origin until the first
    /// kept frame, the previous packet's end after a re-open.
    anchor: Option<DeviceTime>,
    /// Start and end of the last placed frames.
    last: Option<(DeviceTime, DeviceTime)>,
    /// Stamps later than this are no timestamp.
    horizon: Option<DeviceTime>,
}

impl PacketStamper {
    /// A track at `rate` whose frame 0 is `origin`.
    #[must_use]
    pub fn new(rate: SampleRate, origin: DeviceTime) -> Self {
        Self {
            rate,
            origin,
            anchor: Some(origin),
            last: None,
            horizon: None,
        }
    }

    /// The rate frames are counted at.
    #[must_use]
    pub fn rate(&self) -> SampleRate {
        self.rate
    }

    /// Frames from now on are at `rate` (a re-open onto another rate).
    pub fn set_rate(&mut self, rate: SampleRate) {
        self.rate = rate;
    }

    /// Stamps later than `horizon` are treated as no timestamp (`None`: no horizon). A capture
    /// adapter sets it to a time no real stamp can pass (the WASAPI capture loop: a bound past
    /// the stream's start; the Android source: the clock read when a chunk arrived).
    pub fn set_horizon(&mut self, horizon: Option<DeviceTime>) {
        self.horizon = horizon;
    }

    /// Device time just after the last placed frame.
    #[must_use]
    pub fn end(&self) -> Option<DeviceTime> {
        self.last.map(|(_, end)| end)
    }

    /// The end of the last placed frame, or the origin before any.
    #[must_use]
    pub fn end_or_origin(&self) -> DeviceTime {
        self.end().unwrap_or(self.origin)
    }

    /// The stream was re-opened: the next packet is trimmed to the end of the previous one and
    /// is the first of a new stream.
    pub fn reopened(&mut self) {
        self.anchor = Some(self.end_or_origin());
    }

    /// Places a packet of `frames` frames stamped `stamp` (`None`: no usable timestamp), or
    /// `None` when it has no frames or every frame predates the anchor.
    pub fn place(&mut self, stamp: Option<DeviceTime>, frames: u64) -> Option<Placed> {
        if frames == 0 {
            return None;
        }
        let usable = stamp.filter(|t| self.horizon.is_none_or(|h| *t <= h));
        let mut ts = usable.unwrap_or_else(|| self.end_or_origin());
        let mut trim = 0;
        if let Some(anchor) = self.anchor
            && ts < anchor
        {
            // Frames before the anchor predate the origin (or overlap the previous stream);
            // the first kept frame sits exactly at the anchor.
            trim = DeviceTime::frames_in_ticks(anchor.ticks() - ts.ticks(), self.rate);
            if trim >= frames {
                return None;
            }
            ts = ts.after_frames(trim, self.rate).max(anchor);
        }
        let ts = follow_previous(ts, self.last);
        let first_of_stream = self.anchor.is_some();
        self.last = Some((ts, ts.after_frames(frames - trim, self.rate)));
        self.anchor = None;
        Some(Placed {
            at: ts,
            trim,
            first_of_stream,
        })
    }
}

/// What a bounded queue does with frames offered to it ([`QueueCap::admit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// Dropped: the queue is full, or still draining after it was.
    Drop,
    /// Kept.
    Keep,
    /// Kept, right after frames were dropped: the consumer is told of the loss
    /// ([`DiscontinuityKind::DataLost`](super::DiscontinuityKind::DataLost) at these frames).
    KeepAfterLoss,
}

/// The drop rule of a live queue holding at most `limit` samples: once frames would pass the
/// limit they are dropped until the consumer has drained the queue to half the limit; the next
/// kept frames follow a loss. Markers and ends are never offered to it.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueueCap {
    dropping: bool,
}

impl QueueCap {
    /// A queue that is not dropping.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `n` samples are kept with `queued` samples already queued and room for `limit`.
    pub fn admit(&mut self, queued: u64, n: u64, limit: u64) -> Admission {
        if self.dropping {
            if queued + n > limit / 2 {
                return Admission::Drop;
            }
            self.dropping = false;
            return Admission::KeepAfterLoss;
        }
        if queued + n > limit {
            self.dropping = true;
            return Admission::Drop;
        }
        Admission::Keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;
    /// 10 ms in ticks.
    const PQ: u64 = 100_000;
    const T0: u64 = 1_000_000_000;

    fn rate() -> SampleRate {
        SampleRate::new(SR).unwrap()
    }

    fn t(ticks: u64) -> DeviceTime {
        DeviceTime::from_ticks(ticks)
    }

    #[test]
    fn capture_stamp_follow_previous_keeps_jitter_and_moves_backward_stamps() {
        let prev = Some((t(T0), t(T0 + PQ)));
        assert_eq!(follow_previous(t(T0 + 10), None), t(T0 + 10));
        assert_eq!(follow_previous(t(T0), prev), t(T0 + PQ), "at the start");
        assert_eq!(follow_previous(t(T0 - 1), prev), t(T0 + PQ), "before it");
        assert_eq!(
            follow_previous(t(T0 + 1), prev),
            t(T0 + 1),
            "inside: jitter"
        );
        assert_eq!(follow_previous(t(T0 + 2 * PQ), prev), t(T0 + 2 * PQ));
    }

    #[test]
    fn capture_stamp_horizon_turns_a_future_stamp_into_no_timestamp() {
        let mut s = PacketStamper::new(rate(), t(T0));
        s.set_horizon(Some(t(T0 + 10 * PQ)));
        assert_eq!(s.place(Some(t(T0)), 480).unwrap().at, t(T0));
        // Past the horizon: the previous end, not the bogus stamp.
        assert_eq!(s.place(Some(t(T0 + 50 * PQ)), 480).unwrap().at, t(T0 + PQ));
        // At the horizon exactly: still believed.
        assert_eq!(
            s.place(Some(t(T0 + 10 * PQ)), 480).unwrap().at,
            t(T0 + 10 * PQ)
        );
        // No horizon: any stamp is believed.
        s.set_horizon(None);
        assert_eq!(
            s.place(Some(t(T0 + 50 * PQ)), 480).unwrap().at,
            t(T0 + 50 * PQ)
        );
    }

    #[test]
    fn capture_stamp_first_of_stream_follows_the_anchor() {
        let mut s = PacketStamper::new(rate(), t(T0));
        assert!(s.place(Some(t(T0 - 2 * PQ)), 480).is_none(), "trimmed away");
        let p = s.place(Some(t(T0 - PQ / 2)), 480).unwrap();
        assert_eq!((p.at, p.trim, p.first_of_stream), (t(T0), 240, true));
        assert!(!s.place(Some(t(T0 + PQ)), 480).unwrap().first_of_stream);
        s.reopened();
        // The new stream's first packet overlaps the old one's end by 5 ms (240 frames).
        let p = s.place(Some(t(T0 + PQ + PQ / 2)), 480).unwrap();
        assert_eq!(
            (p.at, p.trim, p.first_of_stream),
            (t(T0 + 2 * PQ), 240, true)
        );
        assert!(s.place(Some(t(T0)), 0).is_none(), "no frames");
    }

    #[test]
    fn capture_stamp_queue_cap_drops_until_half_then_marks_the_loss() {
        let mut cap = QueueCap::new();
        assert_eq!(cap.admit(0, 100, 100), Admission::Keep);
        assert_eq!(cap.admit(100, 1, 100), Admission::Drop);
        assert_eq!(cap.admit(51, 0, 100), Admission::Drop, "still above half");
        assert_eq!(cap.admit(40, 10, 100), Admission::KeepAfterLoss);
        assert_eq!(cap.admit(50, 10, 100), Admission::Keep);
    }
}
