use crate::atomic_float::AtomicF64;
use anyhow::Context;
use cpal::{
    FromSample, OutputCallbackInfo, Sample, SampleFormat, Stream,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use ringbuf::{
    CachingCons, HeapRb,
    traits::{Consumer, Observer},
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::Thread,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, warn};

pub trait Backend: Send + Sync {
    fn play(&self, path: PathBuf) -> Result<(), anyhow::Error>;
    fn play_next(&self, path: PathBuf) -> Result<(), anyhow::Error>;
}

#[derive(Debug)]
pub enum BackendEvent {
    Finished,
}

/// Handle to the cpal backend task
pub struct CpalBackendTask {
    cancellation_token: CancellationToken,
    message_tx: mpsc::UnboundedSender<CpalBackendMessage>,
}

/// Messages to the cpal backend task
pub enum CpalBackendMessage {
    Play { path: PathBuf },
    PlayNext { path: PathBuf },
}

impl CpalBackendTask {
    pub fn spawn(
        cancellation_token: CancellationToken,
        event_tx: mpsc::UnboundedSender<BackendEvent>,
        progress_seconds: Arc<AtomicF64>,
    ) -> Result<Self, anyhow::Error> {
        let host = cpal::default_host();

        let Some(device) = host.default_output_device() else {
            anyhow::bail!("No output devices available");
        };

        let supported_output_configs = device
            .supported_output_configs()
            .context("Failed to get supported output configs")?;

        let output_config_range = supported_output_configs
            .max_by(|a, b| a.cmp_default_heuristics(b))
            .ok_or_else(|| anyhow::anyhow!("Failed to choose output config"))?;

        let output_config = output_config_range
            .try_with_standard_sample_rate()
            .unwrap_or_else(|| output_config_range.with_max_sample_rate());

        debug!(
            channels = output_config.channels(),
            sample_rate = output_config.sample_rate(),
            sample_format = ?output_config.sample_format(),
            buffer_size = ?output_config.buffer_size(),
            "Configured output"
        );

        let sample_rate = output_config.sample_rate() as usize;
        let channels = output_config.channels() as usize;

        let samples_per_second = sample_rate as f64 * channels as f64;

        let (data_tx, data_rx) = tokio::sync::mpsc::unbounded_channel();

        let error_callback = |err| error!(?err, "cpal error");

        let stream = match output_config.sample_format() {
            SampleFormat::I8 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i8>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::I16 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i16>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::I32 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i32>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::I64 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i64>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::U8 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u8>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::U16 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u16>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::U32 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u32>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::U64 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u64>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::F32 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<f32>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            SampleFormat::F64 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<f64>(data_rx, event_tx, progress_seconds, samples_per_second),
                error_callback,
                None,
            )?,
            other => anyhow::bail!("Unsupported sample format: {other:?}"),
        };

        stream.play().context("Failed to start stream")?;

        let (message_tx, message_rx) = mpsc::unbounded_channel();

        tokio::spawn({
            let cancellation_token = cancellation_token.clone();
            async move {
                debug!("Cpal backend task starting");

                let mut backend = CpalBackend {
                    stream,
                    data_tx,
                    sample_rate,
                    channels,
                    message_rx,
                };

                let result = backend.run(cancellation_token).await;

                if let Err(error) = result {
                    error!(?error, "Cpal backend task errored");
                } else {
                    debug!("Cpal backend task finished");
                }
            }
        });

        Ok(Self {
            cancellation_token,
            message_tx,
        })
    }

    pub fn cancel(&self) {
        debug!("Cancelling cpal backend task");
        self.cancellation_token.cancel();
    }
}

impl Backend for CpalBackendTask {
    fn play(&self, path: PathBuf) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(CpalBackendMessage::Play { path })
            .map_err(|_| anyhow::anyhow!("Failed to send, cpal backend task has been dropped"))?;

        Ok(())
    }

    fn play_next(&self, path: PathBuf) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(CpalBackendMessage::PlayNext { path })
            .map_err(|_| anyhow::anyhow!("Failed to send, cpal backend task has been dropped"))?;

        Ok(())
    }
}

/// Owned state for the cpal backend task
struct CpalBackend {
    stream: Stream,
    data_tx: mpsc::UnboundedSender<DataCallbackMessage>,
    sample_rate: usize,
    channels: usize,
    message_rx: mpsc::UnboundedReceiver<CpalBackendMessage>,
}

impl CpalBackend {
    async fn run(&mut self, cancellation_token: CancellationToken) -> Result<(), anyhow::Error> {
        loop {
            tokio::select! {
                Some(message) = self.message_rx.recv() => {
                    if let Err(error) = self.handle_message(message) {
                        error!(?error, "Failed to handle message");
                    }
                }

                _ = cancellation_token.cancelled() => {
                    debug!("Cancelled");
                    break;
                }
            }
        }

        Ok(())
    }

    fn handle_message(&mut self, message: CpalBackendMessage) -> Result<(), anyhow::Error> {
        match message {
            CpalBackendMessage::Play { path } => {
                let (consumer, done, thread) =
                    crate::decode::spawn_decode(path, self.sample_rate, self.channels)?;

                self.data_tx
                    .send(DataCallbackMessage::PlayNow {
                        buffer: DataCallbackBuffer {
                            buffer: consumer,
                            done,
                            thread,
                        },
                    })
                    .map_err(|_| anyhow::anyhow!("Failed to send, data callback dropped"))?;
            }
            CpalBackendMessage::PlayNext { path } => {
                let (consumer, done, thread) =
                    crate::decode::spawn_decode(path, self.sample_rate, self.channels)?;

                self.data_tx
                    .send(DataCallbackMessage::PlayNext {
                        buffer: DataCallbackBuffer {
                            buffer: consumer,
                            done,
                            thread,
                        },
                    })
                    .map_err(|_| anyhow::anyhow!("Failed to send, data callback dropped"))?;
            }
        }

        Ok(())
    }
}

fn make_data_callback<T: Sample + FromSample<f32>>(
    mut rx: mpsc::UnboundedReceiver<DataCallbackMessage>,
    event_tx: mpsc::UnboundedSender<BackendEvent>,
    progress_seconds: Arc<AtomicF64>,
    samples_per_second: f64,
) -> impl FnMut(&mut [T], &OutputCallbackInfo) {
    let mut state = DataCallbackState {
        current: None,
        next: None,

        current_progress_samples: 0,
    };

    move |output_buffer, _| {
        // Handle messages
        while let Ok(message) = rx.try_recv() {
            match message {
                DataCallbackMessage::PlayNow { buffer } => {
                    state.current = Some(buffer);
                    state.current_progress_samples = 0;
                }
                DataCallbackMessage::PlayNext { buffer } => {
                    state.next = Some(buffer);
                }
            }
        }

        // Read from current buffer
        if let Some(current) = &mut state.current {
            let mut buffer_iter = current.buffer.pop_iter();

            let mut samples = 0;

            for output_sample in output_buffer {
                let Some(buffer_sample) = buffer_iter.next() else {
                    break;
                };
                *output_sample = Sample::from_sample(buffer_sample);
                samples += 1;
            }

            // Update progress
            state.current_progress_samples += samples;
            progress_seconds.store(
                state.current_progress_samples as f64 / samples_per_second,
                Ordering::Relaxed,
            );

            // Wake decoder thread
            current.thread.unpark();
        }

        if state
            .current
            .as_ref()
            .is_some_and(|current| current.buffer.is_empty() && current.done.load(Ordering::SeqCst))
        {
            debug!("Finished current buffer");

            state.current = state.next.take();
            state.next = None;
            state.current_progress_samples = 0;

            let _ = event_tx.send(BackendEvent::Finished);
        } else if state
            .current
            .as_ref()
            .is_some_and(|current| current.buffer.is_empty())
        {
            warn!("Underrun!");
        }
    }
}

struct DataCallbackState {
    current: Option<DataCallbackBuffer>,
    next: Option<DataCallbackBuffer>,

    current_progress_samples: usize,
}

enum DataCallbackMessage {
    PlayNow { buffer: DataCallbackBuffer },
    PlayNext { buffer: DataCallbackBuffer },
}

struct DataCallbackBuffer {
    buffer: CachingCons<Arc<HeapRb<f32>>>,
    done: Arc<AtomicBool>,
    thread: Thread,
}
