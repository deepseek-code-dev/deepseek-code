use super::*;
use crate::{
    driver::{
        tasks::error::{Error, Result},
        Channels,
        DecodeConfig,
        DecodeMode,
    },
    events::context_data::{RtpData, VoiceData},
};
use discortp::{rtp::RtpExtensionPacket, Packet, PacketSize};
use opus2::{Decoder as OpusDecoder, ErrorCode};
use tracing::{error, warn};

#[derive(Debug)]
pub struct SsrcState {
    playout_buffer: PlayoutBuffer,
    decoder: OpusDecoder,
    decode_size: PacketDecodeSize,
    pub(crate) prune_time: Instant,
    pub(crate) disconnected: bool,
    channels: Channels,
}

impl SsrcState {
    pub fn new(pkt: &RtpPacket<'_>, _crypto_mode: CryptoMode, config: &Config) -> Self {
        let playout_capacity = config.playout_buffer_length.get() + config.playout_spike_length;
        let (sample_rate, channels) = match config.decode_mode {
            DecodeMode::Decode(config) => (config.sample_rate, config.channels),
            DecodeMode::Decrypt | DecodeMode::Pass => Default::default(),
        };

        Self {
            playout_buffer: PlayoutBuffer::new(usize::from(playout_capacity), pkt.get_sequence().0),
            decoder: OpusDecoder::new(sample_rate.into(), channels.into())
                .expect("Failed to create new Opus decoder for source."),
            decode_size: PacketDecodeSize::TwentyMillis,
            prune_time: Instant::now() + config.decode_state_timeout.into(),
            disconnected: false,
            channels,
        }
    }

    pub fn reconfigure_decoder(&mut self, config: DecodeConfig) {
        self.decoder = OpusDecoder::new(config.sample_rate.into(), config.channels.into())
            .expect("Failed to create new Opus decoder for source.");

        self.channels = config.channels;
    }

    pub fn store_packet(&mut self, packet: StoredPacket, config: &Config) {
        self.playout_buffer.store_packet(packet, config);
    }

    pub fn skip_packet(&mut self, seq: RtpSequence) {
        self.playout_buffer.skip_packet(seq);
    }

    pub fn refresh_timer(&mut self, state_timeout: Duration) {
        if !self.disconnected {
            self.prune_time = Instant::now() + state_timeout;
        }
    }

    pub fn get_voice_tick(&mut self, config: &Config) -> Result<Option<VoiceData>> {
        // Acquire a packet from the playout buffer:
        // Update nexts, lasts...
        // different cases: null packet who we want to decode as a miss, and packet who we must ignore temporarily.
        let m_pkt = self.playout_buffer.fetch_packet(config);
        let pkt = match m_pkt {
            PacketLookup::Packet(packet) => Some(packet),
            PacketLookup::MissedPacket => None,
            PacketLookup::Filling => return Ok(None),
        };

        let mut out = VoiceData {
            packet: None,
            decoded_voice: None,
        };

        let should_decode = config.decode_mode.should_decode();
        if let Some(StoredPacket {
            packet,
            decrypted,
            payload_offset,
            payload_end_pad,
        }) = pkt
        {
            let rtp = RtpPacket::new(&packet).unwrap();

            let payload = rtp.payload();
            // Keep the bounds verified during UDP receive, including DAVE and RTP padding.
            // A transport-only suffix includes non-Opus bytes.
            let end = payload
                .len()
                .checked_sub(payload_end_pad)
                .ok_or(Error::IllegalVoicePacket)?;
            let opus = payload
                .get(payload_offset..end)
                .ok_or(Error::IllegalVoicePacket)?;

            // We still need to compute missed packets here in case of long loss chains or similar.
            // This occurs due to the fallback in 'store_packet' (i.e., empty buffer and massive seq difference).
            // Normal losses should be handled by the below `else` branch.
            let new_seq: u16 = rtp.get_sequence().into();
            let missed_packets = new_seq.saturating_sub(self.playout_buffer.next_seq().0);

            // TODO: maybe hand over audio and extension indices alongside packet?
            let (audio, _packet_size) = self.scan_and_decode(
                opus,
                // The verified offset has already skipped RTP extensions.
                false,
                missed_packets,
                should_decode && decrypted,
            )?;

            let rtp_data = RtpData {
                packet,
                payload_offset,
                payload_end_pad,
            };

            out.packet = Some(rtp_data);
            out.decoded_voice = audio;
        } else if should_decode {
            let mut audio = vec![0; self.decode_size.len()];
            let dest_samples = (&mut audio[..])
                .try_into()
                .expect("Decode logic will cap decode buffer size at i32::MAX.");
            let len = self.decoder.decode(&[], dest_samples, false)?;
            audio.truncate(2 * len);

            out.decoded_voice = Some(audio);
        }

        Ok(Some(out))
    }

    fn scan_and_decode(
        &mut self,
        data: &[u8],
        extension: bool,
        missed_packets: u16,
        decode: bool,
    ) -> Result<(Option<Vec<i16>>, usize)> {
        let start = if extension {
            RtpExtensionPacket::new(data)
                .map(|pkt| pkt.packet_size())
                .ok_or_else(|| {
                    error!("Extension packet indicated, but insufficient space.");
                    Error::IllegalVoicePacket
                })
        } else {
            Ok(0)
        }?;

        let pkt = if decode {
            let mut out = vec![0; self.decode_size.len()];

            for _ in 0..missed_packets {
                let dest_samples = (&mut out[..])
                    .try_into()
                    .expect("Decode logic will cap decode buffer size at i32::MAX.");
                if let Err(e) = self.decoder.decode(&[], dest_samples, false) {
                    warn!("Issue while decoding for missed packet: {:?}.", e);
                }
            }

            // In general, we should expect 20 ms frames.
            // However, Discord occasionally like to surprise us with something bigger.
            // This is *sender-dependent behaviour*.
            //
            // This should scan up to find the "correct" size that a source is using,
            // and then remember that.
            loop {
                let tried_audio_len = self.decoder.decode(&data[start..], &mut out, false);
                match tried_audio_len {
                    Ok(audio_len) => {
                        // Decoding to stereo: audio_len refers to sample count irrespective of channel count.
                        // => multiply by number of channels.
                        out.truncate(self.channels.channels() * audio_len);

                        break;
                    },
                    Err(e) if e.code() == ErrorCode::BufferTooSmall => {
                        if self.decode_size.can_bump_up() {
                            self.decode_size = self.decode_size.bump_up();
                            out = vec![0; self.decode_size.len()];
                        } else {
                            error!("Received packet larger than Opus standard maximum,");
                            return Err(Error::IllegalVoicePacket);
                        }
                    },
                    Err(e) => {
                        error!("Failed to decode received packet: {:?}.", e);
                        return Err(e.into());
                    },
                }
            }

            Some(out)
        } else {
            None
        };

        Ok((pkt, data.len() - start))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use discortp::rtp::MutableRtpPacket;
    use opus2::{Application, Channels as OpusChannels, Encoder};

    /// Plays 25 frames of a chord, each followed by `tail` and holding `head` before the audio.
    /// The bounds name both, as DAVE and the transport do.
    fn heard(head: &[u8], tail: &[u8]) -> Vec<i16> {
        let config = Config::default().decode_mode(DecodeMode::Decode(DecodeConfig::default()));
        let mut encoder = Encoder::new(48_000, OpusChannels::Stereo, Application::Audio).unwrap();
        let mut state = None;
        let mut out = vec![];
        for n in 0..25u16 {
            let pcm: Vec<i16> = (0..960)
                .flat_map(|i| {
                    let t = (f64::from(n) * 960.0 + f64::from(i)) / 48_000.0;
                    let v = [220.0, 1_300.0, 5_100.0]
                        .iter()
                        .map(|f| (t * f * std::f64::consts::TAU).sin() * 4_000.0)
                        .sum::<f64>() as i16;
                    [v, v]
                })
                .collect();
            let audio = encoder.encode_vec(&pcm, 1_000).unwrap();
            let mut bytes = vec![0u8; MutableRtpPacket::minimum_packet_size()];
            bytes.extend(head.iter().chain(&audio).chain(tail));
            let mut rtp = MutableRtpPacket::new(&mut bytes[..]).unwrap();
            rtp.set_version(RTP_VERSION);
            rtp.set_payload_type(RTP_PROFILE_TYPE);
            rtp.set_sequence((1_000 + n).into());
            rtp.set_timestamp((48_000 + u32::from(n) * 960).into());
            let state = state.get_or_insert_with(|| {
                SsrcState::new(&rtp.to_immutable(), CryptoMode::Aes256Gcm, &config)
            });
            state.store_packet(
                StoredPacket {
                    packet: bytes.into(),
                    decrypted: true,
                    payload_offset: head.len(),
                    payload_end_pad: tail.len(),
                },
                &config,
            );
            if let Some(voice) = state.get_voice_tick(&config).unwrap() {
                out.extend(voice.decoded_voice.unwrap());
            }
        }
        out
    }

    #[test]
    fn bytes_around_the_opus_frame_do_not_change_what_is_heard() {
        let clean = heard(&[], &[]);
        assert!(clean.iter().any(|s| s.unsigned_abs() > 5_000));
        // A DAVE trailer (tag, nonce, size, marker) and the transport's tag and nonce.
        let tail: Vec<u8> = (0..32u8).map(|i| 0xFA ^ i.wrapping_mul(37)).collect();
        assert_eq!(heard(&[0x32, 0x10, 0xFF, 0x90], &tail), clean);
    }
}
