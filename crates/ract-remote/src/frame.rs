//! Frame updates: the difference between two display lists, and the client's copy of the list.

use aura_render::DisplayCommand;
use serde::{Deserialize, Serialize};

use crate::{Cmd, WireError};

/// The change from one display list to the next. The receiver keeps the first `head` commands and the last `tail`
/// commands of the list it holds, and puts `replace` between them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameUpdate {
    /// 1 for the first update of a connection, then one more each time. A receiver takes only the next number.
    pub seq: u64,
    pub head: u32,
    pub tail: u32,
    pub replace: Vec<Cmd>,
}

impl FrameUpdate {
    /// The update that turns `prev` into `next`, numbered `seq`. The common head and tail stay, and only the middle goes.
    pub fn between(seq: u64, prev: &[Cmd], next: &[Cmd]) -> Self {
        let head = prev.iter().zip(next).take_while(|(a, b)| a == b).count();
        // The tail must not overlap the head, so it is searched only in what the head left of the shorter list.
        let room = prev.len().min(next.len()) - head;
        let tail = prev.iter().rev().zip(next.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
        FrameUpdate {
            seq,
            head: u32::try_from(head).expect("a display list has at most u32::MAX commands"),
            tail: u32::try_from(tail).expect("a display list has at most u32::MAX commands"),
            replace: next[head..next.len() - tail].to_vec(),
        }
    }

    /// The list this update makes from `prev`. A head and tail that do not fit in `prev` are an error.
    pub fn apply_to(&self, prev: &[Cmd]) -> Result<Vec<Cmd>, WireError> {
        let (head, tail) = (self.head as usize, self.tail as usize);
        let fits = head.checked_add(tail).is_some_and(|kept| kept <= prev.len());
        if !fits {
            return Err(WireError::OutOfRange { head: self.head, tail: self.tail, previous: prev.len() });
        }
        let mut next = Vec::with_capacity(head + self.replace.len() + tail);
        next.extend_from_slice(&prev[..head]);
        next.extend_from_slice(&self.replace);
        next.extend_from_slice(&prev[prev.len() - tail..]);
        Ok(next)
    }
}

/// Server side, one per connection: diffs each display list against the one the client holds.
#[derive(Debug, Default)]
pub struct FrameSender {
    seq: u64,
    last: Vec<Cmd>,
}

impl FrameSender {
    /// The update that brings the client from the last list sent to `list`. Every call numbers an update, even one that
    /// changes nothing, so that the client never sees a gap.
    pub fn update(&mut self, list: &[DisplayCommand]) -> FrameUpdate {
        let next: Vec<Cmd> = list.iter().map(Cmd::from_display).collect();
        self.seq += 1;
        let update = FrameUpdate::between(self.seq, &self.last, &next);
        self.last = next;
        update
    }
}

/// Client side: the display list, rebuilt from the updates applied so far.
#[derive(Debug, Default)]
pub struct Screen {
    seq: u64,
    commands: Vec<Cmd>,
}

impl Screen {
    /// The list to draw.
    pub fn commands(&self) -> &[Cmd] {
        &self.commands
    }

    /// Applies an update and returns the new list. An update that is not the next in sequence is refused, and so is one
    /// whose head and tail do not fit the list. A refused update changes nothing.
    pub fn apply(&mut self, update: &FrameUpdate) -> Result<&[Cmd], WireError> {
        let expected = self.seq.saturating_add(1);
        if update.seq != expected {
            return Err(WireError::OutOfOrder { expected, got: update.seq });
        }
        self.commands = update.apply_to(&self.commands)?;
        self.seq = expected;
        Ok(&self.commands)
    }
}

#[cfg(test)]
mod tests {
    use aura_layout::{ComputedRect, Style};

    use super::*;
    use crate::{decode, encode, ServerMsg};

    fn rect(x: f32) -> ComputedRect {
        ComputedRect { x, y: 0.0, width: 1.0, height: 1.0 }
    }

    fn clip(x: f32) -> Cmd {
        Cmd::PushClip { rect: rect(x).into() }
    }

    fn quad(x: f32) -> Cmd {
        Cmd::Quad { rect: rect(x).into(), style: Style::default() }
    }

    /// Sends `prev` as a full list and then `next` as a diff, both through the wire format, and checks that the screen
    /// ends up showing `next`. Returns the diff so a test can look at its size.
    fn round_trip(prev: &[Cmd], next: &[Cmd]) -> FrameUpdate {
        let mut screen = Screen::default();
        let bytes = encode(&ServerMsg::Frame(FrameUpdate::between(1, &[], prev))).unwrap();
        let ServerMsg::Frame(first) = decode(&bytes).unwrap() else { panic!("expected a frame") };
        assert_eq!(screen.apply(&first).unwrap(), prev);

        let bytes = encode(&ServerMsg::Frame(FrameUpdate::between(2, prev, next))).unwrap();
        let ServerMsg::Frame(update) = decode(&bytes).unwrap() else { panic!("expected a frame") };
        assert_eq!(screen.apply(&update).unwrap(), next);
        update
    }

    #[test]
    fn an_unchanged_list_is_an_empty_diff() {
        let list = [clip(1.0), quad(2.0), Cmd::PopClip];
        let update = round_trip(&list, &list);
        assert_eq!((update.head, update.tail), (3, 0));
        assert!(update.replace.is_empty());
    }

    #[test]
    fn only_the_changed_middle_is_sent() {
        let prev = [clip(1.0), quad(2.0), quad(3.0), Cmd::PopClip];
        let next = [clip(1.0), quad(9.0), quad(3.0), Cmd::PopClip];
        let update = round_trip(&prev, &next);
        assert_eq!((update.head, update.tail), (1, 2));
        assert_eq!(update.replace, vec![quad(9.0)]);
    }

    #[test]
    fn a_list_that_grows_sends_the_new_middle() {
        let prev = [clip(1.0), Cmd::PopClip];
        let next = [clip(1.0), quad(2.0), quad(3.0), Cmd::PopClip];
        let update = round_trip(&prev, &next);
        assert_eq!((update.head, update.tail), (1, 1));
        assert_eq!(update.replace, vec![quad(2.0), quad(3.0)]);
    }

    #[test]
    fn a_list_that_shrinks_drops_the_middle() {
        let prev = [clip(1.0), quad(2.0), quad(3.0), Cmd::PopClip];
        let next = [clip(1.0), Cmd::PopClip];
        let update = round_trip(&prev, &next);
        assert_eq!((update.head, update.tail), (1, 1));
        assert!(update.replace.is_empty());
    }

    #[test]
    fn empty_lists_both_ways() {
        let list = [quad(1.0), Cmd::PopClip];
        assert!(round_trip(&[], &[]).replace.is_empty());
        assert_eq!(round_trip(&[], &list).replace, list.to_vec());
        assert!(round_trip(&list, &[]).replace.is_empty());
    }

    #[test]
    fn repeated_commands_do_not_overlap_the_head_and_tail() {
        // Head and tail both want the same commands here; the diff must not count one command twice.
        let three = [quad(1.0), quad(1.0), quad(1.0)];
        let two = [quad(1.0), quad(1.0)];
        let update = FrameUpdate::between(1, &three, &two);
        assert_eq!((update.head, update.tail), (2, 0));
        assert!(update.replace.is_empty());
        round_trip(&three, &two);
        round_trip(&two, &three);
    }

    #[test]
    fn an_update_out_of_sequence_is_refused_and_changes_nothing() {
        let mut screen = Screen::default();
        let list = [clip(1.0)];
        screen.apply(&FrameUpdate::between(1, &[], &list)).unwrap();

        let repeat = FrameUpdate::between(1, &[], &[quad(5.0)]);
        assert_eq!(screen.apply(&repeat), Err(WireError::OutOfOrder { expected: 2, got: 1 }));
        let skip = FrameUpdate::between(3, &list, &[quad(5.0)]);
        assert_eq!(screen.apply(&skip), Err(WireError::OutOfOrder { expected: 2, got: 3 }));
        assert_eq!(screen.commands(), &list[..]);

        // Number 2 is still the next one, so it applies.
        let next = screen.apply(&FrameUpdate::between(2, &list, &[quad(5.0)])).unwrap();
        assert_eq!(next, &[quad(5.0)][..]);
    }

    #[test]
    fn an_update_that_does_not_fit_the_list_is_refused_and_changes_nothing() {
        let mut screen = Screen::default();
        let list = [clip(1.0), quad(2.0)];
        screen.apply(&FrameUpdate::between(1, &[], &list)).unwrap();

        let head_too_long = FrameUpdate { seq: 2, head: 3, tail: 0, replace: vec![] };
        assert_eq!(screen.apply(&head_too_long), Err(WireError::OutOfRange { head: 3, tail: 0, previous: 2 }));
        // Head and tail each fit on their own but overlap.
        let overlap = FrameUpdate { seq: 2, head: 2, tail: 1, replace: vec![] };
        assert_eq!(screen.apply(&overlap), Err(WireError::OutOfRange { head: 2, tail: 1, previous: 2 }));
        let huge = FrameUpdate { seq: 2, head: u32::MAX, tail: u32::MAX, replace: vec![] };
        assert!(matches!(screen.apply(&huge), Err(WireError::OutOfRange { .. })));
        assert_eq!(screen.commands(), &list[..]);

        // Still at number 1, so the next update applies to the unchanged list.
        let ok = FrameUpdate { seq: 2, head: 2, tail: 0, replace: vec![Cmd::PopClip] };
        assert_eq!(screen.apply(&ok).unwrap().len(), 3);
    }

    #[test]
    fn a_sender_and_a_screen_follow_a_changing_display_list() {
        let rect = |x| ComputedRect { x, y: 0.0, width: 5.0, height: 5.0 };
        let lists = [
            vec![DisplayCommand::PushClip(rect(0.0)), DisplayCommand::PopClip],
            vec![
                DisplayCommand::PushClip(rect(0.0)),
                DisplayCommand::PushClip(rect(1.0)),
                DisplayCommand::PopClip,
                DisplayCommand::PopClip,
            ],
            vec![DisplayCommand::PushClip(rect(0.0)), DisplayCommand::PopClip],
            vec![],
        ];
        let mut sender = FrameSender::default();
        let mut screen = Screen::default();
        for (i, list) in lists.iter().enumerate() {
            let update = sender.update(list);
            assert_eq!(update.seq, i as u64 + 1);
            let bytes = encode(&ServerMsg::Frame(update)).unwrap();
            let ServerMsg::Frame(update) = decode(&bytes).unwrap() else { panic!("expected a frame") };
            let expected: Vec<Cmd> = list.iter().map(Cmd::from_display).collect();
            assert_eq!(screen.apply(&update).unwrap(), &expected[..]);
        }
    }
}
