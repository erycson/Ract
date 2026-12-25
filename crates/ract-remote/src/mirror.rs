//! The client's copy of what the server sends: fonts to register, the images, and the display list to draw.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use aura_render::hover::{clip_region, hover_variant, hovered_ids, HoverSlot};
use aura_render::scroll::{self, ScrollMark};
use aura_render::select::{self, Outcome, PopupState, SelectPopup, SelectSlot};
use aura_layout::{Color, ComputedRect};
use aura_render::{attach_prepared, content_digest, decode_image_bytes, release_prepared, DisplayCommand};

use crate::decode::{load, Decoded, Done, LoadError, Picture};
use crate::{Button, DecodeQueue, Digest, Event, ImageMsg, ImageStore, Screen, ServerMsg, StoredImage, Via, WireError};

/// The most pixels of a picture the client decodes from a file: a file of a few kilobytes can name billions of them, and
/// each takes 4 bytes once decoded. 8K video is 33 million.
const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// The most bytes the client holds of what a server sent: the decoded images, the font files and the kept asset files,
/// added up. What does not fit is left out. The kept files take at most a quarter of it.
const MAX_HELD_BYTES: usize = 768 * 1024 * 1024;

/// The bytes held, against `MAX_HELD_BYTES`.
#[derive(Debug)]
struct Held {
    limit: usize,
    /// The decoded images of this connection.
    images: usize,
    /// The images of this connection being decoded, at the size their headers give.
    decoding: usize,
    /// The font files handed to the renderer or waiting for it, on every connection: a registered font stays.
    fonts: usize,
    /// The asset files kept in the cache.
    files: usize,
}

impl Default for Held {
    fn default() -> Self {
        Self { limit: MAX_HELD_BYTES, images: 0, decoding: 0, fonts: 0, files: 0 }
    }
}

impl Held {
    fn fits(&self, bytes: usize) -> bool {
        (self.images + self.decoding + self.fonts + self.files).saturating_add(bytes) <= self.limit
    }

    /// Counts a font of `bytes`, if it fits.
    fn take_font(&mut self, bytes: usize) -> bool {
        let fits = self.fits(bytes);
        if fits {
            self.fonts += bytes;
        } else {
            eprintln!("ract-client: a font of {bytes} bytes is left out, the server's files are over {} bytes", self.limit);
        }
        fits
    }
}

/// The size a picture's header declares, read without decoding it.
fn header_size(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()
}

/// Where the client gets an asset it does not have yet: the reference the server sent for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub path: String,
    pub digest: Digest,
    pub via: Via,
}

/// A font file in the order the server sent it: its bytes, or the reference of a file the client has not got yet.
#[derive(Debug)]
enum Font {
    Ready(Vec<u8>),
    Wait(Need),
}

/// An image that waits for its file: the key and size the server gave it, and where the file comes from.
#[derive(Debug, Clone)]
struct ImageWait {
    key: u64,
    width: u32,
    height: u32,
    need: Need,
}

/// A file the decode queue has: its bytes, and the images that take its pixels.
#[derive(Debug)]
struct Decoding {
    bytes: Arc<Vec<u8>>,
    waits: Vec<ImageWait>,
}

/// What a popup's outcome sends on: the input itself, nothing, or the choice as `Event::Choose`.
fn passed(outcome: Outcome, event: Event) -> Option<Event> {
    match outcome {
        Outcome::Pass => Some(event),
        Outcome::Taken => None,
        Outcome::Chose(choice) => Some(Event::Choose {
            select: choice.select as u64,
            index: choice.index as u32,
            value: choice.value,
            x: choice.at.0,
            y: choice.at.1,
        }),
    }
}

/// The part of the segment from `a` to `b` inside `rect`, as its parameters along the segment (0 at `a`, 1 at `b`), if any.
/// The edges count as inside, as `ComputedRect::contains` counts them.
fn inside_part(rect: &ComputedRect, a: (f32, f32), b: (f32, f32)) -> Option<(f32, f32)> {
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    let axes = [(a.0, b.0 - a.0, rect.x, rect.x + rect.width), (a.1, b.1 - a.1, rect.y, rect.y + rect.height)];
    for (start, delta, lo, hi) in axes {
        if delta == 0.0 {
            if start < lo || start > hi {
                return None;
            }
        } else {
            let (enter, exit) = ((lo - start) / delta, (hi - start) / delta);
            let (enter, exit) = if enter <= exit { (enter, exit) } else { (exit, enter) };
            t0 = t0.max(enter);
            t1 = t1.min(exit);
            if t0 > t1 {
                return None;
            }
        }
    }
    Some((t0, t1))
}

/// One hover slot of the frame, and the index in `display` of the quad it resolves, when the client resolves it. `clip` is
/// the box its region is cut to: the scroll views the slot is inside of, as the server clips its own regions to them.
#[derive(Debug)]
struct Slot {
    slot: HoverSlot,
    quad: Option<usize>,
    clip: Option<ComputedRect>,
}

/// The hover regions of a frame's slots, each as the pointer takes them: the slot's box, cut to the views around it.
fn hit_regions(slots: &[Slot]) -> impl Iterator<Item = (usize, ComputedRect)> + '_ {
    slots.iter().filter_map(|entry| {
        let region = entry.slot.region?;
        Some((entry.slot.id, entry.clip.map_or(region, |clip| clip_region(region, clip))))
    })
}

/// The box a command at `at` in the frame is clipped to by the scroll views whose content it is in: their boxes, cut to one
/// another. None when no view holds it.
fn clip_at(views: &[(usize, ScrollMark)], at: usize) -> Option<ComputedRect> {
    views
        .iter()
        .filter(|(start, mark)| start + mark.first as usize <= at && at < start + mark.end as usize)
        .map(|(_, mark)| mark.rect)
        .reduce(clip_region)
}

/// What the client knows of one scroll view: the offset the server last painted it at (`seen`), the offset the client shows
/// it at (`local`), and the offsets the client has sent since that the server has not painted yet, in order (`sent`).
#[derive(Debug)]
struct ScrollState {
    seen: f32,
    local: f32,
    sent: Vec<f32>,
}

/// Moves a command's box down by `by`. False for a command with no box of its own to move (a marker), which a client
/// cannot place itself.
fn shift(cmd: &mut DisplayCommand, by: f32) -> bool {
    match cmd {
        DisplayCommand::Quad { rect, .. } | DisplayCommand::Image { rect, .. } => rect.y += by,
        // A text's rotation pivot is an absolute point, the centre of its box, so it moves with the box.
        DisplayCommand::Text { rect, rotation, .. } => {
            rect.y += by;
            rotation.2 += by;
        }
        DisplayCommand::PushClip(rect) | DisplayCommand::PushRoundedClip(rect, _) => rect.y += by,
        DisplayCommand::PopClip => {}
        DisplayCommand::Hover(_) | DisplayCommand::Select(_) | DisplayCommand::Pointer(_) | DisplayCommand::Scroll(_) => {
            return false
        }
    }
    true
}

/// Client side, one per connection. `apply` takes each message the server sends, in order. Fonts and the sans family are
/// queued until the renderer takes them (`take_fonts`, `take_sans`), and `display` is the list to draw.
///
/// In `PointerMode::Tree` the server sends no display list: the mirror holds the fonts and images only, and the client's
/// own screen lays out the tree and runs its input. What follows is about the other modes.
///
/// The hover state is resolved here, with no round trip: `pointer` moves the pointer over the frame's hover regions, and
/// each local slot's quad takes the style that the server's paint would give it. `needs_pointer` says whether the server
/// has to hear the pointer, which it does only for slots the client cannot resolve.
///
/// A select the frame marks as openable opens here too: `route` takes its pointer and key input while the popup is open,
/// and draws the popup from the options the frame carried. Only the choice goes up, as `Event::Choose`.
#[derive(Debug, Default)]
pub struct Mirror {
    images: ImageStore,
    /// How many images this client has taken in, on every connection so far (see `images_taken`).
    images_taken: u64,
    screen: Screen,
    /// What is drawn: the frame's commands, then the open popup's, if any.
    display: Vec<DisplayCommand>,
    /// How many commands of `display` are the frame's; the popup's follow them.
    frame_len: usize,
    slots: Vec<Slot>,
    /// The regions of the boxes that take a pointer handler, as the last frame gave them.
    regions: Vec<ComputedRect>,
    /// The selects of the last frame that a client may open, in paint order.
    selects: Vec<SelectSlot>,
    /// The popup of an open select, driven by the input the window gives (see `aura_render::select::SelectPopup`).
    popup: SelectPopup,
    /// The ids of the hover regions under the pointer, as the server's paint would see them.
    hovered: HashSet<usize>,
    /// Where the pointer is, in the frame's coordinates, as the last `pointer` call put it. A view the client moves brings
    /// its regions under a pointer that did not move, so the hover state is taken again from here.
    pointer_at: Option<(f32, f32)>,
    /// The font files in the order the server sent them, until the renderer takes the ready ones (`take_fonts`).
    fonts: Vec<Font>,
    /// Font files this client has received and queued for registration, on every connection so far.
    fonts_total: usize,
    /// Font files of a resumed session that the client already has, to be skipped as the server replays them.
    fonts_to_skip: usize,
    /// The fonts given up as unavailable, by digest. They are counted in `fonts_total` but the client does not have them.
    lost_fonts: HashSet<Digest>,
    sans: Option<String>,
    /// The images whose file the client has not got yet. A resumed connection sends them again.
    image_waits: Vec<ImageWait>,
    /// Where pictures are decoded. With none, each is decoded by the call that brings its file.
    decoder: Option<DecodeQueue>,
    /// The images of this connection whose file is being decoded, by digest.
    decoding: HashMap<Digest, Decoding>,
    /// The files being loaded, by digest, and whether the server sent each one.
    loading: HashMap<Digest, bool>,
    /// Counts the connections, so that a load started for an earlier one is not taken for this one.
    generation: u64,
    /// The bytes of every asset the client has, by digest, so a file it has once is not fetched again. Each one was checked
    /// against its digest before it was kept.
    cache: HashMap<Digest, Arc<Vec<u8>>>,
    held_bytes: Held,
    /// The assets the server said it cannot send on this connection. Nothing waits for them.
    unavailable: HashSet<Digest>,
    frame_changed: bool,
    /// The scroll views of the last frame that was drawn, by id: what the server painted each at, and what the client shows.
    scrolls: BTreeMap<String, ScrollState>,
    /// The scroll views of the last frame the server sent, as it marked them. A wheel turn asks them (see `turn_local`).
    views: Vec<ScrollMark>,
    /// Whether the last frame could not be drawn, because it cannot move a view the client has moved (see `rebuild`).
    held: bool,
}

impl Mirror {
    /// Starts a connection. A resumed session replays its fonts from the first, so the ones already registered are skipped,
    /// and its images and frames start again from nothing. The last frame stays on screen until the first new one arrives.
    pub fn begin(&mut self, resumed: bool) {
        self.images.clear();
        release_prepared();
        self.held_bytes.images = 0;
        // The server sends the references of the images again, so the ones waiting now are sent again with them.
        self.image_waits.clear();
        self.decoding.clear();
        self.held_bytes.decoding = 0;
        self.loading.clear();
        self.generation += 1;
        if let Some(queue) = self.decoder.as_mut() {
            queue.clear();
        }
        self.unavailable.clear();
        self.screen = Screen::default();
        if !resumed {
            // A new session sends its own fonts, and nothing of the old one is waited for.
            self.fonts_total = 0;
            self.lost_fonts.clear();
            self.fonts.retain(|font| matches!(font, Font::Ready(_)));
        }
        self.fonts_to_skip = self.fonts_total;
        // A press or a key from the old connection has no release or key up to pair with on this one.
        self.popup.reset_input();
        // A sent offset may never have arrived, so it is sent again if the view still differs; a new connection starts its
        // views again from the server's.
        if resumed {
            for state in self.scrolls.values_mut() {
                state.sent.clear();
            }
        } else {
            self.scrolls.clear();
        }
    }

    /// Applies one message. A message that is not valid for this connection is an error and changes nothing. The welcome
    /// that starts a connection is read by the client, so it does nothing here.
    pub fn apply(&mut self, msg: ServerMsg) -> Result<(), WireError> {
        match msg {
            // The client reads the welcome and the acks itself, so neither changes what is drawn.
            ServerMsg::Welcome { .. } | ServerMsg::Ack { .. } => Ok(()),
            // The pieces are put together before they reach the mirror (see `Assembler`).
            ServerMsg::Chunk { .. } => Err(WireError::BadChunk),
            // A mirror draws the display list of the other modes.
            ServerMsg::Tree(_) => Err(WireError::BadTree("a tree on a connection that draws commands")),
            ServerMsg::Image(image) => {
                if self.awaits(image.key) {
                    return Err(WireError::ImageAlreadySent { key: image.key });
                }
                let bytes = image.rgba.len();
                if !self.held_bytes.fits(bytes) {
                    eprintln!("ract-client: an image of {bytes} bytes is left out, over {} held", self.held_bytes.limit);
                    return Ok(());
                }
                self.images.insert(image)?;
                self.images_taken += 1;
                self.held_bytes.images += bytes;
                Ok(())
            }
            ServerMsg::Frame(update) => {
                self.screen.apply(&update)?;
                // A frame the client cannot draw as the server painted it (see `rebuild`) keeps the last one on screen.
                if self.rebuild() {
                    self.frame_changed = true;
                    self.held = false;
                } else {
                    self.held = true;
                }
                Ok(())
            }
            ServerMsg::Font { data } => {
                if !self.skip_font() && self.held_bytes.take_font(data.len()) {
                    self.fonts.push(Font::Ready(data));
                }
                Ok(())
            }
            ServerMsg::FontRef { path, digest, via } => {
                // One that was unavailable is taken when the replay names it again.
                if !self.skip_font() || self.lost_fonts.remove(&digest) {
                    match self.cache.get(&digest) {
                        Some(bytes) => {
                            if self.held_bytes.take_font(bytes.len()) {
                                self.fonts.push(Font::Ready((**bytes).clone()));
                            }
                        }
                        None if self.unavailable.contains(&digest) => {}
                        None => self.fonts.push(Font::Wait(Need { path, digest, via })),
                    }
                }
                Ok(())
            }
            ServerMsg::ImageRef { key, width, height, path, digest, via } => {
                // A key is sent once per connection, whether its pixels are here already or still to come.
                if self.images.get(key).is_some() || self.awaits(key) {
                    return Err(WireError::ImageAlreadySent { key });
                }
                let wait = ImageWait { key, width, height, need: Need { path, digest, via } };
                let decoding = || self.decoding.get(&digest).map(|decoding| &decoding.bytes);
                match self.cache.get(&digest).or_else(decoding).cloned() {
                    Some(bytes) => {
                        if self.add_image(&wait, &bytes)? && self.rebuild() {
                            self.frame_changed = true;
                        }
                    }
                    None if self.unavailable.contains(&digest) => {}
                    None => self.image_waits.push(wait),
                }
                Ok(())
            }
            ServerMsg::AssetBytes { digest, data } => self.provide(digest, data),
            ServerMsg::AssetUnavailable { digest, reason } => {
                self.give_up(digest, &reason);
                Ok(())
            }
            ServerMsg::Sans { family } => {
                self.sans = Some(family);
                Ok(())
            }
        }
    }

    /// Whether an image under `key` still waits for its file or its pixels.
    fn awaits(&self, key: u64) -> bool {
        let decoding = self.decoding.values().flat_map(|decoding| &decoding.waits);
        self.image_waits.iter().chain(decoding).any(|wait| wait.key == key)
    }

    /// Whether the font the server just sent is one a resumed connection already has, as the replay sends them. A font that
    /// is not skipped counts towards `fonts_total`, so that every font the client has queued is counted once.
    fn skip_font(&mut self) -> bool {
        if self.fonts_to_skip > 0 {
            self.fonts_to_skip -= 1;
            return true;
        }
        self.fonts_total += 1;
        false
    }

    /// The font files received since the last call, in the order the server sent them. A font that waits for its file holds
    /// back the ones after it, so the order holds.
    pub fn take_fonts(&mut self) -> Vec<Vec<u8>> {
        let ready = self.fonts.iter().take_while(|font| matches!(font, Font::Ready(_))).count();
        self.fonts
            .drain(..ready)
            .filter_map(|font| match font {
                Font::Ready(data) => Some(data),
                Font::Wait(_) => None,
            })
            .collect()
    }

    /// What the client must get before it can draw what the server has sent: the file of each font and image that waits, once
    /// per digest, in the order they came. Each one goes to `provide`.
    pub fn needs(&self) -> Vec<Need> {
        let fonts = self.fonts.iter().filter_map(|font| match font {
            Font::Wait(need) => Some(need),
            Font::Ready(_) => None,
        });
        let images = self.image_waits.iter().map(|wait| &wait.need);
        let mut out: Vec<Need> = Vec::new();
        for need in fonts.chain(images).filter(|need| !self.loading.contains_key(&need.digest)) {
            if !out.iter().any(|known| known.digest == need.digest) {
                out.push(need.clone());
            }
        }
        out
    }

    /// Stops waiting for the asset with `digest`: the images that use it are left out, and a font no longer holds back the
    /// fonts after it.
    fn give_up(&mut self, digest: Digest, reason: &str) {
        let paths: Vec<String> = self.needs().into_iter().filter(|need| need.digest == digest).map(|need| need.path).collect();
        eprintln!("ract-client: asset {} is unavailable ({reason}); drawing without it", paths.join(", "));
        self.unavailable.insert(digest);
        if self.fonts.iter().any(|font| matches!(font, Font::Wait(need) if need.digest == digest)) {
            self.lost_fonts.insert(digest);
        }
        self.fonts.retain(|font| !matches!(font, Font::Wait(need) if need.digest == digest));
        self.image_waits.retain(|wait| wait.need.digest != digest);
        // The fonts behind it are ready to be taken now.
        self.frame_changed = true;
    }

    /// Takes the bytes of the asset with `digest`, read from the client's folder, fetched from a URL, or sent by the server.
    /// They must hash to `digest`: otherwise they are refused, and nothing changes. The bytes are kept, and every font and
    /// image that waits for them gets them. With a decode queue, one of its threads checks the digest, and `take_decoded`
    /// takes the bytes in or gives the refusal.
    pub fn provide(&mut self, digest: Digest, bytes: Vec<u8>) -> Result<(), WireError> {
        let Some(queue) = self.decoder.as_mut() else {
            if content_digest(&bytes) != digest {
                return Err(WireError::DigestMismatch { digest });
            }
            return self.accept(digest, bytes);
        };
        match queue.load(digest, self.generation, Box::new(move || Some(bytes))) {
            Ok(()) => {
                self.loading.insert(digest, true);
                Ok(())
            }
            Err(read) => {
                let bytes = load(digest, read).map_err(|_| WireError::DigestMismatch { digest })?;
                self.accept(digest, bytes)
            }
        }
    }

    /// Gets the asset with `digest` with `read`, which reads it from the client's folder or hands over what was fetched. It
    /// is checked as `provide` checks it. With a decode queue, `read` runs on one of its threads and this returns true; the
    /// digest of a file that could not be had comes from `take_decoded`. Without one, returns false when it could not be had.
    pub fn obtain(&mut self, digest: Digest, read: impl FnOnce() -> Option<Vec<u8>> + Send + 'static) -> bool {
        let mut read: Box<dyn FnOnce() -> Option<Vec<u8>> + Send> = Box::new(read);
        if let Some(queue) = self.decoder.as_mut() {
            match queue.load(digest, self.generation, read) {
                Ok(()) => {
                    self.loading.insert(digest, false);
                    return true;
                }
                Err(back) => read = back,
            }
        }
        load(digest, read).is_ok_and(|bytes| self.accept(digest, bytes).is_ok())
    }

    /// Takes in bytes that hash to `digest`.
    fn accept(&mut self, digest: Digest, bytes: Vec<u8>) -> Result<(), WireError> {
        let (held, changed) = (&mut self.held_bytes, &mut self.frame_changed);
        self.fonts.retain_mut(|font| {
            if !matches!(font, Font::Wait(need) if need.digest == digest) {
                return true;
            }
            // Left out or filled, the fonts behind it may be ready now.
            *changed = true;
            let fits = held.take_font(bytes.len());
            if fits {
                *font = Font::Ready(bytes.clone());
            }
            fits
        });
        let (waiting_now, still_waiting): (Vec<ImageWait>, Vec<ImageWait>) =
            std::mem::take(&mut self.image_waits).into_iter().partition(|wait| wait.need.digest == digest);
        self.image_waits = still_waiting;
        let bytes = Arc::new(bytes);
        let mut drew = false;
        for wait in &waiting_now {
            drew |= self.add_image(wait, &bytes)?;
        }
        let kept = bytes.len();
        if !self.cache.contains_key(&digest)
            && self.held_bytes.files.saturating_add(kept) <= self.held_bytes.limit / 4
            && self.held_bytes.fits(kept)
        {
            self.held_bytes.files += kept;
            self.cache.insert(digest, bytes);
        }
        if drew && self.rebuild() {
            self.frame_changed = true;
        }
        Ok(())
    }

    /// Loads and decodes files with `queue` from now on: the call that brings a file only hands it over, and `take_decoded`
    /// takes in what is ready.
    pub fn set_decoder(&mut self, queue: DecodeQueue) {
        self.decoder = Some(queue);
    }

    /// Whether a file is still being loaded or decoded.
    pub fn decoding(&self) -> bool {
        !self.loading.is_empty() || !self.decoding.is_empty()
    }

    /// Takes in what the decode queue has finished: the files loaded, and the pictures, with which the frame is drawn. A
    /// result that nothing of this connection waits for is dropped. Returns the digests of the files that could not be had,
    /// for the server to send; a file the server sent that does not hash to its digest is an error, as `provide`'s is.
    pub fn take_decoded(&mut self) -> Result<Vec<Digest>, WireError> {
        let mut refused = Vec::new();
        let mut drew = false;
        let mut result = Ok(());
        while let Some((digest, done)) = self.decoder.as_mut().and_then(DecodeQueue::try_recv) {
            match done {
                Done::Loaded(generation, loaded) => {
                    if generation != self.generation {
                        continue;
                    }
                    let Some(sent) = self.loading.remove(&digest) else { continue };
                    match loaded {
                        Ok(bytes) => result = result.and(self.accept(digest, bytes)),
                        Err(_) if sent => result = result.and(Err(WireError::DigestMismatch { digest })),
                        Err(e) => {
                            if e == LoadError::Mismatch {
                                eprintln!("ract-client: a file does not match its digest; the server sends it");
                            }
                            refused.push(digest);
                        }
                    }
                }
                Done::Decoded(mut picture) => {
                    let Some(Decoding { waits, .. }) = self.decoding.remove(&digest) else { continue };
                    for (n, wait) in waits.iter().enumerate() {
                        // The pixels are copied only for an image that is not the last to take them.
                        let picture = if n + 1 < waits.len() { picture.clone() } else { picture.take() };
                        self.held_bytes.decoding -= wait.width as usize * wait.height as usize * 4;
                        match self.store_image(wait, picture) {
                            Ok(stored) => drew |= stored,
                            Err(e) => eprintln!("ract-client: {}: {e}", wait.need.path),
                        }
                    }
                }
            }
        }
        if drew && self.rebuild() {
            self.frame_changed = true;
        }
        result.map(|()| refused)
    }

    /// Takes the image `wait` describes, from `bytes`: stores it, or gives it to the decode queue. Returns whether it was
    /// stored. It is left out when the file is not an image of the size the server gave, or has too many pixels. Both are
    /// checked on the header, before any pixel is decoded.
    fn add_image(&mut self, wait: &ImageWait, bytes: &Arc<Vec<u8>>) -> Result<bool, WireError> {
        let path = &wait.need.path;
        let Some((width, height)) = header_size(bytes) else {
            eprintln!("ract-client: {path} is not an image; drawing without it");
            return Ok(false);
        };
        if (width, height) != (wait.width, wait.height) {
            eprintln!("ract-client: {path} is {width}x{height}, not the size the server gave; drawing without it");
            return Ok(false);
        }
        if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            eprintln!("ract-client: {path} is {width}x{height}, over {MAX_IMAGE_PIXELS} pixels; drawing without it");
            return Ok(false);
        }
        let decoded = width as usize * height as usize * 4;
        if !self.held_bytes.fits(decoded) {
            eprintln!("ract-client: {path} is left out, over {} bytes held", self.held_bytes.limit);
            return Ok(false);
        }
        let digest = wait.need.digest;
        if self.decoder.as_mut().is_some_and(|queue| queue.submit(digest, Arc::clone(bytes), decoded)) {
            self.held_bytes.decoding += decoded;
            let entry = || Decoding { bytes: Arc::clone(bytes), waits: Vec::new() };
            self.decoding.entry(digest).or_insert_with(entry).waits.push(wait.clone());
            return Ok(false);
        }
        self.store_image(wait, decode_image_bytes(bytes).map(Decoded::plain))
    }

    /// Stores the decoded pixels of the image `wait` describes. Returns false, and leaves it out, when there are none.
    fn store_image(&mut self, wait: &ImageWait, picture: Picture) -> Result<bool, WireError> {
        let Some(Decoded { width, height, rgba, mips }) = picture else {
            eprintln!("ract-client: {} is not an image; drawing without it", wait.need.path);
            return Ok(false);
        };
        let decoded = rgba.len();
        self.images.insert(ImageMsg { key: wait.key, width, height, rgba })?;
        if let (Some(mips), Some(stored)) = (mips, self.images.get(wait.key)) {
            attach_prepared(&stored.rgba, mips);
        }
        self.images_taken += 1;
        self.held_bytes.images += decoded;
        Ok(true)
    }

    /// The pixels the client has under `key`. A client of `PointerMode::Tree` draws the image nodes of its tree with them.
    pub fn image(&self, key: u64) -> Option<&StoredImage> {
        self.images.get(key)
    }

    /// How many images have come in. It rises with each one, so a screen drawn without some pixels knows when to look again.
    pub fn images_taken(&self) -> u64 {
        self.images_taken
    }

    /// The sans family received since the last call, if it changed.
    pub fn take_sans(&mut self) -> Option<String> {
        self.sans.take()
    }

    /// Whether a frame arrived since the last call. The window redraws when it has.
    pub fn take_frame_changed(&mut self) -> bool {
        std::mem::take(&mut self.frame_changed)
    }

    /// Moves the content of the scroll view `id` to `offset` on the client, with no round trip. Returns whether it moved. A
    /// view the frame does not let the client move, an unknown id, or the offset the view is at already changes nothing.
    pub fn scroll(&mut self, id: &str, offset: f32) -> bool {
        let Some(state) = self.scrolls.get_mut(id) else { return false };
        if state.local == offset {
            return false;
        }
        let before = std::mem::replace(&mut state.local, offset);
        if self.rebuild() {
            self.frame_changed = true;
            self.held = false;
            return true;
        }
        if let Some(state) = self.scrolls.get_mut(id) {
            state.local = before;
        }
        false
    }

    /// Whether the last frame could not be drawn, because it cannot move a view the client has moved. The server has to hear
    /// the offset of that view (see `take_scroll_syncs`) before the frame can be drawn.
    pub fn held(&self) -> bool {
        self.held
    }

    /// The offset the client shows the scroll view `id` at, once it has moved it. None for a view the client has not moved.
    pub fn local_scroll(&self, id: &str) -> Option<f32> {
        self.scrolls.get(id).map(|state| state.local)
    }

    /// The scroll views of the last frame the server sent, in paint order, as the server marked them.
    pub fn scroll_views(&self) -> Vec<ScrollMark> {
        self.views.clone()
    }

    /// The offset the server last painted the scroll view `id` at, in the last frame it sent. None when no frame has marked it.
    pub fn server_scroll(&self, id: &str) -> Option<f32> {
        self.scrolls.get(id).map(|state| state.seen)
    }

    /// Takes a wheel turn at (x, y), when the innermost view there is one the client moves itself. That is the view the
    /// server's wheel would pick, and the turn is the client's whether or not the view moves: at its end the server would
    /// move nothing either. Returns false, and changes nothing, when the server has to take the turn.
    fn turn_local(&mut self, x: f32, y: f32, dy: f32) -> bool {
        let Some(mark) = self.views.iter().filter(|m| m.rect.contains(x, y)).max_by_key(|m| m.order).cloned() else {
            return false;
        };
        if !(mark.local && self.views.iter().filter(|m| m.id == mark.id).count() == 1) {
            return false;
        }
        let local = self.scrolls.get(&mark.id).map_or(mark.offset, |state| state.local);
        match scroll::wheel_offset(local, dy, scroll::content_height(mark.max_bottom), mark.rect.height) {
            None => true,
            Some(next) => self.scroll(&mark.id, next),
        }
    }

    /// The scroll views whose offset the server must hear, as `(id, offset)` to send in `Event::Scroll`. A view is due when
    /// the client shows it at an offset the server has not been sent, and each due offset is taken here as sent, so it is not
    /// offered again until the server has painted it. A connection that drops takes them back (see `begin`).
    pub fn take_scroll_syncs(&mut self) -> Vec<(String, f32)> {
        let mut due = Vec::new();
        for (id, state) in self.scrolls.iter_mut() {
            let needed = match state.sent.last() {
                Some(last) => *last != state.local,
                None => state.seen != state.local,
            };
            if needed {
                state.sent.push(state.local);
                due.push((id.clone(), state.local));
            }
        }
        due
    }

    /// The display list to draw: the last frame, with any image left out that the connection has no pixels for.
    pub fn display(&self) -> &[DisplayCommand] {
        &self.display
    }

    /// Moves the pointer to (x, y), in the frame's coordinates, and resolves the hover states that change. Returns whether
    /// a drawn quad changed. Nothing goes to the server: `needs_pointer` says when it must hear the pointer.
    pub fn pointer(&mut self, x: f32, y: f32) -> bool {
        self.popup.pointer_move(x, y);
        let mut changed = self.popup.take_changed();
        self.pointer_at = Some((x, y));
        let hovered = hovered_ids(hit_regions(&self.slots), x, y);
        if hovered != self.hovered {
            self.hovered = hovered;
            changed |= self.resolve();
        }
        if changed {
            self.popup_changed();
        }
        changed
    }

    /// Whether the server has to hear the pointer: some element's hover state is one only the server can paint. While a
    /// popup is open the pointer is the popup's, and nothing goes up for it.
    pub fn needs_pointer(&self) -> bool {
        !self.popup.is_open() && self.slots.iter().any(|entry| !entry.slot.local)
    }

    /// The points that bring the server's pointer from `from` to `to`, in order, the last being `to`: where the server's
    /// pointer is (`from`, None when the client does not know it), and where it must go. A box the path crosses without
    /// either end inside it gets one point of its own inside it, so that the server runs its enter and its leave. None when
    /// the path touches no box that takes a pointer, so that nothing needs to go up. Nothing goes up while a popup is open.
    pub fn pointer_path(&self, from: Option<(f32, f32)>, to: (f32, f32)) -> Option<Vec<(f32, f32)>> {
        if self.popup.is_open() {
            return None;
        }
        let inside = |(x, y): (f32, f32)| self.regions.iter().any(|region| region.contains(x, y));
        let mut touched = inside(to);
        let mut crossed = Vec::new();
        if let Some(from) = from {
            touched |= inside(from);
            for region in &self.regions {
                if region.contains(from.0, from.1) || region.contains(to.0, to.1) {
                    continue;
                }
                if let Some((t0, t1)) = inside_part(region, from, to) {
                    touched = true;
                    // The middle of the part of the path inside the box lies inside it; the clamp keeps rounding inside too.
                    let t = (t0 + t1) / 2.0;
                    // Not `clamp`, which panics on a box the server gave a negative or undefined size.
                    let x = (from.0 + (to.0 - from.0) * t).max(region.x).min(region.x + region.width);
                    let y = (from.1 + (to.1 - from.1) * t).max(region.y).min(region.y + region.height);
                    crossed.push((t, (x, y)));
                }
            }
        }
        if !touched {
            return None;
        }
        crossed.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut path: Vec<(f32, f32)> = crossed.into_iter().map(|(_, point)| point).collect();
        path.push(to);
        Some(path)
    }

    /// Whether a select's popup is open.
    pub fn popup_open(&self) -> bool {
        self.popup.is_open()
    }

    /// The id and state of the open popup, if one is open.
    pub fn popup(&self) -> Option<(usize, PopupState)> {
        self.popup.opened().map(|open| (open.slot.id, open.state))
    }

    /// The selects of the last frame that a client may open, in paint order.
    pub fn selects(&self) -> &[SelectSlot] {
        &self.selects
    }

    /// Takes an input event of the window. It returns the event when the server has to hear it, and `None` when the open
    /// popup or a select took it: then nothing goes to the server. A choice comes back as `Event::Choose`, the only event
    /// a select sends.
    pub fn route(&mut self, event: Event) -> Option<Event> {
        let out = match event {
            Event::PointerDown { button, x, y } => {
                let outcome = self.popup.press_down(button == Button::Left, x, y, &self.selects);
                passed(outcome, Event::PointerDown { button, x, y })
            }
            Event::PointerUp { button, x, y } => {
                passed(self.popup.press_up(button == Button::Left, x, y), Event::PointerUp { button, x, y })
            }
            // A turn over a view the client moves itself is taken here, with no message, as the server would take it.
            Event::Wheel { x, y, dx, dy } => match self.popup.wheel(x, y, dy) {
                Outcome::Pass if self.turn_local(x, y, dy) => None,
                outcome => passed(outcome, Event::Wheel { x, y, dx, dy }),
            },
            Event::Key { virtual_key, down: true } => passed(self.popup.key_down(virtual_key), Event::Key { virtual_key, down: true }),
            Event::Key { virtual_key, down: false } => {
                passed(self.popup.key_up(virtual_key), Event::Key { virtual_key, down: false })
            }
            Event::Char { ch } => passed(self.popup.char(ch), Event::Char { ch }),
            other => {
                self.popup.other_input();
                Some(other)
            }
        };
        if self.popup.take_changed() {
            self.popup_changed();
        }
        out
    }

    /// Redraws after the popup's state changed.
    fn popup_changed(&mut self) {
        self.compose();
        self.frame_changed = true;
    }

    /// Sets `display` to the frame's commands followed by the open popup's, if there is one.
    fn compose(&mut self) {
        self.display.truncate(self.frame_len);
        if let Some(open) = self.popup.opened() {
            self.display.extend(select::commands(&open.slot, &open.state));
        }
    }

    /// Sets each local slot's quad to the style its hover state picks, as the server's paint picks it. Returns whether any
    /// quad changed.
    fn resolve(&mut self) -> bool {
        let mut changed = false;
        for entry in &self.slots {
            let Some(index) = entry.quad else { continue };
            let slot = &entry.slot;
            // A slot with no variant only gives the pointer its region.
            if slot.hover.is_none() && slot.ancestor.is_none() {
                continue;
            }
            let hovered = self.hovered.contains(&slot.id);
            let under = slot.anchors.iter().any(|anchor| self.hovered.contains(anchor));
            let style = hover_variant(&slot.base, slot.hover.as_ref(), slot.ancestor.as_ref(), hovered, under);
            match self.display.get_mut(index) {
                Some(DisplayCommand::Quad { style: drawn, .. }) if *drawn != *style => {
                    *drawn = style.clone();
                    changed = true;
                }
                // A run of a paragraph: what a local slot may change of its text, none of which moves it.
                Some(DisplayCommand::Text { color, italic, underline, strikeout, .. }) => {
                    let ink = Color { a: style.color.a * style.opacity, ..style.color };
                    let now = (ink, style.font_italic, style.text_underline, style.text_line_through);
                    if (*color, *italic, *underline, *strikeout) != now {
                        (*color, *italic, *underline, *strikeout) = now;
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        changed
    }

    /// Reads the server's offset of each view in a frame. An offset the client sent that the server has now painted is the
    /// client's own, and the server is caught up to it. Any other change of the server's offset is the server's, and the
    /// client takes it.
    fn reconcile(&mut self, views: &[(usize, ScrollMark)]) {
        for (_, mark) in views {
            let state = self
                .scrolls
                .entry(mark.id.clone())
                .or_insert_with(|| ScrollState { seen: mark.offset, local: mark.offset, sent: Vec::new() });
            if mark.offset != state.seen {
                match state.sent.iter().position(|sent| *sent == mark.offset) {
                    Some(at) => {
                        state.sent.drain(..=at);
                    }
                    None => {
                        state.local = mark.offset;
                        state.sent.clear();
                    }
                }
                state.seen = mark.offset;
            }
        }
        self.scrolls.retain(|id, _| views.iter().any(|(_, mark)| mark.id == *id));
    }

    /// Sets `display` from the last frame, with each scroll view the client has moved drawn at the client's offset. Returns
    /// false, and changes nothing shown, when a view the client has moved cannot be moved here: the frame does not mark it
    /// movable (a listener or a nested view is in it), or a second view has its id. The last display stays until the
    /// server's view agrees with the client's.
    fn rebuild(&mut self) -> bool {
        let items: Vec<Option<DisplayCommand>> =
            self.screen.commands().iter().map(|cmd| cmd.to_display(&self.images)).collect();
        let views: Vec<(usize, ScrollMark)> = items
            .iter()
            .enumerate()
            .filter_map(|(at, item)| match item {
                Some(DisplayCommand::Scroll(mark)) => Some((at, (**mark).clone())),
                _ => None,
            })
            .collect();
        self.reconcile(&views);
        self.views = views.iter().map(|(_, mark)| mark.clone()).collect();

        // A view's content is painted at the server's offset, so the client moves it by the difference to its own. The
        // content is the commands `first..end` from the mark, and the thumb is the command after `end`.
        let mut moves: Vec<(usize, usize, f32)> = Vec::new();
        let mut thumbs: Vec<(usize, ComputedRect)> = Vec::new();
        for (at, mark) in &views {
            let local = self.scrolls[&mark.id].local;
            if local == mark.offset {
                continue;
            }
            let unique = views.iter().filter(|(_, other)| other.id == mark.id).count() == 1;
            if !(mark.local && unique) {
                return false;
            }
            moves.push((at + mark.first as usize, at + mark.end as usize, mark.offset - local));
            if mark.thumb {
                if let Some(bar) = scroll::thumb(mark.rect, mark.border, mark.max_bottom, local) {
                    thumbs.push((at + mark.end as usize + 1, bar));
                }
            }
        }

        let mut display = Vec::with_capacity(items.len());
        let mut slots = Vec::new();
        let mut selects = Vec::new();
        let mut regions = Vec::new();
        for (at, item) in items.into_iter().enumerate() {
            let Some(mut cmd) = item else { continue };
            if matches!(cmd, DisplayCommand::Scroll(_)) {
                continue;
            }
            if let Some((_, bar)) = thumbs.iter().find(|(thumb, _)| *thumb == at) {
                if let DisplayCommand::Quad { rect, .. } = &mut cmd {
                    *rect = *bar;
                }
            }
            let by: f32 = moves.iter().filter(|m| m.0 <= at && at < m.1).map(|m| m.2).sum();
            // A hover slot moves its region with its box, and the region is cut to the views around it below.
            if let DisplayCommand::Hover(slot) = &mut cmd {
                if let Some(region) = slot.region.as_mut() {
                    region.y += by;
                }
            } else if by != 0.0 && !shift(&mut cmd, by) {
                return false;
            }
            match cmd {
                DisplayCommand::Hover(slot) => {
                    // A local slot's quad is the next command drawn, so it is at the index the list has now.
                    let quad = slot.local.then_some(display.len());
                    let clip = clip_at(&views, at);
                    slots.push(Slot { slot: *slot, quad, clip });
                }
                // A popup of rows with no height cannot be scrolled, so such a select is left to the server.
                DisplayCommand::Select(slot) if slot.look.font_size > 0.0 => selects.push(*slot),
                DisplayCommand::Select(_) => {}
                DisplayCommand::Pointer(rect) => regions.push(rect),
                cmd => display.push(cmd),
            }
        }
        // A view the client moved carries its hover regions with it, so the pointer, which did not move, may now be over other
        // rows. The hover state is the one under the pointer over the regions as they are now.
        if !moves.is_empty() {
            if let Some((x, y)) = self.pointer_at {
                self.hovered = hovered_ids(hit_regions(&slots), x, y);
            }
        }
        // An open popup stays open over a frame that leaves its select as it was. A frame that changes the select
        // (its options, its state, where it is) closes the popup, as the server's own popup would not survive it.
        self.popup.retain(&selects);
        self.selects = selects;
        self.frame_len = display.len();
        self.display = display;
        self.slots = slots;
        self.regions = regions;
        self.compose();
        self.resolve();
        true
    }
}

#[cfg(test)]
mod tests {
    use aura_layout::ComputedRect;

    use super::*;
    use crate::{AssetPolicy, Cmd, FrameSender, FrameUpdate, ImageSender};

    /// A 2x2 PNG, as a file in the app's folder holds it.
    const PNG: [u8; 134] = [
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x02,
        0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xB6, 0x0D, 0x24, 0x00, 0x00, 0x00, 0x01, 0x73, 0x52, 0x47,
        0x42, 0x00, 0xAE, 0xCE, 0x1C, 0xE9, 0x00, 0x00, 0x00, 0x04, 0x67, 0x41, 0x4D, 0x41, 0x00, 0x00, 0xB1, 0x8F, 0x0B, 0xFC,
        0x61, 0x05, 0x00, 0x00, 0x00, 0x09, 0x70, 0x48, 0x59, 0x73, 0x00, 0x00, 0x0E, 0xC3, 0x00, 0x00, 0x0E, 0xC3, 0x01, 0xC7,
        0x6F, 0xA8, 0x64, 0x00, 0x00, 0x00, 0x1B, 0x49, 0x44, 0x41, 0x54, 0x18, 0x57, 0x63, 0x38, 0x21, 0x27, 0xF7, 0x5F, 0xEE,
        0x84, 0xDC, 0x7F, 0x06, 0x39, 0xB9, 0x13, 0xFF, 0x19, 0x18, 0x18, 0xFE, 0x03, 0x00, 0x41, 0x80, 0x07, 0x09, 0xCD, 0x84,
        0xC7, 0xC1, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    /// The command of a 2x2 image with `key`, as a frame draws it.
    fn png_image(key: u64) -> DisplayCommand {
        DisplayCommand::Image {
            rect: ComputedRect { x: 0.0, y: 0.0, width: 2.0, height: 2.0 },
            key,
            rgba: std::sync::Arc::new(vec![3u8; 16]),
            width: 2,
            height: 2,
            border_radius: 0.0,
            opacity: 1.0,
            file: None,
        }
    }

    fn font_ref(digest: Digest) -> ServerMsg {
        ServerMsg::FontRef { path: "fonts/a.woff2".to_string(), digest, via: Via::Local }
    }

    fn clip(x: f32) -> DisplayCommand {
        DisplayCommand::PushClip(ComputedRect { x, y: 0.0, width: 1.0, height: 1.0 })
    }

    #[test]
    fn a_picture_over_the_pixel_ceiling_is_left_out() {
        let side = 6400;
        let mut file = std::io::Cursor::new(Vec::new());
        image::GrayImage::new(side, side).write_to(&mut file, image::ImageFormat::Png).unwrap();
        let file = file.into_inner();
        let digest = content_digest(&file);
        let mut mirror = Mirror::default();
        let path = "big.png".to_string();
        let reference = ServerMsg::ImageRef { key: 1, width: side, height: side, path, digest, via: Via::Local };
        mirror.apply(reference).unwrap();
        mirror.provide(digest, file).unwrap();
        assert!(mirror.images.get(1).is_none(), "a picture of {side}x{side} was decoded");
    }

    /// A mirror that decodes in a queue, whose decoder says which thread ran it.
    fn queued() -> (Mirror, std::sync::mpsc::Receiver<Option<String>>) {
        let (ran, threads) = std::sync::mpsc::channel();
        let decode = move |bytes: &[u8]| {
            let _ = ran.send(std::thread::current().name().map(str::to_string));
            decode_image_bytes(bytes).map(Decoded::plain)
        };
        let mut mirror = Mirror::default();
        mirror.set_decoder(DecodeQueue::with(Box::new(decode), usize::MAX));
        (mirror, threads)
    }

    /// A mirror whose decodes wait until the gate is dropped, and which says when one has started.
    fn held() -> (Mirror, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (started_tx, started) = std::sync::mpsc::channel();
        let (gate, gate_rx) = std::sync::mpsc::channel::<()>();
        let gate_rx = std::sync::Mutex::new(gate_rx);
        let decode = move |bytes: &[u8]| {
            let _ = started_tx.send(());
            let _ = gate_rx.lock().unwrap().recv();
            decode_image_bytes(bytes)
        };
        let mut mirror = Mirror::default();
        mirror.set_decoder(DecodeQueue::with_decoder(decode));
        (mirror, started, gate)
    }

    /// Takes what is loaded until a decode has started.
    fn start_decode(mirror: &mut Mirror, started: &std::sync::mpsc::Receiver<()>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while started.try_recv().is_err() {
            assert!(std::time::Instant::now() < deadline, "no decode started");
            std::thread::yield_now();
            mirror.take_decoded().unwrap();
        }
    }

    fn png_ref(key: u64) -> ServerMsg {
        let digest = content_digest(&PNG);
        ServerMsg::ImageRef { key, width: 2, height: 2, path: "img/a.png".to_string(), digest, via: Via::Local }
    }

    /// Takes the decoded pictures until none is being decoded.
    fn finish_decodes(mirror: &mut Mirror) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while mirror.decoding() {
            assert!(std::time::Instant::now() < deadline, "the picture was not decoded");
            std::thread::yield_now();
            assert_eq!(mirror.take_decoded(), Ok(Vec::new()));
        }
    }

    #[test]
    fn a_queued_picture_is_decoded_once_on_another_thread_and_drawn_when_taken() {
        let (mut mirror, threads) = queued();
        mirror.apply(png_ref(7)).unwrap();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&[png_image(7), png_image(8)]))).unwrap();
        mirror.provide(content_digest(&PNG), PNG.to_vec()).unwrap();
        // A second image of the same file, named while it is decoded, takes the same pixels.
        mirror.apply(png_ref(8)).unwrap();
        assert!(mirror.decoding() && mirror.needs().is_empty(), "it is not asked for again");
        assert!(mirror.display().is_empty(), "nothing is drawn until the pixels are taken");
        mirror.take_frame_changed();

        finish_decodes(&mut mirror);
        assert!(mirror.take_frame_changed(), "the window is told to draw the image");
        assert_eq!(mirror.display().len(), 2);
        let expected = decode_image_bytes(&PNG).unwrap().2;
        assert_eq!(*mirror.image(7).unwrap().rgba, expected);
        assert_eq!(*mirror.image(8).unwrap().rgba, expected);
        assert_eq!(threads.try_iter().collect::<Vec<_>>(), [Some("ract-decode".to_string())]);
        assert_eq!((mirror.held_bytes.decoding, mirror.held_bytes.images), (0, 32));
    }

    #[test]
    fn a_file_is_loaded_off_the_callers_thread_and_refused_by_who_brought_it() {
        let (mut mirror, _threads) = queued();
        mirror.apply(png_ref(7)).unwrap();
        let digest = content_digest(&PNG);
        let caller = std::thread::current().id();
        assert!(mirror.obtain(digest, move || {
            assert_ne!(std::thread::current().id(), caller);
            Some(b"another file".to_vec())
        }));
        assert!(mirror.needs().is_empty(), "it is not asked for while it loads");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let refused = loop {
            let refused = mirror.take_decoded().unwrap();
            if !refused.is_empty() {
                break refused;
            }
            assert!(std::time::Instant::now() < deadline, "no refusal");
        };
        assert_eq!(refused, [digest], "the server is asked for it");
        assert_eq!(mirror.needs().len(), 1, "the image still waits");

        // The same bytes from the server are an error.
        mirror.provide(digest, b"another file".to_vec()).unwrap();
        let error = loop {
            if let Err(error) = mirror.take_decoded() {
                break error;
            }
            assert!(std::time::Instant::now() < deadline, "no error");
        };
        assert_eq!(error, WireError::DigestMismatch { digest });
    }

    #[test]
    fn a_key_named_again_is_refused_while_its_picture_is_to_come_and_after() {
        let (mut mirror, started, gate) = held();
        let pixels = || ServerMsg::Image(ImageMsg { key: 7, width: 2, height: 2, rgba: vec![0; 16] });
        let refused = Err(WireError::ImageAlreadySent { key: 7 });
        mirror.apply(png_ref(7)).unwrap();
        // Waiting for its file.
        assert_eq!((mirror.apply(png_ref(7)), mirror.apply(pixels())), (refused.clone(), refused.clone()));
        mirror.provide(content_digest(&PNG), PNG.to_vec()).unwrap();
        // Loading, then decoding.
        assert_eq!(mirror.apply(png_ref(7)), refused);
        start_decode(&mut mirror, &started);
        assert_eq!((mirror.apply(png_ref(7)), mirror.apply(pixels())), (refused.clone(), refused.clone()));
        drop(gate);
        finish_decodes(&mut mirror);
        assert_eq!(mirror.apply(png_ref(7)), refused);
        // A new connection starts with no key taken.
        mirror.begin(true);
        assert_eq!(mirror.apply(png_ref(7)), Ok(()));
    }

    #[test]
    fn a_picture_decoded_for_the_connection_before_is_dropped() {
        let (mut mirror, started, gate) = held();
        mirror.apply(png_ref(7)).unwrap();
        mirror.provide(content_digest(&PNG), PNG.to_vec()).unwrap();
        start_decode(&mut mirror, &started);
        // The decode that runs gives its result to a connection that is gone.
        mirror.begin(true);
        assert!(!mirror.decoding());
        drop(gate);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while mirror.decoder.as_mut().unwrap().is_pending() {
            assert!(std::time::Instant::now() < deadline, "the result did not come");
            std::thread::yield_now();
            mirror.take_decoded().unwrap();
        }
        assert!(mirror.image(7).is_none());
        assert_eq!((mirror.held_bytes.decoding, mirror.held_bytes.images, mirror.images_taken()), (0, 0, 0));
    }

    #[test]
    fn what_the_server_sends_past_the_ceiling_is_left_out() {
        let mut mirror = Mirror::default();
        mirror.held_bytes.limit = 40;
        for key in 1..=3 {
            mirror.apply(ServerMsg::Image(ImageMsg { key, width: 2, height: 2, rgba: vec![0; 16] })).unwrap();
        }
        assert!(mirror.images.get(2).is_some(), "what fits is kept");
        assert!(mirror.images.get(3).is_none(), "what does not fit is not");
        mirror.apply(ServerMsg::Font { data: vec![1; 8] }).unwrap();
        mirror.apply(ServerMsg::Font { data: vec![2] }).unwrap();
        assert_eq!(mirror.take_fonts(), vec![vec![1; 8]]);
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

    /// A scroll view as the server frames it at `offset`: its viewport clip, then its one content clip, which is painted at
    /// `10 - offset`, then the end of the content.
    fn view(offset: f32, local: bool) -> Vec<DisplayCommand> {
        let mark = ScrollMark {
            id: "list".into(),
            order: 0,
            rect: ComputedRect { x: 0.0, y: 0.0, width: 100.0, height: 50.0 },
            border: [0.0; 3],
            max_bottom: 200.0,
            offset,
            local,
            first: 2,
            end: 3,
            thumb: false,
        };
        let content = DisplayCommand::PushClip(ComputedRect { x: 0.0, y: 10.0 - offset, width: 1.0, height: 1.0 });
        vec![DisplayCommand::Scroll(Box::new(mark)), clip(0.0), content, DisplayCommand::PopClip]
    }

    fn content_y(mirror: &Mirror) -> f32 {
        match &mirror.display()[1] {
            DisplayCommand::PushClip(rect) => rect.y,
            other => panic!("the content clip is at 1: {other:?}"),
        }
    }

    #[test]
    fn a_view_the_client_moved_is_held_when_a_frame_cannot_move_it_and_drawn_when_the_server_agrees() {
        let mut sender = FrameSender::default();
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(sender.update(&view(0.0, true)))).unwrap();
        assert!(mirror.take_frame_changed());

        assert!(mirror.scroll("list", 40.0));
        assert!(mirror.take_frame_changed());
        assert_eq!(content_y(&mirror), -30.0, "the client draws the content at 40");
        assert_eq!(mirror.take_scroll_syncs(), vec![("list".to_string(), 40.0)]);

        // The next frame marks the view as not movable, and the server is still at 0. The client keeps the list it shows,
        // and draws nothing new.
        mirror.apply(ServerMsg::Frame(sender.update(&view(0.0, false)))).unwrap();
        assert!(!mirror.take_frame_changed(), "a held frame draws nothing new");
        assert_eq!(content_y(&mirror), -30.0, "the held display stays at the client's offset");

        // The server hears 40, and its frame at 40 is drawn as the server draws it.
        mirror.apply(ServerMsg::Frame(sender.update(&view(40.0, false)))).unwrap();
        assert!(mirror.take_frame_changed());
        assert_eq!(content_y(&mirror), -30.0, "the server's own frame at 40 is what is drawn");
        assert!(mirror.take_scroll_syncs().is_empty(), "the server has the offset");
    }

    #[test]
    fn a_view_the_client_cannot_move_is_not_moved_and_the_scroll_is_refused() {
        let mut sender = FrameSender::default();
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(sender.update(&view(0.0, false)))).unwrap();
        assert!(!mirror.scroll("list", 40.0), "the server's frame does not let the client move the list");
        assert_eq!(content_y(&mirror), 10.0);
        assert!(mirror.take_scroll_syncs().is_empty());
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
            file: None,
        };
        let list = [image];
        let pixels = ImageSender::default().take_new(&list, &AssetPolicy::default()).remove(0);
        let update = FrameSender::default().update(&list);

        // A frame before the pixels is drawn without the image, and does not panic.
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(update.clone())).unwrap();
        assert!(mirror.display().is_empty());

        // The pixels arrive, and the next frame draws the image.
        let mut mirror = Mirror::default();
        mirror.apply(pixels).unwrap();
        mirror.apply(ServerMsg::Frame(update)).unwrap();
        assert_eq!(mirror.display().len(), 1);
    }

    #[test]
    fn a_font_waits_for_its_file_and_holds_back_the_fonts_after_it() {
        let bytes = b"font a".to_vec();
        let digest = content_digest(&bytes);
        let mut mirror = Mirror::default();
        mirror.apply(font_ref(digest)).unwrap();
        mirror.apply(ServerMsg::Font { data: vec![2] }).unwrap();
        assert!(mirror.take_fonts().is_empty(), "the font after a waiting one waits too");
        assert_eq!(mirror.needs(), vec![Need { path: "fonts/a.woff2".to_string(), digest, via: Via::Local }]);

        // Bytes that do not hash to the digest change nothing.
        assert_eq!(mirror.provide(digest, b"font b".to_vec()), Err(WireError::DigestMismatch { digest }));
        assert!(mirror.take_fonts().is_empty());
        assert_eq!(mirror.needs().len(), 1);

        mirror.provide(digest, bytes.clone()).unwrap();
        assert_eq!(mirror.take_fonts(), vec![bytes, vec![2]]);
        assert!(mirror.needs().is_empty());
    }

    #[test]
    fn a_font_the_client_has_already_is_registered_at_once() {
        let bytes = b"font a".to_vec();
        let digest = content_digest(&bytes);
        let mut mirror = Mirror::default();
        mirror.provide(digest, bytes.clone()).unwrap();
        mirror.apply(font_ref(digest)).unwrap();
        assert_eq!(mirror.take_fonts(), vec![bytes]);
        assert!(mirror.needs().is_empty());
    }

    #[test]
    fn an_image_ref_is_drawn_once_its_file_is_provided() {
        let digest = content_digest(&PNG);
        let list = [png_image(7)];
        let mut mirror = Mirror::default();
        let reference = ServerMsg::ImageRef { key: 7, width: 2, height: 2, path: "img/a.png".to_string(), digest, via: Via::Local };
        mirror.apply(reference).unwrap();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&list))).unwrap();
        assert!(mirror.display().is_empty(), "the image waits for its file");
        assert_eq!(mirror.needs().len(), 1);

        mirror.provide(digest, PNG.to_vec()).unwrap();
        assert_eq!(mirror.display().len(), 1);
        assert!(mirror.needs().is_empty());
        assert!(mirror.take_frame_changed(), "the window is told to draw the image");
    }

    #[test]
    fn an_image_file_of_another_size_than_the_server_gave_is_left_out() {
        let digest = content_digest(&PNG);
        let mut mirror = Mirror::default();
        let reference = ServerMsg::ImageRef { key: 7, width: 3, height: 3, path: "img/a.png".to_string(), digest, via: Via::Local };
        mirror.apply(reference).unwrap();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&[png_image(7)]))).unwrap();
        mirror.provide(digest, PNG.to_vec()).unwrap();
        assert!(mirror.display().is_empty(), "the file is 2x2, and the server said 3x3");
    }

    #[test]
    fn a_new_connection_forgets_the_images_it_waited_for_and_the_server_sends_them_again() {
        let digest = content_digest(&PNG);
        let reference = ServerMsg::ImageRef { key: 7, width: 2, height: 2, path: "img/a.png".to_string(), digest, via: Via::Local };
        let mut mirror = Mirror::default();
        mirror.apply(reference.clone()).unwrap();
        assert_eq!(mirror.needs().len(), 1);
        mirror.begin(true);
        assert!(mirror.needs().is_empty());
        mirror.apply(reference).unwrap();
        mirror.provide(digest, PNG.to_vec()).unwrap();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&[png_image(7)]))).unwrap();
        assert_eq!(mirror.display().len(), 1);
    }

    #[test]
    fn bytes_the_server_sends_for_a_want_are_checked_like_any_others() {
        let bytes = b"font a".to_vec();
        let digest = content_digest(&bytes);
        let mut mirror = Mirror::default();
        mirror.apply(font_ref(digest)).unwrap();
        let wrong = ServerMsg::AssetBytes { digest, data: b"bad".to_vec() };
        assert_eq!(mirror.apply(wrong), Err(WireError::DigestMismatch { digest }));
        assert!(mirror.take_fonts().is_empty(), "nothing that came matched, so the font still waits");
        mirror.apply(ServerMsg::AssetBytes { digest, data: bytes.clone() }).unwrap();
        assert_eq!(mirror.take_fonts(), vec![bytes]);
    }

    fn quad_colour(mirror: &Mirror) -> Option<aura_layout::Color> {
        mirror.display().iter().find_map(|cmd| match cmd {
            DisplayCommand::Quad { style, .. } => Some(style.background_color),
            _ => None,
        })
    }

    #[test]
    fn a_local_hover_slot_switches_its_quad_with_the_pointer_and_is_not_drawn() {
        use aura_layout::Color;
        let rect = ComputedRect { x: 0.0, y: 0.0, width: 10.0, height: 10.0 };
        let base = aura_layout::Style { background_color: Color::rgba(255, 255, 255, 1.0), ..Default::default() };
        let hover = aura_layout::Style { background_color: Color::rgba(255, 0, 0, 1.0), ..Default::default() };
        let red = Color::rgba(255, 0, 0, 1.0);
        let white = Color::rgba(255, 255, 255, 1.0);
        let list = [
            DisplayCommand::Hover(Box::new(HoverSlot {
                id: 3,
                region: Some(rect),
                anchors: vec![],
                base: base.clone(),
                hover: Some(hover),
                ancestor: None,
                local: true,
            })),
            DisplayCommand::Quad { rect, style: base },
        ];
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&list))).unwrap();
        assert_eq!(mirror.display().len(), 1, "the marker is not drawn");
        assert!(!mirror.needs_pointer(), "a local hover needs no pointer");
        assert_eq!(quad_colour(&mirror), Some(white));

        assert!(mirror.pointer(5.0, 5.0), "the pointer entered the region");
        assert_eq!(quad_colour(&mirror), Some(red));
        assert!(!mirror.pointer(5.0, 5.0), "the same place changes nothing");
        assert!(mirror.pointer(50.0, 50.0), "the pointer left the region");
        assert_eq!(quad_colour(&mirror), Some(white));
    }

    #[test]
    fn a_server_hover_slot_says_the_pointer_must_be_sent() {
        let rect = ComputedRect { x: 0.0, y: 0.0, width: 10.0, height: 10.0 };
        let list = [DisplayCommand::Hover(Box::new(HoverSlot {
            id: 0,
            region: Some(rect),
            anchors: vec![],
            base: aura_layout::Style::default(),
            hover: Some(aura_layout::Style { z_index: 2, ..Default::default() }),
            ancestor: None,
            local: false,
        }))];
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&list))).unwrap();
        assert!(mirror.needs_pointer());
        assert!(mirror.display().is_empty());
    }

    #[test]
    fn a_hover_slot_survives_the_wire() {
        let rect = ComputedRect { x: 1.0, y: 2.0, width: 3.0, height: 4.0 };
        let slot = HoverSlot {
            id: 7,
            region: Some(rect),
            anchors: vec![2, 5],
            base: aura_layout::Style::default(),
            hover: None,
            ancestor: Some(aura_layout::Style { z_index: 4, ..Default::default() }),
            local: true,
        };
        let cmd = Cmd::from_display(&DisplayCommand::Hover(Box::new(slot)));
        let back = cmd.to_display(&ImageStore::default()).unwrap();
        let DisplayCommand::Hover(back) = back else { panic!("a hover slot") };
        assert_eq!((back.id, back.anchors.clone(), back.local), (7, vec![2, 5], true));
        assert_eq!(back.region.map(|r| (r.x, r.y, r.width, r.height)), Some((1.0, 2.0, 3.0, 4.0)));
        assert_eq!(back.ancestor.map(|s| s.z_index), Some(4));
        assert!(back.hover.is_none());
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
    fn a_font_whose_file_was_unavailable_is_taken_on_a_resumed_connection() {
        let file = vec![9; 8];
        let digest = content_digest(&file);
        let reference = || ServerMsg::FontRef { path: "f.ttf".to_string(), digest, via: Via::Local };
        let mut mirror = Mirror::default();
        mirror.apply(reference()).unwrap();
        mirror.apply(ServerMsg::AssetUnavailable { digest, reason: "busy".to_string() }).unwrap();
        mirror.begin(true);
        mirror.apply(reference()).unwrap();
        mirror.provide(digest, file.clone()).unwrap();
        assert_eq!(mirror.take_fonts(), vec![file]);
    }

    #[test]
    fn a_new_session_counts_its_fonts_from_the_start() {
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Font { data: vec![1] }).unwrap();
        mirror.take_fonts();
        // The session expired, and the new one sends its own font.
        mirror.begin(false);
        mirror.apply(ServerMsg::Font { data: vec![2] }).unwrap();
        mirror.take_fonts();
        mirror.begin(true);
        mirror.apply(ServerMsg::Font { data: vec![2] }).unwrap();
        mirror.apply(ServerMsg::Font { data: vec![3] }).unwrap();
        assert_eq!(mirror.take_fonts(), vec![vec![3]]);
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

    /// A mirror holding a frame that marks each of `regions` as a box that takes a pointer.
    fn pointer_frame(regions: &[ComputedRect]) -> Mirror {
        let list: Vec<DisplayCommand> = regions.iter().map(|r| DisplayCommand::Pointer(*r)).collect();
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&list))).unwrap();
        assert!(mirror.display().is_empty(), "a pointer marker draws nothing");
        mirror
    }

    #[test]
    fn a_pointer_box_turned_inside_out_does_not_panic() {
        let rect = ComputedRect { x: 10.0, y: 10.0, width: -5.0, height: -5.0 };
        let mirror = pointer_frame(&[rect]);
        assert!(mirror.pointer_path(Some((0.0, 0.0)), (20.0, 20.0)).is_some());
    }

    #[test]
    fn a_select_whose_rows_would_have_no_height_is_not_opened() {
        let mut frame = select_frame(20, 15);
        if let DisplayCommand::Select(slot) = &mut frame[0] {
            slot.look.font_size = -6.5;
        }
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&frame))).unwrap();
        mirror.route(Event::PointerDown { button: Button::Left, x: 20.0, y: 20.0 });
        mirror.route(Event::PointerUp { button: Button::Left, x: 20.0, y: 20.0 });
        // With the popup open, a wheel turn over rows of no height overflows.
        if mirror.popup_open() {
            let lay = select::layout(&mirror.selects()[0]);
            mirror.route(Event::Wheel { x: lay.box_rect.x + 5.0, y: lay.box_rect.y + 1.0, dx: 0.0, dy: -100.0 });
        }
        assert!(!mirror.popup_open());
    }

    #[test]
    fn a_pointer_box_survives_the_wire_and_draws_nothing() {
        let rect = ComputedRect { x: 1.0, y: 2.0, width: 3.0, height: 4.0 };
        let cmd = Cmd::from_display(&DisplayCommand::Pointer(rect));
        let Some(DisplayCommand::Pointer(back)) = cmd.to_display(&ImageStore::default()) else { panic!("a pointer box") };
        assert_eq!((back.x, back.y, back.width, back.height), (1.0, 2.0, 3.0, 4.0));
        assert!(pointer_frame(&[rect]).display().is_empty());
    }

    #[test]
    fn a_path_that_touches_no_pointer_box_needs_no_message() {
        let mirror = pointer_frame(&[ComputedRect { x: 100.0, y: 100.0, width: 50.0, height: 50.0 }]);
        assert_eq!(mirror.pointer_path(Some((0.0, 0.0)), (10.0, 10.0)), None);
        assert_eq!(mirror.pointer_path(None, (10.0, 10.0)), None);
    }

    #[test]
    fn a_path_into_or_out_of_a_pointer_box_ends_at_its_point() {
        let mirror = pointer_frame(&[ComputedRect { x: 100.0, y: 100.0, width: 50.0, height: 50.0 }]);
        assert_eq!(mirror.pointer_path(Some((0.0, 0.0)), (120.0, 120.0)), Some(vec![(120.0, 120.0)]));
        assert_eq!(mirror.pointer_path(None, (120.0, 120.0)), Some(vec![(120.0, 120.0)]));
        assert_eq!(mirror.pointer_path(Some((120.0, 120.0)), (0.0, 0.0)), Some(vec![(0.0, 0.0)]));
    }

    #[test]
    fn a_path_across_a_pointer_box_gets_a_point_inside_it() {
        let rect = ComputedRect { x: 100.0, y: 100.0, width: 50.0, height: 50.0 };
        let mirror = pointer_frame(&[rect]);
        // Left of the box to right of it, along y = 120: the part inside the box is x from 100 to 150.
        let path = mirror.pointer_path(Some((0.0, 120.0)), (300.0, 120.0)).unwrap();
        assert_eq!(path.len(), 2, "one point inside the box, then the pointer: {path:?}");
        assert!(rect.contains(path[0].0, path[0].1), "{path:?}");
        assert_eq!(path[1], (300.0, 120.0));
    }

    #[test]
    fn a_path_across_two_pointer_boxes_visits_them_in_order() {
        let first = ComputedRect { x: 100.0, y: 100.0, width: 50.0, height: 50.0 };
        let second = ComputedRect { x: 200.0, y: 100.0, width: 50.0, height: 50.0 };
        // The paint order is not the path's: the frame lists the second box first.
        let mirror = pointer_frame(&[second, first]);
        let path = mirror.pointer_path(Some((0.0, 120.0)), (300.0, 120.0)).unwrap();
        assert_eq!(path.len(), 3, "{path:?}");
        assert!(first.contains(path[0].0, path[0].1), "{path:?}");
        assert!(second.contains(path[1].0, path[1].1), "{path:?}");
        assert_eq!(path[2], (300.0, 120.0));
    }

    /// A frame with one select of `count` options, selected `selected`, and its quad.
    fn select_frame(count: usize, selected: usize) -> Vec<DisplayCommand> {
        let rect = ComputedRect { x: 10.0, y: 10.0, width: 120.0, height: 30.0 };
        let options = (0..count).map(|i| (format!("v{i}"), format!("Option {i}"))).collect();
        let look = select::Look {
            background: aura_layout::Color::WHITE,
            border: aura_layout::Color::BLACK,
            color: aura_layout::Color::BLACK,
            font_size: 14.0,
            font_weight: 400,
            line_height: 1.2,
            letter_spacing: 0.0,
        };
        vec![
            DisplayCommand::Select(Box::new(SelectSlot { id: 3, rect, options, selected, viewport: (800.0, 600.0), look })),
            DisplayCommand::Quad { rect, style: aura_layout::Style::default() },
        ]
    }

    /// A mirror with the select's popup open: a click on the select, with no message to the server.
    fn open(count: usize, selected: usize) -> Mirror {
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&select_frame(count, selected)))).unwrap();
        assert!(!mirror.needs_pointer());
        assert_eq!(mirror.route(Event::PointerDown { button: Button::Left, x: 20.0, y: 20.0 }), None);
        assert_eq!(mirror.route(Event::PointerUp { button: Button::Left, x: 20.0, y: 20.0 }), None);
        assert!(mirror.popup_open(), "a click on the select opens its popup");
        mirror
    }

    /// The point at the middle of row `row` of the open popup, in the frame's coordinates.
    fn row_centre(mirror: &Mirror, row: usize) -> (f32, f32) {
        let lay = select::layout(&mirror.selects()[0]);
        (lay.box_rect.x + 5.0, lay.box_rect.y + 1.0 + lay.row_h * (row as f32 + 0.5))
    }

    #[test]
    fn opening_hovering_scrolling_and_closing_send_nothing_to_the_server() {
        let mut mirror = open(20, 0);
        // Hover moves the highlight, as the pointer crosses the options.
        let (x, y) = row_centre(&mirror, 4);
        assert!(mirror.pointer(x, y));
        assert_eq!(mirror.popup().map(|(_, state)| state.highlighted), Some(4));
        // A wheel turn inside the list scrolls it, and takes the wheel.
        assert_eq!(mirror.route(Event::Wheel { x, y, dx: 0.0, dy: -120.0 }), None);
        assert!(mirror.popup().map_or(false, |(_, state)| state.scroll > 0), "the list scrolled");
        // A click outside closes it, and the click is taken too.
        assert_eq!(mirror.route(Event::PointerDown { button: Button::Left, x: 500.0, y: 500.0 }), None);
        assert_eq!(mirror.route(Event::PointerUp { button: Button::Left, x: 500.0, y: 500.0 }), None);
        assert!(!mirror.popup_open());
    }

    #[test]
    fn a_release_on_another_option_chooses_it_once() {
        let mut mirror = open(3, 0);
        let (x, y) = row_centre(&mirror, 2);
        mirror.pointer(x, y);
        assert_eq!(mirror.route(Event::PointerDown { button: Button::Left, x, y }), None);
        assert_eq!(
            mirror.route(Event::PointerUp { button: Button::Left, x, y }),
            Some(Event::Choose { select: 3, index: 2, value: "v2".into(), x, y }),
            "exactly the choice goes up"
        );
        assert!(!mirror.popup_open(), "the choice closes the popup");
    }

    #[test]
    fn choosing_the_selected_option_sends_nothing() {
        let mut mirror = open(3, 1);
        let (x, y) = row_centre(&mirror, 1);
        assert_eq!(mirror.route(Event::PointerDown { button: Button::Left, x, y }), None);
        assert_eq!(mirror.route(Event::PointerUp { button: Button::Left, x, y }), None);
        assert!(!mirror.popup_open());
    }

    #[test]
    fn the_keyboard_moves_the_highlight_and_enter_chooses_it() {
        let mut mirror = open(5, 0);
        for key in [0x28, 0x28] {
            assert_eq!(mirror.route(Event::Key { virtual_key: key, down: true }), None);
            assert_eq!(mirror.route(Event::Key { virtual_key: key, down: false }), None, "the release is taken with the press");
        }
        assert_eq!(mirror.popup().map(|(_, state)| state.highlighted), Some(2));
        // The pointer was last at the click on the select, which is where the choice is reported.
        assert_eq!(mirror.route(Event::Key { virtual_key: 0x0D, down: true }), Some(Event::Choose {
            select: 3,
            index: 2,
            value: "v2".into(),
            x: 20.0,
            y: 20.0,
        }));
        assert_eq!(mirror.route(Event::Char { ch: '\r' }), None, "the character Enter types is dropped");
        assert_eq!(mirror.route(Event::Key { virtual_key: 0x0D, down: false }), None);
        assert_eq!(mirror.route(Event::Char { ch: 'a' }), Some(Event::Char { ch: 'a' }), "typing after the popup goes on");
    }

    #[test]
    fn escape_closes_without_a_choice_and_tab_goes_on_to_the_page() {
        let mut mirror = open(3, 0);
        assert_eq!(mirror.route(Event::Key { virtual_key: 0x1B, down: true }), None);
        assert!(!mirror.popup_open());
        assert_eq!(mirror.route(Event::Char { ch: '\u{1b}' }), None, "the character Escape types is dropped");

        let mut mirror = open(3, 0);
        assert_eq!(mirror.route(Event::Key { virtual_key: 0x09, down: true }), Some(Event::Key { virtual_key: 0x09, down: true }));
        assert!(!mirror.popup_open(), "Tab closes the popup");
    }

    #[test]
    fn a_press_outside_a_closed_select_goes_to_the_server() {
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(FrameSender::default().update(&select_frame(3, 0)))).unwrap();
        let down = Event::PointerDown { button: Button::Left, x: 500.0, y: 500.0 };
        assert_eq!(mirror.route(down.clone()), Some(down));
        let up = Event::PointerUp { button: Button::Left, x: 500.0, y: 500.0 };
        assert_eq!(mirror.route(up.clone()), Some(up), "the release of a press the server had goes to it too");
    }

    #[test]
    fn the_popup_is_drawn_after_the_frame_and_follows_its_state() {
        let mut mirror = open(3, 0);
        let (x, y) = row_centre(&mirror, 1);
        mirror.pointer(x, y);
        let (_, state) = mirror.popup().unwrap();
        let expected = select::commands(&mirror.selects()[0], &state);
        let drawn = mirror.display();
        let frame = select_frame(3, 0);
        // `DisplayCommand` has no equality, so the lists are compared as their debug forms.
        assert_eq!(format!("{:?}", &drawn[..1]), format!("{:?}", &frame[1..]), "the frame comes first, unchanged");
        assert_eq!(format!("{:?}", &drawn[1..]), format!("{expected:?}"), "the popup follows, as select::commands paints it");
    }

    #[test]
    fn a_frame_that_changes_the_select_closes_its_popup() {
        // One sender for the whole connection, so that the frames are numbered in sequence.
        let mut sender = FrameSender::default();
        let mut mirror = Mirror::default();
        mirror.apply(ServerMsg::Frame(sender.update(&select_frame(3, 0)))).unwrap();
        assert_eq!(mirror.route(Event::PointerDown { button: Button::Left, x: 20.0, y: 20.0 }), None);
        assert_eq!(mirror.route(Event::PointerUp { button: Button::Left, x: 20.0, y: 20.0 }), None);
        assert!(mirror.popup_open());
        // The same select in the same state keeps the popup open.
        mirror.apply(ServerMsg::Frame(sender.update(&select_frame(3, 0)))).unwrap();
        assert!(mirror.popup_open());
        // A new selected option closes it.
        mirror.apply(ServerMsg::Frame(sender.update(&select_frame(3, 2)))).unwrap();
        assert!(!mirror.popup_open());
    }
}
