//! Input from the client: the events of the window, each with a sequence number.

use serde::{Deserialize, Serialize};

use crate::{Act, WireError};

/// The widest and tallest resize accepted, in pixels.
const MAX_SIDE: u32 = 16_384;
/// The largest scale factor of a resize accepted.
const MAX_SCALE: f32 = 8.0;
/// The most points a pointer path may carry. A client cuts a path that waits for an ack to its own 32, but sends a path that
/// goes out at once whole, so this bound is above the client's.
pub const MAX_PATH: usize = 256;

/// A mouse button, as `aura_pal::MouseButton`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// One input event, as `aura_pal::WindowEvent` reports it, plus the window's size. Coordinates are in pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    PointerMove { x: f32, y: f32 },
    PointerDown { button: Button, x: f32, y: f32 },
    PointerUp { button: Button, x: f32, y: f32 },
    /// A wheel turn at the pointer (x, y). The position comes with it, as the client need not send every pointer move.
    Wheel { x: f32, y: f32, dx: f32, dy: f32 },
    /// A key going down or up. `virtual_key` is the platform's key code, as `aura_pal` gives it.
    Key { virtual_key: u32, down: bool },
    /// A character typed, after the keyboard layout.
    Char { ch: char },
    Resize { width: u32, height: u32, scale: f32 },
    /// A choice made in a `<select>` the client opened itself: option `index` of the select `select`, with its `value`. The
    /// server runs it only if the last frame it drew has that option with that value. The pointer (x, y) comes with it, as for
    /// a press. Last in the enum, so the earlier events keep their numbers on the wire.
    Choose { select: u64, index: u32, value: String, x: f32, y: f32 },
    /// A pointer that moved across boxes that take pointer handlers, to (x, y). The points in `via` come first, in order, each
    /// inside a box the path crossed, so that the server runs the enter and leave of every box on the way. Last in the enum,
    /// so the earlier events keep their numbers on the wire.
    PointerPath { x: f32, y: f32, via: Vec<(f32, f32)> },
    /// The offset a client has moved the scroll view `id` to, on its own, so that the server's view of it agrees with the
    /// client's before a press that depends on where the content is. Last in the enum, so the earlier events keep their
    /// numbers on the wire.
    Scroll { id: String, offset: f32 },
}

/// An event with its sequence number. The client numbers them from 1, and never reuses a number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputEvent {
    pub seq: u64,
    pub event: Event,
}

/// Server side, one per connection: decides which input events and acts to run. A number that is not above the last one run is a
/// repeat (the client resends what it has not seen acknowledged), and it is ignored.
#[derive(Debug, Default)]
pub struct InputGate {
    last: u64,
}

/// Checks a window size and scale factor: each side from 1 to 16384 pixels, and a finite scale above 0 up to 8. The
/// client's `Hello` and its resizes both pass through here.
pub fn check_resize(width: u32, height: u32, scale: f32) -> Result<(), WireError> {
    let sides_ok = (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height);
    if !sides_ok || !(scale.is_finite() && scale > 0.0 && scale <= MAX_SCALE) {
        return Err(WireError::BadResize { width, height, scale });
    }
    Ok(())
}

/// Checks the values of a pointer event against what a client may send: a path carries at most `MAX_PATH` points, and every
/// coordinate and wheel delta is a finite number.
fn check_pointer(event: &Event) -> Result<(), WireError> {
    if let Event::PointerPath { via, .. } = event {
        if via.len() > MAX_PATH {
            return Err(WireError::Codec(format!("a pointer path of {} points is over the {MAX_PATH} point limit", via.len())));
        }
    }
    let point = |x: &f32, y: &f32| x.is_finite() && y.is_finite();
    let finite = match event {
        Event::PointerMove { x, y } | Event::PointerDown { x, y, .. } | Event::PointerUp { x, y, .. } => point(x, y),
        Event::Choose { x, y, .. } => point(x, y),
        Event::Wheel { x, y, dx, dy } => point(x, y) && dx.is_finite() && dy.is_finite(),
        Event::PointerPath { x, y, via } => point(x, y) && via.iter().all(|(vx, vy)| point(vx, vy)),
        _ => true,
    };
    if !finite {
        return Err(WireError::Codec("a pointer coordinate or wheel delta is not a finite number".to_string()));
    }
    Ok(())
}

impl InputGate {
    /// The highest number run so far, 0 if none. A resumed session tells its client this, so the client resends only what
    /// came after it.
    pub fn last(&self) -> u64 {
        self.last
    }

    /// `Ok(true)` if the event should run, `Ok(false)` if it is a repeat, and an error if a value is out of range. An
    /// event refused for its value does not count as seen.
    pub fn admit(&mut self, input: &InputEvent) -> Result<bool, WireError> {
        if input.seq <= self.last {
            return Ok(false);
        }
        if let Event::Resize { width, height, scale } = input.event {
            check_resize(width, height, scale)?;
        }
        check_pointer(&input.event)?;
        self.last = input.seq;
        Ok(true)
    }

    /// Whether `act` should run: false if it is a repeat. Acts and events share one run of numbers. The values of an act
    /// were checked as it was decoded.
    pub fn admit_act(&mut self, act: &Act) -> bool {
        let new = act.seq > self.last;
        self.last = self.last.max(act.seq);
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode, encode};

    fn input(seq: u64, event: Event) -> InputEvent {
        InputEvent { seq, event }
    }

    #[test]
    fn every_event_round_trips_with_its_sequence_number() {
        let events = [
            Event::PointerMove { x: 1.5, y: -2.0 },
            Event::PointerPath { x: 9.0, y: 8.0, via: vec![(2.0, 1.0), (5.5, 6.25)] },
            Event::PointerDown { button: Button::Left, x: 3.0, y: 4.0 },
            Event::PointerUp { button: Button::Right, x: 0.5, y: 0.25 },
            Event::Wheel { x: 3.0, y: 4.0, dx: 0.0, dy: -120.0 },
            Event::Key { virtual_key: 0x41, down: true },
            Event::Key { virtual_key: 0x41, down: false },
            Event::Choose { select: 7, index: 2, value: "b".into(), x: 12.0, y: 30.0 },
            Event::Char { ch: 'ç' },
            Event::Resize { width: 1280, height: 720, scale: 1.25 },
            Event::Scroll { id: "list".into(), offset: 40.5 },
        ];
        for (i, event) in events.into_iter().enumerate() {
            let sent = input(i as u64 + 1, event);
            let back: InputEvent = decode(&encode(&sent).unwrap()).unwrap();
            assert_eq!(back, sent);
        }
    }

    #[test]
    fn a_repeated_or_older_number_is_ignored() {
        let mut gate = InputGate::default();
        assert_eq!(gate.admit(&input(1, Event::Char { ch: 'a' })), Ok(true));
        assert_eq!(gate.admit(&input(1, Event::Char { ch: 'a' })), Ok(false), "a repeat is ignored");
        assert_eq!(gate.admit(&input(3, Event::Char { ch: 'b' })), Ok(true), "a skipped number still runs");
        assert_eq!(gate.admit(&input(2, Event::Char { ch: 'c' })), Ok(false), "an older number is ignored");
        assert_eq!(gate.admit(&input(3, Event::Char { ch: 'd' })), Ok(false), "a repeat after a skip is ignored");
        assert_eq!(gate.admit(&input(0, Event::Char { ch: 'e' })), Ok(false), "numbers start at 1");
    }

    #[test]
    fn acts_and_events_share_their_numbers() {
        use crate::tree::{ActKind, Target};
        let act = |seq| Act { target: Target(1), frame: 1, seq, kind: ActKind::Choose { index: 0, value: String::new() } };
        let mut gate = InputGate::default();
        assert_eq!(gate.admit(&input(1, Event::Char { ch: 'a' })), Ok(true));
        assert!(!gate.admit_act(&act(1)), "an event had that number");
        assert!(gate.admit_act(&act(2)));
        assert!(!gate.admit_act(&act(2)), "a repeat is ignored");
        assert_eq!(gate.admit(&input(2, Event::Char { ch: 'b' })), Ok(false), "an act had that number");
        assert_eq!(gate.last(), 2);
    }

    #[test]
    fn a_resize_out_of_range_is_refused_and_does_not_count_as_seen() {
        let mut gate = InputGate::default();
        let bad = [
            Event::Resize { width: 0, height: 720, scale: 1.0 },
            Event::Resize { width: 1280, height: MAX_SIDE + 1, scale: 1.0 },
            Event::Resize { width: 1280, height: 720, scale: 0.0 },
            Event::Resize { width: 1280, height: 720, scale: f32::NAN },
            Event::Resize { width: 1280, height: 720, scale: 9.0 },
        ];
        for event in bad {
            assert!(matches!(gate.admit(&input(1, event)), Err(WireError::BadResize { .. })));
        }
        // Number 1 was never run, so a valid event with it runs.
        assert_eq!(gate.admit(&input(1, Event::Resize { width: 800, height: 600, scale: 2.0 })), Ok(true));
    }

    #[test]
    fn a_pointer_path_over_the_limit_is_refused_and_does_not_count_as_seen() {
        let mut gate = InputGate::default();
        let over = Event::PointerPath { x: 2.0, y: 2.0, via: vec![(1.0, 1.0); MAX_PATH + 1] };
        assert!(matches!(gate.admit(&input(1, over)), Err(WireError::Codec(_))), "a path longer than the limit is refused");
        let at_limit = Event::PointerPath { x: 2.0, y: 2.0, via: vec![(1.0, 1.0); MAX_PATH] };
        assert_eq!(gate.admit(&input(1, at_limit)), Ok(true), "a path at the limit is admitted, and number 1 was not used up by the refusal");
    }

    #[test]
    fn a_pointer_value_that_is_not_finite_is_refused_and_does_not_count_as_seen() {
        let mut gate = InputGate::default();
        let bad = [
            Event::PointerMove { x: f32::NAN, y: 1.0 },
            Event::PointerDown { button: Button::Left, x: 1.0, y: f32::INFINITY },
            Event::PointerUp { button: Button::Right, x: f32::NEG_INFINITY, y: 1.0 },
            Event::Wheel { x: 1.0, y: 1.0, dx: 0.0, dy: f32::NAN },
            Event::Wheel { x: f32::INFINITY, y: 1.0, dx: 0.0, dy: 120.0 },
            Event::Choose { select: 7, index: 0, value: "a".into(), x: f32::NAN, y: 1.0 },
            Event::PointerPath { x: 1.0, y: 1.0, via: vec![(2.0, 2.0), (f32::NAN, 3.0)] },
            Event::PointerPath { x: f32::INFINITY, y: 1.0, via: vec![] },
        ];
        for event in bad {
            assert!(matches!(gate.admit(&input(1, event.clone())), Err(WireError::Codec(_))), "refused: {event:?}");
        }
        // Number 1 was never run, so a finite event with it runs.
        assert_eq!(gate.admit(&input(1, Event::PointerMove { x: -3.0, y: 4.5 })), Ok(true));
    }

    #[test]
    fn a_resize_read_from_the_wire_is_checked_when_admitted() {
        let wire = encode(&input(1, Event::Resize { width: 0, height: 600, scale: 1.0 })).unwrap();
        let received: InputEvent = decode(&wire).unwrap();
        assert!(matches!(InputGate::default().admit(&received), Err(WireError::BadResize { width: 0, .. })));
    }
}
