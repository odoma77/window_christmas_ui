//! Turning the pages of the opened folder with a laptop touchpad.
//!
//! A two-finger horizontal swipe arrives as horizontal wheel messages in small steps. The pages
//! follow the fingers while they move, and when the messages stop the folder settles on the
//! nearest page: the next one once the swipe went far enough, else back. A mouse wheel moves in
//! whole notches instead and turns one page per notch (handled by the window).

/// Wheel delta of one notch of a mouse wheel.
pub const NOTCH: i32 = 120;
/// Touchpad travel (wheel units) that moves the pages by one whole page.
const UNITS_PER_PAGE: f32 = 1300.0;
/// Share of a page a swipe must travel to turn it.
const TURN_SHARE: f32 = 0.28;

/// A mouse wheel (or tilt wheel) moves in whole notches; a precision touchpad in small steps.
pub fn is_touchpad(delta: i32) -> bool {
    delta % NOTCH != 0
}

/// A touchpad swipe in progress.
#[derive(Debug, Default)]
pub struct TouchpadSwipe {
    /// Travel so far, in pages (forward positive), while a swipe is in progress.
    travel: Option<f32>,
}

impl TouchpadSwipe {
    pub fn is_active(&self) -> bool {
        self.travel.is_some()
    }

    /// Adds wheel travel (forward positive); a swipe moves at most one page.
    pub fn add(&mut self, forward: i32) {
        let travel = self.travel.unwrap_or_default() + forward as f32 / UNITS_PER_PAGE;
        self.travel = Some(travel.clamp(-1.0, 1.0));
    }

    /// Travel so far, in pages.
    pub fn travel(&self) -> f32 {
        self.travel.unwrap_or_default()
    }

    /// Ends the swipe: the page to settle on.
    pub fn finish(&mut self, page: usize, pages: usize) -> usize {
        let travel = self.travel.take().unwrap_or_default();
        let last = pages.saturating_sub(1);
        if travel >= TURN_SHARE {
            (page + 1).min(last)
        } else if travel <= -TURN_SHARE {
            page.saturating_sub(1)
        } else {
            page.min(last)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swipe(steps: &[i32], page: usize, pages: usize) -> usize {
        let mut swipe = TouchpadSwipe::default();
        for step in steps {
            swipe.add(*step);
        }
        swipe.finish(page, pages)
    }

    #[test]
    fn wheel_notches_are_not_a_touchpad() {
        assert!(!is_touchpad(120));
        assert!(!is_touchpad(-240));
        assert!(is_touchpad(17));
        assert!(is_touchpad(-45));
    }

    #[test]
    fn a_long_enough_swipe_turns_one_page() {
        assert_eq!(swipe(&[40; 10], 0, 3), 1); // 400 units
        assert_eq!(swipe(&[-40; 10], 2, 3), 1);
        // however long, one page per swipe
        assert_eq!(swipe(&[60; 60], 0, 3), 1);
    }

    #[test]
    fn a_short_swipe_settles_back() {
        assert_eq!(swipe(&[30, 30], 1, 3), 1);
        assert_eq!(swipe(&[40; 6], 1, 3), 1); // 240 units: turned a page before, not any more
        assert_eq!(swipe(&[40, 40, 40, -100], 1, 3), 1);
    }

    #[test]
    fn no_page_past_the_ends() {
        assert_eq!(swipe(&[50; 10], 2, 3), 2);
        assert_eq!(swipe(&[-50; 10], 0, 3), 0);
    }

    #[test]
    fn finishing_ends_the_swipe() {
        let mut swipe = TouchpadSwipe::default();
        swipe.add(30);
        assert!(swipe.is_active());
        swipe.finish(0, 2);
        assert!(!swipe.is_active());
        assert_eq!(swipe.travel(), 0.0);
    }
}
