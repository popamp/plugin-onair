//! The station: what plays, resampled, encoded to Ogg Opus and sent to
//! the Icecast server, with its connection from the request to a drop.
//! The time is what the player has fed: it feeds silence at the pace of
//! the clock when nothing plays, so the fed time runs with the clock.

use crate::icecast::{self, About, Server, Sound};
use crate::ogg::{self, Place};
use crate::opus::{self, Encoder, FRAME};
use crate::resample::Resampler;
use popamp_plugin_api::TrackMeta;

/// How long the server has to answer the request, in seconds.
pub const ANSWER_WAIT: f64 = 10.0;
/// How long a dropped station waits before it connects again, in seconds.
pub const RETRY_AFTER: f64 = 5.0;
/// Packets in one page: 200 ms.
const PAGE: usize = 10;
/// The most bytes that wait here for the player to take them; pages past
/// that are skipped whole, so a slow network costs gaps, not memory.
const OUTBOX_MAX: usize = 64 * 1024;
/// The longest comment of a stream, in bytes.
const COMMENT_MAX: usize = 1000;
const AGENT: &str = concat!("Popamp-OnAir/", env!("CARGO_PKG_VERSION"));
const VENDOR: &str = concat!("Popamp On Air ", env!("CARGO_PKG_VERSION"), ", libopus 1.3.1");

/// The player's connection functions.
pub trait Link {
    /// A handle, or why there is none.
    fn open(&mut self, address: &str, tls: bool) -> Result<u32, String>;
    /// How many bytes were taken, or why the connection is gone.
    fn write(&mut self, handle: u32, data: &[u8]) -> Result<usize, String>;
    /// What came, and why the connection is gone if it is.
    fn read(&mut self, handle: u32) -> (Vec<u8>, Option<String>);
    fn close(&mut self, handle: u32);
}

/// What the user set.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub server: Server,
    pub about: About,
    pub kbps: u32,
    /// 1 or 2.
    pub channels: usize,
    /// Connect again after a drop, once it was on air.
    pub reconnect: bool,
}

enum Conn {
    /// The request is sent; the answer comes in `got`.
    Asking {
        handle: u32,
        since: f64,
        got: Vec<u8>,
    },
    OnAir {
        handle: u32,
    },
    /// Dropped; it connects again at `until`.
    Waiting {
        until: f64,
    },
}

/// One Ogg Opus stream on air; a new track starts the next, so the
/// server shows its title.
struct Chain {
    pages: ogg::Stream,
    packets: Vec<Vec<u8>>,
    granule: u64,
}

pub struct Station {
    config: Config,
    conn: Conn,
    /// Seconds fed since the start.
    clock: f64,
    encoder: Encoder,
    /// The rate it resamples from, and how.
    resampler: Option<(u32, Resampler)>,
    /// Stereo at 48 kHz, less than a packet, or more until it is encoded.
    pending: Vec<f32>,
    chain: Option<Chain>,
    serial: u32,
    comments: Vec<String>,
    /// Bytes of whole pages the player has not taken yet.
    outbox: Vec<u8>,
    was_on_air: bool,
}

impl Station {
    /// Connects and asks to be the mount point's source; the answer comes
    /// with a later feed.
    pub fn start(config: Config, link: &mut impl Link) -> Result<Station, String> {
        let encoder = Encoder::new(config.channels, config.kbps)?;
        let mut station = Station {
            config,
            conn: Conn::Waiting { until: 0.0 },
            clock: 0.0,
            encoder,
            resampler: None,
            pending: Vec::new(),
            chain: None,
            serial: 0x6f6e_6169, // "onai"
            comments: Vec::new(),
            outbox: Vec::new(),
            was_on_air: false,
        };
        station.connect(link)?;
        Ok(station)
    }

    /// Takes what played, interleaved stereo at `rate`. An error ends the
    /// station and says why.
    pub fn feed(&mut self, link: &mut impl Link, rate: u32, music: &[f32]) -> Result<(), String> {
        if rate == 0 {
            return Ok(());
        }
        self.clock += (music.len() / 2) as f64 / rate as f64;
        self.poll(link)?;
        self.take(rate, music);
        self.encode()?;
        self.flush(link)
    }

    /// A new track: the stream on air ends and the next carries its tags.
    pub fn track(&mut self, link: &mut impl Link, tags: &TrackMeta) -> Result<(), String> {
        self.comments = comments_of(tags);
        if self.chain.is_some() {
            self.end_chain(link)?;
            self.begin_chain(link)?;
        }
        Ok(())
    }

    /// Ends the stream and closes the connection.
    pub fn stop(mut self, link: &mut impl Link) {
        if self.chain.is_some() {
            let _ = self.end_chain(link);
        }
        if let Some(handle) = self.handle() {
            link.close(handle);
        }
    }

    fn handle(&self) -> Option<u32> {
        match self.conn {
            Conn::Asking { handle, .. } | Conn::OnAir { handle } => Some(handle),
            Conn::Waiting { .. } => None,
        }
    }

    fn connect(&mut self, link: &mut impl Link) -> Result<(), String> {
        let server = &self.config.server;
        let handle = link.open(&server.address, server.tls)?;
        let sound = Sound { kbps: self.config.kbps, channels: self.config.channels, rate: opus::RATE };
        self.conn = Conn::Asking { handle, since: self.clock, got: Vec::new() };
        match link.write(handle, &server.request(&self.config.about, sound, AGENT)) {
            Ok(_) => Ok(()),
            Err(why) => self.dropped(link, why),
        }
    }

    /// Reads what the server said and moves the connection on.
    fn poll(&mut self, link: &mut impl Link) -> Result<(), String> {
        match &self.conn {
            Conn::Asking { handle, since, .. } => self.listen(link, *handle, *since),
            Conn::OnAir { handle } => match link.read(*handle) {
                (_, Some(why)) => self.dropped(link, why),
                _ => Ok(()),
            },
            Conn::Waiting { until } if self.clock >= *until => self.connect(link),
            Conn::Waiting { .. } => Ok(()),
        }
    }

    /// Waits for the answer to the request, [`ANSWER_WAIT`] at most.
    fn listen(&mut self, link: &mut impl Link, handle: u32, since: f64) -> Result<(), String> {
        let (data, gone) = link.read(handle);
        let Conn::Asking { got, .. } = &mut self.conn else { unreachable!("asking") };
        got.extend(data);
        match (icecast::answer(got, &self.config.server.mount), gone) {
            (Some(Ok(())), None) => self.go_on_air(link, handle),
            (Some(Err(why)), _) => {
                link.close(handle);
                Err(why)
            }
            (_, Some(why)) => self.dropped(link, why),
            (None, None) if self.clock - since > ANSWER_WAIT => self.dropped(link, format!("no answer in {ANSWER_WAIT} s")),
            (None, None) => Ok(()),
        }
    }

    fn go_on_air(&mut self, link: &mut impl Link, handle: u32) -> Result<(), String> {
        self.conn = Conn::OnAir { handle };
        self.was_on_air = true;
        self.outbox.clear();
        self.begin_chain(link)
    }

    /// The connection is gone: after being on air it waits and tries again,
    /// if the user wants that; otherwise the station ends.
    fn dropped(&mut self, link: &mut impl Link, why: String) -> Result<(), String> {
        if let Some(handle) = self.handle() {
            link.close(handle);
        }
        self.chain = None;
        self.outbox.clear();
        let why = format!("{}: {why}", self.config.server.address);
        if self.was_on_air && self.config.reconnect {
            self.conn = Conn::Waiting { until: self.clock + RETRY_AFTER };
            Ok(())
        } else {
            Err(why)
        }
    }

    fn take(&mut self, rate: u32, music: &[f32]) {
        if self.resampler.as_ref().is_none_or(|(from, _)| *from != rate) {
            self.resampler = Some((rate, Resampler::new(rate, opus::RATE)));
        }
        let (_, r) = self.resampler.as_mut().expect("set above");
        self.pending.extend(r.process(music));
    }

    /// Encodes whole packets; off air the sound is dropped.
    fn encode(&mut self) -> Result<(), String> {
        while self.pending.len() >= FRAME * 2 {
            let frame: Vec<f32> = self.pending.drain(..FRAME * 2).collect();
            let Some(chain) = self.chain.as_mut() else { continue };
            let pcm = match self.config.channels {
                1 => frame.as_chunks::<2>().0.iter().map(|[l, r]| (l + r) * 0.5).collect(),
                _ => frame,
            };
            chain.packets.push(self.encoder.encode(&pcm)?);
            chain.granule += FRAME as u64;
            if chain.packets.len() >= PAGE {
                let page = chain.pages.page(&std::mem::take(&mut chain.packets), chain.granule, Place::Middle);
                self.send(page, false);
            }
        }
        Ok(())
    }

    fn begin_chain(&mut self, link: &mut impl Link) -> Result<(), String> {
        self.encoder.reset();
        self.serial = self.serial.wrapping_add(1);
        let mut pages = ogg::Stream::new(self.serial);
        let head = pages.page(&[self.encoder.head()], 0, Place::First);
        let tags = pages.page(&[opus::tags(VENDOR, &self.comments)], 0, Place::Middle);
        self.send(head, true);
        self.send(tags, true);
        self.chain = Some(Chain { pages, packets: Vec::new(), granule: 0 });
        self.flush(link)
    }

    fn end_chain(&mut self, link: &mut impl Link) -> Result<(), String> {
        if let Some(mut chain) = self.chain.take() {
            let last = chain.pages.page(&chain.packets, chain.granule, Place::Last);
            self.send(last, true);
        }
        self.flush(link)
    }

    /// Queues a page; one past the limit is skipped, unless the stream
    /// cannot be read without it.
    fn send(&mut self, page: Vec<u8>, needed: bool) {
        if needed || self.outbox.len() + page.len() <= OUTBOX_MAX {
            self.outbox.extend(page);
        }
    }

    /// Gives the player what it takes of the queue.
    fn flush(&mut self, link: &mut impl Link) -> Result<(), String> {
        let Conn::OnAir { handle } = self.conn else { return Ok(()) };
        if self.outbox.is_empty() {
            return Ok(());
        }
        match link.write(handle, &self.outbox) {
            Ok(taken) => {
                self.outbox.drain(..taken.min(self.outbox.len()));
                Ok(())
            }
            Err(why) => self.dropped(link, why),
        }
    }
}

/// The tags a stream carries, as Vorbis comments.
fn comments_of(tags: &TrackMeta) -> Vec<String> {
    [("TITLE", &tags.title), ("ARTIST", &tags.artist), ("ALBUM", &tags.album)]
        .into_iter()
        .filter_map(|(key, value)| value.as_deref().map(|v| (key, v.trim())))
        .filter(|(_, v)| !v.is_empty())
        .map(|(key, v)| clip(format!("{key}={v}"), COMMENT_MAX))
        .collect()
}

fn clip(mut s: String, max: usize) -> String {
    if s.len() > max {
        let end = (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
        s.truncate(end);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ogg::read_pages;

    /// A server in a test: what was opened and sent, what it answers.
    #[derive(Default)]
    struct Fake {
        opened: Vec<String>,
        sent: Vec<Vec<u8>>,
        answers: std::collections::VecDeque<(Vec<u8>, Option<String>)>,
        closed: Vec<u32>,
        /// How many bytes a write takes; all when none.
        room: Option<usize>,
        refuse_open: Option<String>,
    }

    impl Link for Fake {
        fn open(&mut self, address: &str, _: bool) -> Result<u32, String> {
            if let Some(why) = &self.refuse_open {
                return Err(why.clone());
            }
            self.opened.push(address.into());
            self.sent.push(Vec::new());
            Ok(self.opened.len() as u32)
        }

        fn write(&mut self, handle: u32, data: &[u8]) -> Result<usize, String> {
            let n = self.room.map_or(data.len(), |r| r.min(data.len()));
            self.sent[handle as usize - 1].extend(&data[..n]);
            Ok(n)
        }

        fn read(&mut self, _: u32) -> (Vec<u8>, Option<String>) {
            self.answers.pop_front().unwrap_or_default()
        }

        fn close(&mut self, handle: u32) {
            self.closed.push(handle);
        }
    }

    impl Fake {
        fn answer(&mut self, text: &str) {
            self.answers.push_back((text.as_bytes().to_vec(), None));
        }

        fn hang_up(&mut self, why: &str) {
            self.answers.push_back((Vec::new(), Some(why.into())));
        }

        /// What went out on the `n`th connection after the request.
        fn stream(&self, n: usize) -> Vec<ogg::Read> {
            let sent = &self.sent[n];
            let body = sent.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            read_pages(&sent[body..])
        }
    }

    fn config(reconnect: bool) -> Config {
        Config {
            server: Server::new("radio.example:8000", false, "/live", "", "hackme").unwrap(),
            about: About { name: "Night".into(), ..About::default() },
            kbps: 96,
            channels: 2,
            reconnect,
        }
    }

    /// `seconds` of a quiet tone at `rate`, fed in pieces of 50 ms.
    fn play(s: &mut Station, link: &mut Fake, rate: u32, seconds: f64) -> Result<(), String> {
        let piece: Vec<f32> = (0..rate as usize / 20).flat_map(|i| [(i as f32 * 0.05).sin() * 0.1; 2]).collect();
        for _ in 0..(seconds * 20.0).round() as usize {
            s.feed(link, rate, &piece)?;
        }
        Ok(())
    }

    fn on_air(reconnect: bool) -> (Station, Fake) {
        let mut link = Fake::default();
        let mut s = Station::start(config(reconnect), &mut link).unwrap();
        link.answer("HTTP/1.1 100 Continue\r\n\r\n");
        play(&mut s, &mut link, 44_100, 1.0).unwrap();
        (s, link)
    }

    fn tags_of(page: &ogg::Read) -> String {
        String::from_utf8_lossy(&page.packets[0]).into_owned()
    }

    #[test]
    fn it_asks_the_server_and_streams_ogg_opus_once_the_server_says_yes() {
        let mut link = Fake::default();
        let mut s = Station::start(config(false), &mut link).unwrap();
        assert_eq!(link.opened, ["radio.example:8000"]);
        assert!(link.sent[0].starts_with(b"PUT /live HTTP/1.1\r\n"));
        play(&mut s, &mut link, 44_100, 0.5).unwrap();
        assert!(link.sent[0].ends_with(b"\r\n\r\n"), "no sound before the answer");
        link.answer("HTTP/1.1 100 Continue\r\n\r\n");
        play(&mut s, &mut link, 44_100, 2.0).unwrap();
        let pages = link.stream(0);
        assert_eq!(pages[0].place, Place::First);
        assert!(pages[0].packets[0].starts_with(b"OpusHead"));
        assert!(tags_of(&pages[1]).starts_with("OpusTags"));
        let audio = &pages[2..];
        assert!(audio.len() >= 9, "about 2 s in pages of 200 ms: {}", audio.len());
        for (n, p) in audio.iter().enumerate() {
            assert_eq!(p.packets.len(), PAGE);
            assert_eq!(p.granule, ((n + 1) * PAGE * FRAME) as u64, "the position counts 48 kHz frames");
            assert_eq!(p.serial, pages[0].serial);
            assert_eq!(p.sequence, n as u32 + 2);
        }
    }

    #[test]
    fn a_refusal_ends_the_station_with_the_reason() {
        let mut link = Fake::default();
        let mut s = Station::start(config(true), &mut link).unwrap();
        link.answers.push_back((b"HTTP/1.0 401 Authentication Required\r\n\r\n".to_vec(), Some("closed".into())));
        let why = play(&mut s, &mut link, 48_000, 0.1).unwrap_err();
        assert_eq!(why, "the server refused the user name or the password", "the answer counts, not the close after it");
        assert_eq!(link.closed, [1]);
    }

    #[test]
    fn a_server_that_says_nothing_ends_the_station_after_a_while() {
        let mut link = Fake::default();
        let mut s = Station::start(config(true), &mut link).unwrap();
        play(&mut s, &mut link, 48_000, ANSWER_WAIT - 0.5).unwrap();
        let why = play(&mut s, &mut link, 48_000, 1.0).unwrap_err();
        assert_eq!(why, "radio.example:8000: no answer in 10 s");
    }

    #[test]
    fn a_server_that_cannot_be_reached_ends_the_station_even_with_reconnect() {
        let mut link = Fake::default();
        let mut s = Station::start(config(true), &mut link).unwrap();
        link.hang_up("connection refused");
        assert_eq!(play(&mut s, &mut link, 48_000, 0.1).unwrap_err(), "radio.example:8000: connection refused");
        let not_allowed = Fake { refuse_open: Some("radio.example:8000 is not allowed".into()), ..Fake::default() };
        assert_eq!(Station::start(config(true), &mut { not_allowed }).err().unwrap(), "radio.example:8000 is not allowed");
    }

    #[test]
    fn after_a_drop_it_connects_again_and_starts_a_new_stream() {
        let (mut s, mut link) = on_air(true);
        link.hang_up("connection reset");
        play(&mut s, &mut link, 44_100, RETRY_AFTER - 0.5).unwrap();
        assert_eq!(link.opened.len(), 1, "it waits before it tries again");
        play(&mut s, &mut link, 44_100, 1.0).unwrap();
        assert_eq!(link.opened.len(), 2);
        assert_eq!(link.closed, [1]);
        link.answer("HTTP/1.0 200 OK\r\n\r\n");
        play(&mut s, &mut link, 44_100, 1.0).unwrap();
        let (old, new) = (link.stream(0), link.stream(1));
        assert_eq!(new[0].place, Place::First, "the new connection gets the head first");
        assert_ne!(new[0].serial, old[0].serial);
    }

    #[test]
    fn without_reconnect_a_drop_ends_the_station() {
        let (mut s, mut link) = on_air(false);
        link.hang_up("connection reset");
        assert_eq!(play(&mut s, &mut link, 44_100, 0.1).unwrap_err(), "radio.example:8000: connection reset");
    }

    #[test]
    fn a_new_track_ends_the_stream_and_the_next_one_carries_its_title() {
        let (mut s, mut link) = on_air(false);
        let tags = TrackMeta { title: Some("Song".into()), artist: Some("Band".into()), album: Some(" ".into()), ..TrackMeta::default() };
        s.track(&mut link, &tags).unwrap();
        play(&mut s, &mut link, 48_000, 1.0).unwrap();
        let pages = link.stream(0);
        let end = pages.iter().position(|p| p.place == Place::Last).expect("the first stream ends");
        let (first, next) = (&pages[..=end], &pages[end + 1..]);
        assert_eq!(
            first.last().unwrap().granule,
            first.iter().map(|p| p.packets.len() as u64).sum::<u64>() * FRAME as u64 - 2 * FRAME as u64
        );
        assert_eq!(next[0].place, Place::First);
        let tags = tags_of(&next[1]);
        assert!(tags.contains("TITLE=Song") && tags.contains("ARTIST=Band") && !tags.contains("ALBUM"), "{tags}");
        assert!(next[2].packets.len() == PAGE);
    }

    #[test]
    fn a_slow_network_loses_whole_pages_and_never_a_piece_of_one() {
        let (mut s, mut link) = on_air(false);
        link.room = Some(200);
        play(&mut s, &mut link, 48_000, 20.0).unwrap();
        link.room = None;
        play(&mut s, &mut link, 48_000, 0.2).unwrap();
        s.stop(&mut link);
        let pages = link.stream(0);
        let skipped = pages.windows(2).filter(|w| w[1].sequence != w[0].sequence + 1).count();
        assert!(skipped > 0, "200 bytes a feed is 32 kbps, less than the stream");
        assert_eq!(pages.last().unwrap().place, Place::Last, "every byte that went out is part of a whole page");
    }

    #[test]
    fn stop_ends_the_stream_and_closes() {
        let (s, mut link) = on_air(false);
        s.stop(&mut link);
        assert_eq!(link.stream(0).last().unwrap().place, Place::Last);
        assert_eq!(link.closed, [1]);
    }

    #[test]
    fn mono_is_one_channel_from_both() {
        let mut link = Fake::default();
        let mut s = Station::start(Config { channels: 1, ..config(false) }, &mut link).unwrap();
        link.answer("HTTP/1.1 100 Continue\r\n\r\n");
        play(&mut s, &mut link, 48_000, 0.5).unwrap();
        assert_eq!(link.stream(0)[0].packets[0][9], 1, "OpusHead says one channel");
        assert!(String::from_utf8_lossy(&link.sent[0]).contains("ice-channels=1"));
    }

    #[test]
    fn comments_are_clipped_on_a_character() {
        let long = TrackMeta { title: Some("я".repeat(COMMENT_MAX)), ..TrackMeta::default() };
        let c = comments_of(&long);
        assert!(c[0].len() <= COMMENT_MAX && c[0].starts_with("TITLE=я"));
    }
}
