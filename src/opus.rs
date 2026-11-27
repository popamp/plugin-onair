//! The Opus encoder: packets of 20 ms at 48 kHz, by libopus 1.3.1
//! ([unsafe-libopus](https://crates.io/crates/unsafe-libopus), libopus
//! transpiled to Rust, so it builds for wasm without a C compiler), and
//! the two header packets of an Ogg Opus stream (RFC 7845).

use unsafe_libopus as unsafe_op;

/// Opus always runs at 48 kHz here; the station resamples to it.
pub const RATE: u32 = 48_000;
/// Frames in one packet: 20 ms.
pub const FRAME: usize = 960;
/// The largest packet libopus makes for one frame.
const PACKET_MAX: usize = 1275;

pub struct Encoder {
    st: *mut unsafe_op::OpusEncoder,
    channels: usize,
    /// Frames of delay the decoder skips at the start: the encoder's lookahead.
    pre_skip: u16,
}

impl Encoder {
    /// An encoder for music, `channels` 1 or 2, at `kbps` (6 to 510).
    pub fn new(channels: usize, kbps: u32) -> Result<Encoder, String> {
        let mut error = 0;
        let st = unsafe { unsafe_op::opus_encoder_create(RATE as i32, channels as i32, unsafe_op::OPUS_APPLICATION_AUDIO, &mut error) };
        if st.is_null() || error != unsafe_op::OPUS_OK {
            return Err(format!("the Opus encoder does not start: {}", strerror(error)));
        }
        let mut lookahead = 0i32;
        let set = unsafe {
            [
                ctl(st, unsafe_op::OPUS_SET_BITRATE_REQUEST, Some(kbps as i32 * 1000)),
                ctl(st, unsafe_op::OPUS_SET_SIGNAL_REQUEST, Some(unsafe_op::OPUS_SIGNAL_MUSIC)),
                unsafe_op::opus_encoder_ctl_impl(st, unsafe_op::OPUS_GET_LOOKAHEAD_REQUEST, unsafe_op::varargs!(&mut lookahead)),
            ]
        };
        let encoder = Encoder { st, channels, pre_skip: lookahead as u16 };
        match set.into_iter().find(|&e| e != unsafe_op::OPUS_OK) {
            Some(e) => Err(format!("the Opus encoder refuses {kbps} kbps: {}", strerror(e))),
            None => Ok(encoder),
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn pre_skip(&self) -> u16 {
        self.pre_skip
    }

    /// One packet from [`FRAME`] frames, interleaved.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>, String> {
        assert_eq!(pcm.len(), FRAME * self.channels, "a packet takes one frame of samples");
        let mut packet = vec![0u8; PACKET_MAX];
        let n = unsafe { unsafe_op::opus_encode_float(self.st, pcm.as_ptr(), FRAME as i32, packet.as_mut_ptr(), PACKET_MAX as i32) };
        if n < 0 {
            return Err(format!("Opus cannot encode: {}", strerror(n)));
        }
        packet.truncate(n as usize);
        Ok(packet)
    }

    /// Forgets what came before, for a stream that starts anew.
    pub fn reset(&mut self) {
        unsafe { ctl(self.st, unsafe_op::OPUS_RESET_STATE, None) };
    }

    /// The first packet of a stream: `OpusHead`.
    pub fn head(&self) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.push(1); // version
        head.push(self.channels as u8);
        head.extend(self.pre_skip.to_le_bytes());
        head.extend(RATE.to_le_bytes()); // the rate of the input, for players that show it
        head.extend(0i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping: mono or stereo
        head
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { unsafe_op::opus_encoder_destroy(self.st) };
    }
}

/// The second packet of a stream: `OpusTags`, comments as `KEY=value`.
pub fn tags(vendor: &str, comments: &[String]) -> Vec<u8> {
    fn text(out: &mut Vec<u8>, s: &str) {
        out.extend((s.len() as u32).to_le_bytes());
        out.extend(s.as_bytes());
    }
    let mut out = b"OpusTags".to_vec();
    text(&mut out, vendor);
    out.extend((comments.len() as u32).to_le_bytes());
    for c in comments {
        text(&mut out, c);
    }
    out
}

/// An encoder setting with one number, or none. (The crate's
/// `opus_encoder_ctl!` cannot be used from outside it.)
unsafe fn ctl(st: *mut unsafe_op::OpusEncoder, request: i32, value: Option<i32>) -> i32 {
    match value {
        Some(v) => unsafe_op::opus_encoder_ctl_impl(st, request, unsafe_op::varargs!(v)),
        None => unsafe_op::opus_encoder_ctl_impl(st, request, unsafe_op::varargs!()),
    }
}

fn strerror(code: i32) -> String {
    match code {
        unsafe_op::OPUS_BAD_ARG => "a bad argument".into(),
        unsafe_op::OPUS_ALLOC_FAIL => "out of memory".into(),
        unsafe_op::OPUS_INTERNAL_ERROR => "an internal error".into(),
        other => format!("error {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, hz: f32) -> Vec<f32> {
        (0..frames).flat_map(|i| [(i as f32 * hz * std::f32::consts::TAU / RATE as f32).sin() * 0.5; 2]).collect()
    }

    fn decode(packets: &[Vec<u8>]) -> Vec<f32> {
        let mut error = 0;
        let dec = unsafe { unsafe_op::opus_decoder_create(RATE as i32, 2, &mut error) };
        assert_eq!(error, unsafe_op::OPUS_OK);
        let mut out = Vec::new();
        for p in packets {
            let mut pcm = vec![0f32; FRAME * 2];
            let n = unsafe { unsafe_op::opus_decode_float(dec, p.as_ptr(), p.len() as i32, pcm.as_mut_ptr(), FRAME as i32, 0) };
            assert_eq!(n, FRAME as i32);
            out.extend(pcm);
        }
        unsafe { unsafe_op::opus_decoder_destroy(dec) };
        out
    }

    #[test]
    fn what_it_encodes_decodes_to_the_same_sound_after_the_pre_skip() {
        let mut e = Encoder::new(2, 128).unwrap();
        let input = sine(FRAME * 50, 1000.0);
        let packets: Vec<Vec<u8>> = input.chunks(FRAME * 2).map(|c| e.encode(c).unwrap()).collect();
        let bytes: usize = packets.iter().map(Vec::len).sum();
        let kbps = bytes as f64 * 8.0 / 1000.0;
        assert!((100.0..160.0).contains(&kbps), "one second at about 128 kbps: {kbps}");
        let output = decode(&packets);
        let skip = e.pre_skip() as usize * 2;
        let (a, b) = (&input[FRAME * 10..FRAME * 80], &output[FRAME * 10 + skip..FRAME * 80 + skip]);
        let noise: f32 = a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum();
        let signal: f32 = a.iter().map(|x| x * x).sum();
        let snr = 10.0 * (signal / noise).log10();
        assert!(snr > 20.0, "the sound came back: SNR {snr} dB");
    }

    #[test]
    fn its_head_says_the_channels_and_the_pre_skip() {
        let e = Encoder::new(1, 64).unwrap();
        let head = e.head();
        assert_eq!(&head[..8], b"OpusHead");
        assert_eq!(head.len(), 19);
        assert_eq!(head[9], 1, "mono");
        assert_eq!(u16::from_le_bytes([head[10], head[11]]), e.pre_skip());
        assert!(e.pre_skip() > 0);
    }

    #[test]
    fn tags_are_a_vendor_and_comments_with_their_lengths() {
        let t = tags("Popamp", &["TITLE=Song".into()]);
        assert_eq!(
            t,
            [&b"OpusTags"[..], &6u32.to_le_bytes(), b"Popamp", &1u32.to_le_bytes(), &10u32.to_le_bytes(), b"TITLE=Song"].concat()
        );
    }

    #[test]
    fn a_bitrate_opus_cannot_do_is_refused() {
        assert!(Encoder::new(2, 0).is_err());
    }
}
