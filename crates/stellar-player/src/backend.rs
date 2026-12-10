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
    fn pause(&self) -> Result<(), anyhow::Error>;
    fn unpause(&self) -> Result<(), anyhow::Error>;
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
    Pause,
    Unpause,
}

impl CpalBackendTask {
    pub fn spawn(
        cancellation_token: CancellationToken,
        backend_event_tx: mpsc::UnboundedSender<BackendEvent>,
        progress_seconds: Arc<AtomicF64>,
    ) -> Result<Self, anyhow::Error> {
        let host = cpal::default_host();

        let Some(device) = host.default_output_device() else {
            anyhow::bail!("No output devices available");
        };

        let output_config = device
            .default_output_config()
            .context("Failed to get default output config")?;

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

        let (data_event_tx, data_event_rx) = tokio::sync::mpsc::unbounded_channel();
        let (data_message_tx, data_message_rx) = tokio::sync::mpsc::unbounded_channel();

        let error_callback = |err| error!(?err, "cpal error");

        let stream = match output_config.sample_format() {
            SampleFormat::I8 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i8>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::I16 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i16>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::I32 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i32>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::I64 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<i64>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::U8 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u8>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::U16 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u16>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::U32 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u32>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::U64 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<u64>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::F32 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<f32>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            SampleFormat::F64 => device.build_output_stream(
                output_config.config(),
                make_data_callback::<f64>(
                    data_message_rx,
                    data_event_tx,
                    progress_seconds.clone(),
                    samples_per_second,
                ),
                error_callback,
                None,
            )?,
            other => anyhow::bail!("Unsupported sample format: {other:?}"),
        };

        let (backend_message_tx, backend_message_rx) = mpsc::unbounded_channel();

        tokio::spawn({
            let cancellation_token = cancellation_token.clone();
            async move {
                debug!("Cpal backend task starting");

                let mut backend = CpalBackend {
                    stream,
                    data_message_tx,
                    data_event_rx,
                    sample_rate,
                    channels,
                    backend_message_rx,
                    backend_event_tx,
                    progress_seconds,
                    is_paused: false,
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
            message_tx: backend_message_tx,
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

    fn pause(&self) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(CpalBackendMessage::Pause)
            .map_err(|_| anyhow::anyhow!("Failed to send, cpal backend task has been dropped"))?;

        Ok(())
    }

    fn unpause(&self) -> Result<(), anyhow::Error> {
        self.message_tx
            .send(CpalBackendMessage::Unpause)
            .map_err(|_| anyhow::anyhow!("Failed to send, cpal backend task has been dropped"))?;

        Ok(())
    }
}

/// Owned state for the cpal backend task
struct CpalBackend {
    stream: Stream,
    data_message_tx: mpsc::UnboundedSender<DataCallbackMessage>,
    data_event_rx: mpsc::UnboundedReceiver<DataCallbackEvent>,
    sample_rate: usize,
    channels: usize,
    backend_event_tx: mpsc::UnboundedSender<BackendEvent>,
    backend_message_rx: mpsc::UnboundedReceiver<CpalBackendMessage>,
    progress_seconds: Arc<AtomicF64>,
    is_paused: bool,
}

impl CpalBackend {
    async fn run(&mut self, cancellation_token: CancellationToken) -> Result<(), anyhow::Error> {
        loop {
            tokio::select! {
                Some(message) = self.backend_message_rx.recv() => {
                    if let Err(error) = self.handle_backend_message(message) {
                        error!(?error, "Failed to handle backend message");
                    }
                }

                Some(event) = self.data_event_rx.recv() => {
                    if let Err(error) = self.handle_data_event(event) {
                        error!(?error, "Failed to handle data callback event");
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

    fn handle_backend_message(&mut self, message: CpalBackendMessage) -> Result<(), anyhow::Error> {
        match message {
            CpalBackendMessage::Play { path } => {
                let (consumer, done, thread) =
                    crate::decode::spawn_decode(path, self.sample_rate, self.channels)?;

                self.data_message_tx
                    .send(DataCallbackMessage::PlayNow {
                        buffer: DataCallbackBuffer {
                            buffer: consumer,
                            done,
                            thread,
                        },
                    })
                    .map_err(|_| anyhow::anyhow!("Failed to send, data callback dropped"))?;

                if self.is_paused {
                    // If the stream is paused, reset progress.
                    // If the stream is playing, the data callback will update progress next time it runs.
                    self.progress_seconds.store(0.0, Ordering::Relaxed);
                } else {
                    self.ensure_playing()?;
                }
            }
            CpalBackendMessage::PlayNext { path } => {
                let (consumer, done, thread) =
                    crate::decode::spawn_decode(path, self.sample_rate, self.channels)?;

                self.data_message_tx
                    .send(DataCallbackMessage::PlayNext {
                        buffer: DataCallbackBuffer {
                            buffer: consumer,
                            done,
                            thread,
                        },
                    })
                    .map_err(|_| anyhow::anyhow!("Failed to send, data callback dropped"))?;

                if !self.is_paused {
                    self.ensure_playing()?;
                }
            }
            CpalBackendMessage::Pause => {
                if !self.is_paused {
                    // Start fading out in the data callback. When the fade finishes, it sends
                    // DataCallbackEvent::FadeOutFinished so we can pause the output stream.
                    self.data_message_tx
                        .send(DataCallbackMessage::FadeOut)
                        .map_err(|_| anyhow::anyhow!("Failed to send, data callback dropped"))?;

                    self.is_paused = true;
                }
            }
            CpalBackendMessage::Unpause => {
                self.ensure_playing()?;

                self.is_paused = false;
            }
        }

        Ok(())
    }

    fn handle_data_event(&mut self, event: DataCallbackEvent) -> Result<(), anyhow::Error> {
        match event {
            DataCallbackEvent::BufferFinished { has_more } => {
                self.backend_event_tx.send(BackendEvent::Finished)?;

                if !has_more {
                    self.stream.pause()?;
                }

                Ok(())
            }
            DataCallbackEvent::FadeOutFinished => {
                // If we're still paused, pause the output stream
                if self.is_paused {
                    tracing::debug!(
                        "Received DataCallbackEvent::FadeOutFinished, pausing output stream"
                    );

                    self.stream.pause()?;
                } else {
                }

                Ok(())
            }
        }
    }

    fn ensure_playing(&mut self) -> Result<(), anyhow::Error> {
        // Play the output stream
        self.stream.play()?;

        // Start fading in in the data callback
        self.data_message_tx
            .send(DataCallbackMessage::FadeIn)
            .map_err(|_| anyhow::anyhow!("Failed to send, data callback dropped"))?;

        Ok(())
    }
}

fn make_data_callback<T: Sample + FromSample<f32>>(
    mut rx: mpsc::UnboundedReceiver<DataCallbackMessage>,
    event_tx: mpsc::UnboundedSender<DataCallbackEvent>,
    progress_seconds: Arc<AtomicF64>,
    samples_per_second: f64,
) -> impl FnMut(&mut [T], &OutputCallbackInfo) {
    let mut state = DataCallbackState {
        current: None,
        next: None,

        current_progress_samples: 0,
    };

    // Fade takes `PAUSE_UNPAUSE_FADE_SECONDS` to change from 0 to 1
    let fade_samples_total = (FADE_SECONDS * samples_per_second) as usize;
    // Set to the max when fading in and zero when fading out
    let mut fade_samples_target = fade_samples_total;
    // Start at zero and fade in when first playing
    let mut fade_samples_current = 0;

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
                DataCallbackMessage::FadeIn => {
                    // Start fading in by setting the target to the max
                    fade_samples_target = fade_samples_total;
                }
                DataCallbackMessage::FadeOut => {
                    // Start fading out by setting the target to zero
                    fade_samples_target = 0;
                }
            }
        }

        // Read from current buffer
        if let Some(current) = &mut state.current {
            let mut buffer_iter = current.buffer.pop_iter();

            let mut samples = 0;

            for output_sample in output_buffer {
                let buffer_sample = match buffer_iter.next() {
                    Some(buffer_sample) => {
                        samples += 1;
                        buffer_sample
                    }
                    None => {
                        // Fill with 0's to overwrite the previous data
                        0.0
                    }
                };

                // Calculate multiplier from fading in/out
                let fade_multiplier = fade_samples_current as f32 / fade_samples_total as f32;

                if fade_samples_current < fade_samples_target {
                    // Fading in
                    fade_samples_current += 1;

                    if fade_samples_current == fade_samples_target {
                        tracing::debug!("Finished fading in");
                    }
                } else if fade_samples_current > fade_samples_target {
                    // Fading out
                    fade_samples_current -= 1;

                    if fade_samples_current == fade_samples_target {
                        tracing::debug!(
                            "Finished fading out, sending DataCallbackEvent::FadeOutFinished"
                        );
                        let _ = event_tx.send(DataCallbackEvent::FadeOutFinished);
                    }
                }

                let buffer_sample = buffer_sample * fade_multiplier;

                *output_sample = Sample::from_sample(buffer_sample);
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

            let _ = event_tx.send(DataCallbackEvent::BufferFinished {
                has_more: state.current.is_some(),
            });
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
    FadeIn,
    FadeOut,
}

enum DataCallbackEvent {
    /// Sent when the data callback finishes the current buffer.
    BufferFinished {
        /// Whether there is another buffer to play next.
        has_more: bool,
    },
    FadeOutFinished,
}

struct DataCallbackBuffer {
    buffer: CachingCons<Arc<HeapRb<f32>>>,
    done: Arc<AtomicBool>,
    thread: Thread,
}

/// How long to fade in/out when starting/pausing, in seconds.
const FADE_SECONDS: f64 = 0.01;
