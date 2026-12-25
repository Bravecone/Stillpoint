//! Estimates how many pictures Windows handed over too late to be recorded.
//!
//! A moment without a new picture is usually no fault: nothing changed on the screen. It is
//! suspicious only if a picture arrives afterwards that had been put together well before that
//! moment. What Windows never hands over, or what a slowed-down program never draws, stays
//! invisible here, and the time of handing over is measured in this process. So this is an
//! estimate: it is written down, never used for a warning.

use std::collections::VecDeque;

/// A picture handed over: when Windows had composed it, and when it arrived.
pub(crate) type Arrival = (i64, i64);

pub(crate) struct LateFrames {
    /// Handing over normally takes less than this.
    normal: i64,
    /// Recent moments without a new picture, oldest first.
    without: VecDeque<i64>,
    /// The recorder itself was held up until then, so earlier pictures say nothing about Windows.
    held_up_until: i64,
    pub count: u64,
}

impl LateFrames {
    const REMEMBERED: usize = 240;

    /// `refresh` is the time between two refreshes of the screen.
    pub fn new(refresh: i64) -> Self {
        Self { normal: 2 * refresh, without: VecDeque::with_capacity(Self::REMEMBERED), held_up_until: i64::MIN, count: 0 }
    }

    pub fn is_late(&self, (composed, arrived): Arrival) -> bool {
        arrived - composed > self.normal
    }

    pub fn nothing_new(&mut self, at: i64) {
        if self.without.len() == Self::REMEMBERED {
            self.without.pop_front();
        }
        self.without.push_back(at);
    }

    pub fn arrived(&mut self, late: impl Iterator<Item = Arrival>) {
        for (composed, arrived) in late.filter(|l| l.0 >= self.held_up_until) {
            let before = self.without.len();
            self.without.retain(|at| !(composed + self.normal..arrived).contains(at));
            self.count += (before - self.without.len()) as u64;
        }
    }

    /// The recorder paused or was held up until `at`.
    pub fn held_up(&mut self, at: i64) {
        self.held_up_until = at;
        self.without.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 10_000;

    #[test]
    fn an_unchanged_screen_is_no_fault() {
        let mut l = LateFrames::new(6 * MS);
        for i in 0..1000 {
            l.nothing_new(i * 16 * MS);
        }
        // The next change is handed over at the usual speed.
        let change = (16_000 * MS, 16_005 * MS);
        assert!(!l.is_late(change));
        l.arrived([change].into_iter());
        assert_eq!(l.count, 0);
        assert_eq!(l.without.len(), LateFrames::REMEMBERED);
    }

    #[test]
    fn a_late_picture_counts_each_missed_moment_once() {
        let mut l = LateFrames::new(6 * MS);
        for at in [100, 116, 132, 148, 164] {
            l.nothing_new(at * MS);
        }
        // Composed at 110 ms: missing at 132 and 148, not yet expected at 116, there at 164.
        let late = (110 * MS, 160 * MS);
        assert!(l.is_late(late));
        l.arrived([late, late].into_iter());
        assert_eq!(l.count, 2);
    }

    #[test]
    fn a_delay_of_the_recorder_is_not_blamed_on_windows() {
        let mut l = LateFrames::new(6 * MS);
        l.nothing_new(100 * MS);
        l.held_up(1100 * MS);
        l.nothing_new(1101 * MS);
        // Composed during the standstill, handled after it.
        l.arrived([(500 * MS, 1102 * MS)].into_iter());
        assert_eq!(l.count, 0);
    }
}
