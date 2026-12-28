//! Lock-free SPSC audio ring buffer and `cpal` output stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};

/// Fixed output sample rate produced by the decoder engine.
pub const SAMPLE_RATE: u32 = 48_000;
/// Fixed interleaved output channel count (stereo).
pub const CHANNELS: u16 = 2;
/// Maximum frames requested from a decoder in a single render call.
pub const MAX_FRAMES: u32 = 4_096;

/// Producer side of the lock-free audio ring buffer, owned by the audio worker.
pub struct AudioRingProducer {
    producer: Producer<f32>,
    capacity: usize,
    written: u64,
    cleared_at: u64,
    discard_until: Arc<AtomicU64>,
}

/// Consumer side of the lock-free audio ring buffer, owned by the `cpal` RT callback.
pub struct AudioRingConsumer {
    consumer: Consumer<f32>,
    read: u64,
    discard_until: Arc<AtomicU64>,
}

/// Creates a paired lock-free SPSC audio ring buffer holding `capacity_samples` `f32` samples.
#[must_use]
pub fn audio_ring(capacity_samples: usize) -> (AudioRingProducer, AudioRingConsumer) {
    let capacity = capacity_samples.max(usize::from(CHANNELS));
    let (producer, consumer) = RingBuffer::new(capacity);
    let discard_until = Arc::new(AtomicU64::new(0));
    (
        AudioRingProducer {
            producer,
            capacity,
            written: 0,
            cleared_at: 0,
            discard_until: Arc::clone(&discard_until),
        },
        AudioRingConsumer {
            consumer,
            read: 0,
            discard_until,
        },
    )
}

impl AudioRingProducer {
    /// Pushes interleaved samples scaled by `gain` into the ring, returning how
    /// many samples were written.
    pub fn push_samples(&mut self, samples: &[f32], gain: f32) -> usize {
        let count = samples.len().min(self.producer.slots());
        if count == 0 {
            return 0;
        }
        let Ok(chunk) = self.producer.write_chunk_uninit(count) else {
            return 0;
        };
        let written = chunk.fill_from_iter(samples[..count].iter().map(|&sample| sample * gain));
        self.written = self.written.saturating_add(written as u64);
        written
    }

    /// Signals the consumer to discard all samples written up to this point
    /// without locking or blocking the real-time audio callback.
    pub fn clear(&mut self) {
        self.cleared_at = self.written;
        self.discard_until.store(self.written, Ordering::Release);
    }

    /// Number of live (un-discarded) samples currently sitting in the ring buffer.
    #[must_use]
    pub fn buffered_samples(&self) -> usize {
        let in_ring = self.capacity.saturating_sub(self.producer.slots());
        let live =
            usize::try_from(self.written.saturating_sub(self.cleared_at)).unwrap_or(usize::MAX);
        in_ring.min(live)
    }

    /// Number of whole stereo frames that can be written without overflowing.
    #[must_use]
    pub fn free_frames(&self) -> u32 {
        u32::try_from(self.producer.slots() / usize::from(CHANNELS)).unwrap_or(u32::MAX)
    }

    /// Returns `true` when no samples remain buffered for the output device.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buffered_samples() == 0
    }
}

impl AudioRingConsumer {
    /// Fills `out` with the next samples from the ring, padding with silence on
    /// underrun. Real-time safe: performs no locks and no heap allocations.
    pub fn fill_output(&mut self, out: &mut [f32]) {
        let target = self.discard_until.load(Ordering::Acquire);
        if self.read < target {
            let pending = usize::try_from(target - self.read).unwrap_or(usize::MAX);
            let to_skip = pending.min(self.consumer.slots());
            if to_skip > 0
                && let Ok(chunk) = self.consumer.read_chunk(to_skip)
            {
                chunk.commit_all();
                self.read = self.read.saturating_add(to_skip as u64);
            }
        }

        let to_read = out.len().min(self.consumer.slots());
        let mut copied = 0;
        if to_read > 0
            && let Ok(chunk) = self.consumer.read_chunk(to_read)
        {
            let (first, second) = chunk.as_slices();
            out[..first.len()].copy_from_slice(first);
            let total = first.len() + second.len();
            if !second.is_empty() {
                out[first.len()..total].copy_from_slice(second);
            }
            chunk.commit_all();
            self.read = self.read.saturating_add(total as u64);
            copied = total;
        }
        out[copied..].fill(0.0);
    }
}

/// Active `cpal` audio output stream. Stops when dropped.
pub struct AudioOutput {
    _stream: cpal::Stream,
}

/// Opens the default `cpal` output device at [`SAMPLE_RATE`] / [`CHANNELS`] and
/// moves `consumer` into the real-time callback.
pub fn start_cpal_output(mut consumer: AudioRingConsumer) -> Result<AudioOutput, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_owned())?;
    let config = cpal::StreamConfig {
        channels: CHANNELS,
        sample_rate: cpal::SampleRate(SAMPLE_RATE),
        buffer_size: cpal::BufferSize::Default,
    };
    let stream = device
        .build_output_stream(
            &config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                consumer.fill_output(out);
            },
            |err| log::error!("audio output: {err}"),
            None,
        )
        .map_err(|err| err.to_string())?;
    stream.play().map_err(|err| err.to_string())?;
    Ok(AudioOutput { _stream: stream })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_transfers_scaled_samples_and_pads_underrun_with_silence() {
        let (mut tx, mut rx) = audio_ring(16);
        assert!(tx.is_empty());

        let written = tx.push_samples(&[1.0, -1.0, 0.5, -0.5], 0.5);
        assert_eq!(written, 4);
        assert_eq!(tx.buffered_samples(), 4);

        let mut out = [99.0; 6];
        rx.fill_output(&mut out);
        assert_eq!(out, [0.5, -0.5, 0.25, -0.25, 0.0, 0.0]);
        assert!(tx.is_empty());
    }

    #[test]
    fn clear_discards_stale_samples_without_dropping_subsequent_writes() {
        let (mut tx, mut rx) = audio_ring(16);
        tx.push_samples(&[1.0, 2.0, 3.0, 4.0], 1.0);
        tx.clear();
        tx.push_samples(&[10.0, 20.0], 1.0);

        let mut out = [0.0; 4];
        rx.fill_output(&mut out);
        assert_eq!(out, [10.0, 20.0, 0.0, 0.0]);
        assert!(tx.is_empty());
    }

    #[test]
    fn ring_handles_wraparound_across_multiple_chunks() {
        let (mut tx, mut rx) = audio_ring(8);
        tx.push_samples(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 1.0);
        let mut out = [0.0; 4];
        rx.fill_output(&mut out);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);

        // Writing 6 samples now wraps around the end of the 8-slot ring.
        assert_eq!(tx.push_samples(&[7.0, 8.0, 9.0, 10.0, 11.0, 12.0], 1.0), 6);
        let mut out2 = [0.0; 8];
        rx.fill_output(&mut out2);
        assert_eq!(out2, [5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0]);
    }
}
