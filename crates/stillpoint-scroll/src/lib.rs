//! Scrolling capture: turns many pictures of a scrolled area into one tall picture.
//!
//! - [`stitch`] finds out how far the content moved between two pictures and joins them. If the
//!   pictures do not prove the distance, it says so; it never guesses.
//! - [`run`] scrolls and collects pictures until the end, or follows somebody who scrolls by hand.
//! - [`spool`] writes the finished rows into a PNG file at once.
//!
//! Nothing here knows Windows: taking pictures and scrolling is behind the trait [`run::Page`], so
//! everything can be tested with invented pages.

pub mod run;
pub mod spool;
pub mod stitch;

/// Where a picture ends at the latest: 60,000 rows or 120 megapixels.
pub fn most_rows(width: usize) -> usize {
    60_000.min(120_000_000 / width.max(1))
}
