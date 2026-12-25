//! Puts recorded sound on the clock of the video.
//!
//! Windows says when each packet of sound was recorded, on the same clock as the captured
//! frames. Sound cards run slightly fast or slow against it, and the loopback of an output
//! delivers nothing while nothing plays. No Windows calls here, so that all of it can be tested.

use std::collections::VecDeque;

pub(crate) const RATE: i64 = 48_000;
pub(crate) type Frame = [i16; 2];

/// Beyond this, a packet was not a little late: something was missing before it.
const JUMP: i64 = RATE / 25;
/// Smaller differences come from the time stamps themselves.
const TOLERANCE: f64 = 48.0;
/// Sound nobody asked for is not kept longer than this.
const KEEP: usize = 5 * RATE as usize;

/// Number of the sound frame nearest to a time in 100 ns units. A frame is 208.33 units long, so
/// rounding down would put a time that was itself rounded one frame too early.
pub(crate) fn frame_at(time: i64) -> i64 {
    (time as i128 * RATE as i128 + 5_000_000).div_euclid(10_000_000) as i64
}

/// Sound is mixed at most about this long before a program's own clock says that it is heard.
const NORMAL_LEAD: i64 = 200_000;
/// Smaller changes of the lead are only the moment at which a packet was read.
const LEAD_CHANGE: i64 = 50_000;
/// The lead is known after this many packets, 100 ms, and then follows the last 5 seconds.
const FIRST_PACKETS: usize = 10;
const LEAD_PACKETS: usize = 500;

/// Takes the delay of the output device out of the time stamps.
///
/// Wireless headphones, for example, are heard some 200 ms late, and Windows stamps recorded
/// system sound with that later time. The program that plays it knows nothing of this and shows
/// its pictures at once, so the recording must not contain the delay either. It gives itself
/// away: the packets are read long before the time they carry.
#[derive(Default)]
pub(crate) struct Stamps {
    /// How long after its end each of the last packets was read; negative if before.
    read_after: VecDeque<i64>,
    correction: i64,
    /// The first packets wait here until the lead is known.
    held: Vec<(i64, Vec<Frame>)>,
}

impl Stamps {
    /// Takes a packet stamped `time` and read at `read`; hands out packets with the right time.
    pub fn add(&mut self, time: i64, read: i64, packet: &[Frame], out: &mut dyn FnMut(i64, &[Frame])) {
        self.read_after.push_back(read - time - packet.len() as i64 * 10_000_000 / RATE);
        if self.read_after.len() > LEAD_PACKETS {
            self.read_after.pop_front();
        }
        // The packet that was read soonest shows the lead best.
        let soonest = self.read_after.iter().min().copied().unwrap_or(0);
        let wanted = (soonest + NORMAL_LEAD).min(0);
        if self.read_after.len() < FIRST_PACKETS {
            return self.held.push((time, packet.to_vec()));
        }
        if self.read_after.len() == FIRST_PACKETS || (wanted - self.correction).abs() > LEAD_CHANGE {
            self.correction = wanted;
        }
        for (time, packet) in self.held.drain(..) {
            out(time + self.correction, &packet);
        }
        out(time + self.correction, packet);
    }
}

/// The sound of one source, by the time at which it was heard.
#[derive(Default)]
pub(crate) struct Timeline {
    /// Number of the first frame in `frames`.
    first: i64,
    frames: VecDeque<Frame>,
    /// How far the packets are ahead of what is stored, smoothed.
    drift: f64,
    /// The next packet follows the stored ones without a pause. Otherwise only its time counts.
    continues: bool,
    /// Breaks between packets, and the silence that filled them.
    pub gaps: u64,
    pub gap_frames: i64,
    /// Where the last packet ended.
    last_end: Option<i64>,
    /// Time covered by the packets less their length, in frames.
    pub missing: i64,
}

impl Timeline {
    pub fn end(&self) -> i64 {
        self.first + self.frames.len() as i64
    }

    /// Adds a packet whose first frame was recorded at `time`.
    pub fn push(&mut self, time: i64, packet: &[Frame]) {
        if packet.is_empty() {
            return;
        }
        let at = frame_at(time);
        if let Some(gap) = self.last_end.map(|end| at - end).filter(|gap| *gap > JUMP) {
            self.gaps += 1;
            self.gap_frames += gap;
        }
        self.missing += self.last_end.map_or(0, |end| at - end);
        self.last_end = Some(at + packet.len() as i64);
        let ahead = at - self.end();
        let mut packet = packet;
        if !self.continues || ahead.abs() > JUMP {
            self.drift = 0.0;
            if ahead > 0 {
                if ahead as usize > KEEP {
                    self.frames.clear();
                    self.first = at;
                } else {
                    self.frames.extend(std::iter::repeat_n([0; 2], ahead as usize));
                }
            } else {
                packet = packet.get((-ahead) as usize..).unwrap_or(&[]);
            }
            self.frames.extend(packet);
            self.continues = !self.frames.is_empty();
        } else {
            self.drift += (ahead as f64 - self.drift) / 16.0;
            // One frame in a packet more or less cannot be heard, and is enough for a clock
            // that is 0.2% wrong.
            if self.drift > TOLERANCE {
                self.frames.push_back(packet[0]);
                self.drift -= 1.0;
            } else if self.drift < -TOLERANCE {
                packet = &packet[1..];
                self.drift += 1.0;
            }
            self.frames.extend(packet);
        }
        let excess = self.frames.len().saturating_sub(KEEP);
        self.frames.drain(..excess);
        self.first += excess as i64;
    }

    /// Adds the frames `from..from + into.len()` to `into`; silence where there are none.
    /// Everything before the end of this range is forgotten.
    pub fn mix(&mut self, from: i64, into: &mut [Frame]) {
        for (i, out) in into.iter_mut().enumerate() {
            let at = from + i as i64 - self.first;
            if let Some(f) = usize::try_from(at).ok().and_then(|at| self.frames.get(at)) {
                *out = [out[0].saturating_add(f[0]), out[1].saturating_add(f[1])];
            }
        }
        let to = from + into.len() as i64;
        // Asked beyond the end: the source is silent, and this silence has been used.
        self.continues &= to <= self.end();
        let gone = (to - self.first).clamp(0, self.frames.len() as i64);
        self.frames.drain(..gone as usize);
        self.first = (self.first + gone).max(to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: usize = 480;

    /// Time of a frame, rounded as Windows would.
    fn time(frame: f64) -> i64 {
        (frame * 1e7 / RATE as f64).round() as i64
    }

    #[test]
    fn silence_where_nothing_played() {
        let mut t = Timeline::default();
        t.push(time(1000.0), &[[5, 6]; PACKET]);
        t.push(time(9000.0), &[[7, 8]; PACKET]);
        let mut out = vec![[0; 2]; 10_000];
        t.mix(0, &mut out);
        assert_eq!((out[999], out[1000], out[1479], out[1480]), ([0, 0], [5, 6], [5, 6], [0, 0]));
        assert_eq!((t.gaps, t.gap_frames), (1, 9000 - 1480));
        assert_eq!((out[8999], out[9000], out[9479], out[9480]), ([0, 0], [7, 8], [7, 8], [0, 0]));
        // What was asked for already does not come back.
        t.push(time(9480.0), &[[9, 9]; PACKET]);
        t.push(time(9960.0), &[[9, 9]; PACKET]);
        let mut out = [[0; 2]; 441];
        t.mix(10_000, &mut out);
        assert_eq!((out[0], out[439], out[440]), ([9, 9], [9, 9], [0, 0]));
    }

    #[test]
    fn sources_are_added_without_overflow() {
        let (mut a, mut b) = (Timeline::default(), Timeline::default());
        a.push(0, &[[30_000, -30_000]; PACKET]);
        b.push(0, &[[10_000, -10_000]; PACKET]);
        let mut out = [[0; 2]; PACKET];
        a.mix(0, &mut out);
        b.mix(0, &mut out);
        assert_eq!(out[100], [i16::MAX, i16::MIN]);
    }

    /// Thirty minutes with a clock that is 0.1% wrong: a mark every second stays in place.
    #[test]
    fn a_wrong_clock_does_not_add_up() {
        for speed in [0.999, 1.0, 1.001] {
            let mut t = Timeline::default();
            let (mut sent, mut asked, mut worst, mut marks) = (0i64, 0i64, 0i64, 0);
            while asked < 30 * 60 * RATE {
                // The card's own count runs at `speed`; the content follows the true time.
                let real = |n: i64| n as f64 / speed;
                let packet: Vec<Frame> = (0..PACKET as i64)
                    .map(|i| {
                        let (now, next) = (real(sent + i) as i64, real(sent + i + 1) as i64);
                        [(now / RATE != next / RATE) as i16 * 1000, 0]
                    })
                    .collect();
                t.push(time(real(sent)), &packet);
                sent += PACKET as i64;
                while asked + 9600 < real(sent) as i64 {
                    let mut out = [[0; 2]; 800];
                    t.mix(asked, &mut out);
                    for (i, _) in out.iter().enumerate().filter(|(_, f)| f[0] != 0) {
                        let at = (asked + i as i64) % RATE;
                        worst = worst.max(at.min(RATE - at));
                        marks += 1;
                    }
                    asked += 800;
                }
            }
            assert!(marks >= 1700, "{speed}: {marks} marks");
            assert!(worst < RATE / 100, "{speed}: {worst} frames off");
        }
    }

    /// Read every 10 ms, 0 to 10 ms after it was mixed, with the stamp ahead by the device's delay.
    #[test]
    fn the_delay_of_the_device_is_taken_out() {
        let run = |delay: &dyn Fn(i64) -> i64| {
            let (mut s, mut worst, mut last) = (Stamps::default(), 0i64, 0);
            for n in 0..2000i64 {
                let mixed = n * 100_000;
                let read = mixed + 100_000 + (n * 7919 % 100) * 1000;
                s.add(mixed + delay(n), read, &[[0; 2]; PACKET], &mut |time, p| {
                    assert_eq!(p.len(), PACKET);
                    // The first seconds after a change of the device may still be wrong.
                    if !(1000..1010).contains(&last) {
                        worst = worst.max((time - last * 100_000).abs());
                    }
                    last += 1;
                });
            }
            assert_eq!(last, 2000, "no packet is lost, and their order stays");
            worst
        };
        // Wired: stamps at most 20 ms ahead stay as they are.
        assert_eq!((run(&|_| 0), run(&|_| 150_000)), (0, 150_000));
        // Wireless, also when the delay changes meanwhile: right to 25 ms.
        assert!(run(&|_| 2_300_000) <= 250_000, "{}", run(&|_| 2_300_000));
        assert!(run(&|n| if n < 1000 { 0 } else { 2_300_000 }) <= 250_000);
    }

    #[test]
    fn memory_stays_limited() {
        let mut t = Timeline::default();
        for i in 0..2000 {
            t.push(time((i * PACKET) as f64), &[[1, 1]; PACKET]);
        }
        t.push(time(1e9), &[[1, 1]; PACKET]);
        assert!(t.frames.len() <= KEEP);
    }
}
