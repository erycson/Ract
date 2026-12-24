//! The display list on the wire: `Cmd` mirrors `aura_render::DisplayCommand`, and `ImageMsg` carries the pixels of an image
//! once per connection.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aura_layout::{Align, Color, ComputedRect, Style};
use aura_render::hover::HoverSlot;
use aura_render::scroll::ScrollMark;
use aura_render::select::{Look, SelectSlot};
use aura_render::{AssetFile, DisplayCommand};
use serde::{Deserialize, Serialize};

use crate::{AssetPolicy, ServerMsg, WireError};

/// The most options of one select, and the most anchors of one hover slot, that a receiver reads.
const MAX_CMD_ITEMS: usize = 65_536;

/// A rectangle, compared bit for bit so that a diff can use `==`. Its wire form is that of `ComputedRect`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Rect(pub ComputedRect);

impl PartialEq for Rect {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (self.0, other.0);
        [a.x, a.y, a.width, a.height].map(f32::to_bits) == [b.x, b.y, b.width, b.height].map(f32::to_bits)
    }
}

impl From<ComputedRect> for Rect {
    fn from(rect: ComputedRect) -> Self {
        Rect(rect)
    }
}

/// One draw command, as `DisplayCommand` but for the wire. An image has no pixels here: `key` names an `ImageMsg` that
/// the connection has been sent before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    Quad {
        rect: Rect,
        style: Style,
    },
    Text {
        rect: Rect,
        text: String,
        font_size: f32,
        font_weight: u16,
        rotation: (f32, f32, f32),
        italic: bool,
        underline: bool,
        strikeout: bool,
        line_height: f32,
        letter_spacing: f32,
        align: Align,
        color: Color,
    },
    Image {
        rect: Rect,
        key: u64,
        width: u32,
        height: u32,
        border_radius: f32,
        opacity: f32,
    },
    PushClip {
        rect: Rect,
    },
    PushRoundedClip {
        rect: Rect,
        radius: f32,
    },
    PopClip,
    /// The hover state of an element, as `DisplayCommand::Hover`: its id and anchors are the hit-counter ids of the frame.
    Hover {
        id: u64,
        region: Option<Rect>,
        #[serde(deserialize_with = "crate::frame::bounded::<_, _, MAX_CMD_ITEMS>")]
        anchors: Vec<u64>,
        base: Style,
        hover: Option<Style>,
        ancestor: Option<Style>,
        local: bool,
    },
    /// A select the client may open, as `DisplayCommand::Select`. Its options come with the frame; the popup is built on the
    /// client from them.
    Select {
        id: u64,
        rect: Rect,
        #[serde(deserialize_with = "crate::frame::bounded::<_, _, MAX_CMD_ITEMS>")]
        options: Vec<(String, String)>,
        selected: u64,
        viewport: (f32, f32),
        look: Look,
    },
    /// The region of a box that takes a pointer handler, as `DisplayCommand::Pointer`. Last in the enum, so the earlier
    /// commands keep their numbers on the wire.
    Pointer {
        rect: Rect,
    },
    /// A scroll view, as `DisplayCommand::Scroll` (see `ScrollMark` for what each field is). Last in the enum, so the earlier
    /// commands keep their numbers on the wire.
    Scroll {
        id: String,
        order: u32,
        rect: Rect,
        border: [f32; 3],
        max_bottom: f32,
        offset: f32,
        local: bool,
        first: u32,
        end: u32,
        thumb: bool,
    },
}

impl Cmd {
    /// The wire form of one command. An image keeps its key and size; its pixels are left to `ImageSender`.
    pub fn from_display(cmd: &DisplayCommand) -> Self {
        match cmd {
            DisplayCommand::Quad { rect, style } => Cmd::Quad { rect: (*rect).into(), style: style.clone() },
            DisplayCommand::Text {
                rect,
                text,
                font_size,
                font_weight,
                rotation,
                italic,
                underline,
                strikeout,
                line_height,
                letter_spacing,
                align,
                color,
            } => Cmd::Text {
                rect: (*rect).into(),
                text: text.clone(),
                font_size: *font_size,
                font_weight: *font_weight,
                rotation: *rotation,
                italic: *italic,
                underline: *underline,
                strikeout: *strikeout,
                line_height: *line_height,
                letter_spacing: *letter_spacing,
                align: *align,
                color: *color,
            },
            DisplayCommand::Image { rect, key, width, height, border_radius, opacity, .. } => Cmd::Image {
                rect: (*rect).into(),
                key: *key,
                width: *width,
                height: *height,
                border_radius: *border_radius,
                opacity: *opacity,
            },
            DisplayCommand::PushClip(rect) => Cmd::PushClip { rect: (*rect).into() },
            DisplayCommand::PushRoundedClip(rect, radius) => {
                Cmd::PushRoundedClip { rect: (*rect).into(), radius: *radius }
            }
            DisplayCommand::PopClip => Cmd::PopClip,
            DisplayCommand::Hover(slot) => Cmd::Hover {
                id: slot.id as u64,
                region: slot.region.map(Rect::from),
                anchors: slot.anchors.iter().map(|a| *a as u64).collect(),
                base: slot.base.clone(),
                hover: slot.hover.clone(),
                ancestor: slot.ancestor.clone(),
                local: slot.local,
            },
            DisplayCommand::Pointer(rect) => Cmd::Pointer { rect: (*rect).into() },
            DisplayCommand::Scroll(mark) => Cmd::Scroll {
                id: mark.id.clone(),
                order: mark.order,
                rect: mark.rect.into(),
                border: mark.border,
                max_bottom: mark.max_bottom,
                offset: mark.offset,
                local: mark.local,
                first: mark.first,
                end: mark.end,
                thumb: mark.thumb,
            },
            DisplayCommand::Select(slot) => Cmd::Select {
                id: slot.id as u64,
                rect: slot.rect.into(),
                options: slot.options.clone(),
                selected: slot.selected as u64,
                viewport: slot.viewport,
                look: slot.look,
            },
        }
    }
}

/// The pixels of one image: `width * height * 4` bytes of straight RGBA, as `DisplayCommand::Image` holds them. Sent
/// once per connection, before the first frame that uses `key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageMsg {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Server side, one per connection: the images this connection has been sent, so that each goes out once.
#[derive(Debug, Default)]
pub struct ImageSender {
    sent: HashSet<u64>,
}

impl ImageSender {
    /// The messages for the images in `list` that this connection has not had yet. They are marked as sent, so the messages
    /// must go out before the frame that uses them. An image with a file in the app's folder is a reference to the file
    /// (`ImageRef`), which the client decodes; one with no file (an SVG, a canvas, a data URL) carries its pixels (`Image`).
    pub fn take_new(&mut self, list: &[DisplayCommand], assets: &AssetPolicy) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        for cmd in list {
            if let DisplayCommand::Image { key, width, height, rgba, file, .. } = cmd {
                out.extend(self.take(*key, (*width, *height), rgba, file.as_deref(), assets));
            }
        }
        out
    }

    /// `take_new` for one image: its message, or None if this connection has had it.
    pub fn take(
        &mut self,
        key: u64,
        (width, height): (u32, u32),
        rgba: &[u8],
        file: Option<&AssetFile>,
        assets: &AssetPolicy,
    ) -> Option<ServerMsg> {
        if !self.sent.insert(key) {
            return None;
        }
        Some(match file {
            Some(file) => ServerMsg::ImageRef {
                key,
                width,
                height,
                path: file.path.clone(),
                digest: file.digest,
                via: assets.via(&file.path).unwrap_or(crate::Via::Server),
            },
            None => ServerMsg::Image(ImageMsg { key, width, height, rgba: rgba.to_vec() }),
        })
    }
}

impl Cmd {
    /// The display command this one draws, for the client's renderer. An image whose key has no pixels on this connection,
    /// or whose size differs from the pixels, gives `None`, and the command is left out. The server sends images before the
    /// frame that uses them, so this only happens with a peer that broke that rule.
    pub fn to_display(&self, images: &ImageStore) -> Option<DisplayCommand> {
        Some(match self {
            Cmd::Quad { rect, style } => DisplayCommand::Quad { rect: rect.0, style: style.clone() },
            Cmd::Text {
                rect,
                text,
                font_size,
                font_weight,
                rotation,
                italic,
                underline,
                strikeout,
                line_height,
                letter_spacing,
                align,
                color,
            } => DisplayCommand::Text {
                rect: rect.0,
                text: text.clone(),
                font_size: *font_size,
                font_weight: *font_weight,
                rotation: *rotation,
                italic: *italic,
                underline: *underline,
                strikeout: *strikeout,
                line_height: *line_height,
                letter_spacing: *letter_spacing,
                align: *align,
                color: *color,
            },
            Cmd::Image { rect, key, width, height, border_radius, opacity } => {
                let stored = images.get(*key)?;
                if stored.width != *width || stored.height != *height || stored.rgba.is_empty() {
                    return None;
                }
                DisplayCommand::Image {
                    rect: rect.0,
                    key: *key,
                    rgba: Arc::clone(&stored.rgba),
                    width: *width,
                    height: *height,
                    border_radius: *border_radius,
                    opacity: *opacity,
                    file: None,
                }
            }
            Cmd::PushClip { rect } => DisplayCommand::PushClip(rect.0),
            Cmd::PushRoundedClip { rect, radius } => DisplayCommand::PushRoundedClip(rect.0, *radius),
            Cmd::PopClip => DisplayCommand::PopClip,
            Cmd::Hover { id, region, anchors, base, hover, ancestor, local } => DisplayCommand::Hover(Box::new(HoverSlot {
                id: *id as usize,
                region: region.as_ref().map(|r| r.0),
                anchors: anchors.iter().map(|a| *a as usize).collect(),
                base: base.clone(),
                hover: hover.clone(),
                ancestor: ancestor.clone(),
                local: *local,
            })),
            Cmd::Pointer { rect } => DisplayCommand::Pointer(rect.0),
            Cmd::Scroll { id, order, rect, border, max_bottom, offset, local, first, end, thumb } => {
                DisplayCommand::Scroll(Box::new(ScrollMark {
                    id: id.clone(),
                    order: *order,
                    rect: rect.0,
                    border: *border,
                    max_bottom: *max_bottom,
                    offset: *offset,
                    local: *local,
                    first: *first,
                    end: *end,
                    thumb: *thumb,
                }))
            }
            Cmd::Select { id, rect, options, selected, viewport, look } => {
                DisplayCommand::Select(Box::new(SelectSlot {
                    id: *id as usize,
                    rect: rect.0,
                    options: options.clone(),
                    selected: *selected as usize,
                    viewport: *viewport,
                    look: *look,
                }))
            }
        })
    }
}

/// An image as the client holds it: the size it was sent at, and its pixels, shared with the commands that draw it.
#[derive(Debug, Clone)]
pub struct StoredImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

/// Client side: the image pixels received on this connection, by key.
#[derive(Debug, Default)]
pub struct ImageStore {
    images: HashMap<u64, StoredImage>,
}

impl ImageStore {
    /// Stores an image. The pixels must match the size, and a key already stored is refused.
    pub fn insert(&mut self, msg: ImageMsg) -> Result<(), WireError> {
        let size = (msg.width as usize).checked_mul(msg.height as usize).and_then(|n| n.checked_mul(4));
        if size != Some(msg.rgba.len()) {
            return Err(WireError::BadImage { key: msg.key });
        }
        if self.images.contains_key(&msg.key) {
            return Err(WireError::ImageAlreadySent { key: msg.key });
        }
        let stored = StoredImage { width: msg.width, height: msg.height, rgba: Arc::new(msg.rgba) };
        self.images.insert(msg.key, stored);
        Ok(())
    }

    pub fn get(&self, key: u64) -> Option<&StoredImage> {
        self.images.get(&key)
    }

    /// Forgets every image, as a new connection starts with none.
    pub fn clear(&mut self) {
        self.images.clear();
    }

    pub fn len(&self) -> usize {
        self.images.len()
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aura_layout::{DisplayMode, Edges, FloatSide, FlexDir, Justify, OverflowMode, TableRole, Val};
    use aura_render::AssetFile;

    use super::*;
    use crate::{decode, encode, FrameSender, ServerMsg};

    fn rect(x: f32) -> ComputedRect {
        ComputedRect { x, y: 2.0, width: 30.0, height: 40.0 }
    }

    #[test]
    fn a_text_command_keeps_every_field_of_its_display_form() {
        let display = DisplayCommand::Text {
            rect: rect(1.0),
            text: "olá".to_string(),
            font_size: 14.5,
            font_weight: 600,
            rotation: (0.1, 0.2, 0.3),
            italic: true,
            underline: false,
            strikeout: true,
            line_height: 1.5,
            letter_spacing: 0.25,
            align: Align::Center,
            color: Color::rgba(10, 20, 30, 0.5),
        };
        let wire = Cmd::from_display(&display);
        let Cmd::Text { rect: r, text, font_size, font_weight, rotation, italic, underline, strikeout, align, color, .. } =
            &wire
        else {
            panic!("expected a text command: {wire:?}");
        };
        assert_eq!(r.0.x, 1.0);
        assert_eq!(text, "olá");
        assert_eq!((*font_size, *font_weight, *rotation), (14.5, 600, (0.1, 0.2, 0.3)));
        assert_eq!((*italic, *underline, *strikeout), (true, false, true));
        assert_eq!((*align, *color), (Align::Center, Color::rgba(10, 20, 30, 0.5)));
        // The wire form encodes and decodes to the same command.
        let back: Cmd = decode(&encode(&wire).unwrap()).unwrap();
        assert_eq!(back, wire);
    }

    #[test]
    fn a_quad_and_clips_round_trip_through_the_wire() {
        let cmds = [
            Cmd::Quad { rect: rect(0.0).into(), style: Style::default() },
            Cmd::PushClip { rect: rect(3.0).into() },
            Cmd::PushRoundedClip { rect: rect(4.0).into(), radius: 6.5 },
            Cmd::PopClip,
            Cmd::Pointer { rect: rect(5.0).into() },
        ];
        for cmd in cmds {
            let back: Cmd = decode(&encode(&cmd).unwrap()).unwrap();
            assert_eq!(back, cmd);
        }
    }

    #[test]
    fn a_quad_with_a_non_default_style_round_trips_equal() {
        // Several fields set away from their defaults, including nested enums, options and `Val` variants with data.
        let mut style = Style::default();
        style.display = DisplayMode::TableRole(TableRole::Cell);
        style.flex_direction = FlexDir::RowReverse;
        style.justify_content = Justify::SpaceBetween;
        style.align_items = Align::End;
        style.align_self = Some(Align::Center);
        style.flex_grow = 1.5;
        style.flex_wrap = true;
        style.flex_basis = Val::Calc(50.0, -9.0);
        style.width = Val::Viewport { vw: 10.0, vh: 20.0, px: -3.0 };
        style.height = Val::Percent(100.0);
        style.float = Some(FloatSide::Left);
        style.content_box = Some(false);
        style.padding = Edges::xy(Val::Px(4.0), Val::Percent(2.0));
        style.margin = Edges { top: Val::Auto, right: Val::Px(1.0), bottom: Val::Px(2.0), left: Val::Auto };
        style.overflow = OverflowMode::Scroll;
        style.inline = true;
        style.z_index = -2;
        style.gap = 8.0;
        let cmd = Cmd::Quad { rect: rect(5.0).into(), style: style.clone() };

        let back: Cmd = decode(&encode(&cmd).unwrap()).unwrap();
        assert_eq!(back, cmd);
        let Cmd::Quad { style: back_style, .. } = back else { panic!("expected a quad") };
        assert_eq!(back_style, style);
        assert_ne!(back_style, Style::default(), "the style must differ from the default to mean anything");
    }

    #[test]
    fn a_1024_square_image_fits_in_one_message_and_round_trips() {
        // 4 MiB of pixels, sent as they are, so the message stays under the 8 MiB limit.
        let side = 1024u32;
        let rgba: Vec<u8> = (0..side * side * 4).map(|i| (i % 251) as u8).collect();
        let msg = ImageMsg { key: 42, width: side, height: side, rgba };
        let wire = encode(&ServerMsg::Image(msg.clone())).unwrap();
        assert!(wire.len() <= crate::MAX_MESSAGE_BYTES, "the image is {} bytes", wire.len());
        assert!(wire.len() >= (side * side * 4) as usize, "the pixels are sent as they are");
        match decode::<ServerMsg>(&wire).unwrap() {
            ServerMsg::Image(back) => assert_eq!(back, msg),
            other => panic!("expected an image: {other:?}"),
        }
    }

    fn image(key: u64, side: u32) -> DisplayCommand {
        DisplayCommand::Image {
            rect: rect(0.0),
            key,
            rgba: Arc::new(vec![9u8; (side * side * 4) as usize]),
            width: side,
            height: side,
            border_radius: 0.0,
            opacity: 1.0,
            file: None,
        }
    }

    #[test]
    fn an_image_is_sent_once_per_connection_and_never_in_a_frame() {
        let list = [image(7, 64)];
        let policy = AssetPolicy::default();
        let mut images = ImageSender::default();
        let first = images.take_new(&list, &policy);
        let [ServerMsg::Image(pixels)] = &first[..] else { panic!("the pixels of the image: {first:?}") };
        assert_eq!(first.len(), 1);
        assert_eq!(pixels.rgba.len(), 64 * 64 * 4);
        assert!(images.take_new(&list, &policy).is_empty(), "the second frame must not send the pixels again");

        // A frame that uses the image carries the key, not the 16 KiB of pixels.
        let update = FrameSender::default().update(&list);
        let frame = encode(&ServerMsg::Frame(update)).unwrap();
        assert!(frame.len() < 1024, "a frame with an image is {} bytes", frame.len());

        // A new connection has not been sent the image yet.
        assert_eq!(ImageSender::default().take_new(&list, &policy).len(), 1);
    }

    /// An image whose file is `img/a.png` in the app's folder.
    fn file_image(key: u64, side: u32) -> DisplayCommand {
        DisplayCommand::Image {
            rect: rect(0.0),
            key,
            rgba: Arc::new(vec![9u8; (side * side * 4) as usize]),
            width: side,
            height: side,
            border_radius: 0.0,
            opacity: 1.0,
            file: Some(Arc::new(AssetFile { path: "img/a.png".to_string(), digest: [3; 32] })),
        }
    }

    #[test]
    fn an_image_the_policy_places_on_the_client_is_sent_as_a_reference() {
        let local = AssetPolicy::default().with_rule("img", crate::Source::Local).unwrap();
        let sent = ImageSender::default().take_new(&[file_image(5, 2)], &local);
        assert_eq!(
            sent,
            vec![ServerMsg::ImageRef {
                key: 5,
                width: 2,
                height: 2,
                path: "img/a.png".to_string(),
                digest: [3; 32],
                via: crate::Via::Local,
            }]
        );
        // Under the default policy the file comes from the server. An image with no file (an SVG rasterized) carries pixels.
        let server = ImageSender::default().take_new(&[file_image(5, 2)], &AssetPolicy::default());
        assert!(matches!(server.as_slice(), [ServerMsg::ImageRef { via: crate::Via::Server, .. }]));
        let svg = ImageSender::default().take_new(&[image(6, 2)], &local);
        assert!(matches!(svg.as_slice(), [ServerMsg::Image(_)]));
    }

    #[test]
    fn the_client_stores_an_image_once_and_checks_its_size() {
        let mut images = ImageSender::default();
        let msg = images.take_new(&[image(7, 2)], &AssetPolicy::default()).remove(0);
        let mut store = ImageStore::default();
        // The message goes through the wire format and comes back as the same pixels.
        let msg: ImageMsg = match decode::<ServerMsg>(&encode(&msg).unwrap()).unwrap() {
            ServerMsg::Image(msg) => msg,
            other => panic!("expected an image: {other:?}"),
        };
        store.insert(msg.clone()).unwrap();
        assert_eq!(store.get(7).map(|m| m.rgba.len()), Some(16));
        assert_eq!(store.insert(msg), Err(WireError::ImageAlreadySent { key: 7 }));
        assert_eq!(store.len(), 1);

        let short = ImageMsg { key: 8, width: 2, height: 2, rgba: vec![0; 15] };
        assert_eq!(store.insert(short), Err(WireError::BadImage { key: 8 }));
        let huge = ImageMsg { key: 9, width: u32::MAX, height: u32::MAX, rgba: vec![0; 16] };
        assert_eq!(store.insert(huge), Err(WireError::BadImage { key: 9 }));
        assert!(store.get(8).is_none() && store.get(9).is_none());
    }

    #[test]
    fn a_wire_command_converts_back_and_an_image_without_pixels_is_left_out() {
        let mut store = ImageStore::default();
        let ServerMsg::Image(msg) = ImageSender::default().take_new(&[image(7, 2)], &AssetPolicy::default()).remove(0) else {
            panic!("the pixels of the image");
        };
        store.insert(msg).unwrap();

        let drawn = Cmd::Image { rect: rect(0.0).into(), key: 7, width: 2, height: 2, border_radius: 1.0, opacity: 0.5 };
        match drawn.to_display(&store) {
            Some(DisplayCommand::Image { key, width, height, rgba, border_radius, opacity, .. }) => {
                assert_eq!((key, width, height, border_radius, opacity), (7, 2, 2, 1.0, 0.5));
                assert_eq!(rgba.len(), 16);
            }
            other => panic!("expected an image: {other:?}"),
        }

        // No pixels for the key, or a size that differs from the pixels, is skipped rather than panicking.
        let missing = Cmd::Image { rect: rect(0.0).into(), key: 8, width: 2, height: 2, border_radius: 0.0, opacity: 1.0 };
        assert!(missing.to_display(&store).is_none());
        let wrong_size = Cmd::Image { rect: rect(0.0).into(), key: 7, width: 4, height: 4, border_radius: 0.0, opacity: 1.0 };
        assert!(wrong_size.to_display(&store).is_none());
        // An empty image is stored, as an app may have one, and has nothing to draw.
        store.insert(ImageMsg { key: 9, width: 0, height: 5, rgba: Vec::new() }).unwrap();
        let empty = Cmd::Image { rect: rect(0.0).into(), key: 9, width: 0, height: 5, border_radius: 0.0, opacity: 1.0 };
        assert!(empty.to_display(&store).is_none());

        assert!(matches!(Cmd::PopClip.to_display(&store), Some(DisplayCommand::PopClip)));
        assert!(matches!(
            Cmd::PushRoundedClip { rect: rect(1.0).into(), radius: 2.0 }.to_display(&store),
            Some(DisplayCommand::PushRoundedClip(r, radius)) if r.x == 1.0 && radius == 2.0
        ));
    }
}
