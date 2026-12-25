//! Which parts of a recording are kept. Nothing is cut out of the file itself: the editor plays
//! and exports only the kept parts. Times are in 100 ns from the start of the recording.

/// Anything shorter is no picture any more, only a flicker left between two cuts.
pub const SHORTEST: i64 = 400_000;

/// A part of the recording; `to` is no longer in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Span {
    pub from: i64,
    pub to: i64,
}

impl Span {
    pub fn length(self) -> i64 {
        self.to - self.from
    }

    pub fn contains(self, time: i64) -> bool {
        self.from <= time && time < self.to
    }

    pub fn touches(self, other: Self) -> bool {
        self.from < other.to && other.from < self.to
    }
}

/// The kept parts, in order, apart from each other, and never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    length: i64,
    spans: Vec<Span>,
}

impl Kept {
    /// All of a recording of this length.
    pub fn all(length: i64) -> Self {
        let length = length.max(1);
        Self { length, spans: vec![Span { from: 0, to: length }] }
    }

    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// Length of the recording itself.
    pub fn source_length(&self) -> i64 {
        self.length
    }

    /// Length of what is kept.
    pub fn length(&self) -> i64 {
        self.spans.iter().map(|s| s.length()).sum()
    }

    pub fn is_all(&self) -> bool {
        self.spans == [Span { from: 0, to: self.length }]
    }

    /// Takes this part out. False if that changes nothing or would leave nothing.
    pub fn cut(&mut self, from: i64, to: i64) -> bool {
        if from >= to {
            return false;
        }
        let parts = |s: &Span| [Span { from: s.from, to: s.to.min(from) }, Span { from: s.from.max(to), to: s.to }];
        let left = self.spans.iter().flat_map(|s| if s.to <= from || s.from >= to { [*s, Span { from: 0, to: 0 }] } else { parts(s) });
        self.replace(left.collect())
    }

    /// Keeps nothing outside this part; what was already cut out inside it stays out.
    pub fn trim(&mut self, from: i64, to: i64) -> bool {
        let inside = self.spans.iter().map(|s| Span { from: s.from.max(from), to: s.to.min(to) });
        self.replace(inside.collect())
    }

    /// Where the first part begins and the last one ends.
    pub fn ends(&self) -> (i64, i64) {
        (self.spans[0].from, self.spans[self.spans.len() - 1].to)
    }

    /// Moves the outer ends, inwards or outwards. What was cut out between them stays out.
    pub fn set_ends(&mut self, from: i64, to: i64) -> bool {
        let mut next = self.clone();
        let (a, b) = self.ends();
        next.restore(from, a);
        next.restore(b, to);
        next.trim(from, to);
        let changed = next != *self;
        *self = next;
        changed
    }

    /// Takes a part back in.
    pub fn restore(&mut self, from: i64, to: i64) -> bool {
        let (from, to) = (from.max(0), to.min(self.length));
        if from >= to {
            return false;
        }
        let mut all = self.spans.clone();
        all.push(Span { from, to });
        all.sort_by_key(|s| s.from);
        let mut joined: Vec<Span> = Vec::new();
        for s in all {
            match joined.last_mut() {
                Some(last) if s.from <= last.to => last.to = last.to.max(s.to),
                _ => joined.push(s),
            }
        }
        self.replace(joined)
    }

    fn replace(&mut self, mut spans: Vec<Span>) -> bool {
        // A part that was this short before the change is the recording itself; it may stay.
        spans.retain(|s| s.length() >= SHORTEST.min(self.length));
        if spans.is_empty() || spans == self.spans {
            return false;
        }
        self.spans = spans;
        true
    }

    /// Where a moment of the recording is in the result; `None` if it is cut out.
    pub fn to_result(&self, source: i64) -> Option<i64> {
        let mut before = 0;
        for s in &self.spans {
            if source < s.from {
                return None;
            }
            if source < s.to {
                return Some(before + source - s.from);
            }
            before += s.length();
        }
        None
    }

    /// The moment of the recording shown at this time of the result, at most its last one.
    pub fn to_source(&self, result: i64) -> i64 {
        let mut left = result.max(0);
        for s in &self.spans {
            if left < s.length() {
                return s.from + left;
            }
            left -= s.length();
        }
        self.spans.last().map_or(0, |s| s.to - 1)
    }

    /// The moment of the recording shown `later` after this one in the result. A stretch that is
    /// cut out does not count; the end of the recording is never passed.
    pub fn after(&self, source: i64, later: i64) -> i64 {
        let Some(at) = self.next(source).and_then(|t| self.to_result(t)) else { return self.length };
        if at + later >= self.length() { self.ends().1 } else { self.to_source(at + later) }
    }

    /// How much of this stretch is in the result.
    pub fn within(&self, part: Span) -> i64 {
        self.spans.iter().map(|s| (s.to.min(part.to) - s.from.max(part.from)).max(0)).sum()
    }

    /// This moment, or the next one that is kept. `None` after the end.
    pub fn next(&self, source: i64) -> Option<i64> {
        self.spans.iter().find(|s| source < s.to).map(|s| source.max(s.from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 10_000_000;

    fn seconds(k: &Kept) -> Vec<(i64, i64)> {
        k.spans().iter().map(|s| (s.from / S, s.to / S)).collect()
    }

    #[test]
    fn cutting_trimming_and_taking_back() {
        let mut k = Kept::all(10 * S);
        assert!(k.is_all() && k.cut(2 * S, 4 * S) && k.cut(6 * S, 7 * S));
        assert_eq!((seconds(&k), k.length() / S), (vec![(0, 2), (4, 6), (7, 10)], 7));
        assert!(!k.cut(2 * S, 4 * S), "already out");
        assert!(k.cut(S, 5 * S), "across a gap");
        assert_eq!(seconds(&k), [(0, 1), (5, 6), (7, 10)]);
        assert!(k.trim(0, 9 * S) && !k.trim(-S, 20 * S));
        assert_eq!(seconds(&k), [(0, 1), (5, 6), (7, 9)]);
        let mut ends = k.clone();
        assert!(ends.set_ends(3 * S, 10 * S) && !ends.set_ends(5 * S, 12 * S));
        assert_eq!(seconds(&ends), [(5, 6), (7, 10)], "the start falls on the next kept part");
        assert!(ends.set_ends(2 * S, 8 * S));
        assert_eq!((seconds(&ends), ends.ends()), (vec![(2, 6), (7, 8)], (2 * S, 8 * S)));
        assert!(k.restore(6 * S, 7 * S));
        assert_eq!(seconds(&k), [(0, 1), (5, 9)]);
        assert!(k.restore(-S, 20 * S) && k.is_all());
    }

    #[test]
    fn something_always_stays_and_no_flicker_does() {
        let mut k = Kept::all(10 * S);
        assert!(!k.cut(0, 10 * S) && !k.cut(-S, 20 * S) && !k.trim(12 * S, 13 * S) && !k.cut(5 * S, 5 * S) && !k.cut(6 * S, 5 * S));
        assert!(k.is_all());
        assert!(k.cut(2 * S, 4 * S) && k.cut(4 * S + SHORTEST / 2, 6 * S));
        assert_eq!(seconds(&k), [(0, 2), (6, 10)], "20 ms between two cuts are dropped");
        // A recording of one picture can still be opened.
        let mut one = Kept::all(SHORTEST / 4);
        assert!(!one.cut(0, S) && one.is_all());
    }

    #[test]
    fn times_match_in_both_directions() {
        let mut k = Kept::all(10 * S);
        k.cut(0, S);
        k.cut(3 * S, 5 * S);
        assert_eq!([0, S, 2 * S, 3 * S, 4 * S, 5 * S, 10 * S].map(|t| k.to_result(t)), [None, Some(0), Some(S), None, None, Some(2 * S), None]);
        for t in (0..k.length()).step_by(777_777) {
            assert_eq!(k.to_result(k.to_source(t)), Some(t));
        }
        assert_eq!((k.to_source(-5), k.to_source(99 * S)), (S, 10 * S - 1));
        assert_eq!([0, 2 * S, 3 * S, 10 * S].map(|t| k.next(t)), [Some(S), Some(2 * S), Some(5 * S), None]);
        assert_eq!([0, 2 * S, 9 * S, 10 * S].map(|t| k.after(t, 2 * S) / S), [5, 6, 10, 10], "3 to 5 is cut out");
        assert_eq!(k.within(Span { from: 2 * S, to: 6 * S }), 2 * S);
    }
}
