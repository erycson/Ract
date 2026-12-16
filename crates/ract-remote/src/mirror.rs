//! The client's copy of what the server sends: fonts to register, the images, and the display list to draw.

use aura_render::DisplayCommand;

use crate::{Screen, ImageStore, ServerMsg, WireError};

/// Client side, one per connection. `apply` takes each message the server sends, in order. Fonts and the sans family are
/// queued until the renderer takes them (`take_fonts`, `take_sans`), and `display` is the list to draw.
#[derive(Debug, Default)]
pub struct Mirror {
    images: ImageStore,
    screen: Screen,
    display: Vec<DisplayCommand>,
    fonts: Vec<Vec<u8>>,
    /// Font files this client has received and queued for registration, on every connection so far.
    fonts_total: usize,
    /// Font files of a resumed session that the client already has, to be skipped as the server replays them.
    fonts_to_skip: usize,
    sans: Option<String>,
    frame_changed: bool,
}

impl Mirror {
    /// Starts a connection. A resumed session replays its fonts from the first, so the ones already registered are skipped,
    /// and its images and frames start again from nothing. The last frame stays on screen until the first new one arrives.
    pub fn begin(&mut self, resumed: bool) {
        self.images.clear();
        self.screen = Screen::default();
        self.fonts_to_skip = if resumed { self.fonts_total } else { 0 };
    }

    /// Applies one message. A message that is not valid for this connection is an error and changes nothing. The welcome
    /// that starts a connection is read by the client, so it does nothing here.
    pub fn apply(&mut self, msg: ServerMsg) -> Result<(), WireError> {
        match msg {
            ServerMsg::Welcome { .. } => Ok(()),
            ServerMsg::Image(image) => self.images.insert(image),
            ServerMsg::Frame(update) => {
                let commands = self.screen.apply(&update)?;
                self.display = commands.iter().filter_map(|cmd| cmd.to_display(&self.images)).collect();
                self.frame_changed = true;
                Ok(())
            }
            ServerMsg::Font { data } => {
                if self.fonts_to_skip > 0 {
                    self.fonts_to_skip -= 1;
                } else {
                    self.fonts.push(data);
                    self.fonts_total += 1;
                }
                Ok(())
            }
            ServerMsg::Sans { family } => {
                self.sans = Some(family);
                Ok(())
            }
        }
    }

    /// The font files received since the last call, in the order the server sent them.
    pub fn take_fonts(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.fonts)
    }

    /// The sans family received since the last call, if it changed.
    pub fn take_sans(&mut self) -> Option<String> {
        self.sans.take()
    }

    /// Whether a frame arrived since the last call. The window redraws when it has.
    pub fn take_frame_changed(&mut self) -> bool {
        std::mem::take(&mut self.frame_changed)
    }

    /// The display list to draw: the last frame, with any image left out that the connection has no pixels for.
    pub fn display(&self) -> &[DisplayCommand] {
        &self.display
    }
}

#[cfg(test)]
mod tests {
    use aura_layout::ComputedRect;

    use super::*;
    use crate::{FrameSender, FrameUpdate, ImageSender};

    fn clip(x: f32) -> DisplayCommand {
        DisplayCommand::PushClip(ComputedRect { x, y: 0.0, width: 1.0, height: 1.0 })
    }

    #[test]
    fn fonts_and_sans_are_queued_once_in_order() {
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Font { data: vec![1] }).unwrap();
        mirror.apply(ServerMsg::Font { data: vec![2, 2] }).unwrap();
        mirror.apply(ServerMsg::Sans { family: "Inter".into() }).unwrap();
        assert_eq!(mirror.take_fonts(), vec![vec![1], vec![2, 2]]);
        assert!(mirror.take_fonts().is_empty(), "taken once");
        assert_eq!(mirror.take_sans().as_deref(), Some("Inter"));
        assert_eq!(mirror.take_sans(), None);
    }

    #[test]
    fn a_frame_becomes_the_display_list_and_marks_a_change() {
        let mut mirror = Mirror::default();
        let list = [clip(1.0), DisplayCommand::PopClip];
        let update = FrameSender::default().update(&list);
        mirror.apply(ServerMsg::Frame(update)).unwrap();
        assert_eq!(mirror.display().len(), 2);
        assert!(mirror.take_frame_changed());
        assert!(!mirror.take_frame_changed(), "the change is taken once");
    }

    #[test]
    fn an_image_is_drawn_once_its_pixels_have_arrived() {
        let image = DisplayCommand::Image {
            rect: ComputedRect { x: 0.0, y: 0.0, width: 2.0, height: 2.0 },
            key: 7,
            rgba: std::sync::Arc::new(vec![3u8; 16]),
            width: 2,
            height: 2,
            border_radius: 0.0,
            opacity: 1.0,
        };
        let list = [image];
        let pixels = ImageSender::default().take_new(&list).remove(0);
        let update = FrameSender::default().update(&list);

        // A frame before the pixels is drawn without the image, and does not panic.
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(update.clone())).unwrap();
        assert!(mirror.display().is_empty());

        // The pixels arrive, and the next frame draws the image.
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Image(pixels)).unwrap();
        mirror.apply(ServerMsg::Frame(update)).unwrap();
        assert_eq!(mirror.display().len(), 1);
    }

    #[test]
    fn an_out_of_order_frame_is_refused_and_changes_nothing() {
        let mut mirror = Mirror::default();
        let skipped = FrameUpdate { seq: 2, head: 0, tail: 0, replace: vec![] };
        assert_eq!(mirror.apply(ServerMsg::Frame(skipped)), Err(WireError::OutOfOrder { expected: 1, got: 2 }));
        assert!(mirror.display().is_empty());
        assert!(!mirror.take_frame_changed());
    }

    #[test]
    fn a_resumed_connection_skips_the_fonts_it_already_has() {
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Font { data: vec![1] }).unwrap();
        mirror.apply(ServerMsg::Font { data: vec![2] }).unwrap();
        assert_eq!(mirror.take_fonts().len(), 2);
        // The connection drops. The resumed session replays both fonts, then a third one.
        mirror.begin(true);
        mirror.apply(ServerMsg::Font { data: vec![1] }).unwrap();
        mirror.apply(ServerMsg::Font { data: vec![2] }).unwrap();
        mirror.apply(ServerMsg::Font { data: vec![3] }).unwrap();
        assert_eq!(mirror.take_fonts(), vec![vec![3]], "only the new font is registered");
    }

    #[test]
    fn a_resumed_connection_numbers_its_frames_from_the_start_and_keeps_the_last_one_until_then() {
        let mut mirror = Mirror::default();
        let list = [clip(1.0), DisplayCommand::PopClip];
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&list))).unwrap();
        mirror.begin(true);
        assert_eq!(mirror.display().len(), 2, "the last frame is still shown while the client reconnects");
        // The resumed session's first frame is number 1 again, and a frame that is not in order is still refused.
        assert!(mirror.apply(ServerMsg::Frame(FrameUpdate { seq: 2, head: 0, tail: 0, replace: vec![] })).is_err());
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&list))).unwrap();
        assert_eq!(mirror.display().len(), 2);
    }
}
