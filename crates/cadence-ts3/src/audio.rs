//! Voice packets.
//!
//! TeamSpeak music is sent as `OpusMusic` packets: one Opus frame of 960 samples (20 ms at
//! 48 kHz, stereo) per voice packet, with the payload `[packet id u16][codec u8][opus
//! data]`. The packet id increases by one for every voice packet and wraps at 65 535. An
//! empty packet marks the end of a transmission.

use std::time::{Duration, Instant};

use tsproto_packets::packets::{AudioData, CodecType, OutAudio, OutPacket};

/// Length of one voice packet's audio.
pub const FRAME: Duration = Duration::from_millis(20);

#[derive(Debug, Default)]
pub struct VoiceSender {
    packet_id: u16,
}

impl VoiceSender {
    pub fn new() -> Self {
        Self { packet_id: 0 }
    }

    pub fn packet_id(&self) -> u16 {
        self.packet_id
    }

    fn next_id(&mut self) -> u16 {
        let id = self.packet_id;
        self.packet_id = self.packet_id.wrapping_add(1);
        id
    }

    /// One voice packet carrying an encoded Opus frame.
    pub fn frame(&mut self, opus: &[u8]) -> OutPacket {
        let id = self.next_id();
        OutAudio::new(&AudioData::C2S {
            id,
            codec: CodecType::OpusMusic,
            data: opus,
        })
    }

    /// The empty packet that tells the server the transmission is over.
    pub fn end(&mut self) -> OutPacket {
        let id = self.next_id();
        OutAudio::new(&AudioData::C2S {
            id,
            codec: CodecType::OpusMusic,
            data: &[],
        })
    }
}

/// The time at which a frame must be sent so the stream keeps its real-time pace.
///
/// `start` is when the first frame was sent; frame `index` (counting from zero) is due
/// `index + 1` frame lengths later, so a sender that got ahead of schedule waits and one
/// that fell behind does not burst.
pub fn frame_deadline(start: Instant, index: u32) -> Instant {
    start + FRAME * (index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_packets_carry_the_packet_id_the_music_codec_and_the_frame() {
        let mut sender = VoiceSender::new();
        let packet = sender.frame(&[1, 2, 3, 4]);
        let content = packet.content();
        assert_eq!(&content[..2], &0u16.to_be_bytes());
        assert_eq!(
            content[2],
            num_traits::ToPrimitive::to_u8(&CodecType::OpusMusic).unwrap()
        );
        assert_eq!(&content[3..], &[1, 2, 3, 4]);
        assert_eq!(
            packet.header().packet_type(),
            tsproto_packets::packets::PacketType::Voice
        );
        assert_eq!(sender.packet_id(), 1);

        let end = sender.end();
        assert_eq!(&end.content()[..2], &1u16.to_be_bytes());
        assert_eq!(end.content().len(), 3, "the end packet carries no audio");
    }

    #[test]
    fn packet_ids_wrap_after_65_535() {
        let mut sender = VoiceSender {
            packet_id: u16::MAX,
        };
        assert_eq!(sender.frame(&[]).content()[..2], u16::MAX.to_be_bytes());
        assert_eq!(sender.frame(&[]).content()[..2], 0u16.to_be_bytes());
    }

    #[test]
    fn frames_keep_real_time() {
        let start = Instant::now();
        assert_eq!(frame_deadline(start, 0), start + FRAME);
        assert_eq!(frame_deadline(start, 49), start + Duration::from_secs(1));
    }
}
